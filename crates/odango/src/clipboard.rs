//! System clipboard and primary selection.
//!
//! Wayland goes through `smithay-clipboard` on winit's own display
//! connection, started ([`Clipboard::start`]) right after the window is
//! created: it binds its data device on its own thread, and the compositor
//! only announces the current selection (and the focus serial needed to set
//! one) when the window gains focus, so it must be listening by then. Running
//! on its own thread, it costs startup nothing measurable. Elsewhere (X11 for now) text is
//! kept inside odango, so copy and paste still work within the terminal.

use raw_window_handle::RawDisplayHandle;

pub struct Clipboard {
    display: RawDisplayHandle,
    backend: Option<Backend>,
}

enum Backend {
    Wayland(smithay_clipboard::Clipboard),
    X11(crate::clipboard_x11::X11Clipboard),
    Local { clipboard: String, primary: String },
}

impl Backend {
    fn local() -> Self {
        Backend::Local {
            clipboard: String::new(),
            primary: String::new(),
        }
    }
}

impl Clipboard {
    /// `display` must stay valid for the lifetime of the clipboard (it is
    /// the event loop's, which outlives every window).
    pub fn new(display: RawDisplayHandle) -> Self {
        Self {
            display,
            backend: None,
        }
    }

    /// Connect now instead of on first use.
    pub fn start(&mut self) {
        self.backend();
    }

    fn backend(&mut self) -> &mut Backend {
        self.backend.get_or_insert_with(|| match self.display {
            RawDisplayHandle::Wayland(h) => {
                // SAFETY: the display pointer comes from the live event loop.
                Backend::Wayland(unsafe { smithay_clipboard::Clipboard::new(h.display.as_ptr()) })
            }
            RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_) => {
                match crate::clipboard_x11::X11Clipboard::new() {
                    Some(c) => Backend::X11(c),
                    None => Backend::local(),
                }
            }
            _ => Backend::local(),
        })
    }

    pub fn store(&mut self, primary: bool, text: String) {
        match self.backend() {
            Backend::Wayland(c) if primary => c.store_primary(text),
            Backend::Wayland(c) => c.store(text),
            Backend::X11(c) => c.store(primary, text),
            Backend::Local { primary: p, .. } if primary => *p = text,
            Backend::Local { clipboard, .. } => *clipboard = text,
        }
    }

    pub fn load(&mut self, primary: bool) -> Option<String> {
        match self.backend() {
            Backend::Wayland(c) if primary => c.load_primary().ok(),
            Backend::Wayland(c) => c.load().ok(),
            Backend::X11(c) => c.load(primary),
            Backend::Local { primary: p, .. } if primary => Some(p.clone()),
            Backend::Local { clipboard, .. } => Some(clipboard.clone()),
        }
    }
}
