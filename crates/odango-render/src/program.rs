//! Shader program creation with a program-binary cache.
//!
//! Even with Mesa's own shader cache, `glLinkProgram` costs ~3.5 ms of CPU at
//! startup (GLSL front-end setup before the cache is consulted). Loading a
//! binary from `glGetProgramBinary` skips GLSL entirely. The cache key covers
//! the driver (`GL_RENDERER`, `GL_VERSION`) and the shader sources; a binary
//! the driver rejects anyway (e.g. after a driver rebuild with the same
//! version string) just falls back to a normal link, which rewrites it.

use std::path::{Path, PathBuf};

use glow::HasContext;

const MAGIC: &[u8; 4] = b"ODPB";

pub(crate) enum Link {
    Ready(glow::Program),
    /// Linking was started but not waited for; see [`Link::finish`].
    Pending {
        program: glow::Program,
        shaders: Vec<glow::Shader>,
        save_to: Option<PathBuf>,
    },
}

/// # Safety
/// `gl` must be current on this thread.
pub(crate) unsafe fn create(
    gl: &glow::Context,
    vs: &str,
    fs: &str,
    cache_dir: Option<&Path>,
) -> Result<Link, String> {
    unsafe {
        let binaries = gl.get_parameter_i32(glow::NUM_PROGRAM_BINARY_FORMATS) > 0;
        let path = cache_dir.filter(|_| binaries).map(|dir| {
            let mut h = Fnv::new();
            h.write(gl.get_parameter_string(glow::RENDERER).as_bytes());
            h.write(gl.get_parameter_string(glow::VERSION).as_bytes());
            h.write(vs.as_bytes());
            h.write(fs.as_bytes());
            dir.join(format!("program-{:016x}.bin", h.0))
        });
        if let Some(program) = path.as_deref().and_then(|p| load(gl, p)) {
            return Ok(Link::Ready(program));
        }

        // With KHR_parallel_shader_compile the link may run on a driver
        // thread and is only waited for at the first draw.
        let exts = gl.supported_extensions();
        if exts.contains("GL_KHR_parallel_shader_compile")
            || exts.contains("GL_ARB_parallel_shader_compile")
        {
            gl.max_shader_compiler_threads(u32::MAX);
        }
        // Compile and link without querying any status: a status query forces
        // the work to finish (and, per shader, forces a real compile that the
        // driver's shader cache could otherwise skip).
        let program = gl.create_program()?;
        if path.is_some() {
            gl.program_binary_retrievable_hint(program, true);
        }
        let mut shaders = Vec::new();
        for (kind, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, src);
            gl.compile_shader(shader);
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        Ok(Link::Pending {
            program,
            shaders,
            save_to: path,
        })
    }
}

impl Link {
    /// Wait for the link to complete and return the program.
    ///
    /// # Safety
    /// `gl` must be current on this thread.
    pub(crate) unsafe fn finish(self, gl: &glow::Context) -> Result<glow::Program, String> {
        let (program, shaders, save_to) = match self {
            Link::Ready(program) => return Ok(program),
            Link::Pending {
                program,
                shaders,
                save_to,
            } => (program, shaders, save_to),
        };
        unsafe {
            let linked = gl.get_program_link_status(program);
            let mut log = String::new();
            if !linked {
                for &s in &shaders {
                    if !gl.get_shader_compile_status(s) {
                        log.push_str(&gl.get_shader_info_log(s));
                    }
                }
                log.push_str(&gl.get_program_info_log(program));
            }
            for s in shaders {
                gl.detach_shader(program, s);
                gl.delete_shader(s);
            }
            if !linked {
                gl.delete_program(program);
                return Err(log);
            }
            if let Some(path) = save_to {
                save(gl, program, &path);
            }
            Ok(program)
        }
    }
}

unsafe fn load(gl: &glow::Context, path: &Path) -> Option<glow::Program> {
    let data = std::fs::read(path).ok()?;
    let (head, buffer) = data.split_at_checked(8)?;
    if &head[..4] != MAGIC {
        return None;
    }
    let format = u32::from_le_bytes(head[4..8].try_into().ok()?);
    unsafe {
        let program = gl.create_program().ok()?;
        gl.program_binary(
            program,
            &glow::ProgramBinary {
                buffer: buffer.to_vec(),
                format,
            },
        );
        if gl.get_program_link_status(program) {
            Some(program)
        } else {
            gl.delete_program(program);
            None
        }
    }
}

/// Best effort: a failure only means the next start links from source again.
unsafe fn save(gl: &glow::Context, program: glow::Program, path: &Path) {
    // `get_program_binary` reports failure through `glGetError`, so clear any
    // stale error first (e.g. from a rejected cached binary).
    for _ in 0..16 {
        if unsafe { gl.get_error() } == glow::NO_ERROR {
            break;
        }
    }
    let Some(binary) = (unsafe { gl.get_program_binary(program) }) else {
        return;
    };
    if binary.buffer.is_empty() {
        return;
    }
    let mut data = Vec::with_capacity(8 + binary.buffer.len());
    data.extend_from_slice(MAGIC);
    data.extend_from_slice(&binary.format.to_le_bytes());
    data.extend_from_slice(&binary.buffer);
    let Some(dir) = path.parent() else { return };
    let _ = std::fs::create_dir_all(dir);
    // Write to a temporary file and rename, so a concurrently starting
    // instance never reads a torn binary.
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, &data).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        // Separator, so ("ab","c") and ("a","bc") differ.
        self.0 = (self.0 ^ 0xff).wrapping_mul(0x0100_0000_01b3);
    }
}
