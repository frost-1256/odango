//! odango 🍡 — frontend: window, tabs, input, drawing.

mod anim;
mod blur;
mod cli;
mod clipboard;
mod clipboard_x11;
mod copymode;
mod gl;
mod input;
mod palette;
mod quick;
mod rawterm;
mod search;
mod settings;
mod tui;

use std::error::Error;
use std::num::NonZeroU32;
use std::path::Path;
use std::time::{Duration, Instant};

use glutin::api::egl::context::PossiblyCurrentContext;
use glutin::api::egl::surface::Surface;
use glutin::context::NotCurrentGlContext;
use glutin::display::GlDisplay;
use glutin::surface::{GlSurface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use odango_config::keys::{Action, Dir as KeyDir, KeyCombo};
use odango_config::{Config, Palette, Rgb};
use odango_font::FontSet;
use odango_mux::layout::{Direction, Rect, Split, Tab, TabId};
use odango_mux::{Mux, MuxEvent, Pane, PaneId, PaneSize};
use odango_render::{Highlight, Hover, Label, PaneView, Renderer, Scene};
use odango_term::{COLOR_COUNT, MouseMode, SelectionKind, Term};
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
/// Logical width of a tab in the tab bar.
const TAB_WIDTH: f32 = 150.0;
/// Divider moved by one keyboard resize step, in logical pixels.
const RESIZE_STEP: f32 = 20.0;

/// What a close confirmation would close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseTarget {
    Pane(PaneId),
    Window,
}

/// "A program is still running; close anyway?"
struct Confirm {
    target: CloseTarget,
    message: String,
}

/// Names of the programs in `jobs` for a confirmation message.
fn running_message(what: &str, jobs: &[String]) -> String {
    let names = match jobs {
        [] => String::new(),
        [one] => format!("\u{201c}{one}\u{201d} is"),
        [one, rest @ ..] => format!("\u{201c}{one}\u{201d} and {} more are", rest.len()),
    };
    format!("Close {what}? {names} still running.")
}

#[derive(Debug, Clone)]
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
    /// Whether this window is a dropdown (`--dropdown`).
    dropdown: bool,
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
    /// The theme shown while one is previewed in the command palette, and
    /// the colors to go back to.
    theme_preview: Option<(String, Box<SavedColors>)>,
    /// `-s NAME`: the panes live in session server NAME.
    session: Option<String>,
}

/// A palette and the dark / light pair it may come from.
type SavedColors = (Palette, Option<Box<(Palette, Palette)>>);

/// Everything that exists once the window is up.
struct Gfx {
    // Field order matters for drop: GL objects before the context, context before the window.
    renderer: Renderer,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    /// Background blur through ext-background-effect-v1 (before `window`:
    /// it uses the window's surface).
    blur: Option<blur::Blur>,
    /// [`blur::Blur::new`] was tried (it is only tried once).
    blur_tried: bool,
    window: Window,
    fonts: FontSet,
    mux: Mux,
    /// Tabs in tab-bar order; each owns a tree of panes.
    tabs: Vec<Tab>,
    active_tab: usize,
    next_tab_id: TabId,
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
    /// When the blinking cursor began fading in or out.
    blink_fade_at: Instant,
    /// The blink fade step on screen.
    blink_drawn: u32,
    anim: anim::Animator,
    /// `animation` from the config.
    animations: bool,
    /// The next [`Gfx::relayout`] animates the panes to their new places.
    animate_layout: bool,
    /// The next `relayout` leaves the terminals' sizes alone (session: the
    /// tabs changed in another client).
    keep_sizes: bool,
    first_frame: bool,
    /// Pane areas in the active tab (from [`Gfx::relayout`]).
    visible: Vec<(PaneId, Rect)>,
    /// Gaps between panes: drawn as dividers, dragged with the mouse.
    gaps: Vec<Rect>,
    /// Where panes go: the window minus padding and the tab bar.
    content: Rect,
    /// Width of a divider, in pixels.
    gap: f32,
    /// Tab bar strip (zero height with a single tab).
    tab_bar: Rect,
    /// Clickable area of each tab.
    tab_rects: Vec<Rect>,
    /// Last window title set, to avoid setting it every frame.
    title: String,
    /// Last IME cursor area; the compositor is only told when it moves.
    ime_area: Option<(f32, f32, u32, u32)>,
    /// A close waiting for the user's answer.
    confirm: Option<Confirm>,
    /// The user confirmed closing the window.
    quit: bool,
    /// Link under the pointer while Ctrl is held: its pane, cells and target.
    hover: Option<(PaneId, Hover, String)>,
    /// Scrollback search in progress (keys go to its query).
    search: Option<search::Search>,
    /// Open command palette (keys go to it).
    command_palette: Option<palette::Palette>,
    /// Quick select labels on screen (keys pick one).
    quick: Option<quick::QuickSelect>,
    /// Copy mode in progress (keys move its cursor).
    copy: Option<copymode::CopyMode>,
    /// A theme picked in the command palette, to make current.
    theme_commit: Option<String>,
}

#[derive(Default)]
struct MouseState {
    /// The left button went down on a link (its release is swallowed).
    link_click: bool,
    /// Pointer position in window pixels.
    pos: (f64, f64),
    /// Pane under the pointer.
    pane: Option<PaneId>,
    /// Cell under the pointer in `pane`, last reported or selected.
    cell: (usize, usize),
    /// Buttons held, as reported to the application.
    held: Option<MouseButton>,
    /// Left button is down for a selection.
    selecting: bool,
    /// A single click waits for movement before it starts a selection.
    press_point: Option<odango_term::Point>,
    last_click: Option<(Instant, (usize, usize), u8)>,
    /// Divider index being dragged.
    dragging: Option<usize>,
}

impl App {
    /// Follow the command palette: preview the theme under its selection,
    /// go back to the previous colors when it moves away or closes, and
    /// keep a theme that was picked (until the config file changes).
    fn sync_theme(&mut self) {
        let Some(gfx) = &mut self.gfx else { return };
        let old = self.config.clone();
        if let Some(name) = gfx.theme_commit.take() {
            if let Some(p) = odango_config::theme(&name) {
                self.config.palette = p;
                self.config.schemes = None;
            }
            self.theme_preview = None;
        } else {
            let want = gfx
                .command_palette
                .as_ref()
                .and_then(palette::Palette::chosen_theme);
            let showing = self.theme_preview.as_ref().map(|(n, _)| n.clone());
            if want == showing {
                return;
            }
            match want {
                Some(name) => {
                    let Some(p) = odango_config::theme(&name) else {
                        return;
                    };
                    let saved = match self.theme_preview.take() {
                        Some((_, saved)) => saved,
                        None => {
                            Box::new((self.config.palette.clone(), self.config.schemes.clone()))
                        }
                    };
                    self.config.palette = p;
                    self.config.schemes = None;
                    self.theme_preview = Some((name, saved));
                }
                None => {
                    let Some((_, saved)) = self.theme_preview.take() else {
                        return;
                    };
                    (self.config.palette, self.config.schemes) = *saved;
                }
            }
        }
        if self.config.palette != old.palette {
            gfx.apply_config(&old, &self.config);
        }
    }

    fn trace(&self, phase: &str) {
        if self.trace_startup {
            eprintln!(
                "[odango] {:6.1} ms  {phase}",
                self.started.elapsed().as_secs_f64() * 1e3
            );
        }
    }

    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<Gfx, Box<dyn Error>> {
        let mut attrs = Window::default_attributes()
            .with_title("odango")
            .with_inner_size(LogicalSize::new(960.0, 600.0))
            .with_transparent(self.config.background_opacity < 1.0);
        if self.dropdown {
            // Quake style: the full width of the screen, a fraction of its
            // height, no decorations. Positioning is up to the compositor
            // (on niri: a window rule matching this app_id).
            attrs = attrs.with_decorations(false).with_resizable(false);
            if let Some(monitor) = event_loop
                .primary_monitor()
                .or_else(|| event_loop.available_monitors().next())
            {
                let scale = monitor.scale_factor();
                let size = monitor.size().to_logical::<f64>(scale);
                attrs = attrs.with_inner_size(LogicalSize::new(
                    size.width,
                    size.height * self.config.dropdown_height as f64,
                ));
                let pos = monitor.position();
                attrs = attrs.with_position(winit::dpi::Position::Physical(
                    winit::dpi::PhysicalPosition::new(pos.x, pos.y),
                ));
            }
        }
        // app_id (Wayland) / WM_CLASS (X11).
        #[cfg(all(unix, not(target_vendor = "apple")))]
        let attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(
            attrs,
            if self.dropdown {
                "odango-dropdown"
            } else {
                "odango"
            },
            "odango",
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
        set_font_features(&mut fonts, &self.config);
        let padding = (self.config.padding * scale as f32).round();
        let size = window.inner_size();
        self.trace("font ready");

        let proxy = self.proxy.clone();
        let notify = move |ev| {
            let _ = proxy.send_event(UserEvent::Mux(ev));
        };
        let pane_size = grid_size(size, &fonts, padding);
        let (mut mux, mut tabs, mut active_tab) = match &self.session {
            Some(name) => {
                odango_mux::session::ensure_server(name, &std::env::current_exe()?)?;
                let attached =
                    odango_mux::session::connect(name, odango_mux::proto::ClientKind::Gui, notify)?;
                let mux = attached.mux;
                mux.set_default_colors(&term_colors(&self.config));
                let (tabs, active) = odango_mux::session::tabs_for(&mux, &attached.layout, true);
                (mux, tabs, active)
            }
            None => (Mux::new(notify)?, Vec::new(), 0),
        };
        if tabs.is_empty() {
            let pane_id = match self.early_pty.take() {
                Some(pty) => mux.add_pane(pty?, pane_size)?,
                None => mux.spawn_pane(
                    self.config.shell.as_deref().map(std::ffi::OsStr::new),
                    pane_size,
                    None,
                )?,
            };
            tabs.push(Tab::new(1, pane_id));
        }
        active_tab = active_tab.min(tabs.len() - 1);
        for id in mux.pane_ids().collect::<Vec<_>>() {
            if let Some(pane) = mux.pane(id) {
                pane.lock_term()
                    .set_default_colors(term_colors(&self.config));
            }
        }
        let next_tab_id = tabs.iter().map(|t| t.id).max().unwrap_or(0) + 1;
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
        let mut gfx = Gfx {
            renderer,
            surface,
            context,
            blur: None,
            blur_tried: false,
            window,
            fonts,
            mux,
            tabs,
            active_tab,
            next_tab_id,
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
            blink_fade_at: Instant::now() - anim::BLINK_FADE,
            blink_drawn: anim::BLINK_STEPS,
            anim: anim::Animator::default(),
            animations: self.config.animation,
            animate_layout: false,
            keep_sizes: false,
            first_frame: true,
            visible: Vec::new(),
            gaps: Vec::new(),
            content: Rect::default(),
            gap: 1.0,
            tab_bar: Rect::default(),
            confirm: None,
            quit: false,
            hover: None,
            search: None,
            command_palette: None,
            quick: None,
            copy: None,
            theme_commit: None,
            tab_rects: Vec::new(),
            title: String::new(),
            ime_area: None,
        };
        gfx.relayout();
        if self.config.background_blur {
            gfx.set_blur(true);
        }
        gfx.set_post_shader(self.config.custom_shader.as_deref());
        Ok(gfx)
    }
}

/// How many cells fit in the window.
fn set_font_features(fonts: &mut FontSet, config: &Config) {
    match odango_font::parse_features(&config.font_features) {
        Ok(features) => fonts.set_features(features),
        Err(e) => eprintln!("odango: config: font_features: {e}"),
    }
}

fn enable_shell_integration(config: &Config) {
    use odango_mux::integration;
    if config.shell_integration {
        if let Err(e) = integration::enable() {
            eprintln!("odango: shell integration: {e}");
        }
    } else {
        integration::disable();
    }
}

/// Open `uri` with the desktop's handler (`xdg-open`), for the schemes a
/// terminal link should open.
fn open_url(uri: &str) {
    const SCHEMES: &[&str] = &["http://", "https://", "ftp://", "file://", "mailto:"];
    if !SCHEMES
        .iter()
        .any(|s| uri.len() >= s.len() && uri[..s.len()].eq_ignore_ascii_case(s))
    {
        eprintln!("odango: not opening link with unknown scheme: {uri}");
        return;
    }
    let child = std::process::Command::new("xdg-open")
        .arg(uri)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match child {
        // Reap it without blocking the event loop.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => eprintln!("odango: xdg-open: {e}"),
    }
}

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

/// How many cells fit in a pane's area.
fn grid_in(area: Rect, fonts: &FontSet) -> PaneSize {
    let m = fonts.metrics();
    PaneSize {
        cols: ((area.w / m.width as f32) as u16).max(2),
        rows: ((area.h / m.height as f32) as u16).max(1),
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

/// Blend `a` towards `b`.
fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgb(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// The config name of a key, without modifiers (`tab`, `pageup`, `f12`, `t`).
fn key_name(key: &Key) -> Option<String> {
    match key {
        Key::Character(s) => {
            let mut chars = s.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            Some(if c == ' ' {
                "space".into()
            } else {
                c.to_lowercase().to_string()
            })
        }
        Key::Named(named) => {
            let name = match named {
                NamedKey::Tab => "tab",
                NamedKey::Enter => "enter",
                NamedKey::Escape => "escape",
                NamedKey::Backspace => "backspace",
                NamedKey::Insert => "insert",
                NamedKey::Delete => "delete",
                NamedKey::Home => "home",
                NamedKey::End => "end",
                NamedKey::PageUp => "pageup",
                NamedKey::PageDown => "pagedown",
                NamedKey::ArrowLeft => "left",
                NamedKey::ArrowRight => "right",
                NamedKey::ArrowUp => "up",
                NamedKey::ArrowDown => "down",
                NamedKey::Space => "space",
                // `F1`..`F24`: the debug name is already the config name.
                NamedKey::F1
                | NamedKey::F2
                | NamedKey::F3
                | NamedKey::F4
                | NamedKey::F5
                | NamedKey::F6
                | NamedKey::F7
                | NamedKey::F8
                | NamedKey::F9
                | NamedKey::F10
                | NamedKey::F11
                | NamedKey::F12
                | NamedKey::F13
                | NamedKey::F14
                | NamedKey::F15
                | NamedKey::F16
                | NamedKey::F17
                | NamedKey::F18
                | NamedKey::F19
                | NamedKey::F20
                | NamedKey::F21
                | NamedKey::F22
                | NamedKey::F23
                | NamedKey::F24 => return Some(format!("{named:?}").to_lowercase()),
                _ => return None,
            };
            Some(name.into())
        }
        _ => None,
    }
}

/// The configured action bound to a key event.
fn key_action(
    event: &winit::event::KeyEvent,
    mods: Mods,
    keys: &odango_config::keys::Keybindings,
) -> Option<Action> {
    let key = key_name(&event.key_without_modifiers())?;
    // Symbols (`=`, `-`, `+`) are reached with Shift on most layouts; a
    // binding like `ctrl+=` should work there too.
    let symbolic = key.chars().count() == 1
        && !key
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == ' ');
    keys.lookup(&KeyCombo {
        ctrl: mods.ctrl,
        shift: mods.shift && !symbolic,
        alt: mods.alt,
        logo: mods.logo,
        key,
    })
}

impl Gfx {
    /// The tab that is on screen.
    fn tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active_tab)
    }

    fn active_id(&self) -> Option<PaneId> {
        self.tab().map(Tab::active)
    }

    /// The focused pane. `None` once its shell has exited (the app is
    /// closing, but window events can still arrive).
    fn active(&self) -> Option<&Pane> {
        self.mux.pane(self.active_id()?)
    }

    /// Compute the pane areas and resize their terminals.
    fn relayout(&mut self) {
        let size = self.window.inner_size();
        let scale = self.window.scale_factor() as f32;
        let m = self.fonts.metrics();
        let (cw, ch) = (m.width as f32, m.height as f32);
        let pad = self.padding;
        self.gap = (3.0 * scale).round().max(1.0);
        let show_tabs = self.tabs.len() > 1;
        let tab_h = if show_tabs {
            (ch + 8.0 * scale).round()
        } else {
            0.0
        };
        self.tab_bar = Rect {
            x: 0.0,
            y: 0.0,
            w: size.width as f32,
            h: tab_h,
        };
        self.tab_rects.clear();
        if show_tabs {
            let tab_w = (TAB_WIDTH * scale).round().max(40.0);
            for i in 0..self.tabs.len() {
                let x = pad + i as f32 * tab_w;
                self.tab_rects.push(Rect {
                    x,
                    y: 0.0,
                    w: tab_w.min((size.width as f32 - x).max(0.0)),
                    h: tab_h,
                });
            }
        }
        self.content = Rect {
            x: pad,
            y: pad + tab_h,
            w: (size.width as f32 - 2.0 * pad).max(cw),
            h: (size.height as f32 - 2.0 * pad - tab_h).max(ch),
        };
        let (panes, gaps) = match self.tab() {
            Some(tab) => tab.layout(self.content, self.gap),
            None => (Vec::new(), Vec::new()),
        };
        let old: Vec<Rect> = self.visible.iter().map(|v| v.1).collect();
        if std::mem::take(&mut self.animate_layout) && self.animations {
            // A new pane grows out of the edge it was split from: sideways
            // when it shares a row with a pane that was there before.
            let grow = |r: Rect| {
                let same_row = old
                    .iter()
                    .any(|o| (o.y - r.y).abs() < 1.0 && (o.h - r.h).abs() < 1.0);
                if same_row {
                    Rect {
                        x: r.x + r.w,
                        w: 0.0,
                        ..r
                    }
                } else {
                    Rect {
                        y: r.y + r.h,
                        h: 0.0,
                        ..r
                    }
                }
            };
            self.anim.relayout(&panes, grow, Instant::now());
        } else {
            self.anim.place(&panes);
        }
        let mux = &self.mux;
        self.anim.retain(|id| mux.pane(id).is_some());
        self.visible = panes;
        self.gaps = gaps;
        if !std::mem::take(&mut self.keep_sizes) {
            self.size_panes();
        }
    }

    /// Size the shown panes' terminals to their areas. In a session, the
    /// client in use decides: this runs when this window lays out, gets
    /// focus or input, not when another client changes the tabs.
    fn size_panes(&self) {
        for &(id, area) in &self.visible {
            if let Some(pane) = self.mux.pane(id) {
                pane.resize(grid_in(area, &self.fonts));
            }
        }
    }

    fn redraw(&mut self, config: &Config, started: Instant, trace: bool) {
        if self.mux.is_remote() {
            self.mux
                .set_layout(odango_mux::layout::encode(&self.tabs, self.active_tab));
        }
        // Synchronized output: keep showing the last frame until the
        // application finishes its update (or takes too long).
        {
            let Some(pane) = self.active() else { return };
            let synchronized = pane.lock_term().modes().synchronized;
            if synchronized && !self.first_frame {
                let since = *self.sync_since.get_or_insert_with(Instant::now);
                if since.elapsed() < SYNC_TIMEOUT {
                    return;
                }
            } else {
                self.sync_since = None;
            }
        }

        // Tab labels: the pane's title, else its directory.
        let mut tab_titles = Vec::with_capacity(self.tabs.len());
        for tab in &self.tabs {
            let title = self.mux.pane(tab.active()).and_then(|pane| {
                let title = pane
                    .lock_term()
                    .title()
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned);
                title.or_else(|| {
                    pane.cwd()
                        .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
                })
            });
            tab_titles.push(title.unwrap_or_else(|| "odango".into()));
        }
        let window_title = tab_titles
            .get(self.active_tab)
            .cloned()
            .unwrap_or_else(|| "odango".into());

        let scale = self.window.scale_factor() as f32;
        let ch = self.fonts.metrics().height as f32;
        let mut clipboard_requests = Vec::new();
        let mut bell = false;
        let mut cursor_area = None;
        {
            let Gfx {
                mux,
                renderer,
                fonts,
                visible,
                gaps,
                tab_bar,
                tab_rects,
                tabs,
                active_tab,
                focused,
                blink_on,
                blink_fade_at,
                anim,
                animations,
                preedit,
                confirm,
                content,
                hover,
                padding,
                search,
                command_palette,
                window,
                quick,
                copy,
                ..
            } = self;
            let tab_bar = *tab_bar;
            let active_id = tabs.get(*active_tab).map(Tab::active);
            let palette = &config.palette;
            let mut scene = Scene::default();
            if tab_bar.h > 0.0 {
                scene.rects.push((
                    [0.0, 0.0, tab_bar.w, tab_bar.h],
                    mix(palette.background, palette.foreground, 0.04),
                ));
                for (i, r) in tab_rects.iter().enumerate() {
                    let active = Some(i) == Some(*active_tab);
                    if active {
                        scene.rects.push((
                            [r.x, r.y, r.w, r.h],
                            mix(palette.background, palette.foreground, 0.12),
                        ));
                    }
                    scene.labels.push(Label {
                        x: r.x + 10.0 * scale,
                        y: r.y + (tab_bar.h - ch) / 2.0,
                        text: tab_titles.get(i).cloned().unwrap_or_default(),
                        color: if active {
                            palette.foreground
                        } else {
                            mix(palette.foreground, palette.background, 0.45)
                        },
                        bold: active,
                        max_x: r.x + r.w - 8.0 * scale,
                    });
                }
            }
            for g in gaps.iter() {
                scene.rects.push((
                    [g.x, g.y, g.w, g.h],
                    mix(palette.background, palette.foreground, 0.16),
                ));
            }

            let now = Instant::now();
            anim.begin();
            let cursor_alpha = if *animations {
                anim::blink_alpha(*blink_on, now.saturating_duration_since(*blink_fade_at))
            } else if *blink_on {
                1.0
            } else {
                0.0
            };
            let split = visible.len() > 1;
            let mut guards = Vec::with_capacity(visible.len());
            for &(id, _) in visible.iter() {
                if let Some(pane) = mux.pane(id) {
                    guards.push((id, pane.lock_term()));
                }
            }
            let search_highlights: Vec<Highlight> = search
                .as_ref()
                .and_then(|s| {
                    let (_, term) = guards.iter().find(|(id, _)| *id == s.pane)?;
                    Some(s.highlights(term))
                })
                .unwrap_or_default();
            let quick_offset = quick
                .as_ref()
                .and_then(|q| guards.iter().find(|(id, _)| *id == q.pane))
                .map_or(0, |(_, t)| t.display_offset() as isize);
            let quick_highlights: Vec<Highlight> = quick
                .iter()
                .flat_map(|q| &q.items)
                .filter(|i| i.label.starts_with(&quick.as_ref().unwrap().typed))
                .map(|i| Highlight {
                    start: i.start,
                    end: i.end,
                    current: false,
                })
                .collect();
            let copy_highlights: Vec<Highlight> = copy
                .iter()
                .map(|c| Highlight {
                    start: c.cursor,
                    end: c.cursor,
                    current: true,
                })
                .collect();
            for (id, guard) in guards.iter_mut() {
                let Some(area) = visible.iter().find(|(pid, _)| pid == id).map(|v| v.1) else {
                    continue;
                };
                let term: &mut Term = guard;
                // Exit status of each command, as a bar in the left padding
                // next to its prompt (shell integration).
                let bar = (3.0 * scale).round();
                if (area.x - content.x).abs() < 1.0 && *padding >= bar + 2.0 * scale {
                    for y in 0..term.rows() {
                        if let Some(status) = term.visible_row(y).exit_status() {
                            let color = if status == 0 {
                                palette.ansi[2]
                            } else {
                                palette.ansi[1]
                            };
                            scene.rects.push((
                                [
                                    area.x - bar - (2.0 * scale).round(),
                                    area.y + y as f32 * ch,
                                    bar,
                                    ch,
                                ],
                                mix(palette.background, color, 0.8),
                            ));
                        }
                    }
                }
                bell |= term.take_bell();
                clipboard_requests.append(&mut term.take_clipboard_requests());
                let focused_pane = Some(*id) == active_id;
                if focused_pane {
                    let m = fonts.metrics();
                    let cursor = term.cursor();
                    cursor_area = Some((
                        PhysicalPosition::new(
                            area.x + cursor.x as f32 * m.width as f32,
                            area.y + cursor.y as f32 * m.height as f32,
                        ),
                        PhysicalSize::new(m.width, m.height),
                    ));
                }
                let m = fonts.metrics();
                let shown_cursor = (term.modes().cursor_visible && term.display_offset() == 0)
                    .then(|| (term.cursor().x, term.cursor().y));
                let frame = anim.pane(
                    *id,
                    shown_cursor,
                    (term.display_offset(), term.history_base()),
                    (m.width as f32, m.height as f32),
                    *animations,
                    now,
                );
                let drawn = frame.rect.unwrap_or(area);
                scene.panes.push(PaneView {
                    term: &*term,
                    x: drawn.x,
                    y: drawn.y,
                    width: drawn.w,
                    height: drawn.h,
                    focused: *focused && focused_pane,
                    cursor_alpha,
                    cursor_px: frame.cursor_px,
                    scroll_px: frame.scroll_px,
                    clip: frame.rect.map(|r| [r.x, r.y, r.w, r.h]),
                    dim: if split && !focused_pane {
                        config.inactive_pane_dim
                    } else {
                        0.0
                    },
                    preedit: if focused_pane {
                        preedit.as_deref()
                    } else {
                        None
                    },
                    hover: match hover {
                        Some((pid, h, _)) if pid == id => *h,
                        _ => Hover::default(),
                    },
                    highlights: if quick.as_ref().is_some_and(|q| q.pane == *id) {
                        &quick_highlights
                    } else if copy.as_ref().is_some_and(|c| c.pane == *id) {
                        &copy_highlights
                    } else if search.as_ref().is_some_and(|s| s.pane == *id) {
                        &search_highlights
                    } else {
                        &[]
                    },
                });
            }
            if let Some(s) = search
                && let Some(&(_, area)) = visible.iter().find(|v| v.0 == s.pane)
            {
                let cw = fonts.metrics().width as f32;
                let pad = (8.0 * scale).round();
                let border = scale.round().max(1.0);
                let w = (46.0 * cw + 2.0 * pad).min(area.w);
                let h = ch + 2.0 * pad;
                let x = (area.x + area.w - w).round();
                let y = area.y;
                scene.overlays.push(([x, y, w, h], palette.cursor));
                scene.overlays.push((
                    [x + border, y + border, w - 2.0 * border, h - 2.0 * border],
                    mix(palette.background, palette.foreground, 0.08),
                ));
                let status = if s.invalid {
                    "invalid".to_owned()
                } else if s.regex {
                    format!("{} .*", s.status())
                } else {
                    s.status()
                };
                let status_w = status.chars().count() as f32 * cw;
                scene.labels.push(Label {
                    x: x + pad,
                    y: y + pad,
                    text: format!("Search: {}\u{258f}", s.query),
                    color: palette.foreground,
                    bold: false,
                    max_x: x + w - pad - status_w - cw,
                });
                scene.labels.push(Label {
                    x: x + w - pad - status_w,
                    y: y + pad,
                    text: status,
                    color: mix(palette.foreground, palette.background, 0.4),
                    bold: false,
                    max_x: x + w,
                });
            }
            if let Some(c) = copy
                && let Some(&(_, area)) = visible.iter().find(|v| v.0 == c.pane)
            {
                let cw = fonts.metrics().width as f32;
                let pad = (6.0 * scale).round();
                let text = match c.visual() {
                    None => "COPY",
                    Some(SelectionKind::Line) => "VISUAL LINE",
                    Some(SelectionKind::Block) => "VISUAL BLOCK",
                    Some(_) => "VISUAL",
                };
                let w = text.len() as f32 * cw + 2.0 * pad;
                let x = (area.x + area.w - w).round();
                let y = area.y + area.h - ch - pad;
                scene
                    .overlays
                    .push(([x, y - pad, w, ch + 2.0 * pad], palette.cursor));
                scene.labels.push(Label {
                    x: x + pad,
                    y,
                    text: text.into(),
                    color: palette.background,
                    bold: true,
                    max_x: x + w,
                });
            }
            if let Some(q) = quick
                && let Some(&(_, area)) = visible.iter().find(|v| v.0 == q.pane)
            {
                let cw = fonts.metrics().width as f32;
                let offset = quick_offset;
                for item in q.items.iter().filter(|i| i.label.starts_with(&q.typed)) {
                    let x = area.x + item.start.col as f32 * cw;
                    let y = area.y + (item.start.line + offset) as f32 * ch;
                    let w = item.label.chars().count() as f32 * cw;
                    scene.overlays.push(([x, y, w, ch], palette.cursor));
                    scene.labels.push(Label {
                        x,
                        y,
                        text: item.label.clone(),
                        color: palette.background,
                        bold: true,
                        max_x: x + w + 1.0,
                    });
                }
            }
            if let Some(p) = command_palette {
                let size = window.inner_size();
                let cw = fonts.metrics().width as f32;
                let pad = (10.0 * scale).round();
                let border = scale.round().max(1.0);
                let line_h = ch + (6.0 * scale).round();
                let matches = p.matches();
                let shown = matches.len().min(palette::VISIBLE);
                let w = (64.0 * cw + 2.0 * pad).min(size.width as f32 - 2.0 * pad);
                let h = ch + 2.0 * pad + shown as f32 * line_h + if shown > 0 { pad } else { 0.0 };
                let x = ((size.width as f32 - w) / 2.0).round();
                let y = (content.y + (24.0 * scale).round()).min(size.height as f32 / 4.0);
                scene.overlays.push(([x, y, w, h], palette.cursor));
                scene.overlays.push((
                    [x + border, y + border, w - 2.0 * border, h - 2.0 * border],
                    mix(palette.background, palette.foreground, 0.08),
                ));
                scene.labels.push(Label {
                    x: x + pad,
                    y: y + pad,
                    text: format!("> {}\u{258f}", p.query),
                    color: palette.foreground,
                    bold: true,
                    max_x: x + w - pad,
                });
                let dim = mix(palette.foreground, palette.background, 0.45);
                let first = p.scroll();
                for (row, e) in matches.iter().enumerate().skip(first).take(shown) {
                    let ry = y + ch + 2.0 * pad + (row - first) as f32 * line_h;
                    let selected = row == p.selected;
                    if selected {
                        scene.overlays.push((
                            [x + border, ry, w - 2.0 * border, line_h],
                            mix(palette.background, palette.foreground, 0.18),
                        ));
                    }
                    let ty = ry + (line_h - ch) / 2.0;
                    let key = e.key.clone().unwrap_or_default();
                    let key_w = key.chars().count() as f32 * cw;
                    scene.labels.push(Label {
                        x: x + pad,
                        y: ty,
                        text: e.title.clone(),
                        color: palette.foreground,
                        bold: selected,
                        max_x: x + w - pad - key_w - 2.0 * cw,
                    });
                    if !key.is_empty() {
                        scene.labels.push(Label {
                            x: x + w - pad - key_w,
                            y: ty,
                            text: key,
                            color: dim,
                            bold: false,
                            max_x: x + w,
                        });
                    }
                }
            }
            if let Some(confirm) = confirm {
                let area = match confirm.target {
                    CloseTarget::Pane(id) => visible.iter().find(|v| v.0 == id).map(|v| v.1),
                    CloseTarget::Window => None,
                }
                .unwrap_or(*content);
                let cw = fonts.metrics().width as f32;
                let hint = "y / Enter: close    n / Esc: cancel";
                let text_w = confirm.message.chars().count().max(hint.chars().count()) as f32 * cw;
                let pad = (12.0 * scale).round();
                let border = scale.round().max(1.0);
                let w = (text_w + 2.0 * pad).min(area.w);
                let h = (2.0 * ch + 2.5 * pad).min(area.h);
                let x = (area.x + (area.w - w) / 2.0).round();
                let y = (area.y + (area.h - h) / 2.0).round();
                scene.overlays.push(([x, y, w, h], palette.cursor));
                scene.overlays.push((
                    [x + border, y + border, w - 2.0 * border, h - 2.0 * border],
                    mix(palette.background, palette.foreground, 0.08),
                ));
                scene.labels.push(Label {
                    x: x + pad,
                    y: y + pad,
                    text: confirm.message.clone(),
                    color: palette.foreground,
                    bold: true,
                    max_x: x + w - pad / 2.0,
                });
                scene.labels.push(Label {
                    x: x + pad,
                    y: y + pad * 1.5 + ch,
                    text: hint.into(),
                    color: mix(palette.foreground, palette.background, 0.4),
                    bold: false,
                    max_x: x + w - pad / 2.0,
                });
            }
            renderer.prepare(&scene, fonts, config);
            drop(scene);
            for (_, mut guard) in guards {
                guard.clear_dirty();
            }
        }
        if let Err(e) = self.renderer.render() {
            eprintln!("odango: shader link failed: {e}");
            std::process::exit(1);
        }
        let _ = self.surface.swap_buffers(&self.context);
        // Keep drawing while something moves (paced by vsync).
        if self.anim.running()
            || (config.custom_shader_animation && self.renderer.has_post_shader())
        {
            self.window.request_redraw();
        }
        self.blink_drawn = anim::blink_step(self.blink_fade_at.elapsed());

        if self.title != window_title {
            self.window.set_title(&window_title);
            self.title = window_title;
        }
        if bell && !self.focused {
            self.window
                .request_user_attention(Some(UserAttentionType::Informational));
        }
        for req in clipboard_requests {
            self.clipboard.store(req.primary, req.text);
        }
        if let Some((pos, size)) = cursor_area {
            let area = (pos.x, pos.y, size.width, size.height);
            if self.ime_area != Some(area) {
                self.window.set_ime_cursor_area(pos, size);
                self.ime_area = Some(area);
            }
        }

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

    /// Whether the active pane's cursor is blinking right now.
    fn blinking(&self, config: &Config) -> bool {
        self.focused
            && self.preedit.is_none()
            && self.active().is_some_and(|p| {
                let m = p.lock_term().modes();
                m.cursor_visible && (m.cursor_blink || config.cursor_blink)
            })
    }

    /// When the event loop must wake up next by itself (cursor blink,
    /// synchronized output timeout); `None` = sleep until an event.
    fn next_deadline(&mut self, config: &Config) -> Option<Instant> {
        let mut next = None;
        if let Some(since) = self.sync_since {
            next = Some(since + SYNC_TIMEOUT);
        }
        if self.blinking(config) {
            let mut at = self.blink_at + BLINK_INTERVAL;
            if self.animations
                && let Some(step) = anim::next_blink_step(self.blink_fade_at, Instant::now())
            {
                at = at.min(step);
            }
            next = Some(next.map_or(at, |n: Instant| n.min(at)));
        } else {
            self.blink_on = true;
        }
        next
    }

    /// Restart the blink cycle with the cursor shown (after typing).
    fn reset_blink(&mut self) {
        if !self.blink_on || self.blink_drawn != anim::BLINK_STEPS {
            self.window.request_redraw();
        }
        self.blink_on = true;
        self.blink_at = Instant::now();
        // Typing shows the cursor at once, without fading in.
        self.blink_fade_at = self.blink_at - anim::BLINK_FADE;
    }

    /// Ask the compositor to blur what is behind the window: through
    /// ext-background-effect-v1 when it has it (niri), else KDE's protocol
    /// (winit).
    fn set_blur(&mut self, on: bool) {
        if on && !self.blur_tried {
            self.blur_tried = true;
            if let (Ok(d), Ok(w)) = (self.window.display_handle(), self.window.window_handle()) {
                self.blur = blur::Blur::new(d.as_raw(), w.as_raw());
            }
        }
        match &mut self.blur {
            Some(b) if b.supported() => b.set(on),
            _ => self.window.set_blur(on),
        }
        self.window.request_redraw();
    }

    /// Compile the config's custom post-processing shader (`None` clears it).
    /// On an error the previous shader stays and the message goes to stderr.
    fn set_post_shader(&mut self, path: Option<&std::path::Path>) {
        let source = match path.map(std::fs::read_to_string) {
            Some(Ok(src)) => Some(src),
            Some(Err(e)) => {
                eprintln!("odango: custom shader: {e}");
                return;
            }
            None => None,
        };
        if let Err(e) = self.renderer.set_post_shader(source.as_deref()) {
            eprintln!("odango: custom shader: {e}");
        }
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
            set_font_features(&mut self.fonts, new);
            self.set_font_size(new.font_size);
        } else if new.font_size != old.font_size {
            self.set_font_size(new.font_size);
        }
        if new.font_features != old.font_features {
            set_font_features(&mut self.fonts, new);
        }
        if new.padding != old.padding {
            self.padding = (new.padding * self.window.scale_factor() as f32).round();
            self.resize(self.window.inner_size());
        }
        self.animations = new.animation;
        if new.background_opacity != old.background_opacity {
            // Wayland: the window's opaque region (the EGL surface always
            // has an alpha channel), so no restart is needed.
            self.window.set_transparent(new.background_opacity < 1.0);
        }
        if new.background_blur != old.background_blur {
            self.set_blur(new.background_blur);
        }
        if new.custom_shader != old.custom_shader {
            self.set_post_shader(new.custom_shader.as_deref());
        }
        if new.shell_integration != old.shell_integration {
            enable_shell_integration(new);
        }
        if new.palette != old.palette {
            let colors = term_colors(new);
            self.mux.set_default_colors(&colors);
            for id in self.mux.pane_ids().collect::<Vec<_>>() {
                if let Some(pane) = self.mux.pane(id) {
                    pane.lock_term().set_default_colors(colors);
                }
            }
        }
        self.relayout();
        self.window.request_redraw();
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
            self.surface.resize(&self.context, w, h);
        }
        self.renderer.resize(size.width, size.height);
        self.relayout();
        self.window.request_redraw();
    }

    fn write_input(&mut self, bytes: &[u8]) {
        if self.mux.is_remote() {
            self.size_panes();
        }
        if let Some(pane) = self.active() {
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
            .active()
            .is_some_and(|p| p.lock_term().modes().bracketed_paste);
        self.write_input(&input::paste_bytes(&text, bracketed));
    }

    fn copy_selection(&mut self, primary: bool) {
        let text = self.active().and_then(|p| p.lock_term().selection_text());
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            self.clipboard.store(primary, text);
        }
    }

    /// Start a shell in `cwd` at (roughly) the current size.
    fn spawn_pane(&mut self, config: &Config, cwd: Option<&Path>) -> Option<PaneId> {
        let m = self.fonts.metrics();
        let size = PaneSize {
            cols: ((self.content.w / m.width as f32) as u16).max(2),
            rows: ((self.content.h / m.height as f32) as u16).max(1),
            cell_width: m.width as u16,
            cell_height: m.height as u16,
        };
        match self
            .mux
            .spawn_pane(config.shell.as_deref().map(std::ffi::OsStr::new), size, cwd)
        {
            Ok(id) => {
                if let Some(pane) = self.mux.pane(id) {
                    pane.lock_term().set_default_colors(term_colors(config));
                }
                Some(id)
            }
            Err(e) => {
                eprintln!("odango: cannot start shell: {e}");
                None
            }
        }
    }

    fn new_tab(&mut self, config: &Config) {
        let cwd = self.active().and_then(Pane::cwd);
        let old = self.active_id();
        let Some(id) = self.spawn_pane(config, cwd.as_deref()) else {
            return;
        };
        let tab_id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(Tab::new(tab_id, id));
        self.active_tab = self.tabs.len() - 1;
        self.pane_focus_changed(old, Some(id));
        self.relayout();
        self.window.request_redraw();
        self.reset_blink();
    }

    fn split(&mut self, config: &Config, split: Split) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let old = tab.active();
        let cwd = self.mux.pane(old).and_then(Pane::cwd);
        let Some(id) = self.spawn_pane(config, cwd.as_deref()) else {
            return;
        };
        self.tabs[self.active_tab].split(split, id);
        self.pane_focus_changed(Some(old), Some(id));
        self.animate_layout = true;
        self.relayout();
        self.window.request_redraw();
        self.reset_blink();
    }

    fn close_pane(&mut self, config: &Config) {
        let Some(id) = self.active_id() else { return };
        let job = config
            .confirm_close
            .then(|| self.mux.pane(id).and_then(Pane::foreground_job))
            .flatten();
        match job {
            Some(job) => self.ask(CloseTarget::Pane(id), running_message("this pane", &[job])),
            None => {
                self.pane_exited(id);
            }
        }
    }

    /// The window's close button: asks first if programs are running.
    fn close_window(&mut self, config: &Config) {
        // In a session, closing the window detaches: nothing stops.
        let jobs: Vec<String> = if config.confirm_close && !self.mux.is_remote() {
            self.tabs
                .iter()
                .flat_map(|tab| tab.panes())
                .filter_map(|id| self.mux.pane(id)?.foreground_job())
                .collect()
        } else {
            Vec::new()
        };
        if jobs.is_empty() {
            self.quit = true;
        } else {
            self.ask(CloseTarget::Window, running_message("the window", &jobs));
        }
    }

    fn ask(&mut self, target: CloseTarget, message: String) {
        self.confirm = Some(Confirm { target, message });
        self.window.request_redraw();
    }

    /// Answer the pending confirmation.
    fn answer(&mut self, yes: bool) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        self.window.request_redraw();
        if yes {
            match confirm.target {
                CloseTarget::Pane(id) => {
                    self.pane_exited(id);
                }
                CloseTarget::Window => self.quit = true,
            }
        }
    }

    /// A key press while a confirmation is shown: `y` / Enter (or the close
    /// shortcut again) closes, modifier keys do nothing, anything else cancels.
    fn confirm_key(&mut self, event: &winit::event::KeyEvent, config: &Config) {
        use winit::keyboard::NamedKey;
        let yes = match &event.logical_key {
            Key::Named(
                NamedKey::Shift
                | NamedKey::Control
                | NamedKey::Alt
                | NamedKey::Super
                | NamedKey::Meta
                | NamedKey::AltGraph,
            ) => return,
            Key::Named(NamedKey::Enter) => true,
            Key::Character(c) if c.eq_ignore_ascii_case("y") => true,
            _ => {
                key_action(event, mods_of(self.modifiers), &config.keys) == Some(Action::ClosePane)
            }
        };
        self.answer(yes);
    }

    fn goto_tab(&mut self, index: usize) {
        if index < self.tabs.len() && index != self.active_tab {
            let old = self.active_id();
            self.active_tab = index;
            self.pane_focus_changed(old, self.active_id());
            self.relayout();
            self.window.request_redraw();
            self.reset_blink();
        }
    }

    fn step_tab(&mut self, delta: isize) {
        let n = self.tabs.len();
        if n < 2 {
            return;
        }
        let index = (self.active_tab as isize + delta).rem_euclid(n as isize) as usize;
        self.goto_tab(index);
    }

    fn move_tab(&mut self, delta: isize) {
        let index = self.active_tab as isize + delta;
        if index < 0 || index >= self.tabs.len() as isize {
            return;
        }
        let index = index as usize;
        self.tabs.swap(self.active_tab, index);
        self.active_tab = index;
        self.window.request_redraw();
    }

    fn focus_dir(&mut self, dir: KeyDir) {
        let dir = match dir {
            KeyDir::Left => Direction::Left,
            KeyDir::Right => Direction::Right,
            KeyDir::Up => Direction::Up,
            KeyDir::Down => Direction::Down,
        };
        let (area, gap) = (self.content, self.gap);
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        if let Some(next) = tab.neighbor(dir, area, gap) {
            let old = tab.active();
            tab.set_active(next);
            self.pane_focus_changed(Some(old), Some(next));
            self.relayout();
            self.window.request_redraw();
            self.reset_blink();
        }
    }

    fn resize_dir(&mut self, dir: KeyDir) {
        let dir = match dir {
            KeyDir::Left => Direction::Left,
            KeyDir::Right => Direction::Right,
            KeyDir::Up => Direction::Up,
            KeyDir::Down => Direction::Down,
        };
        let step = RESIZE_STEP * self.window.scale_factor() as f32;
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.resize(dir, step, self.content, self.gap);
        }
        self.animate_layout = true;
        self.relayout();
        self.window.request_redraw();
    }

    fn toggle_zoom(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.toggle_zoom();
        }
        self.animate_layout = true;
        self.relayout();
        self.window.request_redraw();
    }

    fn scroll_page(&mut self, up: bool) {
        if let Some(pane) = self.active() {
            let mut term = pane.lock_term();
            let half = (term.rows() / 2).max(1) as isize;
            term.scroll_display(if up { half } else { -half });
        }
        self.window.request_redraw();
    }

    fn scroll_to_edge(&mut self, top: bool) {
        if let Some(pane) = self.active() {
            let mut term = pane.lock_term();
            if top {
                term.scroll_display(1 << 30);
            } else {
                term.scroll_to_bottom();
            }
        }
        self.window.request_redraw();
    }

    fn toggle_search(&mut self) {
        if self.search.take().is_none()
            && let Some(id) = self.active_id()
        {
            let mut search = search::Search::new(id);
            // Start from the selected text, if any.
            if let Some(text) = self.active().and_then(|p| p.lock_term().selection_text())
                && !text.contains('\n')
            {
                search.query = text;
            }
            if let Some(pane) = self.mux.pane(id) {
                search.run(&mut pane.lock_term());
            }
            self.search = Some(search);
        }
        self.window.request_redraw();
    }

    /// Change the query (or mode) and search again.
    fn edit_search(&mut self, edit: impl FnOnce(&mut search::Search)) {
        let Some(search) = &mut self.search else {
            return;
        };
        edit(search);
        if let Some(pane) = self.mux.pane(search.pane) {
            search.run(&mut pane.lock_term());
        }
        self.window.request_redraw();
    }

    /// A key press while searching. Returns false for keys that should be
    /// handled as usual (terminal shortcuts other than paste).
    fn search_key(&mut self, event: &winit::event::KeyEvent, config: &Config) -> bool {
        let mods = mods_of(self.modifiers);
        let Some(search) = &mut self.search else {
            return false;
        };
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.search = None;
                self.window.request_redraw();
                return true;
            }
            Key::Named(NamedKey::Enter | NamedKey::ArrowUp | NamedKey::ArrowDown) => {
                let older = match &event.logical_key {
                    Key::Named(NamedKey::ArrowUp) => true,
                    Key::Named(NamedKey::ArrowDown) => false,
                    _ => !self.modifiers.shift_key(),
                };
                if let Some(pane) = self.mux.pane(search.pane) {
                    search.step(&mut pane.lock_term(), older);
                }
                self.window.request_redraw();
                return true;
            }
            Key::Named(NamedKey::Backspace) => {
                self.edit_search(|s| {
                    s.query.pop();
                });
                return true;
            }
            Key::Character(c) if self.modifiers.alt_key() && c.eq_ignore_ascii_case("r") => {
                self.edit_search(|s| s.regex = !s.regex);
                return true;
            }
            _ => {}
        }
        match key_action(event, mods, &config.keys) {
            Some(Action::Paste | Action::PastePrimary) => {
                let primary = key_action(event, mods, &config.keys) == Some(Action::PastePrimary);
                if let Some(text) = self.clipboard.load(primary) {
                    let line = text.lines().next().unwrap_or("").to_owned();
                    self.edit_search(|s| s.query.push_str(&line));
                }
                return true;
            }
            Some(_) => return false,
            None => {}
        }
        if !self.modifiers.control_key()
            && !self.modifiers.alt_key()
            && let Some(text) = &event.text
            && !text.chars().any(char::is_control)
        {
            let text = text.to_string();
            self.edit_search(|s| s.query.push_str(&text));
        }
        // Everything else is swallowed while the search bar is open.
        true
    }

    fn toggle_copy_mode(&mut self) {
        self.window.request_redraw();
        if let Some(c) = self.copy.take() {
            if let Some(pane) = self.mux.pane(c.pane) {
                pane.lock_term().clear_selection();
            }
            return;
        }
        let Some(id) = self.active_id() else { return };
        let Some(pane) = self.mux.pane(id) else {
            return;
        };
        self.copy = Some(copymode::CopyMode::new(id, &pane.lock_term()));
    }

    /// A key press in copy mode.
    fn copy_key(&mut self, event: &winit::event::KeyEvent) {
        use copymode::In;
        let ctrl = self.modifiers.control_key();
        let input = match &event.logical_key {
            Key::Named(NamedKey::ArrowUp) => In::Up,
            Key::Named(NamedKey::ArrowDown) => In::Down,
            Key::Named(NamedKey::ArrowLeft) => In::Left,
            Key::Named(NamedKey::ArrowRight) => In::Right,
            Key::Named(NamedKey::Home) => In::Home,
            Key::Named(NamedKey::End) => In::End,
            Key::Named(NamedKey::PageUp) => In::PageUp,
            Key::Named(NamedKey::PageDown) => In::PageDown,
            Key::Named(NamedKey::Escape) => In::Escape,
            Key::Named(NamedKey::Enter) => In::Enter,
            Key::Character(c) if ctrl => match c.chars().next() {
                Some(c) => In::Ctrl(c.to_ascii_lowercase()),
                None => return,
            },
            Key::Character(c) => match c.chars().next() {
                Some(c) => In::Char(c),
                None => return,
            },
            _ => return,
        };
        let Some(copy) = &mut self.copy else { return };
        let Some(pane) = self.mux.pane(copy.pane) else {
            self.copy = None;
            return;
        };
        let outcome = copy.key(&mut pane.lock_term(), input);
        match outcome {
            copymode::Outcome::Stay => {}
            copymode::Outcome::Exit => self.copy = None,
            copymode::Outcome::Copy(text) => {
                self.copy = None;
                if !text.is_empty() {
                    self.clipboard.store(true, text.clone());
                    self.clipboard.store(false, text);
                }
            }
        }
        self.window.request_redraw();
    }

    fn start_quick(&mut self, mode: quick::Mode) {
        let Some(id) = self.active_id() else { return };
        let Some(pane) = self.mux.pane(id) else {
            return;
        };
        self.quick = quick::QuickSelect::new(id, mode, &pane.lock_term());
        self.window.request_redraw();
    }

    /// A key press while quick select labels are shown (all keys go to it).
    fn quick_key(&mut self, event: &winit::event::KeyEvent) {
        self.window.request_redraw();
        let Some(q) = &mut self.quick else { return };
        let c = match &event.logical_key {
            Key::Character(s) if !self.modifiers.control_key() && !self.modifiers.alt_key() => {
                s.chars().next()
            }
            Key::Named(NamedKey::Shift) => return,
            _ => None,
        };
        let Some(c) = c.filter(char::is_ascii_alphabetic) else {
            self.quick = None;
            return;
        };
        match q.type_char(c) {
            quick::Pick::More => {}
            quick::Pick::None => self.quick = None,
            quick::Pick::Item(text, upper) => {
                let mode = q.mode;
                self.quick = None;
                if mode == quick::Mode::OpenUrl {
                    open_url(&text);
                } else if upper {
                    let bracketed = self
                        .active()
                        .is_some_and(|p| p.lock_term().modes().bracketed_paste);
                    self.write_input(&input::paste_bytes(&text, bracketed));
                } else {
                    self.clipboard.store(true, text.clone());
                    self.clipboard.store(false, text);
                }
            }
        }
    }

    /// A key press while the command palette is open (all keys go to it).
    fn palette_key(&mut self, event: &winit::event::KeyEvent, config: &Config) {
        let mods = mods_of(self.modifiers);
        let Some(p) = &mut self.command_palette else {
            return;
        };
        self.window.request_redraw();
        let ctrl = self.modifiers.control_key();
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => self.command_palette = None,
            Key::Named(NamedKey::Enter) => {
                let chosen = p.chosen();
                self.command_palette = None;
                match chosen {
                    Some(palette::Command::Action(action)) => self.do_action(action, config),
                    Some(palette::Command::Theme(name)) => self.theme_commit = Some(name),
                    None => {}
                }
            }
            Key::Named(NamedKey::ArrowUp) => p.move_selection(-1),
            Key::Named(NamedKey::ArrowDown) => p.move_selection(1),
            Key::Named(NamedKey::Tab) => {
                p.move_selection(if self.modifiers.shift_key() { -1 } else { 1 })
            }
            Key::Character(c)
                if ctrl && c.eq_ignore_ascii_case("p") && !self.modifiers.shift_key() =>
            {
                p.move_selection(-1)
            }
            Key::Character(c) if ctrl && c.eq_ignore_ascii_case("n") => p.move_selection(1),
            Key::Named(NamedKey::Backspace) => {
                let mut q = p.query.clone();
                q.pop();
                p.set_query(q);
            }
            _ => {
                if key_action(event, mods, &config.keys) == Some(Action::CommandPalette) {
                    self.command_palette = None;
                } else if !ctrl
                    && !self.modifiers.alt_key()
                    && let Some(text) = &event.text
                    && !text.chars().any(char::is_control)
                {
                    let q = format!("{}{text}", p.query);
                    p.set_query(q);
                }
            }
        }
    }

    fn jump_prompt(&mut self, delta: isize) {
        if let Some(pane) = self.active() {
            pane.lock_term().scroll_to_prompt(delta);
        }
        self.window.request_redraw();
    }

    /// Select the last command's output and copy it to the clipboard.
    fn copy_last_output(&mut self) {
        let Some(pane) = self.active() else { return };
        let mut term = pane.lock_term();
        let Some((first, last)) = term.last_output() else {
            return;
        };
        term.select_lines(first, last);
        let text = term.selection_text();
        drop(term);
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            self.clipboard.store(false, text.clone());
            self.clipboard.store(true, text);
        }
        self.window.request_redraw();
    }

    fn do_action(&mut self, action: Action, config: &Config) {
        match action {
            Action::Copy => self.copy_selection(false),
            Action::Paste => self.paste(false),
            Action::PastePrimary => self.paste(true),
            Action::NewTab => self.new_tab(config),
            Action::ClosePane => self.close_pane(config),
            Action::NextTab => self.step_tab(1),
            Action::PrevTab => self.step_tab(-1),
            Action::GotoTab(n) => self.goto_tab((n - 1) as usize),
            Action::MoveTabLeft => self.move_tab(-1),
            Action::MoveTabRight => self.move_tab(1),
            Action::SplitRight => self.split(config, Split::Columns),
            Action::SplitDown => self.split(config, Split::Rows),
            Action::Focus(dir) => self.focus_dir(dir),
            Action::Resize(dir) => self.resize_dir(dir),
            Action::ToggleZoom => self.toggle_zoom(),
            Action::FontBigger => self.set_font_size(self.font_size + 1.0),
            Action::FontSmaller => self.set_font_size(self.font_size - 1.0),
            Action::FontReset => self.set_font_size(config.font_size),
            Action::ScrollPageUp => self.scroll_page(true),
            Action::ScrollPageDown => self.scroll_page(false),
            Action::ScrollToTop => self.scroll_to_edge(true),
            Action::ScrollToBottom => self.scroll_to_edge(false),
            Action::JumpPromptUp => self.jump_prompt(-1),
            Action::JumpPromptDown => self.jump_prompt(1),
            Action::CopyLastOutput => self.copy_last_output(),
            Action::Search => self.toggle_search(),
            Action::QuickSelect => self.start_quick(quick::Mode::Copy),
            Action::OpenUrl => self.start_quick(quick::Mode::OpenUrl),
            Action::CopyMode => self.toggle_copy_mode(),
            Action::CommandPalette => {
                self.command_palette = match self.command_palette {
                    Some(_) => None,
                    None => Some(palette::Palette::new(
                        &config.keys,
                        odango_config::theme_names(),
                    )),
                };
                self.window.request_redraw();
            }
        }
    }

    fn key(&mut self, event: &winit::event::KeyEvent, config: &Config) {
        let pressed = event.state == ElementState::Pressed;
        let mods = mods_of(self.modifiers);
        if pressed && self.confirm.is_some() {
            self.consumed_keys.push(event.physical_key);
            self.confirm_key(event, config);
            return;
        }
        if pressed && self.quick.is_some() {
            self.consumed_keys.push(event.physical_key);
            self.quick_key(event);
            return;
        }
        if pressed && self.command_palette.is_some() {
            self.consumed_keys.push(event.physical_key);
            self.palette_key(event, config);
            return;
        }
        if pressed && self.search.is_some() && self.search_key(event, config) {
            self.consumed_keys.push(event.physical_key);
            return;
        }
        // Copy mode takes every key; shortcuts still work.
        if self.copy.is_some() {
            if pressed {
                self.consumed_keys.push(event.physical_key);
                match key_action(event, mods, &config.keys) {
                    Some(action) => self.do_action(action, config),
                    None => self.copy_key(event),
                }
            } else if let Some(i) = self
                .consumed_keys
                .iter()
                .position(|k| *k == event.physical_key)
            {
                self.consumed_keys.swap_remove(i);
            }
            return;
        }
        // Terminal shortcuts are never sent to the application, and neither
        // are their releases (kitty reports releases).
        if pressed && let Some(action) = key_action(event, mods, &config.keys) {
            self.consumed_keys.push(event.physical_key);
            self.do_action(action, config);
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

        let Some(pane) = self.active() else { return };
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
            } else if let Some(pane) = self.active() {
                // Releases (kitty protocol) don't scroll or reset the blink.
                pane.write(&bytes);
            }
        }
    }

    /// The pane under a window position and the cell in it.
    fn hit_test(&self, (x, y): (f64, f64)) -> Option<(PaneId, usize, usize)> {
        let (id, area) = self
            .visible
            .iter()
            .find(|(_, r)| r.contains(x as f32, y as f32))?;
        let (cols, rows) = {
            let term = self.mux.pane(*id)?.lock_term();
            (term.cols(), term.rows())
        };
        let m = self.fonts.metrics();
        let col = (((x as f32 - area.x) / m.width as f32).floor()).max(0.0) as usize;
        let row = (((y as f32 - area.y) / m.height as f32).floor()).max(0.0) as usize;
        Some((*id, col.min(cols - 1), row.min(rows - 1)))
    }

    /// A cell in `pane`, clamped from outside its area (for dragging a
    /// selection past the pane's edge).
    fn cell_in(&self, pane: PaneId, (x, y): (f64, f64)) -> Option<(usize, usize)> {
        let area = self.visible.iter().find(|(id, _)| *id == pane)?.1;
        let (cols, rows) = {
            let term = self.mux.pane(pane)?.lock_term();
            (term.cols(), term.rows())
        };
        let m = self.fonts.metrics();
        let x = (x as f32).clamp(area.x, area.x + area.w - 1.0);
        let y = (y as f32).clamp(area.y, area.y + area.h - 1.0);
        let col = (((x - area.x) / m.width as f32).floor()).max(0.0) as usize;
        let row = (((y - area.y) / m.height as f32).floor()).max(0.0) as usize;
        Some((col.min(cols - 1), row.min(rows - 1)))
    }

    /// Whether mouse events go to the application (Shift forces selection).
    fn reporting_mouse(&self) -> Option<(PaneId, odango_term::Modes)> {
        if self.modifiers.shift_key() {
            return None;
        }
        let (id, _, _) = self.hit_test(self.mouse.pos)?;
        let modes = self.mux.pane(id)?.lock_term().modes();
        (modes.mouse != MouseMode::Off).then_some((id, modes))
    }

    fn report_mouse(
        &self,
        pane: PaneId,
        button: MouseButton,
        action: MouseAction,
        modes: odango_term::Modes,
    ) {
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
        ) && let Some(pane) = self.mux.pane(pane)
        {
            pane.write(&bytes);
        }
    }

    /// Tell a pane its focus state (mode 1004), if it asked.
    fn focus_event(&self, id: PaneId, focused: bool) {
        if let Some(pane) = self.mux.pane(id)
            && pane.lock_term().modes().focus_events
        {
            pane.write(if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    /// Focus moved inside the window: the old pane gets focus-out and the
    /// new one focus-in.
    fn pane_focus_changed(&mut self, old: Option<PaneId>, new: Option<PaneId>) {
        if !self.focused || old == new {
            return;
        }
        if let Some(old) = old {
            self.focus_event(old, false);
        }
        if let Some(new) = new {
            self.focus_event(new, true);
        }
    }

    fn focus_pane(&mut self, id: PaneId) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let old = tab.active();
        if old != id && tab.contains(id) {
            tab.set_active(id);
            self.pane_focus_changed(Some(old), Some(id));
            self.relayout();
            self.window.request_redraw();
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
        let (x, y) = self.mouse.pos;
        if pressed && self.confirm.is_some() {
            self.answer(false);
            return;
        }
        if pressed && self.quick.take().is_some() {
            self.window.request_redraw();
            return;
        }
        if pressed && self.command_palette.take().is_some() {
            self.window.request_redraw();
            return;
        }
        if button == MouseButton::Left {
            if pressed && let Some((_, _, uri)) = &self.hover {
                open_url(uri);
                self.mouse.link_click = true;
                return;
            }
            if !pressed && std::mem::take(&mut self.mouse.link_click) {
                return;
            }
        }

        if pressed {
            if let Some(i) = self
                .gaps
                .iter()
                .position(|g| g.contains(x as f32, y as f32))
            {
                self.mouse.dragging = Some(i);
                return;
            }
            if self.tab_bar.h > 0.0 && (y as f32) < self.tab_bar.h {
                if let Some(i) = self
                    .tab_rects
                    .iter()
                    .position(|r| r.contains(x as f32, y as f32))
                {
                    self.goto_tab(i);
                }
                return;
            }
        } else if self.mouse.dragging.take().is_some() {
            return;
        }

        let Some((id, col, row)) = self.hit_test(self.mouse.pos) else {
            return;
        };
        self.mouse.pane = Some(id);
        self.mouse.cell = (col, row);
        self.focus_pane(id);

        if let Some((target, modes)) = self.reporting_mouse() {
            let action = if pressed {
                self.mouse.held = Some(button);
                MouseAction::Press
            } else {
                self.mouse.held = None;
                MouseAction::Release
            };
            self.report_mouse(target, button, action, modes);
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
        let Some(id) = self.active_id() else { return };
        let Some(pane) = self.mux.pane(id) else {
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

    /// Find the link under the pointer while Ctrl is held (an OSC 8 link,
    /// else a URL in the text) and underline it.
    fn update_hover(&mut self) {
        let new = if self.modifiers.control_key() && !self.modifiers.shift_key() {
            self.link_at(self.mouse.pos)
        } else {
            None
        };
        let same = match (&self.hover, &new) {
            (Some(a), Some(b)) => a.0 == b.0 && a.1 == b.1,
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.hover = new;
            self.window.request_redraw();
        }
        let over_gap = self
            .gaps
            .iter()
            .find(|g| g.contains(self.mouse.pos.0 as f32, self.mouse.pos.1 as f32));
        self.window.set_cursor(match over_gap {
            Some(g) if g.w <= g.h => CursorIcon::RowResize,
            Some(_) => CursorIcon::ColResize,
            None if self.hover.is_some() => CursorIcon::Pointer,
            None => CursorIcon::Text,
        });
    }

    fn link_at(&self, pos: (f64, f64)) -> Option<(PaneId, Hover, String)> {
        let (id, col, row) = self.hit_test(pos)?;
        let pane = self.mux.pane(id)?;
        let term = pane.lock_term();
        let cell = term.visible_row(row).cells.get(col)?;
        if let Some(link) = term.hyperlink(cell) {
            let hover = Hover {
                link: term.link_id(cell),
                span: None,
            };
            return Some((id, hover, link.uri.clone()));
        }
        let (url, a, b) = term.url_at(term.viewport_point(col, row))?;
        let hover = Hover {
            link: 0,
            span: Some((a, b)),
        };
        Some((id, hover, url))
    }

    fn mouse_moved(&mut self, pos: (f64, f64)) {
        self.mouse.pos = pos;
        if let Some(i) = self.mouse.dragging {
            let (area, gap) = (self.content, self.gap);
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                tab.drag_divider(i, pos.0 as f32, pos.1 as f32, area, gap);
            }
            self.relayout();
            self.window.request_redraw();
            return;
        }
        let Some((id, col, row)) = self.hit_test(pos) else {
            self.mouse.pane = None;
            self.update_hover();
            return;
        };
        let moved = self.mouse.pane != Some(id) || self.mouse.cell != (col, row);
        self.mouse.pane = Some(id);
        self.mouse.cell = (col, row);
        if !moved {
            return;
        }
        self.update_hover();
        if let Some((target, modes)) = self.reporting_mouse() {
            match (modes.mouse, self.mouse.held) {
                (MouseMode::Motion, held) => self.report_mouse(
                    target,
                    held.unwrap_or(MouseButton::None),
                    MouseAction::Motion,
                    modes,
                ),
                (MouseMode::Drag, Some(held)) => {
                    self.report_mouse(target, held, MouseAction::Motion, modes)
                }
                _ => {}
            }
            return;
        }
        if !self.mouse.selecting {
            return;
        }
        let Some(id) = self.active_id() else { return };
        let Some((col, row)) = self.cell_in(id, pos) else {
            return;
        };
        let Some(pane) = self.mux.pane(id) else {
            return;
        };
        let mut term = pane.lock_term();
        let point = term.viewport_point(col, row);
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
        if let Some((target, modes)) = self.reporting_mouse() {
            let button = if whole > 0 {
                MouseButton::WheelUp
            } else {
                MouseButton::WheelDown
            };
            for _ in 0..whole.unsigned_abs() {
                self.report_mouse(target, button, MouseAction::Press, modes);
            }
            return;
        }
        let target = self
            .hit_test(self.mouse.pos)
            .map(|(id, _, _)| id)
            .or_else(|| self.active_id());
        let Some(pane) = target.and_then(|id| self.mux.pane(id)) else {
            return;
        };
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

    /// A pane's shell exited: drop it, and its tab when it was the last one.
    /// Returns true when nothing is left.
    /// New output in pane `id`: forward its notifications (OSC 9 / 777)
    /// unless the user is looking at it.
    fn pane_output(&mut self, id: PaneId, config: &Config) {
        let Some(pane) = self.mux.pane(id) else {
            return;
        };
        let (notifications, finished, title) = {
            let mut term = pane.lock_term();
            let n = term.take_notifications();
            let f = term.take_finished_commands();
            let title = if f.is_empty() {
                None
            } else {
                term.title().map(str::to_owned)
            };
            (n, f, title)
        };
        let threshold = config.notify_command_seconds;
        let long: Vec<_> = finished
            .into_iter()
            .filter(|c| threshold > 0.0 && c.elapsed.as_secs_f32() >= threshold)
            .collect();
        if notifications.is_empty() && long.is_empty() {
            return;
        }
        let watching = self.focused && self.visible.iter().any(|v| v.0 == id);
        if watching {
            return;
        }
        for n in notifications {
            odango_config::notify::send(&n.title, &n.body);
        }
        for c in long {
            let status = match c.status {
                Some(0) => "succeeded".to_owned(),
                Some(n) => format!("failed (exit {n})"),
                None => "finished".to_owned(),
            };
            let secs = c.elapsed.as_secs();
            let took = if secs >= 60 {
                format!("{}m {}s", secs / 60, secs % 60)
            } else {
                format!("{secs}s")
            };
            let summary = title.as_deref().unwrap_or("Command");
            odango_config::notify::send(summary, &format!("Command {status} after {took}"));
        }
        self.window
            .request_user_attention(Some(UserAttentionType::Informational));
    }

    /// Session: another client changed the tabs.
    fn take_layout(&mut self, layout: Vec<u8>) {
        self.mux.layout_received(layout.clone());
        self.mux.sync();
        let (tabs, active) = odango_mux::session::tabs_for(&self.mux, &layout, false);
        if tabs.is_empty() {
            return;
        }
        let old = self.active_id();
        self.active_tab = active.min(tabs.len() - 1);
        self.next_tab_id = self
            .next_tab_id
            .max(tabs.iter().map(|t| t.id).max().unwrap_or(0) + 1);
        self.tabs = tabs;
        let new = self.active_id();
        if old != new {
            self.pane_focus_changed(old, new);
        }
        self.keep_sizes = true;
        self.relayout();
        self.window.request_redraw();
    }

    fn pane_exited(&mut self, id: PaneId) -> bool {
        if self.quick.as_ref().is_some_and(|q| q.pane == id) {
            self.quick = None;
        }
        if self.search.as_ref().is_some_and(|s| s.pane == id) {
            self.search = None;
        }
        if self
            .confirm
            .as_ref()
            .is_some_and(|c| c.target == CloseTarget::Pane(id))
        {
            self.confirm = None;
        }
        self.mux.remove_pane(id);
        let Some(index) = self.tabs.iter().position(|tab| tab.contains(id)) else {
            return self.tabs.is_empty();
        };
        let was_active = index == self.active_tab;
        let was_focused = was_active && self.tabs[index].active() == id;
        let empty = self.tabs[index].remove(id);
        if empty {
            self.tabs.remove(index);
            if was_active {
                self.active_tab = index.min(self.tabs.len().saturating_sub(1));
            } else if index < self.active_tab {
                self.active_tab -= 1;
            }
        }
        if was_focused {
            self.pane_focus_changed(None, self.active_id());
        }
        self.animate_layout = was_active;
        self.relayout();
        self.window.request_redraw();
        self.tabs.is_empty()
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
            UserEvent::Mux(MuxEvent::Wakeup(id)) => {
                gfx.pane_output(id, &self.config);
                gfx.window.request_redraw();
            }
            UserEvent::Mux(MuxEvent::Exited(id)) => {
                if gfx.pane_exited(id) {
                    event_loop.exit();
                }
            }
            UserEvent::Mux(MuxEvent::PanesChanged) => gfx.mux.sync(),
            UserEvent::Mux(MuxEvent::Layout(layout)) => gfx.take_layout(layout),
            UserEvent::Mux(MuxEvent::Disconnected) => {
                eprintln!("odango: lost the connection to the session server");
                event_loop.exit();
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
            WindowEvent::CloseRequested => {
                gfx.close_window(&self.config);
                if gfx.quit {
                    event_loop.exit();
                }
            }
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
                if focused {
                    gfx.size_panes();
                }
                if let Some(pane) = gfx.active()
                    && pane.lock_term().modes().focus_events
                {
                    pane.write(if focused { b"\x1b[I" } else { b"\x1b[O" });
                }
                gfx.reset_blink();
                gfx.window.request_redraw();
            }
            WindowEvent::ModifiersChanged(m) => {
                gfx.modifiers = m.state();
                gfx.update_hover();
            }
            WindowEvent::KeyboardInput { event, .. } => gfx.key(&event, &self.config),
            WindowEvent::Ime(Ime::Preedit(text, _)) => {
                // The compositor reports the (often empty) preedit state
                // after every cursor-area commit; only redraw on a change.
                let preedit = (!text.is_empty()).then_some(text);
                if gfx.preedit != preedit {
                    gfx.preedit = preedit;
                    gfx.window.request_redraw();
                }
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                gfx.preedit = None;
                if gfx.confirm.is_some() {
                    gfx.answer(text.eq_ignore_ascii_case("y"));
                    return;
                }
                if let Some(p) = &mut gfx.command_palette {
                    let q = format!("{}{text}", p.query);
                    p.set_query(q);
                    gfx.window.request_redraw();
                    return;
                }
                if gfx.search.is_some() {
                    gfx.edit_search(|s| s.query.push_str(&text));
                    return;
                }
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
                    && let Some((target, modes)) = gfx.reporting_mouse()
                {
                    let button = if cols > 0.0 {
                        MouseButton::WheelLeft
                    } else {
                        MouseButton::WheelRight
                    };
                    gfx.report_mouse(target, button, MouseAction::Press, modes);
                }
                gfx.scroll(lines, &self.config);
            }
            _ => {}
        }
        self.sync_theme();
    }

    /// Last call before the event loop (and the Wayland / X11 connection)
    /// goes away: GL, the window and the clipboard thread must be gone first.
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        drop(self.gfx.take());
        if self.dropdown {
            // Best effort; `odango quake` also copes with a stale file. Only
            // remove it if a newer dropdown has not taken the name since.
            let file = crate::cli::quake_pid_file(self.session.as_deref().unwrap_or("quake"));
            if let Ok(text) = std::fs::read_to_string(&file)
                && text.trim() == std::process::id().to_string()
            {
                let _ = std::fs::remove_file(&file);
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(gfx) = &mut self.gfx else { return };
        if gfx.quit || gfx.tabs.is_empty() {
            event_loop.exit();
            return;
        }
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
        if gfx.blinking(&self.config) && now >= gfx.blink_at + BLINK_INTERVAL {
            gfx.blink_on = !gfx.blink_on;
            gfx.blink_at = now;
            gfx.blink_fade_at = now;
            gfx.window.request_redraw();
        } else if gfx.animations
            && gfx.blinking(&self.config)
            && anim::blink_step(now.saturating_duration_since(gfx.blink_fade_at)) != gfx.blink_drawn
        {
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
    // Hidden: the training load for `nix build .#pgo`.
    if std::env::args().any(|a| a == "--pgo-workload") {
        odango_term::workload::run();
        return Ok(());
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(result) = cli::run(&args) {
        if let Err(e) = result {
            eprintln!("odango: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let session = match args.iter().position(|a| a == "-s" || a == "--session") {
        Some(i) => {
            let name = args.get(i + 1).ok_or("-s: no session name")?;
            if !odango_mux::session::valid_name(name) {
                return Err(format!("bad session name `{name}`").into());
            }
            Some(name.clone())
        }
        None => None,
    };
    let dropdown = args.iter().any(|a| a == "--dropdown");
    if dropdown {
        // Where `odango quake` finds this window to close it.
        let name = session.as_deref().unwrap_or("quake");
        let dir = odango_mux::session::socket_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(
            dir.join(format!("quake-{name}.pid")),
            std::process::id().to_string(),
        );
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
    enable_shell_integration(&config);
    trace_at("shell integration");
    let early_pty = session.is_none().then(|| {
        odango_mux::Pty::spawn(
            config.shell.as_deref().map(std::ffi::OsStr::new),
            PaneSize {
                cols: 80,
                rows: 24,
                cell_width: 8,
                cell_height: 16,
            },
        )
    });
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
        theme_preview: None,
        session,
        dropdown,
    };
    // `exiting` tears the window down while the display connection is alive.
    event_loop.run_app(&mut app)?;
    match app.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
