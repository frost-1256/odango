//! Files (and text) dropped on the window, on Wayland.
//!
//! winit 0.30 reports drops only on X11 (`WindowEvent::DroppedFile`). This
//! module is a drop target on winit's own Wayland connection, with its own
//! event queue dispatched on its own thread. Whoever reads the socket
//! (winit, EGL or this thread) files our events in our queue, but only this
//! thread waits for them: waiting for winit to wake up instead left a drag
//! unanswered until some unrelated event arrived, long after the drop. The
//! dropped data is read from a pipe on another thread and comes back through
//! `on_drop`.

use std::io::Read;
use std::os::fd::AsFd;

use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::{wl_registry, wl_seat, wl_surface};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop, event_created_child,
};

/// What was dropped.
#[derive(Debug, Clone, PartialEq)]
pub enum Dropped {
    /// Local paths (from `text/uri-list`).
    Paths(Vec<String>),
    Text(String),
}

const URI_LIST: &str = "text/uri-list";
const TEXTS: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

struct State {
    surface: ObjectId,
    /// Offers being described (mime types so far).
    offers: Vec<(WlDataOffer, Vec<String>)>,
    /// The offer of the drag over us and the mime type we accepted, if any.
    /// Kept (and destroyed on leave) even when refused.
    current: Option<(WlDataOffer, Option<&'static str>)>,
    on_drop: std::sync::Arc<dyn Fn(Dropped) + Send + Sync>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore WlDataDeviceManager);
delegate_noop!(State: ignore wl_surface::WlSurface);

impl Dispatch<WlDataOffer, ()> for State {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && let Some((_, types)) = state.offers.iter_mut().find(|(o, _)| o == offer)
        {
            types.push(mime_type);
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => state.offers.push((id, Vec::new())),
            wl_data_device::Event::Enter {
                serial,
                surface,
                id,
                ..
            } => {
                let Some(offer) = id else {
                    state.leave();
                    return;
                };
                // This offer was announced just before; destroying it would
                // cancel the drag.
                let types = state
                    .offers
                    .iter()
                    .position(|(o, _)| *o == offer)
                    .map(|i| state.offers.remove(i).1)
                    .unwrap_or_default();
                state.leave();
                let mime = (surface.id() == state.surface)
                    .then(|| pick(&types))
                    .flatten();
                offer.accept(serial, mime.map(str::to_owned));
                if offer.version() >= 3 {
                    let action = if mime.is_some() {
                        DndAction::Copy
                    } else {
                        DndAction::None
                    };
                    offer.set_actions(action, action);
                }
                state.current = Some((offer, mime));
            }
            wl_data_device::Event::Leave => state.leave(),
            wl_data_device::Event::Drop => {
                let Some((offer, mime)) = state.current.take() else {
                    return;
                };
                let pipe = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC);
                let (Some(mime), Ok((read, write))) = (mime, pipe) else {
                    offer.destroy();
                    return;
                };
                offer.receive(mime.to_owned(), write.as_fd());
                drop(write);
                let _ = conn.flush();
                let on_drop = state.on_drop.clone();
                let conn = conn.clone();
                std::thread::spawn(move || {
                    let mut data = Vec::new();
                    // The source writes it and closes its end. Only then is
                    // the drag finished: sources (GTK) drop the transfer
                    // once told so.
                    let read = std::fs::File::from(read).read_to_end(&mut data);
                    if offer.version() >= 3 {
                        offer.finish();
                    }
                    offer.destroy();
                    let _ = conn.flush();
                    if read.is_ok()
                        && let Some(dropped) = parse(mime, &data)
                    {
                        on_drop(dropped);
                    }
                });
            }
            // Clipboard offers are smithay-clipboard's business.
            wl_data_device::Event::Selection { id: Some(offer) } => {
                state.forget(&offer);
                offer.destroy();
            }
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl State {
    fn leave(&mut self) {
        if let Some((offer, _)) = self.current.take() {
            self.forget(&offer);
            offer.destroy();
        }
        // Offers that never entered our window.
        for (offer, _) in self.offers.drain(..) {
            offer.destroy();
        }
    }

    fn forget(&mut self, offer: &WlDataOffer) {
        self.offers.retain(|(o, _)| o != offer);
    }
}

/// The mime type to take from an offer: files first, then text.
fn pick(types: &[String]) -> Option<&'static str> {
    std::iter::once(URI_LIST)
        .chain(TEXTS)
        .find(|t| types.iter().any(|m| m == t))
}

/// What a drop of `data` as `mime` amounts to.
pub fn parse(mime: &str, data: &[u8]) -> Option<Dropped> {
    let text = String::from_utf8_lossy(data);
    if mime == URI_LIST {
        let paths: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|uri| file_path(uri).unwrap_or_else(|| uri.to_owned()))
            .collect();
        return (!paths.is_empty()).then_some(Dropped::Paths(paths));
    }
    (!text.is_empty()).then(|| Dropped::Text(text.into_owned()))
}

/// `file:///a%20b` (or `file://localhost/...`) -> `/a b`.
fn file_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    if !path.starts_with('/') {
        return None;
    }
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = bytes
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Paths as shell words: quoted when they hold anything but safe characters.
pub fn shell_words(paths: &[String]) -> String {
    let mut out = String::new();
    for p in paths {
        let safe = !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-+,:@%=".contains(&b) || b >= 0x80);
        if safe {
            out.push_str(p);
        } else {
            out.push('\'');
            out.push_str(&p.replace('\'', "'\\''"));
            out.push('\'');
        }
        out.push(' ');
    }
    out
}

pub struct Dnd {
    /// Written to (or closed) to stop the thread.
    stop: Option<std::os::fd::OwnedFd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Dnd {
    /// `None` when not on Wayland or the compositor has no data devices.
    pub fn new(
        display: RawDisplayHandle,
        window: RawWindowHandle,
        on_drop: impl Fn(Dropped) + Send + Sync + 'static,
    ) -> Option<Self> {
        let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) = (display, window) else {
            return None;
        };
        // Safety: winit keeps the display and the surface alive for as long
        // as the window exists, and `Dnd` (joining the thread) is dropped
        // with the window.
        let conn = unsafe {
            Connection::from_backend(Backend::from_foreign_display(d.display.as_ptr().cast()))
        };
        let (globals, queue) = registry_queue_init::<State>(&conn).ok()?;
        let qh = queue.handle();
        let manager: WlDataDeviceManager = globals.bind(&qh, 1..=3, ()).ok()?;
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).ok()?;
        let surface = unsafe {
            ObjectId::from_ptr(
                wl_surface::WlSurface::interface(),
                w.surface.as_ptr().cast(),
            )
        }
        .ok()?;
        let device = manager.get_data_device(&seat, &qh, ());
        let state = State {
            surface,
            offers: Vec::new(),
            current: None,
            on_drop: std::sync::Arc::new(on_drop),
        };
        let _ = conn.flush();
        let (stop_read, stop) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).ok()?;
        let thread = std::thread::Builder::new()
            .name("odango-dnd".into())
            .spawn(move || run(queue, state, device, stop_read))
            .ok()?;
        Some(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for Dnd {
    fn drop(&mut self) {
        // Closing the write end makes the read end readable (EOF).
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Dispatch our queue until `stop` becomes readable or the connection fails.
fn run(
    mut queue: EventQueue<State>,
    mut state: State,
    _device: WlDataDevice,
    stop: std::os::fd::OwnedFd,
) {
    use rustix::event::{PollFd, PollFlags, poll};
    loop {
        if queue.dispatch_pending(&mut state).is_err() {
            return;
        }
        let _ = queue.flush();
        // `None`: events arrived meanwhile; dispatch them first.
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let (wayland, stopped) = {
            let fd = guard.connection_fd();
            let mut fds = [
                PollFd::new(&fd, PollFlags::IN),
                PollFd::new(&stop, PollFlags::IN),
            ];
            match poll(&mut fds, None) {
                Ok(_) => (!fds[0].revents().is_empty(), !fds[1].revents().is_empty()),
                Err(rustix::io::Errno::INTR) => (false, false),
                Err(_) => (false, true),
            }
        };
        if stopped {
            return;
        }
        if wayland {
            // Another reader may have taken the events: not an error.
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_lists_become_paths() {
        let data = b"# comment\r\nfile:///home/a/My%20File.png\r\nfile://localhost/tmp/x\r\nhttps://e.org/\r\n";
        assert_eq!(
            parse(URI_LIST, data),
            Some(Dropped::Paths(vec![
                "/home/a/My File.png".into(),
                "/tmp/x".into(),
                "https://e.org/".into(),
            ]))
        );
        assert_eq!(parse(URI_LIST, b"\r\n"), None);
        assert_eq!(parse("text/plain", b"hi"), Some(Dropped::Text("hi".into())));
    }

    #[test]
    fn paths_are_quoted_for_the_shell() {
        let words = shell_words(&[
            "/tmp/a.png".into(),
            "/tmp/it's here".into(),
            "/写真/猫.jpg".into(),
        ]);
        assert_eq!(words, "/tmp/a.png '/tmp/it'\\''s here' /写真/猫.jpg ");
    }

    #[test]
    fn files_are_preferred_over_text() {
        let types = ["text/plain".to_owned(), URI_LIST.to_owned()];
        assert_eq!(pick(&types), Some(URI_LIST));
        assert_eq!(pick(&["image/png".to_owned()]), None);
    }
}
