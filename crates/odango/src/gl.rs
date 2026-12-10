//! GL bring-up on a background thread.
//!
//! Loading the GPU driver (EGL display init) is the most expensive part of
//! startup, and it does not need the window. It runs in parallel with window
//! creation, font loading and shell spawn on the main thread: the context is
//! made current *surfaceless* here so shaders compile off the main thread too,
//! then handed over and bound to the window surface (`docs/DESIGN.md` §4.4).

use std::error::Error;
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread;

use glutin::api::egl::config::Config;
use glutin::api::egl::context::NotCurrentContext;
use glutin::api::egl::display::Display;
use glutin::config::{ConfigTemplateBuilder, GlConfig};
use glutin::context::{ContextApi, ContextAttributesBuilder, PossiblyCurrentGlContext, Version};
use glutin::display::GlDisplay;
use odango_render::Renderer;
use raw_window_handle::RawDisplayHandle;

/// Warm up the GPU driver: `dlopen` the EGL vendor library (for Mesa:
/// libEGL_mesa → libgallium → libLLVM, ~10 ms of mapping and relocation)
/// before the display connection exists. glvnd resolves the same path once
/// the display is created and finds it already loaded, leaving only the
/// display-specific `eglInitialize` on the critical path.
///
/// The vendor is found the way glvnd finds it: the ICD JSON files in its
/// `egl_vendor.d` directories, lowest file name first. Any failure here only
/// means no warm-up.
fn warm_up() -> Option<()> {
    let path = egl_vendor_files()
        .into_iter()
        .find_map(|file| library_path(&std::fs::read_to_string(file).ok()?))?;
    // SAFETY: loading the EGL vendor library runs its initializers, exactly
    // as glvnd is about to; the handle is leaked so it stays loaded.
    let lib = unsafe { libloading::Library::new(path) }.ok()?;
    std::mem::forget(lib);
    Some(())
}

fn egl_vendor_files() -> Vec<std::path::PathBuf> {
    if let Some(files) = std::env::var_os("__EGL_VENDOR_LIBRARY_FILENAMES") {
        return std::env::split_paths(&files).collect();
    }
    let dirs: Vec<std::path::PathBuf> = match std::env::var_os("__EGL_VENDOR_LIBRARY_DIRS") {
        Some(dirs) => std::env::split_paths(&dirs).collect(),
        None => [
            "/etc/glvnd/egl_vendor.d",
            "/run/opengl-driver/share/glvnd/egl_vendor.d",
            "/usr/local/share/glvnd/egl_vendor.d",
            "/usr/share/glvnd/egl_vendor.d",
        ]
        .iter()
        .map(Into::into)
        .collect(),
    };
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<_> = entries
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        if !files.is_empty() {
            files.sort();
            return files;
        }
    }
    Vec::new()
}

/// Pull `"library_path": "..."` out of a glvnd ICD file without a JSON parser.
fn library_path(json: &str) -> Option<String> {
    let rest = &json[json.find("\"library_path\"")? + 14..];
    let rest = &rest[rest.find('"')? + 1..];
    Some(rest[..rest.find('"')?].to_owned())
}

/// On hybrid CPUs (P/E cores) the driver load runs up to ~1.3x faster on a
/// performance core, and it is the critical path of startup. Restrict this
/// thread to the cores with the highest max frequency; returns the original
/// mask, or `None` when all cores are alike or anything is unknown.
fn pin_to_fastest_cores() -> Option<rustix::thread::CpuSet> {
    use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
    let original = sched_getaffinity(None).ok()?;
    let freq = |cpu: usize| -> Option<u64> {
        std::fs::read_to_string(format!(
            "/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq"
        ))
        .ok()?
        .trim()
        .parse()
        .ok()
    };
    let cpus: Vec<(usize, u64)> = (0..CpuSet::MAX_CPU)
        .filter(|&c| original.is_set(c))
        .map(|c| Some((c, freq(c)?)))
        .collect::<Option<_>>()?;
    let max = cpus.iter().map(|&(_, f)| f).max()?;
    if cpus.iter().all(|&(_, f)| f == max) {
        return None;
    }
    let mut fast = CpuSet::new();
    for &(c, f) in &cpus {
        if f == max {
            fast.set(c);
        }
    }
    sched_setaffinity(None, &fast).ok()?;
    Some(original)
}

/// Give every thread of the process its original CPU mask back — including
/// the driver's worker threads, which inherited the pinned one.
fn unpin_all(original: &rustix::thread::CpuSet) {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return;
    };
    for task in tasks.flatten() {
        let tid = task.file_name().to_str().and_then(|t| t.parse().ok());
        if let Some(pid) = tid.and_then(rustix::process::Pid::from_raw) {
            let _ = rustix::thread::sched_setaffinity(Some(pid), original);
        }
    }
}

/// Skip Mesa's scan of its `drirc.d` directory.
///
/// While initializing a display Mesa parses every XML file there — 18 files,
/// several times over — about 5 ms, half of `eglInitialize`. Every entry in
/// them is a workaround keyed to some other application or engine; none
/// applies to odango, whose options are the drivers' built-in defaults either
/// way. `DRIRC_CONFIGDIR` points Mesa at an empty directory instead.
///
/// Left alone when the user set `DRIRC_CONFIGDIR` or has a system-wide
/// `/etc/drirc` (Mesa skips that one too when the variable is set); the
/// per-user `~/.drirc` is read regardless. The variable is kept out of the
/// shell's environment, so programs run in the terminal are unaffected.
///
/// # Safety
/// Modifies the environment: call while the process is single-threaded.
pub unsafe fn skip_drirc_scan() {
    if std::env::var_os("DRIRC_CONFIGDIR").is_some()
        || std::env::var_os("ODANGO_KEEP_DRIRC").is_some()
        || std::path::Path::new("/etc/drirc").exists()
    {
        return;
    }
    let Some(dir) = cache_dir().map(|d| d.join("drirc.d")) else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    // SAFETY: the caller guarantees no other thread is running.
    unsafe { std::env::set_var("DRIRC_CONFIGDIR", &dir) };
    odango_pty::hide_env_from_children("DRIRC_CONFIGDIR");
}

pub struct GlBoot {
    pub display: Display,
    pub config: Config,
    pub context: NotCurrentContext,
    pub renderer: Renderer,
}

/// The raw display pointer outlives this thread: it belongs to the event loop,
/// which lives for the whole program.
pub struct SendHandle(pub RawDisplayHandle);
unsafe impl Send for SendHandle {}

/// Start the GL thread at process start, before the event loop exists.
///
/// The thread is spawned *first* on purpose: once the driver is being loaded,
/// creating any thread waits on glibc's TLS lock until `dlopen` finishes. It
/// warms the driver up, then waits for the display handle to bring up EGL.
///
/// The result comes back over a channel rather than `join`: tearing the thread
/// down (TLS destructors, stack unmap) takes milliseconds nobody should wait for.
pub fn spawn(
    handle: Receiver<SendHandle>,
    started: std::time::Instant,
) -> Receiver<Result<GlBoot, String>> {
    let (tx, rx) = sync_channel(1);
    thread::Builder::new()
        .name("odango-gl".into())
        .spawn(move || {
            let t = started;
            let tracing = std::env::var_os("ODANGO_TRACE_STARTUP").is_some();
            let mark = |what: &str| {
                if tracing {
                    eprintln!(
                        "[odango-gl] {:6.1} ms  {what}",
                        t.elapsed().as_secs_f64() * 1e3
                    );
                }
            };
            let pinned = pin_to_fastest_cores();
            if warm_up().is_some() {
                mark("EGL vendor library loaded");
            }
            let boot = match handle.recv() {
                Ok(handle) => {
                    mark("display handle received");
                    boot(handle.0, &mark).map_err(|e| e.to_string())
                }
                Err(_) => Err("event loop never started".to_owned()),
            };
            if let Some(original) = pinned {
                unpin_all(&original);
            }
            let _ = tx.send(boot);
        })
        .expect("spawn GL thread");
    rx
}

fn boot(raw: RawDisplayHandle, mark: &dyn Fn(&str)) -> Result<GlBoot, Box<dyn Error>> {
    let display = unsafe { Display::new(raw)? };
    mark("EGL display (driver loaded)");
    let template = ConfigTemplateBuilder::new().with_alpha_size(8).build();
    let config = unsafe { display.find_configs(template)? }
        .reduce(|a, b| {
            if b.num_samples() < a.num_samples() {
                b
            } else {
                a
            }
        })
        .ok_or("no suitable EGL config")?;

    let gl_attrs = ContextAttributesBuilder::new()
        .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
        .build(None);
    let gles_attrs = ContextAttributesBuilder::new()
        .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
        .build(None);
    let (context, gles) = unsafe {
        match display.create_context(&config, &gl_attrs) {
            Ok(c) => (c, false),
            Err(_) => (display.create_context(&config, &gles_attrs)?, true),
        }
    };

    mark("config + context");
    // Compile shaders and create GL objects now, without a window surface.
    let current = context.make_current_surfaceless()?;
    let gl = unsafe { glow::Context::from_loader_function_cstr(|s| display.get_proc_address(s)) };
    let renderer = unsafe { Renderer::new(gl, gles, shader_cache_dir().as_deref())? };
    let context = current.make_not_current()?;
    mark("shaders + GL objects");

    Ok(GlBoot {
        display,
        config,
        context,
        renderer,
    })
}

/// `$XDG_CACHE_HOME/odango` (or `~/.cache/odango`).
fn cache_dir() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".cache")))?;
    Some(base.join("odango"))
}

fn shader_cache_dir() -> Option<std::path::PathBuf> {
    Some(cache_dir()?.join("shaders"))
}

#[cfg(test)]
mod tests {
    use super::library_path;

    #[test]
    fn glvnd_icd_library_path() {
        let json = r#"{
            "file_format_version" : "1.0.0",
            "ICD" : { "library_path" : "/nix/store/x-mesa/lib/libEGL_mesa.so.0" }
        }"#;
        assert_eq!(
            library_path(json).as_deref(),
            Some("/nix/store/x-mesa/lib/libEGL_mesa.so.0")
        );
        assert_eq!(library_path(r#"{"ICD":{}}"#), None);
        assert_eq!(library_path(r#"{"library_path": "#), None);
    }
}
