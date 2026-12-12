//! odango 🍡 — frontend: window, tabs, input, drawing.

mod anim;
mod blur;
mod cli;
mod clipboard;
mod clipboard_x11;
mod copymode;
mod dnd;
mod gl;
mod input;
mod marks;
mod modules;
mod overlay;
mod palette;
mod quick;
mod rawterm;
mod search;
mod settings;
mod standby;
mod tui;

use std::collections::HashMap;
use std::error::Error;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use glutin::api::egl::context::PossiblyCurrentContext;
use glutin::api::egl::surface::Surface;
use glutin::context::NotCurrentGlContext;
use glutin::display::GlDisplay;
use glutin::surface::{GlSurface, SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use odango_config::keys::{Action, Dir as KeyDir, KeyCombo};
use odango_config::{Config, Palette, Rgb, TabBar, TabBarPosition};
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
/// Divider moved by one keyboard resize step, in logical pixels.
const RESIZE_STEP: f32 = 20.0;

/// What a confirmation is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseTarget {
    Pane(PaneId),
    Tab(TabId),
    Window,
    /// Run the module at the front of `pending_modules`? (§8.16)
    Module,
}

/// "A program is still running; close anyway?", or "Run this module?".
struct Confirm {
    target: CloseTarget,
    /// Lines (`\n`) of the question.
    message: String,
    shown: Instant,
}

/// Keys are not taken as an answer to a module question this soon after it
/// appears: it may pop up while the user is typing.
const MODULE_QUESTION_DELAY: Duration = Duration::from_millis(700);

/// A module found and checked on a thread (`App::check_modules`).
#[derive(Debug, Clone)]
struct CheckedModule {
    manifest: odango_config::modules::Manifest,
    /// The SHA-256 of its directory, or why it could not be read.
    fingerprint: Result<String, String>,
    /// Allowed with exactly these contents.
    allowed: bool,
    /// Allowed before, but its files changed since.
    changed: bool,
}

/// How the user answered a module question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Consent {
    Always,
    Once,
    Deny,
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
    /// A line from a module, or its end.
    Module(modules::ModuleEvent),
    /// `background_image` decoded (or not) off the main thread.
    BackgroundImage(PathBuf, Result<odango_term::Image, String>),
    /// The modules directory read and fingerprinted off the main thread.
    ModulesChecked(Vec<CheckedModule>),
    /// Files or text dropped on the window (Wayland, see `dnd`).
    Dropped(dnd::Dropped),
    /// A launch for this standby, or the order to quit (`standby`).
    Standby(standby::Event),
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
    /// The colors from before a module changed the theme.
    module_saved_colors: Option<Box<SavedColors>>,
    /// `-s NAME`: the panes live in session server NAME.
    session: Option<String>,
    /// `--standby`: waiting for a launch, no window yet (`standby`).
    standby: Option<standby::Standby>,
    /// The launch this standby took (its directory and environment are
    /// passed on to the next standby).
    launch: Option<standby::Request>,
    /// The next standby has been started (after the first frame).
    prewarm_started: bool,
    /// The environment odango was started with, before it set anything in
    /// it (`DRIRC_CONFIGDIR`): what its shell and its standby get.
    initial_env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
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
    /// Drop target on Wayland (winit only does X11's).
    _dnd: Option<dnd::Dnd>,
    /// The last OSC 22 shape seen under the pointer (`pane_output`).
    pointer_shape: Option<String>,
    /// The animated-image frame time a redraw was requested for.
    image_frame_asked: Option<Instant>,
    /// [`blur::Blur::new`] was tried (it is only tried once).
    blur_tried: bool,
    window: Window,
    /// When frames may be drawn (the swap itself never waits for vsync).
    pacer: Pacer,
    /// Directory names for tab labels of panes without a title, refreshed
    /// after [`CWD_CACHE`].
    cwd_cache: HashMap<PaneId, (Instant, Option<String>)>,
    /// The event loop polls instead of sleeping until then (see `SPIN`).
    spin_until: Option<Instant>,
    fonts: FontSet,
    mux: Mux,
    /// Tabs in tab-bar order; each owns a tree of panes.
    tabs: Vec<Tab>,
    active_tab: usize,
    next_tab_id: TabId,
    clipboard: clipboard::Clipboard,
    modifiers: ModifiersState,
    focused: bool,
    /// Physical (horizontal, vertical) padding.
    padding: (f32, f32),
    /// Center the cell grid in the padded area (`padding_balance`).
    padding_balance: bool,
    /// The pointer is hidden while typing (`mouse_hide_while_typing`).
    mouse_hidden: bool,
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
    /// Tab bar appearance, from the config (hot reloaded).
    tab_bar_mode: TabBar,
    tab_bar_position: TabBarPosition,
    tab_bar_height: f32,
    tab_width: f32,
    pane_gap: f32,
    /// Horizontal scroll of the tab bar in pixels (when the tabs overflow).
    tab_scroll: f32,
    /// Full fade duration (the base scaled by `animation_speed`).
    blink_fade: Duration,
    /// Time between blink toggles (`cursor_blink_interval_ms`).
    blink_interval: Duration,
    anim: anim::Animator,
    /// `animation` from the config.
    animations: bool,
    /// The next [`Gfx::relayout`] animates the panes to their new places.
    animate_layout: bool,
    /// The next `relayout` leaves the terminals' sizes alone (session: the
    /// tabs changed in another client).
    keep_sizes: bool,
    first_frame: bool,
    /// `ODANGO_TRACE_STARTUP`: the first frame showing the shell's prompt
    /// (cursor moved off the origin) is still to be reported.
    prompt_pending: bool,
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
    /// A prefix key (`ctrl+b` in the tmux preset) waiting for its second
    /// key, or a sequence just run that the same keys may repeat until the
    /// instant (tmux's `repeat-time`).
    prefix: Option<(KeyCombo, Option<Instant>)>,
    /// Open command palette (keys go to it).
    command_palette: Option<palette::Palette>,
    /// Quick select labels on screen (keys pick one).
    quick: Option<quick::QuickSelect>,
    /// Copy mode in progress (keys move its cursor).
    copy: Option<copymode::CopyMode>,
    /// A theme picked in the command palette, to make current.
    theme_commit: Option<String>,
    /// Running modules (`modules/<name>/module.toml`).
    modules: modules::Modules,
    /// Text the modules put in the tab bar, by module index.
    module_status: Vec<(usize, String)>,
    /// What modules draw (`draw`), in drawing order.
    module_layers: Vec<overlay::Layer>,
    /// Output highlighting rules from modules.
    module_marks: marks::Marks,
    toasts: Vec<overlay::Toast>,
    /// Keys modules bound at run time: (key, module, action).
    module_keys: Vec<(KeyCombo, usize, String)>,
    /// Pane titles set by modules (over the program's).
    module_titles: HashMap<PaneId, (usize, String)>,
    /// A theme a module asked for (`Some(None)`: back to the config's),
    /// for the app to apply.
    module_theme: Option<Option<String>>,
    /// The tab titles last reported in `title_changed`.
    reported_titles: Vec<(PaneId, String)>,
    /// Modules waiting for the user's yes or no, asked one at a time.
    pending_modules: std::collections::VecDeque<CheckedModule>,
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
    /// Left button went down on a tab (for click vs drag).
    tab_press: Option<TabPress>,
}

struct TabPress {
    id: TabId,
    start: (f64, f64),
    dragging: bool,
}

impl App {
    /// Follow the command palette: preview the theme under its selection,
    /// go back to the previous colors when it moves away or closes, and
    /// keep a theme that was picked (until the config file changes).
    /// Standby: become the window of a launch (see `standby`).
    fn take_launch(&mut self, event_loop: &ActiveEventLoop, request: standby::Request) {
        if self.standby.is_none() {
            return;
        }
        standby::adopt_stdio(&request.stdio);
        self.started = request.started;
        self.trace_startup = request.var("ODANGO_TRACE_STARTUP").is_some();
        // The shell started ahead fits only the same directory and environment.
        let own = &self.initial_env;
        let here = std::env::current_dir().unwrap_or_default();
        if !request.fits(&here, own) {
            if self.trace_startup {
                eprintln!(
                    "[odango] standby: new shell ({})",
                    request.differences(&here, own).join(", ")
                );
            }
            self.early_pty = Some(odango_mux::Pty::spawn_with_env(
                self.config.shell.as_deref().map(std::ffi::OsStr::new),
                PaneSize {
                    cols: 80,
                    rows: 24,
                    cell_width: 8,
                    cell_height: 16,
                },
                Some(&request.cwd),
                &request.env,
            ));
        }
        let _ = std::env::set_current_dir(&request.cwd);
        // Lets the window start the next standby.
        self.standby = None;
        self.launch = Some(request);
        self.resumed(event_loop);
    }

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

    /// A theme a module asked for, until the config file changes; `None`
    /// goes back to the colors from before.
    fn module_theme(&mut self, name: Option<String>) {
        let Some(gfx) = &mut self.gfx else { return };
        let old = self.config.clone();
        match name {
            Some(name) => {
                let Some(p) = odango_config::theme(&name) else {
                    return;
                };
                if self.module_saved_colors.is_none() {
                    self.module_saved_colors = Some(Box::new((
                        self.config.palette.clone(),
                        self.config.schemes.clone(),
                    )));
                }
                self.config.palette = p;
                self.config.schemes = None;
            }
            None => {
                let Some(saved) = self.module_saved_colors.take() else {
                    return;
                };
                (self.config.palette, self.config.schemes) = *saved;
            }
        }
        if self.config.palette != old.palette {
            gfx.apply_config(&old, &self.config);
        }
    }

    /// Find the modules and fingerprint them on a thread; the result comes
    /// back as [`UserEvent::ModulesChecked`].
    fn check_modules(&self) {
        let Some(dir) = Config::path().and_then(|p| odango_config::modules::dir_for(&p)) else {
            return;
        };
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("odango-modules".into())
            .spawn(move || {
                let (manifests, warnings) = odango_config::modules::discover(&dir);
                for w in warnings {
                    eprintln!("odango: {w}");
                }
                if manifests.is_empty() {
                    return;
                }
                let trust = odango_config::trust::store_path()
                    .map(|p| odango_config::trust::Trust::load(&p))
                    .unwrap_or_default();
                let checked = manifests
                    .into_iter()
                    .map(|manifest| {
                        let fingerprint = odango_config::trust::fingerprint(&manifest.dir)
                            .map_err(|e| e.to_string());
                        let allowed = fingerprint
                            .as_ref()
                            .is_ok_and(|f| trust.is_allowed(&manifest.dir, f));
                        let changed = !allowed && trust.knows(&manifest.dir);
                        CheckedModule {
                            manifest,
                            fingerprint,
                            allowed,
                            changed,
                        }
                    })
                    .collect();
                let _ = proxy.send_event(UserEvent::ModulesChecked(checked));
            });
        if let Err(e) = spawned {
            eprintln!("odango: modules: {e}");
        }
    }

    /// Decode the config's `background_image` on a thread (the result comes
    /// back as [`UserEvent::BackgroundImage`]); without one, remove it.
    fn load_background_image(&mut self) {
        let Some(path) = self.config.background_image.clone() else {
            if let Some(gfx) = &mut self.gfx {
                gfx.renderer.set_background_image(None);
                gfx.window.request_redraw();
            }
            return;
        };
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("odango-bg-image".into())
            .spawn(move || {
                let image = std::fs::read(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|data| odango_term::Image::from_png(&data));
                let _ = proxy.send_event(UserEvent::BackgroundImage(path, image));
            });
        if let Err(e) = spawned {
            eprintln!("odango: background image: {e}");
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
            .with_transparent(self.config.background_opacity < 1.0)
            .with_decorations(self.config.window_decorations)
            // Also spares the client-side frame a `dbus-send` for the
            // system's light / dark preference.
            .with_theme(Some(window_theme(&self.config)));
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
        // A launch handed to a standby brings its own token.
        #[cfg(all(unix, not(target_vendor = "apple")))]
        let attrs = match self
            .launch
            .as_ref()
            .and_then(|l| l.var("XDG_ACTIVATION_TOKEN"))
            .and_then(|t| t.to_str())
        {
            Some(token) => winit::platform::startup_notify::WindowAttributesExtStartupNotify::with_activation_token(
                attrs,
                winit::window::ActivationToken::from_raw(token.to_owned()),
            ),
            None => attrs,
        };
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
        set_font_features(&mut fonts, &self.config, scale as f32);
        let padding = padding_px(&self.config, scale as f32);
        let size = window.inner_size();
        self.trace("font ready");

        let proxy = self.proxy.clone();
        let notify = move |ev| {
            if matches!(ev, MuxEvent::Wakeup(_)) {
                frame_trace::io();
            }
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

        // Modules are added after the first frame, once found, checked and
        // allowed (`check_modules`); none while `enable_modules` is off.
        let proxy = self.proxy.clone();
        let modules = modules::Modules::new(Vec::new(), self.session.clone(), move |ev| {
            let _ = proxy.send_event(UserEvent::Module(ev));
        });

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
        // Never block in `swap_buffers`: a swap that waits for vsync stalls
        // the main thread for up to a frame, and keys and pane output wait
        // behind it. Frames are paced by the compositor's frame callbacks on
        // Wayland and by a timer at the monitor's refresh rate elsewhere.
        let _ = surface.set_swap_interval(&context, SwapInterval::DontWait);
        let pacer = Pacer::new(&window);
        let mut renderer = boot.renderer;
        renderer.resize(size.width, size.height);
        self.trace("surface bound");

        window.set_ime_allowed(true);
        window.set_cursor(CursorIcon::Text);
        let dnd = match (window.display_handle(), window.window_handle()) {
            (Ok(d), Ok(w)) => {
                let proxy = self.proxy.clone();
                dnd::Dnd::new(d.as_raw(), w.as_raw(), move |dropped| {
                    let _ = proxy.send_event(UserEvent::Dropped(dropped));
                })
            }
            _ => None,
        };
        if self.trace_startup {
            eprintln!("[odango] font: {}", fonts.primary_path().display());
        }
        let animation_speed = self.config.animation_speed;
        let blink_fade = anim::BLINK_FADE.div_f32(animation_speed.clamp(0.1, 5.0));
        let mut anim = anim::Animator::default();
        anim.set_speed(animation_speed);
        let mut gfx = Gfx {
            pacer,
            cwd_cache: HashMap::new(),
            spin_until: None,
            renderer,
            surface,
            context,
            blur: None,
            blur_tried: false,
            _dnd: dnd,
            pointer_shape: None,
            image_frame_asked: None,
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
            padding_balance: self.config.padding_balance,
            mouse_hidden: false,
            font_size: self.config.font_size,
            scroll_accum: 0.0,
            mouse: MouseState::default(),
            preedit: None,
            consumed_keys: Vec::new(),
            sync_since: None,
            blink_on: true,
            blink_at: Instant::now(),
            blink_fade_at: Instant::now() - blink_fade,
            blink_drawn: anim::BLINK_STEPS,
            tab_bar_mode: self.config.tab_bar,
            tab_bar_position: self.config.tab_bar_position,
            tab_bar_height: self.config.tab_bar_height,
            tab_width: self.config.tab_width,
            pane_gap: self.config.pane_gap,
            tab_scroll: 0.0,
            blink_fade,
            blink_interval: Duration::from_millis(self.config.cursor_blink_interval_ms as u64),
            anim,
            animations: self.config.animation,
            animate_layout: false,
            keep_sizes: false,
            first_frame: true,
            prompt_pending: true,
            visible: Vec::new(),
            gaps: Vec::new(),
            content: Rect::default(),
            gap: 1.0,
            tab_bar: Rect::default(),
            confirm: None,
            quit: false,
            hover: None,
            search: None,
            prefix: None,
            command_palette: None,
            quick: None,
            copy: None,
            theme_commit: None,
            modules,
            module_status: Vec::new(),
            module_layers: Vec::new(),
            module_marks: marks::Marks::default(),
            toasts: Vec::new(),
            module_keys: Vec::new(),
            module_titles: HashMap::new(),
            module_theme: None,
            reported_titles: Vec::new(),
            pending_modules: std::collections::VecDeque::new(),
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
/// Everything about the fonts besides the family and size.
fn set_font_features(fonts: &mut FontSet, config: &Config, scale: f32) {
    match odango_font::parse_features(&config.font_features) {
        Ok(features) => fonts.set_features(features),
        Err(e) => eprintln!("odango: config: font_features: {e}"),
    }
    let variations = odango_font::parse_variations(&config.font_variations).unwrap_or_else(|e| {
        eprintln!("odango: config: font_variations: {e}");
        Vec::new()
    });
    fonts.set_styles(
        config.font_family_bold.as_deref(),
        config.font_family_italic.as_deref(),
        config.font_family_bold_italic.as_deref(),
        config.font_synthetic_style,
        &variations,
    );
    fonts.set_codepoint_map(config.font_codepoint_map.clone());
    fonts.set_cell_adjust(config.line_height, config.cell_width);
    fonts.set_offsets(odango_font::Adjust {
        baseline: config.adjust_baseline * scale,
        underline_position: config.adjust_underline_position * scale,
        stroke_thickness: config.adjust_stroke_thickness * scale,
    });
}

/// Whether the settings `set_font_features` applies differ.
fn font_settings_changed(a: &Config, b: &Config) -> bool {
    a.font_features != b.font_features
        || a.font_variations != b.font_variations
        || a.font_family_bold != b.font_family_bold
        || a.font_family_italic != b.font_family_italic
        || a.font_family_bold_italic != b.font_family_bold_italic
        || a.font_synthetic_style != b.font_synthetic_style
        || a.font_codepoint_map != b.font_codepoint_map
        || (a.line_height, a.cell_width) != (b.line_height, b.cell_width)
        || (
            a.adjust_baseline,
            a.adjust_underline_position,
            a.adjust_stroke_thickness,
        ) != (
            b.adjust_baseline,
            b.adjust_underline_position,
            b.adjust_stroke_thickness,
        )
}

fn enable_shell_integration(config: &Config) {
    use odango_mux::{integration, terminfo};
    if let Err(e) = terminfo::set(&config.term) {
        eprintln!("odango: terminfo: {e} (using {})", terminfo::FALLBACK);
    }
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

/// `padding_x` / `padding_y` (else `padding`) in physical pixels.
fn padding_px(config: &Config, scale: f32) -> (f32, f32) {
    let x = config.padding_x.unwrap_or(config.padding);
    let y = config.padding_y.unwrap_or(config.padding);
    ((x * scale).round(), (y * scale).round())
}

fn grid_size(size: PhysicalSize<u32>, fonts: &FontSet, padding: (f32, f32)) -> PaneSize {
    let m = fonts.metrics();
    let usable_w = (size.width as f32 - 2.0 * padding.0).max(0.0);
    let usable_h = (size.height as f32 - 2.0 * padding.1).max(0.0);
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

/// The window frame's theme (client-side decorations): the palette's.
fn window_theme(config: &Config) -> winit::window::Theme {
    let odango_config::Rgb(r, g, b) = config.palette.background;
    let luma = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
    if luma <= 127.5 {
        winit::window::Theme::Dark
    } else {
        winit::window::Theme::Light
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

/// `ODANGO_TRACE_FRAMES=1`: once a second, how long frames took on the CPU
/// (building the scene and instances / submitting GL calls), to stderr.
/// After a key is sent, the main and I/O threads poll for up to this long
/// instead of sleeping, until the pane answers: waking an idle core costs
/// tens of microseconds per thread. The echo usually comes within a few
/// hundred microseconds, so the spinning is short.
const SPIN: std::time::Duration = std::time::Duration::from_millis(2);

/// How long a tab label's directory name is reused.
const CWD_CACHE: std::time::Duration = std::time::Duration::from_secs(1);

/// Frame pacing without blocking swaps.
///
/// On Wayland, winit holds `request_redraw` back until the compositor's frame
/// callback once [`Window::pre_present_notify`] was called, so a frame is
/// drawn as soon as the compositor can take it. X11 has no such callback: a
/// frame is drawn right away when the last one is at least a refresh
/// interval old, else at the next slot (`pending`), so an idle terminal
/// answers a key immediately and a busy one still draws at most once per
/// refresh. The pane's answer to a key (the echo) skips the wait: the slot
/// isn't aligned to vblank, and waiting for it can miss one.
struct Pacer {
    wayland: bool,
    interval: std::time::Duration,
    last: Option<Instant>,
    /// A key was pressed since the last frame.
    typed: bool,
    /// Output arrived after a key: draw it now.
    urgent: bool,
    /// A frame held back until this time (X11).
    pending: Option<Instant>,
}

impl Pacer {
    fn new(window: &Window) -> Self {
        let wayland = matches!(
            window.window_handle().map(|h| h.as_raw()),
            Ok(raw_window_handle::RawWindowHandle::Wayland(_))
        );
        let mut pacer = Self {
            wayland,
            interval: std::time::Duration::from_micros(16_667),
            last: None,
            typed: false,
            urgent: false,
            pending: None,
        };
        pacer.refresh(window);
        pacer
    }

    /// Re-read the refresh rate (the window may have moved to another monitor).
    fn refresh(&mut self, window: &Window) {
        if self.wayland {
            return;
        }
        if let Some(mhz) = window
            .current_monitor()
            .and_then(|m| m.refresh_rate_millihertz())
            .filter(|&m| m >= 10_000)
        {
            self.interval = std::time::Duration::from_nanos(1_000_000_000_000 / mhz as u64);
        }
    }

    /// May a frame be drawn now? If not, one is scheduled for the next slot.
    fn ready(&mut self, now: Instant) -> bool {
        if self.wayland || self.urgent {
            self.pending = None;
            return true;
        }
        match self.last {
            Some(last) if now < last + self.interval => {
                self.pending = Some(last + self.interval);
                false
            }
            _ => {
                self.pending = None;
                true
            }
        }
    }

    /// Called right before a swap of a frame started at `start`.
    fn presenting(&mut self, window: &Window, start: Instant) {
        self.last = Some(start);
        self.typed = false;
        self.urgent = false;
        if self.wayland {
            window.pre_present_notify();
        }
    }
}

mod frame_trace {
    //! `ODANGO_TRACE_FRAMES=1`: once a second, frame count, build / submit /
    //! swap times, and the latency from a key press to the swap of the first
    //! frame drawn after the pane answered it.
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct Stats {
        since: Option<Instant>,
        frames: u32,
        build: Duration,
        build_max: Duration,
        submit: Duration,
        swap: Duration,
        key: Option<Instant>,
        echoed: Option<Instant>,
        echo: Vec<Duration>,
        latency: Vec<Duration>,
        /// Key frame stages since the key: written, read by the I/O thread,
        /// seen by the main thread, frame started, built, submitted.
        stage: [Option<Instant>; 6],
        stages: Vec<[Duration; 7]>,
        out: Option<Instant>,
        out_latency: Vec<Duration>,
    }

    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static STATS: Mutex<Option<Stats>> = Mutex::new(None);

    pub fn on() -> bool {
        *ON.get_or_init(|| std::env::var_os("ODANGO_TRACE_FRAMES").is_some())
    }

    fn with(f: impl FnOnce(&mut Stats)) {
        if !on() {
            return;
        }
        let mut guard = STATS.lock().unwrap_or_else(|e| e.into_inner());
        f(guard.get_or_insert_with(Stats::default));
    }

    pub fn key() {
        with(|s| {
            if s.key.is_none() {
                s.key = Some(Instant::now());
            }
        });
    }

    /// Stage `i` of the key frame (see `Stats::stage`), first time only.
    pub fn stage(i: usize) {
        with(|s| {
            if s.key.is_some() && s.stage[i].is_none() && (i == 0 || s.stage[i - 1].is_some()) {
                s.stage[i] = Some(Instant::now());
            }
        });
    }

    pub fn io() {
        stage(1);
    }

    pub fn output() {
        stage(2);
        with(|s| {
            if s.out.is_none() {
                s.out = Some(Instant::now());
            }
            if s.key.is_some() && s.echoed.is_none() {
                s.echoed = Some(Instant::now());
            }
        });
    }

    pub fn record(build: Duration, submit: Duration, swap: Duration) {
        with(|s| {
            let now = Instant::now();
            let since = *s.since.get_or_insert(now);
            s.frames += 1;
            s.build += build;
            s.build_max = s.build_max.max(build);
            s.submit += submit;
            s.swap += swap;
            if let Some(o) = s.out.take() {
                s.out_latency.push(now - o);
            }
            if let (Some(k), Some(e)) = (s.key, s.echoed) {
                s.echo.push(e - k);
                s.latency.push(now - k);
                if let [Some(w), Some(io), Some(woke), Some(st), Some(b), Some(sub)] = s.stage {
                    let mut prev = k;
                    let mut out = [Duration::ZERO; 7];
                    for (o, t) in out.iter_mut().zip([w, io, woke, st, b, sub, now]) {
                        *o = t.saturating_duration_since(prev);
                        prev = t;
                    }
                    s.stages.push(out);
                }
                s.key = None;
                s.echoed = None;
                s.stage = [None; 6];
            }
            if now - since >= Duration::from_secs(1) {
                let n = s.frames as f64;
                let ms = |d: Duration| d.as_secs_f64() * 1e3;
                let mut line = format!(
                    "odango: {} frames, build {:.2} ms (max {:.2}), submit {:.2} ms, swap {:.2} ms",
                    s.frames,
                    ms(s.build) / n,
                    ms(s.build_max),
                    ms(s.submit) / n,
                    ms(s.swap) / n,
                );
                if !s.latency.is_empty() {
                    let k = s.latency.len() as f64;
                    let avg = |v: &[Duration]| v.iter().map(|d| ms(*d)).sum::<f64>() / k;
                    let max = s.latency.iter().max().copied().unwrap_or_default();
                    line += &format!(
                        ", {} keys: echo {:.2} ms, key to swap {:.2} ms (max {:.2})",
                        s.latency.len(),
                        avg(&s.echo),
                        avg(&s.latency),
                        ms(max),
                    );
                }
                if !s.out_latency.is_empty() {
                    let k = s.out_latency.len() as f64;
                    line += &format!(
                        ", output to swap {:.2} ms",
                        s.out_latency.iter().map(|d| ms(*d)).sum::<f64>() / k
                    );
                }
                if !s.stages.is_empty() {
                    let k = s.stages.len() as f64;
                    let names = ["write", "io", "wake", "start", "build", "submit", "swap"];
                    line += "\n  key stages (us):";
                    for (i, name) in names.iter().enumerate() {
                        let avg = s.stages.iter().map(|v| v[i].as_secs_f64()).sum::<f64>() / k;
                        line += &format!(" {name} {:.0}", avg * 1e6);
                    }
                }
                eprintln!("{line}");
                let (key, echoed, stage) = (s.key, s.echoed, s.stage);
                *s = Stats {
                    key,
                    echoed,
                    stage,
                    ..Stats::default()
                };
            }
        });
    }
}

/// The visible screen of a terminal as text, a line per row; with `back`,
/// that many scrollback lines above the screen (not the scrolled view) too.
fn screen_text(t: &odango_term::Term, back: usize) -> String {
    let row_text = |row: &odango_term::Row| -> String {
        row.cells
            .iter()
            .filter(|c| !c.flags.contains(odango_term::Flags::WIDE_SPACER))
            .map(|c| match t.cluster(c) {
                Some(s) => s.to_owned(),
                None if c.ch == '\0' => " ".into(),
                None => c.ch.to_string(),
            })
            .collect()
    };
    let mut out = String::new();
    if back == 0 {
        for y in 0..t.rows() {
            out.push_str(row_text(t.visible_row(y)).trim_end());
            out.push('\n');
        }
        return out;
    }
    let back = back.min(100_000) as isize;
    for line in -back..t.rows() as isize {
        if let Some(row) = t.line_row(line) {
            out.push_str(row_text(row).trim_end());
            out.push('\n');
        }
    }
    out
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

/// The key combinations a key event can match, best first: as pressed;
/// by the character typed for a shifted symbol (`ctrl+alt+%` is
/// Ctrl+Alt+Shift+5 on US layouts, `"` is Shift+2 on JIS); a symbol without
/// Shift (`ctrl+=` also works where `=` needs Shift).
fn key_combos(event: &winit::event::KeyEvent, mods: Mods) -> Vec<KeyCombo> {
    let Some(key) = key_name(&event.key_without_modifiers()) else {
        return Vec::new();
    };
    let combo = |shift: bool, key: String| KeyCombo {
        ctrl: mods.ctrl,
        shift,
        alt: mods.alt,
        logo: mods.logo,
        key,
    };
    let symbol = |s: &str| {
        let mut chars = s.chars();
        chars
            .next()
            .filter(|c| !c.is_alphanumeric() && !c.is_whitespace() && chars.next().is_none())
    };
    let mut out = vec![combo(mods.shift, key.clone())];
    if mods.shift {
        if let Key::Character(typed) = &event.logical_key
            && let Some(c) = symbol(typed)
            && c.to_string() != key
        {
            out.push(combo(false, c.to_string()));
        }
        if symbol(&key).is_some() {
            out.push(combo(false, key));
        }
    }
    out
}

/// The configured action bound to a key event.
fn key_action(
    event: &winit::event::KeyEvent,
    mods: Mods,
    keys: &odango_config::keys::Keybindings,
) -> Option<Action> {
    key_combos(event, mods).iter().find_map(|c| keys.lookup(c))
}

/// What the prefix state did with a key.
enum PrefixKey {
    /// Taken (started a sequence or ran one).
    Consumed,
    /// The prefix typed twice: send it to the application as is.
    Raw,
    /// Not a prefix matter: handle the key as usual.
    Pass,
}

/// How long a repeatable sequence (pane focus and resize) can be repeated
/// without the prefix, like tmux's `repeat-time`.
const PREFIX_REPEAT: Duration = Duration::from_millis(500);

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
        let (pad, pad_y) = self.padding;
        self.gap = (self.pane_gap * scale).round().max(0.0);
        let show_tabs = !self.tabs.is_empty()
            && match self.tab_bar_mode {
                TabBar::Auto => self.tabs.len() > 1,
                TabBar::Always => true,
                TabBar::Never => false,
            };
        let tab_h = if show_tabs {
            if self.tab_bar_height > 0.0 {
                (self.tab_bar_height * scale).round().max(ch)
            } else {
                (ch + 8.0 * scale).round()
            }
        } else {
            0.0
        };
        let tab_y = match self.tab_bar_position {
            TabBarPosition::Top => 0.0,
            TabBarPosition::Bottom => (size.height as f32 - tab_h).max(0.0),
        };
        self.tab_bar = Rect {
            x: 0.0,
            y: tab_y,
            w: size.width as f32,
            h: tab_h,
        };
        self.tab_rects.clear();
        if show_tabs {
            let tab_w = (self.tab_width * scale).round().max(40.0);
            let available = (size.width as f32 - 2.0 * pad).max(0.0);
            let max_scroll = (self.tabs.len() as f32 * tab_w - available).max(0.0);
            self.tab_scroll = self.tab_scroll.clamp(0.0, max_scroll);
            // Keep the active tab in view when the tabs are switched, added
            // or closed. (Scrolling with the wheel does not force it back.)
            if max_scroll > 0.0 {
                let left = self.active_tab as f32 * tab_w;
                let right = left + tab_w;
                if left < self.tab_scroll {
                    self.tab_scroll = left;
                } else if right > self.tab_scroll + available {
                    self.tab_scroll = (right - available).min(max_scroll);
                }
            }
            for i in 0..self.tabs.len() {
                let x = pad + i as f32 * tab_w - self.tab_scroll;
                self.tab_rects.push(Rect {
                    x,
                    y: tab_y,
                    w: tab_w,
                    h: tab_h,
                });
            }
        } else {
            self.tab_scroll = 0.0;
        }
        let (content_y, content_h) = match self.tab_bar_position {
            TabBarPosition::Top => (pad_y + tab_h, size.height as f32 - 2.0 * pad_y - tab_h),
            TabBarPosition::Bottom => (pad_y, size.height as f32 - 2.0 * pad_y - tab_h),
        };
        let mut content = Rect {
            x: pad,
            y: content_y,
            w: (size.width as f32 - 2.0 * pad).max(cw),
            h: content_h.max(ch),
        };
        if self.padding_balance {
            // Spread the space the cell grid leaves over both sides instead
            // of leaving it all at the right and bottom.
            let spare_w = content.w % cw;
            let spare_h = content.h % ch;
            content.x += (spare_w / 2.0).floor();
            content.y += (spare_h / 2.0).floor();
            content.w -= spare_w;
            content.h -= spare_h;
        }
        self.content = content;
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

    /// The largest tab-bar scroll offset for the current window and tabs.
    fn tab_max_scroll(&self) -> f32 {
        if self.tab_bar.h <= 0.0 {
            return 0.0;
        }
        let scale = self.window.scale_factor() as f32;
        let tab_w = (self.tab_width * scale).round().max(40.0);
        let width = self.window.inner_size().width as f32;
        let available = (width - 2.0 * self.padding.0).max(0.0);
        (self.tabs.len() as f32 * tab_w - available).max(0.0)
    }

    /// Recompute the tab rectangles from the current scroll offset.
    fn layout_tab_rects(&mut self) {
        let scale = self.window.scale_factor() as f32;
        let tab_w = (self.tab_width * scale).round().max(40.0);
        self.tab_rects.clear();
        if self.tab_bar.h > 0.0 {
            for i in 0..self.tabs.len() {
                self.tab_rects.push(Rect {
                    x: self.padding.0 + i as f32 * tab_w - self.tab_scroll,
                    y: self.tab_bar.y,
                    w: tab_w,
                    h: self.tab_bar.h,
                });
            }
        }
    }

    /// Scroll the tab bar by `amount` pixels (positive = towards later tabs).
    fn scroll_tabs(&mut self, amount: f32) {
        let max = self.tab_max_scroll();
        if max <= 0.0 {
            return;
        }
        self.tab_scroll = (self.tab_scroll + amount).clamp(0.0, max);
        self.layout_tab_rects();
        self.window.request_redraw();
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
        let frame_start = Instant::now();
        frame_trace::stage(3);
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
        let mut own_titles: Vec<(PaneId, String)> = Vec::with_capacity(self.tabs.len());
        let cwd_cache = &mut self.cwd_cache;
        cwd_cache.retain(|id, (at, _)| {
            frame_start.saturating_duration_since(*at) < CWD_CACHE
                && self.tabs.iter().any(|t| t.active() == *id)
        });
        for tab in &self.tabs {
            let id = tab.active();
            let title = self.mux.pane(id).and_then(|pane| {
                let title = pane
                    .lock_term()
                    .title()
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned);
                title.or_else(|| {
                    // A readlink of /proc (or a round trip to the session
                    // server) per tab per frame is too slow for every frame.
                    cwd_cache
                        .entry(id)
                        .or_insert_with(|| {
                            let name = pane.cwd().and_then(|d| {
                                d.file_name().map(|n| n.to_string_lossy().into_owned())
                            });
                            (frame_start, name)
                        })
                        .1
                        .clone()
                })
            });
            own_titles.push((id, title.unwrap_or_else(|| "odango".into())));
        }
        // Modules hear the program's own title, never one a module set, so
        // a module retitling on `title_changed` cannot feed itself.
        let tab_titles: Vec<String> = own_titles
            .iter()
            .map(|(id, own)| match self.module_titles.get(id) {
                Some((_, t)) => t.clone(),
                None => own.clone(),
            })
            .collect();
        if self.modules.wants("title_changed") {
            let titles = own_titles;
            for (id, title) in &titles {
                if !self.reported_titles.contains(&(*id, title.clone())) {
                    self.modules.emit(
                        "title_changed",
                        serde_json::json!({ "pane": id, "title": title }),
                    );
                }
            }
            self.reported_titles = titles;
        }
        let window_title = match &config.window_title {
            Some(title) => title.clone(),
            None => tab_titles
                .get(self.active_tab)
                .cloned()
                .unwrap_or_else(|| "odango".into()),
        };

        let scale = self.window.scale_factor() as f32;
        let window_size = self.window.inner_size();
        let ch = self.fonts.metrics().height as f32;
        let cw = self.fonts.metrics().width as f32;
        let close_hover = self.tab_close_at(self.mouse.pos).map(|(i, _)| i);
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
                blink_fade,
                anim,
                animations,
                preedit,
                confirm,
                content,
                hover,
                search,
                command_palette,
                window,
                quick,
                copy,
                module_status,
                module_layers,
                module_marks,
                toasts,
                ..
            } = self;
            let tab_bar = *tab_bar;
            let active_id = tabs.get(*active_tab).map(Tab::active);
            let palette = &config.palette;
            let mut scene = Scene::default();
            if tab_bar.h > 0.0 {
                scene.rects.push((
                    [0.0, tab_bar.y, tab_bar.w, tab_bar.h],
                    palette.tab_bar_background(),
                ));
                for (i, r) in tab_rects.iter().enumerate() {
                    if r.x + r.w <= 0.0 || r.x >= tab_bar.w {
                        continue;
                    }
                    let active = Some(i) == Some(*active_tab);
                    if active {
                        scene
                            .rects
                            .push(([r.x, r.y, r.w, r.h], palette.tab_active_background()));
                    }
                    let close_size = (tab_bar.h * 0.5).clamp(12.0 * scale, 20.0 * scale).min(r.w);
                    let close = (close_size >= 8.0 * scale).then(|| Rect {
                        x: r.x + r.w - close_size - (4.0 * scale).min((r.w - close_size).max(0.0)),
                        y: r.y + (r.h - close_size) / 2.0,
                        w: close_size,
                        h: close_size,
                    });
                    if let Some(c) = close {
                        if close_hover == Some(i) {
                            // A thin underline instead of a solid block; the
                            // × itself changes color.
                            scene.rects.push((
                                [
                                    c.x + 2.0 * scale,
                                    c.y + c.h - 1.5 * scale,
                                    (c.w - 4.0 * scale).max(1.0),
                                    1.5 * scale,
                                ],
                                palette.cursor,
                            ));
                        }
                        scene.labels.push(Label {
                            x: c.x + (c.w - cw) / 2.0,
                            y: c.y + (c.h - ch) / 2.0,
                            text: "×".into(),
                            color: if close_hover == Some(i) {
                                palette.cursor
                            } else {
                                palette.tab_inactive_foreground()
                            },
                            bold: false,
                            max_x: c.x + c.w,
                        });
                    }
                    scene.labels.push(Label {
                        x: r.x + 10.0 * scale,
                        y: r.y + (tab_bar.h - ch) / 2.0,
                        text: tab_titles.get(i).cloned().unwrap_or_default(),
                        color: if active {
                            palette.tab_active_foreground()
                        } else {
                            palette.tab_inactive_foreground()
                        },
                        bold: active,
                        max_x: close.map_or(r.x + r.w - 8.0 * scale, |c| c.x - 6.0 * scale),
                    });
                }
            }
            // Module status, right-aligned over the end of the tab bar.
            let status: Vec<&str> = module_status.iter().map(|(_, s)| s.as_str()).collect();
            if tab_bar.h > 0.0 && !status.is_empty() {
                let text = status.join("   ");
                let width = unicode_width::UnicodeWidthStr::width(text.as_str()) as f32 * cw;
                let x = (tab_bar.w - width - 12.0 * scale).max(0.0);
                scene.rects.push((
                    [
                        x - 12.0 * scale,
                        tab_bar.y,
                        tab_bar.w - x + 12.0 * scale,
                        tab_bar.h,
                    ],
                    palette.tab_bar_background(),
                ));
                scene.labels.push(Label {
                    x,
                    y: tab_bar.y + (tab_bar.h - ch) / 2.0,
                    text,
                    color: mix(palette.foreground, palette.background, 0.3),
                    bold: false,
                    max_x: tab_bar.w,
                });
            }
            for g in gaps.iter() {
                scene.rects.push(([g.x, g.y, g.w, g.h], palette.split()));
            }

            let now = Instant::now();
            anim.begin();
            let cursor_alpha = if *animations {
                anim::blink_alpha(
                    *blink_on,
                    now.saturating_duration_since(*blink_fade_at),
                    *blink_fade,
                )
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
            // The NORMAL mode cursor, over the matches of a search made with
            // `/` (they stay lit for `n` / `N`).
            let copy_highlights: Vec<Highlight> = copy
                .iter()
                .flat_map(|c| {
                    let matches = search
                        .as_ref()
                        .filter(|s| s.pane == c.pane)
                        .map(|_| search_highlights.iter().copied())
                        .into_iter()
                        .flatten();
                    // The cursor first: the first highlight over a cell wins.
                    std::iter::once(Highlight {
                        start: c.cursor,
                        end: c.cursor,
                        current: true,
                    })
                    .chain(matches)
                })
                .collect();
            let pane_marks: Vec<Vec<odango_render::Mark>> = if module_marks.is_empty() {
                Vec::new()
            } else {
                let marks = guards
                    .iter()
                    .map(|(id, term)| module_marks.marks(*id, term, palette))
                    .collect();
                module_marks.sweep();
                marks
            };
            for (i, (id, guard)) in guards.iter_mut().enumerate() {
                let Some(area) = visible.iter().find(|(pid, _)| pid == id).map(|v| v.1) else {
                    continue;
                };
                let term: &mut Term = guard;
                // Exit status of each command, as a bar in the left padding
                // next to its prompt (shell integration).
                let bar = (3.0 * scale).round();
                if (area.x - content.x).abs() < 1.0 && area.x >= bar + 2.0 * scale {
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
                    // Copy mode draws its own cursor instead.
                    hide_cursor: copy.as_ref().is_some_and(|c| c.pane == *id),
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
                    marks: pane_marks.get(i).map_or(&[], Vec::as_slice),
                });
            }
            // What modules draw: over the panes, under the dialogs.
            if !module_layers.is_empty() || !toasts.is_empty() {
                let m = fonts.metrics();
                let grid = overlay::Grid {
                    cw: m.width as f32,
                    ch: m.height as f32,
                    scale,
                };
                let window_area = overlay::Area {
                    x: content.x,
                    y: content.y,
                    w: content.w,
                    h: content.h,
                };
                for layer in module_layers.iter() {
                    let area = match layer.pane {
                        None => match layer.bounds {
                            overlay::Bounds::Content => window_area,
                            overlay::Bounds::Window => overlay::Area {
                                x: 0.0,
                                y: 0.0,
                                w: window_size.width as f32,
                                h: window_size.height as f32,
                            },
                        },
                        Some(id) => match visible.iter().find(|v| v.0 == id) {
                            Some(&(_, r)) => overlay::Area {
                                x: r.x,
                                y: r.y,
                                w: r.w,
                                h: r.h,
                            },
                            None => continue,
                        },
                    };
                    overlay::draw_layer(&mut scene, layer, area, &grid, palette);
                }
                overlay::draw_toasts(&mut scene, toasts, window_area, &grid, palette);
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
                    CloseTarget::Tab(_) | CloseTarget::Window | CloseTarget::Module => None,
                }
                .unwrap_or(*content);
                let cw = fonts.metrics().width as f32;
                let module = confirm.target == CloseTarget::Module;
                let hint = if module {
                    "a: allow (remember)    o: allow once    n / Esc: don't run"
                } else {
                    "y / Enter: close    n / Esc: cancel"
                };
                let lines: Vec<&str> = confirm.message.split('\n').collect();
                let longest = lines
                    .iter()
                    .map(|l| unicode_width::UnicodeWidthStr::width(*l))
                    .max()
                    .unwrap_or(0);
                let text_w = longest.max(unicode_width::UnicodeWidthStr::width(hint)) as f32 * cw;
                let pad = (12.0 * scale).round();
                let border = scale.round().max(1.0);
                let w = (text_w + 2.0 * pad).min(area.w);
                let h = ((lines.len() + 1) as f32 * ch + 2.5 * pad).min(area.h);
                let x = (area.x + (area.w - w) / 2.0).round();
                let y = (area.y + (area.h - h) / 2.0).round();
                scene.overlays.push(([x, y, w, h], palette.cursor));
                scene.overlays.push((
                    [x + border, y + border, w - 2.0 * border, h - 2.0 * border],
                    mix(palette.background, palette.foreground, 0.08),
                ));
                for (i, line) in lines.iter().enumerate() {
                    scene.labels.push(Label {
                        x: x + pad,
                        y: y + pad + i as f32 * ch,
                        text: (*line).into(),
                        color: palette.foreground,
                        bold: i == 0,
                        max_x: x + w - pad / 2.0,
                    });
                }
                scene.labels.push(Label {
                    x: x + pad,
                    y: y + pad * 1.5 + lines.len() as f32 * ch,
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
        let built = Instant::now();
        frame_trace::stage(4);
        if let Err(e) = self.renderer.render() {
            eprintln!("odango: shader link failed: {e}");
            std::process::exit(1);
        }
        let submitted = Instant::now();
        frame_trace::stage(5);
        self.pacer.presenting(&self.window, frame_start);
        let _ = self.surface.swap_buffers(&self.context);
        frame_trace::record(built - frame_start, submitted - built, submitted.elapsed());
        // Keep drawing while something moves (paced by vsync).
        if self.anim.running()
            || (config.custom_shader_animation && self.renderer.has_post_shader())
        {
            self.window.request_redraw();
        }
        self.blink_drawn = anim::blink_step(self.blink_fade_at.elapsed(), self.blink_fade);

        if self.title != window_title {
            self.window.set_title(&window_title);
            self.title = window_title;
        }
        if bell {
            self.modules.emit("bell", serde_json::json!({}));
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
        if trace
            && self.prompt_pending
            && self.active().is_some_and(|p| {
                let term = p.lock_term();
                let c = term.cursor();
                (c.x, c.y) != (0, 0)
            })
        {
            self.prompt_pending = false;
            eprintln!(
                "[odango] prompt frame: {:.1} ms",
                started.elapsed().as_secs_f64() * 1e3
            );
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
        let mut next = self.pacer.pending;
        if !self.module_layers.is_empty() || !self.toasts.is_empty() {
            let now = Instant::now();
            if overlay::expire(&mut self.module_layers, &mut self.toasts, now) {
                self.window.request_redraw();
            }
            if let Some(at) = overlay::next_expiry(&self.module_layers, &self.toasts) {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        }
        if let Some(since) = self.sync_since {
            next = Some(since + SYNC_TIMEOUT);
        }
        // Once asked for, the redraw is the pacer's to time.
        if let Some(at) = self
            .next_image_frame()
            .filter(|at| Some(*at) != self.image_frame_asked)
        {
            next = Some(next.map_or(at, |n| n.min(at)));
        }
        if self.blinking(config) {
            let mut at = self.blink_at + self.blink_interval;
            if self.animations
                && let Some(step) =
                    anim::next_blink_step(self.blink_fade_at, Instant::now(), self.blink_fade)
            {
                at = at.min(step);
            }
            next = Some(next.map_or(at, |n: Instant| n.min(at)));
        } else {
            self.blink_on = true;
        }
        next
    }

    /// When an animated image in view shows its next frame.
    fn next_image_frame(&self) -> Option<Instant> {
        self.visible
            .iter()
            .filter_map(|(id, _)| self.mux.pane(*id)?.lock_term().next_image_frame())
            .min()
    }

    /// Restart the blink cycle with the cursor shown (after typing).
    fn reset_blink(&mut self) {
        if !self.blink_on || self.blink_drawn != anim::BLINK_STEPS {
            self.window.request_redraw();
        }
        self.blink_on = true;
        self.blink_at = Instant::now();
        // Typing shows the cursor at once, without fading in.
        self.blink_fade_at = self.blink_at - self.blink_fade;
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
            let scale = self.window.scale_factor() as f32;
            set_font_features(&mut self.fonts, new, scale);
            self.set_font_size(new.font_size);
        } else if new.font_size != old.font_size {
            self.set_font_size(new.font_size);
        }
        if new.font_family == old.font_family && font_settings_changed(old, new) {
            let scale = self.window.scale_factor() as f32;
            set_font_features(&mut self.fonts, new, scale);
            self.renderer.clear_glyph_cache();
            self.resize(self.window.inner_size());
        }

        if (
            new.padding,
            new.padding_x,
            new.padding_y,
            new.padding_balance,
        ) != (
            old.padding,
            old.padding_x,
            old.padding_y,
            old.padding_balance,
        ) {
            self.padding = padding_px(new, self.window.scale_factor() as f32);
            self.padding_balance = new.padding_balance;
            self.resize(self.window.inner_size());
        }
        self.animations = new.animation;
        self.anim.set_speed(new.animation_speed);
        self.blink_fade = anim::BLINK_FADE.div_f32(new.animation_speed.clamp(0.1, 5.0));
        self.blink_interval = Duration::from_millis(new.cursor_blink_interval_ms as u64);
        self.tab_bar_mode = new.tab_bar;
        self.tab_bar_position = new.tab_bar_position;
        self.tab_bar_height = new.tab_bar_height;
        self.tab_width = new.tab_width;
        self.pane_gap = new.pane_gap;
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
        if new.shell_integration != old.shell_integration || new.term != old.term {
            enable_shell_integration(new);
        }
        if new.palette != old.palette {
            self.window.set_theme(Some(window_theme(new)));
            let colors = term_colors(new);
            self.mux.set_default_colors(&colors);
            for id in self.mux.pane_ids().collect::<Vec<_>>() {
                if let Some(pane) = self.mux.pane(id) {
                    let report = {
                        let mut term = pane.lock_term();
                        term.set_default_colors(colors);
                        term.take_responses()
                    };
                    // Light / dark reports (mode 2031). A session's server
                    // sends its own from `SetColors`.
                    if !report.is_empty() && !self.mux.is_remote() {
                        pane.write(&report);
                    }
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
        if self.modules.wants("resize") {
            let m = self.fonts.metrics();
            self.modules.emit(
                "resize",
                serde_json::json!({
                    "width": size.width,
                    "height": size.height,
                    "cols": (self.content.w / m.width as f32) as u32,
                    "rows": (self.content.h / m.height as f32) as u32,
                }),
            );
        }
    }

    fn write_input(&mut self, bytes: &[u8]) {
        if self.mux.is_remote() {
            self.size_panes();
        }
        self.spin_until = Some(Instant::now() + SPIN);
        if let Some(pane) = self.active() {
            pane.write(bytes);
            // Both threads poll until the echo arrives (see `SPIN`); after
            // the write, so the kernel starts on the echo first.
            self.mux.expect_output(SPIN);
            pane.lock_term().scroll_to_bottom();
        }
        self.reset_blink();
    }

    /// Type what was dropped on the window into the active pane, as a
    /// paste: paths as shell words, text as it is.
    fn drop_data(&mut self, dropped: dnd::Dropped) {
        let text = match dropped {
            dnd::Dropped::Paths(paths) => dnd::shell_words(&paths),
            dnd::Dropped::Text(text) => text,
        };
        let bracketed = self
            .active()
            .is_some_and(|p| p.lock_term().modes().bracketed_paste);
        self.write_input(&input::paste_bytes(&text, bracketed));
        self.window.focus_window();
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
            if self.modules.wants("copy") {
                self.modules.emit(
                    "copy",
                    serde_json::json!({ "text": text, "primary": primary }),
                );
            }
            self.clipboard.store(primary, text);
        }
    }

    /// Start a shell (or `command`, `sh -c`) in `cwd` at (roughly) the
    /// current size.
    fn spawn_pane(
        &mut self,
        config: &Config,
        cwd: Option<&Path>,
        command: Option<&str>,
    ) -> Option<PaneId> {
        let m = self.fonts.metrics();
        let size = PaneSize {
            cols: ((self.content.w / m.width as f32) as u16).max(2),
            rows: ((self.content.h / m.height as f32) as u16).max(1),
            cell_width: m.width as u16,
            cell_height: m.height as u16,
        };
        let spawned = match command {
            Some(c) => self.mux.spawn_command(c, size, cwd, &[]),
            None => {
                self.mux
                    .spawn_pane(config.shell.as_deref().map(std::ffi::OsStr::new), size, cwd)
            }
        };
        match spawned {
            Ok(id) => {
                if let Some(pane) = self.mux.pane(id) {
                    pane.lock_term().set_default_colors(term_colors(config));
                }
                self.modules
                    .emit("pane_opened", serde_json::json!({ "pane": id }));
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
        self.open_tab(config, cwd.as_deref(), None);
    }

    fn open_tab(
        &mut self,
        config: &Config,
        cwd: Option<&Path>,
        command: Option<&str>,
    ) -> Option<PaneId> {
        let old = self.active_id();
        let id = self.spawn_pane(config, cwd, command)?;
        let tab_id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(Tab::new(tab_id, id));
        self.active_tab = self.tabs.len() - 1;
        self.pane_focus_changed(old, Some(id));
        self.relayout();
        self.window.request_redraw();
        self.reset_blink();
        Some(id)
    }

    fn split(&mut self, config: &Config, split: Split) {
        let cwd = self.active().and_then(Pane::cwd);
        self.open_split(config, split, cwd.as_deref(), None);
    }

    fn open_split(
        &mut self,
        config: &Config,
        split: Split,
        cwd: Option<&Path>,
        command: Option<&str>,
    ) -> Option<PaneId> {
        let old = self.tabs.get(self.active_tab)?.active();
        let id = self.spawn_pane(config, cwd, command)?;
        self.tabs[self.active_tab].split(split, id);
        self.pane_focus_changed(Some(old), Some(id));
        self.animate_layout = true;
        self.relayout();
        self.window.request_redraw();
        self.reset_blink();
        Some(id)
    }

    /// Focus pane `id` wherever it is, switching tabs.
    fn focus_pane_anywhere(&mut self, id: PaneId) -> bool {
        let Some(index) = self.tabs.iter().position(|t| t.contains(id)) else {
            return false;
        };
        let old = self.active_id();
        self.active_tab = index;
        self.tabs[index].set_active(id);
        self.pane_focus_changed(old, Some(id));
        self.relayout();
        self.window.request_redraw();
        self.reset_blink();
        true
    }

    /// What modules get to know about a pane with an event.
    fn pane_context(&self, id: Option<PaneId>) -> serde_json::Value {
        let Some(id) = id else {
            return serde_json::json!({});
        };
        let cwd = self
            .mux
            .pane(id)
            .and_then(Pane::cwd)
            .map(|d| d.to_string_lossy().into_owned());
        serde_json::json!({ "pane": id, "cwd": cwd })
    }

    /// Tell modules about a key that reached the terminal, at a cursor
    /// captured with the key's terminal modes (so normal keys take no extra
    /// lock). `text` is the produced text, or None for keys like Backspace.
    fn emit_key_at(&mut self, pane: PaneId, cursor: (usize, usize), key: &str, text: Option<&str>) {
        if !self.modules.wants("key") {
            return;
        }
        self.modules.emit(
            "key",
            serde_json::json!({
                "pane": pane,
                "cursor": [cursor.0, cursor.1],
                "key": key,
                "text": text,
            }),
        );
    }

    /// Tell modules about text committed by the IME.
    fn emit_key(&mut self, text: &str) {
        if text.is_empty() || !self.modules.wants("key") {
            return;
        }
        let Some(id) = self.active_id() else { return };
        let Some(cursor) = self.mux.pane(id).map(|p| {
            let term = p.lock_term();
            let c = term.cursor();
            (c.x, c.y)
        }) else {
            return;
        };
        self.emit_key_at(id, cursor, "ime", Some(text));
    }

    /// A message from a module. True when the window should close (it
    /// closed the last pane).
    fn module_message(&mut self, ev: modules::ModuleEvent, config: &Config) -> bool {
        if !self.modules.current(&ev) {
            return false;
        }
        let index = ev.index;
        let Some(message) = ev.message else {
            self.modules.stopped(index);
            // What it showed goes with it; its actions and keys stay (they
            // start it again).
            let before = self.module_status.len()
                + self.module_layers.len()
                + self.toasts.len()
                + self.module_titles.len();
            self.module_status.retain(|(i, _)| *i != index);
            self.module_layers.retain(|l| l.module != index);
            self.toasts.retain(|t| t.module != index);
            self.module_titles.retain(|_, (i, _)| *i != index);
            if self.module_marks.clear(index, None) {
                self.window.request_redraw();
            }
            let after = self.module_status.len()
                + self.module_layers.len()
                + self.toasts.len()
                + self.module_titles.len();
            if before != after {
                self.window.request_redraw();
            }
            return false;
        };
        let id = message.get("id").cloned();
        let mut quit = false;
        let result = self.module_command(index, &message, config, &mut quit);
        match (id, result) {
            (Some(id), result) => self.modules.reply(index, id, result),
            (None, Err(e)) => eprintln!("odango: module {}: {e}", self.modules.name(index)),
            (None, Ok(_)) => {}
        }
        quit
    }

    fn module_command(
        &mut self,
        index: usize,
        m: &serde_json::Value,
        config: &Config,
        quit: &mut bool,
    ) -> Result<serde_json::Value, String> {
        use serde_json::{Value, json};
        let str_of = |key: &str| m.get(key).and_then(Value::as_str);
        let pane = || -> Result<PaneId, String> {
            match m.get("pane") {
                None | Some(Value::Null) => self.active_id().ok_or("no pane".into()),
                Some(v) => v
                    .as_u64()
                    .map(|p| p as PaneId)
                    .filter(|p| self.mux.pane(*p).is_some())
                    .ok_or(format!("no pane {v}")),
            }
        };
        let cwd = |this: &Self| -> Option<PathBuf> {
            str_of("cwd")
                .map(PathBuf::from)
                .or_else(|| this.active().and_then(Pane::cwd))
        };
        let opened = |id: Option<PaneId>| match id {
            Some(id) => Ok(json!({ "pane": id })),
            None => Err("cannot start the pane".to_owned()),
        };
        let Some(cmd) = str_of("cmd") else {
            return Err("no `cmd`".into());
        };
        match cmd {
            "notify" => {
                let title = str_of("title").unwrap_or(self.modules.name(index));
                odango_config::notify::send(title, str_of("body").unwrap_or(""));
                Ok(Value::Null)
            }
            "status" => {
                let text = str_of("text").unwrap_or("").replace(['\n', '\r'], " ");
                self.module_status.retain(|(i, _)| *i != index);
                if !text.is_empty() {
                    self.module_status.push((index, text));
                    self.module_status.sort_by_key(|(i, _)| *i);
                }
                self.window.request_redraw();
                Ok(Value::Null)
            }
            "send_text" => {
                let id = pane()?;
                let text = str_of("text").ok_or("no `text`")?;
                if let Some(p) = self.mux.pane(id) {
                    p.write(text.as_bytes());
                }
                Ok(Value::Null)
            }
            "capture" => {
                let id = pane()?;
                let p = self.mux.pane(id).ok_or("no pane")?;
                let back = m.get("lines").and_then(Value::as_u64).unwrap_or(0) as usize;
                Ok(json!({ "text": screen_text(&p.lock_term(), back) }))
            }
            "list" => {
                let focused = self.active_id();
                let mut panes = Vec::new();
                for (t, tab) in self.tabs.iter().enumerate() {
                    for id in tab.panes() {
                        let Some(p) = self.mux.pane(id) else { continue };
                        let title = p.lock_term().title().map(str::to_owned);
                        panes.push(json!({
                            "pane": id,
                            "tab": t,
                            "active": tab.active() == id,
                            "focused": Some(id) == focused,
                            "title": title,
                            "cwd": p.cwd().map(|d| d.to_string_lossy().into_owned()),
                        }));
                    }
                }
                Ok(json!({ "panes": panes, "active_tab": self.active_tab }))
            }
            "split" => {
                let split = match str_of("direction").unwrap_or("right") {
                    "right" => Split::Columns,
                    "down" => Split::Rows,
                    d => return Err(format!("direction `{d}`: right or down")),
                };
                let cwd = cwd(self);
                opened(self.open_split(config, split, cwd.as_deref(), str_of("command")))
            }
            "new_tab" => {
                let cwd = cwd(self);
                opened(self.open_tab(config, cwd.as_deref(), str_of("command")))
            }
            "popup" => {
                let command = str_of("command").ok_or("no `command`")?;
                let cwd = cwd(self);
                let id = self.open_split(config, Split::Columns, cwd.as_deref(), Some(command));
                if id.is_some() && !self.tab().is_some_and(Tab::is_zoomed) {
                    self.toggle_zoom();
                }
                opened(id)
            }
            "focus" => {
                let id = pane()?;
                self.focus_pane_anywhere(id);
                Ok(Value::Null)
            }
            "close" => {
                let id = pane()?;
                *quit = self.pane_exited(id);
                Ok(Value::Null)
            }
            "action" => {
                let name = str_of("name").ok_or("no `name`")?;
                let action = Action::parse(name).ok_or(format!("no action `{name}`"))?;
                self.do_action(action, config);
                Ok(Value::Null)
            }
            "draw" => {
                let name = str_of("layer").unwrap_or("default").to_owned();
                let items = overlay::parse_items(m.get("items").unwrap_or(&Value::Null))?;
                let pane = match m.get("pane") {
                    None | Some(Value::Null) => None,
                    Some(_) => Some(pane()?),
                };
                let bounds = match (pane, str_of("bounds")) {
                    (Some(_), Some(_)) => {
                        return Err("`bounds` cannot be used with `pane`".into());
                    }
                    (None, Some("window")) => overlay::Bounds::Window,
                    (Some(_), None) | (None, Some("content") | None) => overlay::Bounds::Content,
                    (None, Some(b)) => {
                        return Err(format!("bounds `{b}`: content or window"));
                    }
                };
                let z = m.get("z").and_then(Value::as_i64).unwrap_or(0) as i32;
                let layer = overlay::Layer {
                    module: index,
                    name,
                    pane,
                    bounds,
                    items,
                    expires: overlay::deadline(m.get("ms"), Instant::now()),
                    z,
                };
                match self
                    .module_layers
                    .iter_mut()
                    .find(|l| l.module == index && l.name == layer.name)
                {
                    Some(old) => *old = layer,
                    None => self.module_layers.push(layer),
                }
                // Stable: equal z keeps the order layers were made in.
                self.module_layers.sort_by_key(|l| l.z);
                self.window.request_redraw();
                Ok(Value::Null)
            }
            "clear" => {
                let layer = str_of("layer");
                self.module_layers
                    .retain(|l| l.module != index || layer.is_some_and(|n| n != l.name));
                self.window.request_redraw();
                Ok(Value::Null)
            }
            "highlight" => {
                let name = str_of("name").unwrap_or("default");
                let rules = marks::parse_rules(m.get("rules"))?;
                let pane = match m.get("pane") {
                    None | Some(Value::Null) => None,
                    Some(_) => Some(pane()?),
                };
                self.module_marks.set(index, name, pane, rules)?;
                self.window.request_redraw();
                Ok(Value::Null)
            }
            "unhighlight" => {
                if self.module_marks.clear(index, str_of("name")) {
                    self.window.request_redraw();
                }
                Ok(Value::Null)
            }
            "toast" => {
                let text = str_of("text")
                    .ok_or("no `text`")?
                    .replace(['\n', '\r'], " ");
                let now = Instant::now();
                overlay::push_toast(
                    &mut self.toasts,
                    overlay::Toast {
                        module: index,
                        text,
                        level: overlay::parse_level(str_of("level")),
                        expires: overlay::deadline(m.get("ms"), now)
                            .unwrap_or(now + Duration::from_secs(4)),
                    },
                );
                self.window.request_redraw();
                Ok(Value::Null)
            }
            "title" => {
                let id = pane()?;
                match str_of("text").filter(|t| !t.is_empty()) {
                    Some(t) => {
                        self.module_titles
                            .insert(id, (index, t.replace(['\n', '\r'], " ")));
                    }
                    None => {
                        self.module_titles.remove(&id);
                    }
                }
                self.window.request_redraw();
                Ok(Value::Null)
            }
            "bind" => {
                let key = str_of("key").ok_or("no `key`")?;
                let combo = KeyCombo::parse(key).ok_or(format!("bad key `{key}`"))?;
                let action = str_of("action").ok_or("no `action`")?;
                if !odango_config::modules::valid_name(action) {
                    return Err(format!("action `{action}`: use a-z 0-9 _ -"));
                }
                self.module_keys.retain(|(k, _, _)| *k != combo);
                self.module_keys.push((combo, index, action.to_owned()));
                Ok(Value::Null)
            }
            "unbind" => {
                match str_of("key") {
                    Some(key) => {
                        let combo = KeyCombo::parse(key).ok_or(format!("bad key `{key}`"))?;
                        self.module_keys
                            .retain(|(k, i, _)| !(*k == combo && *i == index));
                    }
                    None => self.module_keys.retain(|(_, i, _)| *i != index),
                }
                Ok(Value::Null)
            }
            "add_action" => {
                let name = str_of("name").ok_or("no `name`")?;
                self.modules
                    .add_action(index, name, str_of("title").unwrap_or(name))?;
                Ok(Value::Null)
            }
            "remove_action" => {
                self.modules
                    .remove_action(index, str_of("name").ok_or("no `name`")?);
                Ok(Value::Null)
            }
            "theme" => {
                let name = str_of("name").filter(|n| !n.is_empty());
                if let Some(n) = name
                    && odango_config::theme(n).is_none()
                {
                    return Err(format!("no theme `{n}`"));
                }
                self.module_theme = Some(name.map(str::to_owned));
                Ok(Value::Null)
            }
            "set_clipboard" => {
                let text = str_of("text").ok_or("no `text`")?;
                let primary = str_of("which") == Some("primary");
                self.clipboard.store(primary, text.to_owned());
                Ok(Value::Null)
            }
            "get_selection" => {
                let id = pane()?;
                let p = self.mux.pane(id).ok_or("no pane")?;
                let text = p.lock_term().selection_text();
                Ok(json!({ "text": text }))
            }
            "scroll" => {
                let id = pane()?;
                let p = self.mux.pane(id).ok_or("no pane")?;
                let mut t = p.lock_term();
                match (m.get("lines").and_then(Value::as_i64), str_of("to")) {
                    (_, Some("bottom")) => t.scroll_to_bottom(),
                    (_, Some("top")) => t.scroll_display(isize::MAX / 2),
                    (Some(n), None) => t.scroll_display(n as isize),
                    _ => return Err("`lines` (positive = back) or `to`: top / bottom".into()),
                }
                drop(t);
                self.window.request_redraw();
                Ok(Value::Null)
            }
            "get_layout" => {
                let m = self.fonts.metrics();
                let panes: Vec<Value> = self
                    .visible
                    .iter()
                    .filter_map(|(id, r)| {
                        let p = self.mux.pane(*id)?;
                        let t = p.lock_term();
                        Some(json!({
                            "pane": id,
                            "x": r.x, "y": r.y, "w": r.w, "h": r.h,
                            "cols": t.cols(), "rows": t.rows(),
                            "cursor": [t.cursor().x, t.cursor().y],
                            "scrolled": t.display_offset(),
                        }))
                    })
                    .collect();
                let size = self.window.inner_size();
                Ok(json!({
                    "window": [size.width, size.height],
                    "cell": [m.width, m.height],
                    "scale": self.window.scale_factor(),
                    "panes": panes,
                }))
            }
            other => Err(format!("unknown cmd `{other}`")),
        }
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
        if !jobs.is_empty() {
            self.ask(CloseTarget::Window, running_message("the window", &jobs));
        } else if config.confirm_close && !self.mux.is_remote() && self.tabs.len() > 1 {
            self.ask(
                CloseTarget::Window,
                format!("Close the window? {} tabs are open.", self.tabs.len()),
            );
        } else {
            self.quit = true;
        }
    }

    fn ask(&mut self, target: CloseTarget, message: String) {
        // A close question goes over a module one; the module one comes
        // back after it.
        self.confirm = Some(Confirm {
            target,
            message,
            shown: Instant::now(),
        });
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
                CloseTarget::Tab(id) => self.remove_tab(id),
                CloseTarget::Window => self.quit = true,
                CloseTarget::Module => {}
            }
        }
        self.ask_next_module();
    }

    /// Modules found and checked (`App::check_modules`): add the allowed
    /// ones, queue questions for the rest.
    fn modules_checked(&mut self, checked: Vec<CheckedModule>) {
        for c in checked {
            match &c.fingerprint {
                Err(e) => eprintln!("odango: module {}: cannot check it: {e}", c.manifest.name),
                Ok(fp) if c.allowed => self.modules.add(c.manifest, fp.clone()),
                Ok(_) => {
                    if !self
                        .pending_modules
                        .iter()
                        .any(|p| p.manifest.dir == c.manifest.dir)
                    {
                        self.pending_modules.push_back(c);
                    }
                }
            }
        }
        self.ask_next_module();
    }

    /// Show the question for the next waiting module, unless a question is
    /// already up.
    fn ask_next_module(&mut self) {
        if self.confirm.is_some() {
            return;
        }
        let Some(c) = self.pending_modules.front() else {
            return;
        };
        let m = &c.manifest;
        let run = match &m.run {
            odango_config::modules::Run::Shell(line) => line.clone(),
            odango_config::modules::Run::Argv(argv) => argv.join(" "),
        };
        let mut lines = vec![
            if c.changed {
                format!(
                    "Module \u{201c}{}\u{201d} changed since you allowed it. Run it?",
                    m.name
                )
            } else {
                format!("Run the module \u{201c}{}\u{201d}?", m.name)
            },
            format!("  dir:  {}", m.dir.display()),
            format!("  run:  {run}"),
        ];
        if !m.events.is_empty() {
            lines.push(format!("  hears: {}", m.events.join(", ")));
        }
        lines.push("It runs as you, with no sandbox: allow only code you trust.".into());
        if self.pending_modules.len() > 1 {
            lines.push(format!(
                "({} more after this)",
                self.pending_modules.len() - 1
            ));
        }
        self.ask(CloseTarget::Module, lines.join("\n"));
    }

    /// The answer to the module question. Only `Always` is remembered.
    fn answer_module(&mut self, consent: Consent) {
        if !matches!(
            self.confirm.as_ref().map(|c| c.target),
            Some(CloseTarget::Module)
        ) {
            return;
        }
        self.confirm = None;
        self.window.request_redraw();
        let Some(c) = self.pending_modules.pop_front() else {
            return;
        };
        let Ok(fp) = c.fingerprint else { return };
        match consent {
            Consent::Always => {
                if let Some(path) = odango_config::trust::store_path() {
                    let mut trust = odango_config::trust::Trust::load(&path);
                    trust.allow(&c.manifest.dir, &fp);
                    if let Err(e) = trust.save(&path) {
                        eprintln!("odango: cannot save {}: {e}", path.display());
                    }
                }
                self.modules.add(c.manifest, fp);
            }
            Consent::Once => self.modules.add(c.manifest, fp),
            Consent::Deny => {
                eprintln!("odango: module {} not run (not allowed)", c.manifest.name)
            }
        }
        self.ask_next_module();
    }

    /// `enable_modules` turned off: stop every module and take away all
    /// they showed, bound or asked.
    fn disable_modules(&mut self) {
        self.modules.clear();
        self.pending_modules.clear();
        if self
            .confirm
            .as_ref()
            .is_some_and(|c| c.target == CloseTarget::Module)
        {
            self.confirm = None;
        }
        self.module_status.clear();
        self.module_layers.clear();
        self.module_marks.clear_all();
        self.toasts.clear();
        self.module_titles.clear();
        self.module_keys.clear();
        self.module_theme = Some(None);
        self.window.request_redraw();
    }

    /// A key press while a confirmation is shown: `y` / Enter (or the close
    /// shortcut again) closes, modifier keys do nothing, anything else cancels.
    fn confirm_key(&mut self, event: &winit::event::KeyEvent, config: &Config) {
        use winit::keyboard::NamedKey;
        if let Some(c) = &self.confirm
            && c.target == CloseTarget::Module
        {
            // Only these keys answer, and not right away: Enter or a stray
            // letter typed as the question appears must not run code.
            if c.shown.elapsed() < MODULE_QUESTION_DELAY {
                return;
            }
            let consent = match &event.logical_key {
                Key::Named(NamedKey::Escape) => Consent::Deny,
                Key::Character(ch) => match ch.to_ascii_lowercase().as_str() {
                    "a" => Consent::Always,
                    "o" => Consent::Once,
                    "n" => Consent::Deny,
                    _ => return,
                },
                _ => return,
            };
            self.answer_module(consent);
            return;
        }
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

    /// The close button of tab `index`, in window pixels.
    fn tab_close_rect(&self, index: usize) -> Option<Rect> {
        let r = *self.tab_rects.get(index)?;
        let scale = self.window.scale_factor() as f32;
        let size = (self.tab_bar.h * 0.5)
            .clamp(12.0 * scale, 20.0 * scale)
            .min(r.w);
        if size < 8.0 * scale {
            return None;
        }
        let margin = (4.0 * scale).min((r.w - size).max(0.0));
        Some(Rect {
            x: r.x + r.w - size - margin,
            y: r.y + (r.h - size) / 2.0,
            w: size,
            h: size,
        })
    }

    /// The tab whose close button is under `pos`.
    fn tab_close_at(&self, pos: (f64, f64)) -> Option<(usize, Rect)> {
        if self.tab_bar.h <= 0.0 {
            return None;
        }
        (0..self.tab_rects.len()).find_map(|i| {
            let r = self.tab_close_rect(i)?;
            r.contains(pos.0 as f32, pos.1 as f32).then_some((i, r))
        })
    }

    /// Close a tab (after asking if a program is still running).
    fn close_tab(&mut self, index: usize, config: &Config) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let panes = tab.panes();
        let jobs: Vec<String> = if config.confirm_close {
            panes
                .iter()
                .filter_map(|id| self.mux.pane(*id)?.foreground_job())
                .collect()
        } else {
            Vec::new()
        };
        if !jobs.is_empty() {
            self.ask(CloseTarget::Tab(tab.id), running_message("this tab", &jobs));
        } else if config.confirm_close && panes.len() > 1 {
            self.ask(
                CloseTarget::Tab(tab.id),
                format!("Close this tab? It has {} panes.", panes.len()),
            );
        } else {
            self.remove_tab(tab.id);
        }
    }

    /// Remove every pane of a tab (the tab itself goes with the last pane).
    fn remove_tab(&mut self, id: TabId) {
        let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        for pane in self.tabs[index].panes() {
            if self.pane_exited(pane) {
                self.quit = true;
                break;
            }
        }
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
        self.relayout();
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

    /// Focus the next (`1`) or previous (`-1`) pane of the tab, in order.
    fn cycle_pane(&mut self, step: isize) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let panes = tab.panes();
        let old = tab.active();
        let Some(i) = panes.iter().position(|p| *p == old) else {
            return;
        };
        let next = panes[(i as isize + step).rem_euclid(panes.len() as isize) as usize];
        if next != old {
            tab.set_active(next);
            self.pane_focus_changed(Some(old), Some(next));
            self.relayout();
            self.window.request_redraw();
            self.reset_blink();
        }
    }

    /// Prefix sequences (`ctrl+b %`): start one, finish one, or repeat one.
    fn prefix_key(&mut self, event: &winit::event::KeyEvent, config: &Config) -> PrefixKey {
        let combos = key_combos(event, mods_of(self.modifiers));
        let keys = &config.keys;
        match self.prefix.take() {
            // A modifier on its way to the second key.
            Some(p) if combos.is_empty() => {
                self.prefix = Some(p);
                PrefixKey::Pass
            }
            Some((prefix, Some(until))) => {
                let action = combos.iter().find_map(|c| keys.lookup_sequence(&prefix, c));
                match action {
                    Some(a @ (Action::Focus(_) | Action::Resize(_))) if Instant::now() < until => {
                        self.prefix = Some((prefix, Some(Instant::now() + PREFIX_REPEAT)));
                        self.do_action(a, config);
                        PrefixKey::Consumed
                    }
                    // Anything else ends the repeat and is a key of its own.
                    _ => self.prefix_key(event, config),
                }
            }
            Some((prefix, None)) => {
                if combos.contains(&prefix) {
                    return PrefixKey::Raw;
                }
                let action = combos.iter().find_map(|c| keys.lookup_sequence(&prefix, c));
                // An unbound second key is dropped, as in tmux.
                if let Some(action) = action {
                    if matches!(action, Action::Focus(_) | Action::Resize(_)) {
                        self.prefix = Some((prefix, Some(Instant::now() + PREFIX_REPEAT)));
                    }
                    self.do_action(action, config);
                }
                PrefixKey::Consumed
            }
            None => match combos.into_iter().find(|c| keys.is_prefix(c)) {
                Some(prefix) => {
                    self.prefix = Some((prefix, None));
                    PrefixKey::Consumed
                }
                None => PrefixKey::Pass,
            },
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
            Action::CloseTab => self.close_tab(self.active_tab, config),
            Action::Module(m) => {
                let name = m.name();
                let context = self.pane_context(self.active_id());
                if !self.modules.action(&name, context) {
                    eprintln!("odango: no module action `{name}`");
                }
            }
            Action::NextPane => self.cycle_pane(1),
            Action::PrevPane => self.cycle_pane(-1),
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
                        self.modules.actions(),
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
        let raw = if pressed {
            match self.prefix_key(event, config) {
                PrefixKey::Consumed => {
                    self.consumed_keys.push(event.physical_key);
                    return;
                }
                PrefixKey::Raw => true,
                PrefixKey::Pass => false,
            }
        } else {
            false
        };
        // Copy mode takes every key; shortcuts still work.
        if self.copy.is_some() {
            if pressed {
                self.consumed_keys.push(event.physical_key);
                match key_action(event, mods, &config.keys).filter(|_| !raw) {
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
        // Keys modules bound (checked only when there are some).
        if pressed
            && !raw
            && !self.module_keys.is_empty()
            && let Some((index, name)) = key_combos(event, mods).iter().find_map(|c| {
                self.module_keys
                    .iter()
                    .find(|(k, _, _)| k == c)
                    .map(|(_, i, a)| (*i, a.clone()))
            })
        {
            self.consumed_keys.push(event.physical_key);
            let context = self.pane_context(self.active_id());
            self.modules.run_action(index, &name, context);
            return;
        }
        // Terminal shortcuts are never sent to the application, and neither
        // are their releases (kitty reports releases).
        if pressed
            && !raw
            && let Some(action) = key_action(event, mods, &config.keys)
        {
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
        let (pane_id, modes, cursor) = {
            let term = pane.lock_term();
            let cursor = term.cursor();
            (pane.id(), term.modes(), (cursor.x, cursor.y))
        };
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
                if let Some(name) = key_name(&event.key_without_modifiers()) {
                    self.emit_key_at(pane_id, cursor, &name, event.text.as_deref());
                }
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
        let pixel = self
            .visible
            .iter()
            .find(|(id, _)| *id == pane)
            .map_or((0, 0), |(_, area)| {
                let x = (self.mouse.pos.0 as f32 - area.x).clamp(0.0, area.w - 1.0);
                let y = (self.mouse.pos.1 as f32 - area.y).clamp(0.0, area.h - 1.0);
                (x as u32, y as u32)
            });
        if let Some(bytes) = input::encode_mouse(
            button,
            action,
            mods_of(self.modifiers),
            self.mouse.cell,
            pixel,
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
        if old == new {
            return;
        }
        if let Some(new) = new
            && self.modules.wants("focus_changed")
        {
            let context = self.pane_context(Some(new));
            self.modules.emit("focus_changed", context);
        }
        if !self.focused {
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

    fn mouse_button(
        &mut self,
        state: ElementState,
        button: winit::event::MouseButton,
        config: &Config,
    ) {
        let button = match button {
            winit::event::MouseButton::Left => MouseButton::Left,
            winit::event::MouseButton::Middle => MouseButton::Middle,
            winit::event::MouseButton::Right => MouseButton::Right,
            _ => return,
        };
        let pressed = state == ElementState::Pressed;
        let (x, y) = self.mouse.pos;
        if pressed && let Some(c) = &self.confirm {
            // A click never answers a module question (that takes a key).
            if c.target != CloseTarget::Module {
                self.answer(false);
            }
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
            if self.tab_bar.h > 0.0 && self.tab_bar.contains(x as f32, y as f32) {
                if let Some((i, _)) = self.tab_close_at(self.mouse.pos) {
                    self.close_tab(i, config);
                    return;
                }
                if let Some(i) = self
                    .tab_rects
                    .iter()
                    .position(|r| r.contains(x as f32, y as f32))
                {
                    if button == MouseButton::Middle {
                        self.close_tab(i, config);
                        return;
                    }
                    self.mouse.tab_press = Some(TabPress {
                        id: self.tabs[i].id,
                        start: self.mouse.pos,
                        dragging: false,
                    });
                    self.goto_tab(i);
                }
                return;
            }
            if let Some(i) = self
                .gaps
                .iter()
                .position(|g| g.contains(x as f32, y as f32))
            {
                self.mouse.dragging = Some(i);
                return;
            }
        } else {
            if self.mouse.tab_press.take().is_some() {
                return;
            }
            if self.mouse.dragging.take().is_some() {
                return;
            }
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
        let pos = (self.mouse.pos.0 as f32, self.mouse.pos.1 as f32);
        let over_gap = self.gaps.iter().find(|g| g.contains(pos.0, pos.1));
        let over_tab = self.tab_bar.h > 0.0 && self.tab_bar.contains(pos.0, pos.1);
        self.window
            .set_cursor(if over_tab || self.tab_close_at(self.mouse.pos).is_some() {
                CursorIcon::Pointer
            } else {
                match over_gap {
                    Some(g) if g.w <= g.h => CursorIcon::RowResize,
                    Some(_) => CursorIcon::ColResize,
                    None if self.hover.is_some() => CursorIcon::Pointer,
                    None => self.app_pointer().unwrap_or(CursorIcon::Text),
                }
            });
    }

    /// The pointer shape the program under the pointer asked for (OSC 22).
    fn app_pointer(&self) -> Option<CursorIcon> {
        let (id, _, _) = self.hit_test(self.mouse.pos)?;
        let term = self.mux.pane(id)?.lock_term();
        term.pointer_shape()?.parse().ok()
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
        if std::mem::take(&mut self.mouse_hidden) {
            self.window.set_cursor_visible(true);
        }
        self.mouse.pos = pos;
        let mut dragged = None;
        if let Some(press) = &mut self.mouse.tab_press {
            if !press.dragging {
                let dx = pos.0 - press.start.0;
                let dy = pos.1 - press.start.1;
                press.dragging = dx * dx + dy * dy > 16.0;
            }
            if press.dragging {
                dragged = Some(press.id);
            }
        }
        if let Some(id) = dragged {
            let width = self.window.inner_size().width as f32;
            let edge = 24.0 * self.window.scale_factor() as f32;
            if pos.0 < (self.padding.0 + edge) as f64 {
                self.scroll_tabs(-edge);
            } else if pos.0 > (width - self.padding.0 - edge) as f64 {
                self.scroll_tabs(edge);
            }
            if let Some(current) = self.tabs.iter().position(|t| t.id == id) {
                let target = self
                    .tab_rects
                    .iter()
                    .position(|r| (pos.0 as f32) < r.x + r.w / 2.0)
                    .unwrap_or(self.tabs.len().saturating_sub(1));
                if target != current {
                    let tab = self.tabs.remove(current);
                    let target = target.min(self.tabs.len());
                    self.tabs.insert(target, tab);
                    self.active_tab = target;
                    self.relayout();
                    self.window.request_redraw();
                }
            }
            return;
        }
        if self.tab_bar.h > 0.0 && self.tab_bar.contains(pos.0 as f32, pos.1 as f32) {
            self.mouse.pane = None;
            self.hover = None;
            self.window.set_cursor(CursorIcon::Pointer);
            self.window.request_redraw();
            return;
        }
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
        let (notifications, finished, title, pointer) = {
            let mut term = pane.lock_term();
            let pointer = term.pointer_shape().map(str::to_owned);
            let n = term.take_notifications();
            let f = term.take_finished_commands();
            let title = if f.is_empty() {
                None
            } else {
                term.title().map(str::to_owned)
            };
            (n, f, title, pointer)
        };
        // OSC 22 while the pointer rests on the pane.
        if pointer != self.pointer_shape
            && self
                .hit_test(self.mouse.pos)
                .is_some_and(|(p, _, _)| p == id)
        {
            self.pointer_shape = pointer;
            self.update_hover();
        }
        for c in &finished {
            self.modules.emit(
                "command_finished",
                serde_json::json!({
                    "pane": id,
                    "status": c.status,
                    "seconds": c.elapsed.as_secs_f64(),
                    "title": title,
                }),
            );
        }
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
        // Sizes stay as the other client set them, except for panes this
        // layout moved or added: nobody else sizes those when the change
        // came from `odango cli` (a split or a new tab).
        let before: Vec<(PaneId, Rect)> = self.visible.clone();
        self.keep_sizes = true;
        self.relayout();
        for &(id, area) in &self.visible {
            if !before.contains(&(id, area))
                && let Some(pane) = self.mux.pane(id)
            {
                pane.resize(grid_in(area, &self.fonts));
            }
        }
        self.window.request_redraw();
    }

    fn pane_exited(&mut self, id: PaneId) -> bool {
        if self.quick.as_ref().is_some_and(|q| q.pane == id) {
            self.quick = None;
        }
        if self.search.as_ref().is_some_and(|s| s.pane == id) {
            self.search = None;
        }
        if self.confirm.as_ref().is_some_and(|c| match c.target {
            CloseTarget::Pane(p) => p == id,
            CloseTarget::Tab(t) => self.tabs.iter().any(|tab| tab.id == t && tab.contains(id)),
            CloseTarget::Window | CloseTarget::Module => false,
        }) {
            self.confirm = None;
        }
        self.mux.remove_pane(id);
        self.modules
            .emit("pane_closed", serde_json::json!({ "pane": id }));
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
        // A standby makes its window when a launch arrives.
        if self.gfx.is_some() || self.standby.is_some() {
            return;
        }
        match self.init(event_loop) {
            Ok(mut gfx) => {
                // Draw right away instead of a `request_redraw` round trip
                // through the event loop: the window is already configured.
                gfx.redraw(&self.config, self.started, self.trace_startup);
                self.gfx = Some(gfx);
                if self.config.enable_modules {
                    self.check_modules();
                }
                if self.config.background_image.is_some() {
                    self.load_background_image();
                }
            }
            Err(e) => {
                self.error = Some(e);
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        if let UserEvent::Standby(event) = event {
            match event {
                standby::Event::Go(request) => self.take_launch(event_loop, request),
                standby::Event::Quit => event_loop.exit(),
            }
            return;
        }
        let Some(gfx) = &mut self.gfx else { return };
        match event {
            UserEvent::Mux(MuxEvent::Wakeup(id)) => {
                frame_trace::output();
                gfx.pacer.urgent |= gfx.pacer.typed;
                gfx.pane_output(id, &self.config);
                if gfx.pacer.urgent {
                    // The answer to a key: draw it now instead of waiting
                    // for the next frame slot (or Wayland frame callback).
                    gfx.spin_until = None;
                    gfx.redraw(&self.config, self.started, self.trace_startup);
                } else {
                    gfx.window.request_redraw();
                }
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
            UserEvent::Module(ev) => {
                if gfx.module_message(ev, &self.config) {
                    event_loop.exit();
                }
                if let Some(theme) = gfx.module_theme.take() {
                    self.module_theme(theme);
                }
            }
            UserEvent::Dropped(dropped) => gfx.drop_data(dropped),
            UserEvent::Standby(_) => {}
            UserEvent::ModulesChecked(checked) => {
                // Unless modules were turned off while they were checked.
                if self.config.enable_modules {
                    gfx.modules_checked(checked);
                }
            }
            UserEvent::BackgroundImage(path, image) => {
                // Unless the setting changed while it was decoded.
                if self.config.background_image.as_ref() == Some(&path) {
                    match image {
                        Ok(image) => {
                            gfx.renderer.set_background_image(Some(&image));
                            gfx.window.request_redraw();
                        }
                        Err(e) => eprintln!("odango: background image {}: {e}", path.display()),
                    }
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
                    self.module_saved_colors = None;
                    gfx.apply_config(&old, &self.config);
                    match (old.enable_modules, self.config.enable_modules) {
                        (true, false) => gfx.disable_modules(),
                        (false, true) => self.check_modules(),
                        _ => {}
                    }
                    if old.background_image != self.config.background_image {
                        self.load_background_image();
                    }
                    if old.window_decorations != self.config.window_decorations
                        && !self.dropdown
                        && let Some(gfx) = &self.gfx
                    {
                        gfx.window.set_decorations(self.config.window_decorations);
                    }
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
                if gfx.pacer.ready(Instant::now()) {
                    gfx.redraw(&self.config, self.started, self.trace_startup)
                }
            }
            WindowEvent::Resized(size) => gfx.resize(size),
            WindowEvent::Moved(_) => gfx.pacer.refresh(&gfx.window),
            WindowEvent::ScaleFactorChanged { .. } => {
                gfx.pacer.refresh(&gfx.window);
                let scale = gfx.window.scale_factor() as f32;
                gfx.padding = padding_px(&self.config, scale);
                set_font_features(&mut gfx.fonts, &self.config, scale);
                gfx.set_font_size(gfx.font_size);
            }
            WindowEvent::Focused(focused) => {
                gfx.focused = focused;
                gfx.prefix = None;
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
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state.is_pressed() {
                    frame_trace::key();
                    gfx.pacer.typed = true;
                    if self.config.mouse_hide_while_typing
                        && !gfx.mouse_hidden
                        && !matches!(event.logical_key, Key::Named(_))
                    {
                        gfx.mouse_hidden = true;
                        gfx.window.set_cursor_visible(false);
                    }
                }
                gfx.key(&event, &self.config);
                frame_trace::stage(0);
            }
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
                if let Some(c) = &gfx.confirm {
                    if c.target != CloseTarget::Module {
                        gfx.answer(text.eq_ignore_ascii_case("y"));
                    } else if c.shown.elapsed() >= MODULE_QUESTION_DELAY {
                        match text.to_ascii_lowercase().as_str() {
                            "a" => gfx.answer_module(Consent::Always),
                            "o" => gfx.answer_module(Consent::Once),
                            "n" => gfx.answer_module(Consent::Deny),
                            _ => {}
                        }
                    }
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
                gfx.emit_key(&text);
                gfx.write_input(text.as_bytes());
            }
            WindowEvent::Ime(Ime::Disabled) => {
                gfx.preedit = None;
                gfx.window.request_redraw();
            }
            WindowEvent::CursorMoved { position, .. } => gfx.mouse_moved((position.x, position.y)),
            // X11 (Wayland drops come through `dnd`): one event per file.
            WindowEvent::DroppedFile(path) => gfx.drop_data(dnd::Dropped::Paths(vec![
                path.to_string_lossy().into_owned(),
            ])),
            WindowEvent::MouseInput { state, button, .. } => {
                gfx.mouse_button(state, button, &self.config)
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if gfx.tab_bar.h > 0.0
                    && gfx
                        .tab_bar
                        .contains(gfx.mouse.pos.0 as f32, gfx.mouse.pos.1 as f32)
                {
                    let (x, y) = match delta {
                        MouseScrollDelta::LineDelta(x, y) => (x as f64, y as f64),
                        MouseScrollDelta::PixelDelta(p) => (p.x, p.y),
                    };
                    let amount = if x.abs() > y.abs() { x } else { y };
                    let step = 60.0 * gfx.window.scale_factor();
                    gfx.scroll_tabs((-amount * step) as f32);
                    return;
                }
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
        if !self.prewarm_started && !gfx.first_frame && self.config.prewarm {
            self.prewarm_started = true;
            let (cwd, env) = match &self.launch {
                Some(l) => (l.cwd.clone(), l.env.clone()),
                None => (
                    std::env::current_dir().unwrap_or_default(),
                    self.initial_env.clone(),
                ),
            };
            // Out of the way of this window's own shell starting.
            let _ = std::thread::Builder::new()
                .name("odango-prewarm".into())
                .spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    standby::spawn_next(&cwd, &env);
                });
        }
        if !self.watching_config && !gfx.first_frame {
            self.watching_config = true;
            // The file and those it merges in (`config_file`, as of now).
            for path in Config::path()
                .into_iter()
                .chain(self.config.config_files.clone())
            {
                let proxy = self.proxy.clone();
                odango_config::watch(&path, move || {
                    let _ = proxy.send_event(UserEvent::ConfigChanged);
                });
            }
        }
        let now = Instant::now();
        if gfx.pacer.pending.is_some_and(|at| now >= at) {
            gfx.pacer.pending = None;
            gfx.window.request_redraw();
        }
        if gfx.sync_since.is_some_and(|s| now >= s + SYNC_TIMEOUT) {
            gfx.window.request_redraw();
        }
        if let Some(at) = gfx.next_image_frame()
            && now >= at
            && gfx.image_frame_asked != Some(at)
        {
            gfx.image_frame_asked = Some(at);
            gfx.window.request_redraw();
        }
        if gfx.blinking(&self.config) && now >= gfx.blink_at + gfx.blink_interval {
            gfx.blink_on = !gfx.blink_on;
            gfx.blink_at = now;
            gfx.blink_fade_at = now;
            gfx.window.request_redraw();
        } else if gfx.animations
            && gfx.blinking(&self.config)
            && anim::blink_step(
                now.saturating_duration_since(gfx.blink_fade_at),
                gfx.blink_fade,
            ) != gfx.blink_drawn
        {
            gfx.window.request_redraw();
        }
        let spinning = gfx.spin_until.is_some_and(|t| now < t);
        if !spinning {
            gfx.spin_until = None;
        }
        event_loop.set_control_flow(match gfx.next_deadline(&self.config) {
            _ if spinning => ControlFlow::Poll,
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
    // A plain `odango` goes to a prewarmed process if there is one.
    if args.is_empty() && standby::hand_off() {
        return Ok(());
    }
    let standby = if args.iter().any(|a| a == standby::ARG) {
        match standby::Standby::lock() {
            Some(s) => Some(s),
            // Another one is waiting already.
            None => return Ok(()),
        }
    } else {
        None
    };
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

    let initial_env: Vec<_> = std::env::vars_os().collect();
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
    if let Some(standby) = &standby {
        let proxy = event_loop.create_proxy();
        standby
            .listen(move |event| {
                let _ = proxy.send_event(UserEvent::Standby(event));
            })
            .ok_or("standby: cannot listen")?;
    }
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
        module_saved_colors: None,
        session,
        dropdown,
        standby,
        launch: None,
        prewarm_started: false,
        initial_env,
    };
    // `exiting` tears the window down while the display connection is alive.
    event_loop.run_app(&mut app)?;
    match app.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn x11() -> Pacer {
        Pacer {
            wayland: false,
            interval: Duration::from_millis(16),
            last: None,
            typed: false,
            urgent: false,
            pending: None,
        }
    }

    #[test]
    fn pacer_draws_at_most_once_per_refresh() {
        let mut p = x11();
        let t = Instant::now();
        assert!(p.ready(t), "the first frame is drawn right away");
        p.last = Some(t);
        assert!(!p.ready(t + Duration::from_millis(5)));
        assert_eq!(p.pending, Some(t + Duration::from_millis(16)));
        assert!(p.ready(t + Duration::from_millis(16)));
        assert_eq!(p.pending, None);
    }

    #[test]
    fn pacer_lets_the_answer_to_a_key_through() {
        let mut p = x11();
        let t = Instant::now();
        p.last = Some(t);
        p.urgent = true;
        assert!(p.ready(t + Duration::from_millis(1)));
        assert_eq!(p.pending, None);
    }
}
