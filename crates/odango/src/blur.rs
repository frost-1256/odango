//! Background blur behind a translucent window.
//!
//! winit only speaks KDE's `org_kde_kwin_blur`; compositors such as niri offer
//! the standard `ext-background-effect-v1` instead. This module uses that one
//! when the compositor has it, on winit's own Wayland connection (a separate
//! event queue), and otherwise falls back to winit.

use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_compositor, wl_region, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::{self, Capability, ExtBackgroundEffectManagerV1},
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

#[derive(Default)]
struct State {
    /// The compositor can blur (from the manager's `capabilities`).
    can_blur: bool,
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

impl Dispatch<ExtBackgroundEffectManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtBackgroundEffectManagerV1,
        event: ext_background_effect_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_background_effect_manager_v1::Event::Capabilities { flags } = event {
            state.can_blur = flags
                .into_result()
                .is_ok_and(|f| f.contains(Capability::Blur));
        }
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_region::WlRegion);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore ExtBackgroundEffectSurfaceV1);

pub struct Blur {
    queue: EventQueue<State>,
    state: State,
    compositor: wl_compositor::WlCompositor,
    manager: ExtBackgroundEffectManagerV1,
    surface: wl_surface::WlSurface,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
}

impl Blur {
    /// `None` when not on Wayland or the compositor lacks the protocol.
    pub fn new(display: RawDisplayHandle, window: RawWindowHandle) -> Option<Self> {
        let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) = (display, window) else {
            return None;
        };
        // Safety: winit keeps the display and the surface alive for as long
        // as the window exists, and `Blur` is dropped with the window.
        let conn = unsafe {
            Connection::from_backend(Backend::from_foreign_display(d.display.as_ptr().cast()))
        };
        let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
        let qh = queue.handle();
        let manager: ExtBackgroundEffectManagerV1 = globals.bind(&qh, 1..=1, ()).ok()?;
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).ok()?;
        let id = unsafe {
            ObjectId::from_ptr(
                wl_surface::WlSurface::interface(),
                w.surface.as_ptr().cast(),
            )
        }
        .ok()?;
        let surface = wl_surface::WlSurface::from_id(&conn, id).ok()?;
        let mut state = State::default();
        // Receive the capabilities.
        queue.roundtrip(&mut state).ok()?;
        Some(Self {
            queue,
            state,
            compositor,
            manager,
            surface,
            effect: None,
        })
    }

    /// Whether the compositor said it can blur.
    pub fn supported(&self) -> bool {
        self.state.can_blur
    }

    /// Blur everything behind the window, or stop. Takes effect with the
    /// next frame (the surface commit).
    pub fn set(&mut self, on: bool) {
        let _ = self.queue.dispatch_pending(&mut self.state);
        let qh = self.queue.handle();
        if on && self.state.can_blur {
            let effect = self
                .effect
                .get_or_insert_with(|| self.manager.get_background_effect(&self.surface, &qh, ()));
            let region = self.compositor.create_region(&qh, ());
            region.add(0, 0, i32::MAX, i32::MAX);
            effect.set_blur_region(Some(&region));
            region.destroy();
        } else if let Some(effect) = self.effect.take() {
            effect.set_blur_region(None);
            effect.destroy();
        }
        let _ = self.queue.flush();
    }
}

impl Drop for Blur {
    fn drop(&mut self) {
        if let Some(effect) = self.effect.take() {
            effect.destroy();
        }
        self.manager.destroy();
        let _ = self.queue.flush();
    }
}
