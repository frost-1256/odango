#!/usr/bin/env python3
"""odango module example: an animated rainbow glow around the window.

Toggle it with Ctrl+Alt+R (bound when the module starts) or run
"rainbow: Rainbow glow: toggle" from the command palette.

The glow is an ordinary `draw` layer placed with `"bounds": "window"`, so it
hugs the client window's edge instead of stopping at the terminal padding.
It is a bright 2 px border plus five translucent 2 px rings inside it. Every
side is cut into short segments whose hue follows the position around the
window and moves with time. odango turns each segment into one rectangle per
frame, so none of this code runs while odango draws.

Drawing at 30 Hz is the only cost. It stops as soon as the glow is toggled
off or the module is turned off; while off, the animation thread sleeps.
"""

import colorsys
import json
import math
import os
import sys
import threading
import time

FPS = 30.0
HUE_SPEED = 0.14  # rainbows per second
MAX_SEGMENTS = 64  # around the whole window; keeps the 6 rings under 512
RING_PX = 2.0  # logical pixels: one step of the glow
# (ring number inward, alpha); ring 0 is the bright core
RINGS = (
    (0, 1.0),
    (1, 0.50),
    (2, 0.30),
    (3, 0.17),
    (4, 0.09),
    (5, 0.04),
)

lock = threading.Lock()
out_lock = threading.Lock()
enabled = False
layout = None
layout_asked = 0.0


def send(**command):
    line = json.dumps(command, separators=(",", ":"))
    with out_lock:
        try:
            sys.stdout.write(line + "\n")
            sys.stdout.flush()
        except BrokenPipeError:
            os._exit(0)


def request_layout(force=False):
    """Ask for window and cell geometry, at most five times a second."""
    global layout_asked
    now = time.monotonic()
    if not force and now - layout_asked < 0.2:
        return
    layout_asked = now
    send(cmd="get_layout", id="layout")


def set_enabled(on):
    global enabled
    with lock:
        enabled = on
        if not on:
            # Under the same lock as the animation thread's draw, so a frame
            # built just before the toggle cannot land after this clear.
            send(cmd="clear", layer="rainbow")
    if on:
        request_layout(force=True)
        send(cmd="toast", text="Rainbow glow on", ms=1200)
    else:
        send(cmd="toast", text="Rainbow glow off", ms=1200)


def edge_segments(cols, rows, inset_x, inset_y, thick_x, thick_y):
    """Rectangles for one ring, each with its position (0-1) around the edge.

    Top and bottom span the full width; left and right stop at the corners so
    translucent rings do not stack there.
    """
    x0, y0 = inset_x, inset_y
    x1, y1 = cols - inset_x, rows - inset_y
    w, h = x1 - x0, y1 - y0
    if w <= 0 or h <= 0:
        return []
    perimeter = 2.0 * (w + h)
    step = max(0.5, perimeter / MAX_SEGMENTS)
    out = []

    n = max(1, round(w / step))
    for i in range(n):
        seg = w / n
        out.append((x0 + i * seg, y0, seg, thick_y, (i + 0.5) * seg / perimeter))

    span = h - 2.0 * thick_y
    if span > 0:
        n = max(1, round(span / step))
        for i in range(n):
            seg = span / n
            pos = (w + thick_y + (i + 0.5) * seg) / perimeter
            out.append((x1 - thick_x, y0 + thick_y + i * seg, thick_x, seg, pos))

    n = max(1, round(w / step))
    for i in range(n):
        seg = w / n
        pos = (w + h + (i + 0.5) * seg) / perimeter
        out.append((x1 - (i + 1) * seg, y1 - thick_y, seg, thick_y, pos))

    span = h - 2.0 * thick_y
    if span > 0:
        n = max(1, round(span / step))
        for i in range(n):
            seg = span / n
            pos = (2.0 * w + h + (i + 0.5) * seg) / perimeter
            out.append((x0, y1 - thick_y - (i + 1) * seg, thick_x, seg, pos))

    return out


def rainbow_items(window, cell, scale, now):
    w_px, h_px = window
    cw, ch = cell
    if w_px <= 0 or h_px <= 0 or cw <= 0 or ch <= 0:
        return []
    cols, rows = w_px / cw, h_px / ch
    unit = max(1.0, round(RING_PX * scale))  # one ring, in physical pixels
    breath = 0.8 + 0.2 * math.sin(now * 2.0 * math.pi * 0.35)
    hue_shift = -now * HUE_SPEED
    items = []
    for ring, alpha in RINGS:
        inset = ring * unit
        for x, y, w, h, pos in edge_segments(
            cols, rows, inset / cw, inset / ch, unit / cw, unit / ch
        ):
            r, g, b = colorsys.hsv_to_rgb((pos + hue_shift) % 1.0, 0.88, 1.0)
            items.append(
                {
                    "type": "rect",
                    "x": round(x, 3),
                    "y": round(y, 3),
                    "w": round(w, 3),
                    "h": round(h, 3),
                    "bg": f"#{int(r * 255):02x}{int(g * 255):02x}{int(b * 255):02x}",
                    "alpha": round(alpha if alpha >= 1.0 else alpha * breath, 3),
                }
            )
    return items


def animate():
    """Redraw while the glow is on. Nothing here runs during odango's frames."""
    next_tick = time.monotonic()
    while True:
        now = time.monotonic()
        if now < next_tick:
            time.sleep(min(next_tick - now, 0.05))
            continue
        with lock:
            on, layout_now = enabled, layout
            if on and now - layout_asked > 0.75:
                request_layout()
            if on and layout_now:
                window = layout_now.get("window")
                cell = layout_now.get("cell")
                scale = layout_now.get("scale", 1.0)
                # Drawn under `lock`: toggling off clears the layer under the
                # same lock, so a stale frame cannot follow the clear.
                if window and cell:
                    items = rainbow_items(window, cell, scale, now)
                    if items:
                        send(
                            cmd="draw",
                            layer="rainbow",
                            bounds="window",
                            z=-5,
                            items=items,
                        )
        next_tick = max(now + 0.001, next_tick + 1.0 / FPS)
        if not on:
            # Nothing to animate; wake up rarely and wait for the toggle.
            next_tick = now + 0.1


def handle(event):
    global layout
    kind = event.get("event")
    if kind == "start":
        # Re-binding on every start is the intended pattern (it also covers
        # the module being restarted after a crash).
        send(cmd="bind", key="ctrl+alt+r", action="toggle")
    elif kind == "action" and event.get("name") == "toggle":
        with lock:
            on = not enabled
        set_enabled(on)
    elif kind == "resize":
        with lock:
            on = enabled
        if on:
            request_layout()
    elif event.get("reply") == "layout" and event.get("ok"):
        with lock:
            layout = event.get("result")


def main():
    threading.Thread(target=animate, daemon=True).start()
    for line in sys.stdin:
        try:
            handle(json.loads(line))
        except (ValueError, KeyError, TypeError):
            continue


if __name__ == "__main__":
    main()
