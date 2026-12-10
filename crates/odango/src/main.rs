//! odango 🍡 — frontend: window, input, drawing.

mod clipboard;
mod clipboard_x11;
mod gl;
mod input;

use std::error::Error;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use glutin::api::egl::context::PossiblyCurrentContext;
use glutin::api::egl::surface::Surface;
use glutin::context::NotCurrentGlContext;
use glutin::display::GlDisplay;
use glutin::surface::{GlSurface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use odango_config::Config;
use odango_font::FontSet;
use odango_mux::{Mux, MuxEvent, Pane, PaneId, PaneSize};
use odango_render::{Frame, Renderer};
use odango_term::{COLOR_COUNT, MouseMode, SelectionKind};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{CursorIcon, UserAttentionType, Window, WindowId};

use input::{KeyInput, KeyKind, KeyModes, Mods, MouseAction, MouseButton};

/// Clicks closer together than this count as a double / triple click.
const MULTI_CLICK: Duration = Duration::from_millis(400);
/// Longest time drawing is held back for synchronized output (mode 2026).
const SYNC_TIMEOUT: Duration = Duration::from_millis(150);
const BLINK_INTERVAL: Duration = Duration::from_millis(530);

#[derive(Debug, Clone, Copy)]
enum UserEvent {
    Mux(MuxEvent),
    /// The config file changed on disk.
    ConfigChanged,
    /// The desktop's light / dark preference (`true` = dark).
    ColorScheme(bool),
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
    /// The config file watcher has been started (after the first frame).
    watching_config: bool,
    /// The desktop prefers dark colors (only tracked for theme pairs).
    system_dark: Option<bool>,
    watching_appearance: bool,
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
    clipboard: clipboard::Clipboard,
    modifiers: ModifiersState,
    focused: bool,
    padding: f32,
    /// Font size in logical pixels (changed by zooming).
    font_size: f32,
    /// Fractional lines from touchpad scrolling.
    scroll_accum: f64,
    mouse: MouseState,
    /// IME composition in progress.
    preedit: Option<String>,
    /// Keys whose press was a shortcut: their release is swallowed too.
    consumed_keys: Vec<winit::keyboard::PhysicalKey>,
    /// When synchronized output (mode 2026) began holding frames back.
    sync_since: Option<Instant>,
    /// Cursor blink phase and when it last changed.
    blink_on: bool,
    blink_at: Instant,
    first_frame: bool,
}

#[derive(Default)]
struct MouseState {
    /// Pointer position in window pixels.
    pos: (f64, f64),
    /// Cell under the pointer, last reported or selected.
    cell: (usize, usize),
    /// Buttons held, as reported to the application.
    held: Option<MouseButton>,
    /// Left button is down for a selection.
    selecting: bool,
    /// A single click waits for movement before it starts a selection.
    press_point: Option<odango_term::Point>,
    last_click: Option<(Instant, (usize, usize), u8)>,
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
        // The clipboard connects on its own thread; it must be listening
        // before the window is mapped and focused (see `clipboard.rs`).
        let mut clipboard = clipboard::Clipboard::new(event_loop.display_handle()?.as_raw());
        clipboard.start();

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
        if let Some(pane) = mux.pane(pane_id) {
            pane.lock_term()
                .set_default_colors(term_colors(&self.config));
        }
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
        window.set_cursor(CursorIcon::Text);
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
            clipboard,
            modifiers: ModifiersState::empty(),
            focused: true,
            padding,
            font_size: self.config.font_size,
            scroll_accum: 0.0,
            mouse: MouseState::default(),
            preedit: None,
            consumed_keys: Vec::new(),
            sync_since: None,
            blink_on: true,
            blink_at: Instant::now(),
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

/// The configured colors in the terminal's color table layout, for answering
/// the application's color queries (OSC 4 / 10 / 11 / 12).
fn term_colors(config: &Config) -> [[u8; 3]; COLOR_COUNT] {
    let p = &config.palette;
    let rgb = |c: odango_config::Rgb| [c.0, c.1, c.2];
    let mut t = [[0u8; 3]; COLOR_COUNT];
    for (i, slot) in t.iter_mut().enumerate().take(256) {
        *slot = rgb(p.indexed(i as u8));
    }
    t[odango_term::COLOR_FG] = rgb(p.foreground);
    t[odango_term::COLOR_BG] = rgb(p.background);
    t[odango_term::COLOR_CURSOR] = rgb(p.cursor);
    t
}

fn mods_of(m: ModifiersState) -> Mods {
    Mods {
        shift: m.shift_key(),
        alt: m.alt_key(),
        ctrl: m.control_key(),
        logo: m.super_key(),
    }
}

impl Gfx {
    /// `None` once the pane's shell has exited (the app is closing, but
    /// window events can still arrive).
    fn pane(&self) -> Option<&Pane> {
        self.mux.pane(self.pane_id)
    }

    fn redraw(&mut self, config: &Config, started: Instant, trace: bool) {
        let (title, cursor, bell, clipboard) = {
            // The pane is gone once its shell has exited; the app is closing.
            let Some(pane) = self.mux.pane(self.pane_id) else {
                return;
            };
            let mut term = pane.lock_term();
            // Synchronized output: keep showing the last frame until the
            // application finishes its update (or takes too long).
            if term.modes().synchronized && !self.first_frame {
                let since = *self.sync_since.get_or_insert_with(Instant::now);
                if since.elapsed() < SYNC_TIMEOUT {
                    return;
                }
            } else {
                self.sync_since = None;
            }
            let frame = Frame {
                padding: self.padding,
                focused: self.focused,
                cursor_blink_on: self.blink_on,
                preedit: self.preedit.as_deref(),
            };
            self.renderer
                .prepare(&term, &mut self.fonts, config, &frame);
            term.clear_dirty();
            (
                term.take_title(),
                (term.cursor().x, term.cursor().y),
                term.take_bell(),
                term.take_clipboard_requests(),
            )
        };
        if let Err(e) = self.renderer.render() {
            eprintln!("odango: shader link failed: {e}");
            std::process::exit(1);
        }
        let _ = self.surface.swap_buffers(&self.context);

        if let Some(title) = title {
            self.window.set_title(&title);
        }
        if bell && !self.focused {
            self.window
                .request_user_attention(Some(UserAttentionType::Informational));
        }
        for req in clipboard {
            self.clipboard.store(req.primary, req.text);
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

    /// When the event loop must wake up next by itself (cursor blink,
    /// synchronized output timeout); `None` = sleep until an event.
    fn next_deadline(&mut self, config: &Config) -> Option<Instant> {
        let mut next = None;
        if let Some(since) = self.sync_since {
            next = Some(since + SYNC_TIMEOUT);
        }
        let blinking = self.focused
            && self.preedit.is_none()
            && self.pane().is_some_and(|p| {
                let m = p.lock_term().modes();
                m.cursor_visible && (m.cursor_blink || config.cursor_blink)
            });
        if blinking {
            let at = self.blink_at + BLINK_INTERVAL;
            next = Some(next.map_or(at, |n: Instant| n.min(at)));
        } else {
            self.blink_on = true;
        }
        next
    }

    /// Restart the blink cycle with the cursor shown (after typing).
    fn reset_blink(&mut self) {
        if !self.blink_on {
            self.window.request_redraw();
        }
        self.blink_on = true;
        self.blink_at = Instant::now();
    }

    /// Change the font size (zoom), keeping the loaded faces.
    fn set_font_size(&mut self, size: f32) {
        let size = size.clamp(4.0, 200.0);
        self.font_size = size;
        self.fonts
            .set_size(size * self.window.scale_factor() as f32);
        self.renderer.clear_glyph_cache();
        self.resize(self.window.inner_size());
    }

    /// Apply a reloaded config. Fonts are only reloaded when they changed;
    /// a changed size replaces any zoom.
    fn apply_config(&mut self, old: &Config, new: &Config) {
        if new.font_family != old.font_family {
            match FontSet::load(&new.font_family) {
                Ok(fonts) => self.fonts = fonts,
                Err(e) => eprintln!("odango: font `{}`: {e}", new.font_family),
            }
            self.set_font_size(new.font_size);
        } else if new.font_size != old.font_size {
            self.set_font_size(new.font_size);
        }
        if new.padding != old.padding {
            self.padding = (new.padding * self.window.scale_factor() as f32).round();
            self.resize(self.window.inner_size());
        }
        if new.palette != old.palette
            && let Some(pane) = self.pane()
        {
            pane.lock_term().set_default_colors(term_colors(new));
        }
        self.window.request_redraw();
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
        self.reset_blink();
    }

    fn paste(&mut self, primary: bool) {
        let Some(text) = self.clipboard.load(primary) else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let bracketed = self
            .pane()
            .is_some_and(|p| p.lock_term().modes().bracketed_paste);
        self.write_input(&input::paste_bytes(&text, bracketed));
    }

    fn copy_selection(&mut self, primary: bool) {
        let text = self.pane().and_then(|p| p.lock_term().selection_text());
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            self.clipboard.store(primary, text);
        }
    }

    /// Handle a terminal shortcut; `true` if `event` was one.
    fn shortcut(&mut self, event: &winit::event::KeyEvent, mods: Mods, config: &Config) -> bool {
        let ctrl_shift = mods.ctrl && mods.shift && !mods.alt;
        let unmodified = event.key_without_modifiers();
        let char_key =
            |c: &str| matches!(&unmodified, Key::Character(s) if s.eq_ignore_ascii_case(c));
        if ctrl_shift && char_key("c") {
            self.copy_selection(false);
            return true;
        }
        if ctrl_shift && char_key("v") {
            self.paste(false);
            return true;
        }
        if mods.shift
            && !mods.ctrl
            && !mods.alt
            && let Key::Named(NamedKey::Insert) = event.logical_key
        {
            self.paste(true);
            return true;
        }
        if mods.ctrl && !mods.alt && !mods.shift {
            if char_key("=") || char_key("+") {
                self.set_font_size(self.font_size + 1.0);
                return true;
            }
            if char_key("-") {
                self.set_font_size(self.font_size - 1.0);
                return true;
            }
            if char_key("0") {
                self.set_font_size(config.font_size);
                return true;
            }
        }
        // Shift+PageUp/PageDown scroll the view.
        if mods.shift
            && !mods.ctrl
            && let Key::Named(k @ (NamedKey::PageUp | NamedKey::PageDown)) = event.logical_key
        {
            if let Some(pane) = self.pane() {
                let mut term = pane.lock_term();
                let half = (term.rows() / 2).max(1) as isize;
                term.scroll_display(if k == NamedKey::PageUp { half } else { -half });
            }
            self.window.request_redraw();
            return true;
        }
        false
    }

    fn key(&mut self, event: &winit::event::KeyEvent, config: &Config) {
        let pressed = event.state == ElementState::Pressed;
        let mods = mods_of(self.modifiers);
        // Terminal shortcuts are never sent to the application, and neither
        // are their releases (kitty reports releases).
        if pressed && self.shortcut(event, mods, config) {
            self.consumed_keys.push(event.physical_key);
            return;
        }
        if !pressed
            && let Some(i) = self
                .consumed_keys
                .iter()
                .position(|k| *k == event.physical_key)
        {
            self.consumed_keys.swap_remove(i);
            return;
        }

        let Some(pane) = self.pane() else { return };
        let modes = pane.lock_term().modes();
        let key = KeyInput {
            logical: event.logical_key.clone(),
            unmodified: event.key_without_modifiers(),
            text: event.text.as_ref().map(|t| t.to_string()),
            mods,
            kind: match (pressed, event.repeat) {
                (false, _) => KeyKind::Release,
                (true, true) => KeyKind::Repeat,
                (true, false) => KeyKind::Press,
            },
            location: event.location,
        };
        let key_modes = KeyModes {
            app_cursor: modes.app_cursor,
            app_keypad: modes.app_keypad,
            kitty: modes.kitty_keyboard,
        };
        if let Some(bytes) = input::encode_key(&key, key_modes) {
            if pressed {
                self.write_input(&bytes);
            } else if let Some(pane) = self.pane() {
                // Releases (kitty protocol) don't scroll or reset the blink.
                pane.write(&bytes);
            }
        }
    }

    /// Window pixel position → cell (clamped to the grid).
    fn cell_at(&self, (x, y): (f64, f64)) -> (usize, usize) {
        let m = self.fonts.metrics();
        let Some(pane) = self.pane() else {
            return (0, 0);
        };
        let term = pane.lock_term();
        let col = ((x - self.padding as f64) / m.width as f64)
            .floor()
            .max(0.0) as usize;
        let row = ((y - self.padding as f64) / m.height as f64)
            .floor()
            .max(0.0) as usize;
        (col.min(term.cols() - 1), row.min(term.rows() - 1))
    }

    /// Whether mouse events go to the application (Shift forces selection).
    fn reporting_mouse(&self) -> Option<odango_term::Modes> {
        let modes = self.pane()?.lock_term().modes();
        (modes.mouse != MouseMode::Off && !self.modifiers.shift_key()).then_some(modes)
    }

    fn report_mouse(&self, button: MouseButton, action: MouseAction, modes: odango_term::Modes) {
        if modes.mouse == MouseMode::X10 && action != MouseAction::Press {
            return;
        }
        let (col, row) = self.mouse.cell;
        if let Some(bytes) = input::encode_mouse(
            button,
            action,
            mods_of(self.modifiers),
            col,
            row,
            modes.mouse_encoding,
        ) && let Some(pane) = self.pane()
        {
            pane.write(&bytes);
        }
    }

    fn mouse_button(&mut self, state: ElementState, button: winit::event::MouseButton) {
        let button = match button {
            winit::event::MouseButton::Left => MouseButton::Left,
            winit::event::MouseButton::Middle => MouseButton::Middle,
            winit::event::MouseButton::Right => MouseButton::Right,
            _ => return,
        };
        let pressed = state == ElementState::Pressed;
        self.mouse.cell = self.cell_at(self.mouse.pos);

        if let Some(modes) = self.reporting_mouse() {
            let action = if pressed {
                self.mouse.held = Some(button);
                MouseAction::Press
            } else {
                self.mouse.held = None;
                MouseAction::Release
            };
            self.report_mouse(button, action, modes);
            return;
        }

        match (button, pressed) {
            (MouseButton::Left, true) => self.selection_press(),
            (MouseButton::Left, false) => {
                self.mouse.selecting = false;
                self.mouse.press_point = None;
                // Selecting copies to the primary selection (X11 / Wayland habit).
                self.copy_selection(true);
            }
            (MouseButton::Middle, true) => self.paste(true),
            _ => {}
        }
    }

    fn selection_press(&mut self) {
        let cell = self.mouse.cell;
        let now = Instant::now();
        let count = match self.mouse.last_click {
            Some((at, c, n)) if c == cell && now.duration_since(at) < MULTI_CLICK => n % 3 + 1,
            _ => 1,
        };
        self.mouse.last_click = Some((now, cell, count));
        self.mouse.selecting = true;
        let block = self.modifiers.control_key();
        let Some(pane) = self.mux.pane(self.pane_id) else {
            return;
        };
        let mut term = pane.lock_term();
        let point = term.viewport_point(cell.0, cell.1);
        match count {
            1 => {
                term.clear_selection();
                self.mouse.press_point = Some(point);
                if block {
                    term.start_selection(SelectionKind::Block, point);
                    self.mouse.press_point = None;
                }
            }
            2 => term.start_selection(SelectionKind::Word, point),
            _ => term.start_selection(SelectionKind::Line, point),
        }
        drop(term);
        self.window.request_redraw();
    }

    fn mouse_moved(&mut self, pos: (f64, f64)) {
        self.mouse.pos = pos;
        let cell = self.cell_at(pos);
        let moved = cell != self.mouse.cell;
        self.mouse.cell = cell;
        if !moved {
            return;
        }
        if let Some(modes) = self.reporting_mouse() {
            match (modes.mouse, self.mouse.held) {
                (MouseMode::Motion, held) => self.report_mouse(
                    held.unwrap_or(MouseButton::None),
                    MouseAction::Motion,
                    modes,
                ),
                (MouseMode::Drag, Some(held)) => {
                    self.report_mouse(held, MouseAction::Motion, modes)
                }
                _ => {}
            }
            return;
        }
        if !self.mouse.selecting {
            return;
        }
        let Some(pane) = self.mux.pane(self.pane_id) else {
            return;
        };
        let mut term = pane.lock_term();
        let point = term.viewport_point(cell.0, cell.1);
        if let Some(start) = self.mouse.press_point.take() {
            term.start_selection(SelectionKind::Simple, start);
        }
        term.update_selection(point);
        drop(term);
        self.window.request_redraw();
    }

    fn scroll(&mut self, lines: f64, config: &Config) {
        self.scroll_accum += lines;
        let whole = self.scroll_accum.trunc() as isize;
        if whole == 0 {
            return;
        }
        self.scroll_accum -= whole as f64;
        if let Some(modes) = self.reporting_mouse() {
            let button = if whole > 0 {
                MouseButton::WheelUp
            } else {
                MouseButton::WheelDown
            };
            for _ in 0..whole.unsigned_abs() {
                self.report_mouse(button, MouseAction::Press, modes);
            }
            return;
        }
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
            UserEvent::ConfigChanged => match Config::reload() {
                Ok((mut config, warnings)) => {
                    for w in warnings {
                        eprintln!("odango: config: {w}");
                    }
                    if config.follows_system() {
                        let dark = *self.system_dark.get_or_insert_with(|| {
                            odango_config::appearance::cached().unwrap_or(true)
                        });
                        config.apply_scheme(dark);
                    }
                    let old = std::mem::replace(&mut self.config, config);
                    gfx.apply_config(&old, &self.config);
                }
                Err(e) => eprintln!("odango: config not reloaded: {e}"),
            },
            UserEvent::ColorScheme(dark) => {
                if self.system_dark != Some(dark) {
                    odango_config::appearance::store_cache(dark);
                }
                self.system_dark = Some(dark);
                if self.config.follows_system() {
                    let old = self.config.clone();
                    self.config.apply_scheme(dark);
                    gfx.apply_config(&old, &self.config);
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
            WindowEvent::ScaleFactorChanged { .. } => {
                gfx.padding = (self.config.padding * gfx.window.scale_factor() as f32).round();
                gfx.set_font_size(gfx.font_size);
            }
            WindowEvent::Focused(focused) => {
                gfx.focused = focused;
                if let Some(pane) = gfx.pane()
                    && pane.lock_term().modes().focus_events
                {
                    pane.write(if focused { b"\x1b[I" } else { b"\x1b[O" });
                }
                gfx.reset_blink();
                gfx.window.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => gfx.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } => gfx.key(&event, &self.config),
            WindowEvent::Ime(Ime::Preedit(text, _)) => {
                gfx.preedit = (!text.is_empty()).then_some(text);
                gfx.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                gfx.preedit = None;
                gfx.write_input(text.as_bytes());
            }
            WindowEvent::Ime(Ime::Disabled) => {
                gfx.preedit = None;
                gfx.window.request_redraw();
            }
            WindowEvent::CursorMoved { position, .. } => gfx.mouse_moved((position.x, position.y)),
            WindowEvent::MouseInput { state, button, .. } => gfx.mouse_button(state, button),
            WindowEvent::MouseWheel { delta, .. } => {
                let (cols, lines) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x as f64, y as f64),
                    MouseScrollDelta::PixelDelta(p) => {
                        let m = gfx.fonts.metrics();
                        let per = self.config.scroll_lines as f64;
                        (p.x / m.width as f64 / per, p.y / m.height as f64 / per)
                    }
                };
                // Horizontal wheel only means something to applications.
                if cols.abs() >= 1.0
                    && let Some(modes) = gfx.reporting_mouse()
                {
                    let button = if cols > 0.0 {
                        MouseButton::WheelLeft
                    } else {
                        MouseButton::WheelRight
                    };
                    gfx.report_mouse(button, MouseAction::Press, modes);
                }
                gfx.scroll(lines, &self.config);
            }
            _ => {}
        }
    }

    /// Last call before the event loop (and the Wayland / X11 connection)
    /// goes away: GL, the window and the clipboard thread must be gone first.
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        drop(self.gfx.take());
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(gfx) = &mut self.gfx else { return };
        // Started late so its thread stays out of the startup path.
        if !self.watching_appearance && !gfx.first_frame && self.config.follows_system() {
            self.watching_appearance = true;
            let proxy = self.proxy.clone();
            odango_config::appearance::watch(move |dark| {
                let _ = proxy.send_event(UserEvent::ColorScheme(dark));
            });
        }
        if !self.watching_config && !gfx.first_frame {
            self.watching_config = true;
            if let Some(path) = Config::path() {
                let proxy = self.proxy.clone();
                odango_config::watch(&path, move || {
                    let _ = proxy.send_event(UserEvent::ConfigChanged);
                });
            }
        }
        let now = Instant::now();
        if gfx.sync_since.is_some_and(|s| now >= s + SYNC_TIMEOUT) {
            gfx.window.request_redraw();
        }
        if now >= gfx.blink_at + BLINK_INTERVAL {
            gfx.blink_on = !gfx.blink_on;
            gfx.blink_at = now;
            gfx.window.request_redraw();
        }
        event_loop.set_control_flow(match gfx.next_deadline(&self.config) {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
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
    let mut config = Config::load();
    // With a dark / light theme pair, start in last run's scheme; the portal
    // is asked after the first frame (see `about_to_wait`).
    let system_dark = config
        .follows_system()
        .then(|| odango_config::appearance::cached().unwrap_or(true));
    if let Some(dark) = system_dark {
        config.apply_scheme(dark);
    }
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
        watching_config: false,
        system_dark,
        watching_appearance: false,
    };
    // `exiting` tears the window down while the display connection is alive.
    event_loop.run_app(&mut app)?;
    match app.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
