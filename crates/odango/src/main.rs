//! odango 🍡 — prototype frontend.

mod gl;
mod input;

use std::error::Error;
use std::num::NonZeroU32;
use std::time::Instant;

use glutin::api::egl::context::PossiblyCurrentContext;
use glutin::api::egl::surface::Surface;
use glutin::context::NotCurrentGlContext;
use glutin::display::GlDisplay;
use glutin::surface::{GlSurface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use odango_config::Config;
use odango_font::FontSet;
use odango_mux::{Mux, MuxEvent, Pane, PaneId, PaneSize};
use odango_render::Renderer;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

#[derive(Debug, Clone, Copy)]
enum UserEvent {
    Mux(MuxEvent),
}

struct App {
    config: Config,
    proxy: EventLoopProxy<UserEvent>,
    started: Instant,
    trace_startup: bool,
    gfx: Option<Gfx>,
    error: Option<Box<dyn Error>>,
    /// Font loading started at process start, in parallel with window/GL setup.
    font_loader: Option<std::thread::JoinHandle<Result<FontSet, String>>>,
    /// GPU driver + context + shaders, started right after the event loop.
    gl_boot: Option<std::sync::mpsc::Receiver<Result<gl::GlBoot, String>>>,
    /// Shell forked at process start (see `main`).
    early_pty: Option<std::io::Result<odango_mux::Pty>>,
}

/// Everything that exists once the window is up.
struct Gfx {
    // Field order matters for drop: GL objects before the context, context before the window.
    renderer: Renderer,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    window: Window,
    fonts: FontSet,
    mux: Mux,
    pane_id: PaneId,
    modifiers: ModifiersState,
    focused: bool,
    padding: f32,
    /// Fractional lines from touchpad scrolling.
    scroll_accum: f64,
    first_frame: bool,
}

impl App {
    fn trace(&self, phase: &str) {
        if self.trace_startup {
            eprintln!(
                "[odango] {:6.1} ms  {phase}",
                self.started.elapsed().as_secs_f64() * 1e3
            );
        }
    }

    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<Gfx, Box<dyn Error>> {
        let attrs = Window::default_attributes()
            .with_title("odango")
            .with_inner_size(LogicalSize::new(960.0, 600.0));
        // app_id (Wayland) / WM_CLASS (X11).
        #[cfg(all(unix, not(target_vendor = "apple")))]
        let attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(
            attrs, "odango", "odango",
        );
        // Main thread: window, fonts and shell, while the GL thread loads the driver.
        let window = event_loop.create_window(attrs)?;
        self.trace("window");

        let scale = window.scale_factor();
        let mut fonts = match self.font_loader.take() {
            Some(loader) => loader.join().map_err(|_| "font loader panicked")??,
            None => FontSet::load(&self.config.font_family)?,
        };
        fonts.set_size(self.config.font_size * scale as f32);
        let padding = (self.config.padding * scale as f32).round();
        let size = window.inner_size();
        self.trace("font ready");

        let proxy = self.proxy.clone();
        let mut mux = Mux::new(move |ev| {
            let _ = proxy.send_event(UserEvent::Mux(ev));
        })?;
        let pane_size = grid_size(size, &fonts, padding);
        let pane_id = match self.early_pty.take() {
            Some(pty) => mux.add_pane(pty?, pane_size)?,
            None => mux.spawn_pane(
                self.config.shell.as_deref().map(std::ffi::OsStr::new),
                pane_size,
            )?,
        };
        self.trace("shell spawned");

        self.trace("waiting for GL");
        let boot = match self.gl_boot.take() {
            Some(t) => t,
            None => {
                // Re-initialization (e.g. after `suspended`): boot again.
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                let _ = tx.send(gl::SendHandle(event_loop.display_handle()?.as_raw()));
                gl::spawn(rx, self.started)
            }
        }
        .recv()
        .map_err(|_| "GL thread panicked")??;
        self.trace("GL ready");

        let surface_attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            window.window_handle()?.as_raw(),
            NonZeroU32::new(size.width).unwrap_or(NonZeroU32::MIN),
            NonZeroU32::new(size.height).unwrap_or(NonZeroU32::MIN),
        );
        let surface = unsafe {
            boot.display
                .create_window_surface(&boot.config, &surface_attrs)?
        };
        let context = boot.context.make_current(&surface)?;
        let _ = surface.set_swap_interval(&context, SwapInterval::Wait(NonZeroU32::MIN));
        let mut renderer = boot.renderer;
        renderer.resize(size.width, size.height);
        self.trace("surface bound");

        window.set_ime_allowed(true);
        if self.trace_startup {
            eprintln!("[odango] font: {}", fonts.primary_path().display());
        }
        Ok(Gfx {
            renderer,
            surface,
            context,
            window,
            fonts,
            mux,
            pane_id,
            modifiers: ModifiersState::empty(),
            focused: true,
            padding,
            scroll_accum: 0.0,
            first_frame: true,
        })
    }
}

/// How many cells fit in the window.
fn grid_size(size: PhysicalSize<u32>, fonts: &FontSet, padding: f32) -> PaneSize {
    let m = fonts.metrics();
    let usable_w = (size.width as f32 - 2.0 * padding).max(0.0);
    let usable_h = (size.height as f32 - 2.0 * padding).max(0.0);
    PaneSize {
        cols: ((usable_w / m.width as f32) as u16).max(2),
        rows: ((usable_h / m.height as f32) as u16).max(1),
        cell_width: m.width as u16,
        cell_height: m.height as u16,
    }
}

impl Gfx {
    /// `None` once the pane's shell has exited (the app is closing, but
    /// window events can still arrive).
    fn pane(&self) -> Option<&Pane> {
        self.mux.pane(self.pane_id)
    }

    fn redraw(&mut self, config: &Config, started: Instant, trace: bool) {
        let (title, cursor) = {
            // The pane is gone once its shell has exited; the app is closing.
            let Some(pane) = self.mux.pane(self.pane_id) else {
                return;
            };
            let mut term = pane.lock_term();
            self.renderer
                .prepare(&term, &mut self.fonts, config, self.padding, self.focused);
            term.clear_dirty();
            (term.take_title(), (term.cursor().x, term.cursor().y))
        };
        if let Err(e) = self.renderer.render(config.palette.background) {
            eprintln!("odango: shader link failed: {e}");
            std::process::exit(1);
        }
        let _ = self.surface.swap_buffers(&self.context);

        if let Some(title) = title {
            self.window.set_title(&title);
        }
        let m = self.fonts.metrics();
        self.window.set_ime_cursor_area(
            PhysicalPosition::new(
                self.padding + (cursor.0 as u32 * m.width) as f32,
                self.padding + (cursor.1 as u32 * m.height) as f32,
            ),
            PhysicalSize::new(m.width, m.height),
        );

        if self.first_frame {
            self.first_frame = false;
            if trace {
                eprintln!(
                    "[odango] first frame: {:.1} ms",
                    started.elapsed().as_secs_f64() * 1e3
                );
            }
        }
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
            self.surface.resize(&self.context, w, h);
        }
        self.renderer.resize(size.width, size.height);
        if let Some(pane) = self.pane() {
            pane.resize(grid_size(size, &self.fonts, self.padding));
        }
        self.window.request_redraw();
    }

    fn write_input(&mut self, bytes: &[u8]) {
        if let Some(pane) = self.pane() {
            pane.write(bytes);
            pane.lock_term().scroll_to_bottom();
        }
    }

    fn scroll(&mut self, lines: f64, config: &Config) {
        self.scroll_accum += lines;
        let whole = self.scroll_accum.trunc() as isize;
        if whole == 0 {
            return;
        }
        self.scroll_accum -= whole as f64;
        let Some(pane) = self.pane() else { return };
        let (alt, app_cursor) = {
            let term = pane.lock_term();
            (term.modes().alt_screen, term.modes().app_cursor)
        };
        if alt {
            // Alternate scroll: full-screen apps (less, vim) get arrow keys.
            let key: &[u8] = match (whole > 0, app_cursor) {
                (true, false) => b"\x1b[A",
                (true, true) => b"\x1bOA",
                (false, false) => b"\x1b[B",
                (false, true) => b"\x1bOB",
            };
            for _ in 0..whole.unsigned_abs() * config.scroll_lines {
                pane.write(key);
            }
        } else {
            pane.lock_term()
                .scroll_display(whole * config.scroll_lines as isize);
            self.window.request_redraw();
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        match self.init(event_loop) {
            Ok(mut gfx) => {
                // Draw right away instead of a `request_redraw` round trip
                // through the event loop: the window is already configured.
                gfx.redraw(&self.config, self.started, self.trace_startup);
                self.gfx = Some(gfx);
            }
            Err(e) => {
                self.error = Some(e);
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        let Some(gfx) = &mut self.gfx else { return };
        match event {
            UserEvent::Mux(MuxEvent::Wakeup(_)) => gfx.window.request_redraw(),
            UserEvent::Mux(MuxEvent::Exited(id)) => {
                gfx.mux.remove_pane(id);
                if gfx.mux.is_empty() {
                    event_loop.exit();
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(gfx) = &mut self.gfx else { return };
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => {
                gfx.redraw(&self.config, self.started, self.trace_startup)
            }
            WindowEvent::Resized(size) => gfx.resize(size),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                let size = self.config.font_size * scale_factor as f32;
                match FontSet::new(&self.config.font_family, size) {
                    Ok(fonts) => {
                        gfx.fonts = fonts;
                        gfx.padding = (self.config.padding * scale_factor as f32).round();
                        gfx.renderer.clear_glyph_cache();
                        gfx.resize(gfx.window.inner_size());
                    }
                    Err(e) => eprintln!("[odango] font reload failed: {e}"),
                }
            }
            WindowEvent::Focused(focused) => {
                gfx.focused = focused;
                gfx.window.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => gfx.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let Some(pane) = gfx.pane() else { return };
                // Shift+PageUp/PageDown scroll the view without reaching the application.
                if gfx.modifiers.shift_key()
                    && let Key::Named(k @ (NamedKey::PageUp | NamedKey::PageDown)) =
                        event.logical_key
                {
                    let mut term = pane.lock_term();
                    let half = (term.rows() / 2).max(1) as isize;
                    term.scroll_display(if k == NamedKey::PageUp { half } else { -half });
                    drop(term);
                    gfx.window.request_redraw();
                    return;
                }
                let app_cursor = pane.lock_term().modes().app_cursor;
                if let Some(bytes) = input::key_to_bytes(&event, gfx.modifiers, app_cursor) {
                    gfx.write_input(&bytes);
                }
            }
            WindowEvent::Ime(Ime::Commit(text)) => gfx.write_input(text.as_bytes()),
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64,
                    MouseScrollDelta::PixelDelta(p) => {
                        p.y / gfx.fonts.metrics().height as f64 / self.config.scroll_lines as f64
                    }
                };
                gfx.scroll(lines, &self.config);
            }
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let started = Instant::now();
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("odango {} 🍡", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let trace = std::env::var_os("ODANGO_TRACE_STARTUP").is_some();
    let trace_at = |phase: &str| {
        if trace {
            eprintln!(
                "[odango] {:6.1} ms  {phase}",
                started.elapsed().as_secs_f64() * 1e3
            );
        }
    };

    // SAFETY: no other thread exists yet.
    unsafe { gl::skip_drirc_scan() };
    let config = Config::load();
    // Do everything that touches the dynamic loader before the GL thread starts
    // loading the driver: while that `dlopen` runs, thread creation (TLS lock)
    // and `dlsym` (load lock) block. std resolves `getrandom` lazily via
    // `dlsym` on the first `HashMap`, so take the hash keys now.
    let _ = std::hash::RandomState::new();
    // Likewise the `getrandom` crate (winit's `ahash`), and the libraries
    // winit dlopens (Wayland client, xkbcommon).
    let _ = getrandom::u64();
    let _ = wayland_sys::client::wayland_client_option();
    let _ = xkbcommon_dl::xkbcommon_option();
    let _ = xkbcommon_dl::xkbcommon_compose_option();
    let family = config.font_family.clone();
    let font_loader = std::thread::Builder::new()
        .name("odango-font".into())
        .spawn(move || FontSet::load(&family))
        .ok();
    // The GPU driver load is the critical path: start it as early as possible.
    let (display_tx, display_rx) = std::sync::mpsc::sync_channel(1);
    let gl_boot = Some(gl::spawn(display_rx, started));

    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let _ = display_tx.send(gl::SendHandle(event_loop.display_handle()?.as_raw()));
    trace_at("event loop");
    // The shell is forked once the display handle is out: it is not on the
    // first-frame critical path, the driver load is. (`fork` waits for the
    // driver's `dlopen` to finish only if it needs the loader lock — here, on
    // the main thread, that costs nothing the GL thread is waiting on.)
    // The size is a guess; the pane is resized as soon as the window exists.
    let early_pty = Some(odango_mux::Pty::spawn(
        config.shell.as_deref().map(std::ffi::OsStr::new),
        PaneSize {
            cols: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        },
    ));
    trace_at("shell forked");
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = App {
        font_loader,
        gl_boot,
        early_pty,
        config,
        proxy: event_loop.create_proxy(),
        started,
        trace_startup: trace,
        gfx: None,
        error: None,
    };
    event_loop.run_app(&mut app)?;
    // Tear down GL while the display is still alive.
    drop(app.gfx.take());
    match app.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
