# sctk-adwaita 0.10.1, patched for odango

Upstream: https://github.com/PolyMeilex/sctk-adwaita (MIT, see `LICENSE`).

The change (`src/lib.rs`, `system_config`; plus `'_` lifetimes for current lints): `AdwaitaFrame::new` no longer
runs `dbus-send` (button layout), `gsettings` and `fc-match` (title font). They
run on the first draw. winit creates the frame whenever the compositor picks
client-side decorations, also for undecorated windows (`with_decorations(false)`),
and hides it at once; those windows used to pay for three process spawns on the
startup path (about 13 ms on niri) for a frame that is never drawn.
