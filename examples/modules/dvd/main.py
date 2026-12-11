#!/usr/bin/env python3
"""odango module example: the bouncing DVD logo, as a screensaver.

Toggle it with Ctrl+Alt+D (bound when the module starts) or run
"dvd: DVD: toggle" from the command palette. The logo bounces around the
window, changes color at every edge, and shows a toast when it hits a corner.

It is an ordinary `draw` layer placed with `"bounds": "window"`, so it can
roam the whole client window. Redrawing at 30 Hz costs very little: one
frame is five items (shadow, three bars, text), and nothing runs while it is
off.
"""

import json
import os
import random
import sys
import threading
import time

FPS = 30.0
LOGO_W = 7.0  # cells
LOGO_H = 3.0  # rows
SPEED_X = 7.0  # cells per second
SPEED_Y = 2.6  # rows per second
COLORS = (
    "#ff4d6d",
    "#ffd166",
    "#06d6a0",
    "#4cc9f0",
    "#b388ff",
    "#ff8fab",
    "#f4a261",
)

lock = threading.Lock()
out_lock = threading.Lock()
enabled = False
layout = None
layout_asked = 0.0
cols = 0.0
rows = 0.0
x = None  # logo position in cells; None until the window size is known
y = None
vx = 0.0
vy = 0.0
color = 0
last = 0.0
rng = random.Random()


def send(**command):
    line = json.dumps(command, separators=(",", ":"))
    with out_lock:
        try:
            sys.stdout.write(line + "\n")
            sys.stdout.flush()
        except BrokenPipeError:
            os._exit(0)


def request_layout(force=False):
    """Ask for the window size, at most five times a second."""
    global layout_asked
    now = time.monotonic()
    if not force and now - layout_asked < 0.2:
        return
    layout_asked = now
    send(cmd="get_layout", id="layout")


def place(cols, rows):
    """Start somewhere random, heading towards a random corner."""
    global x, y, vx, vy, color, last
    if cols <= LOGO_W or rows <= LOGO_H:
        x = y = None
        return
    x = rng.uniform(0.0, cols - LOGO_W)
    y = rng.uniform(0.0, rows - LOGO_H)
    vx = SPEED_X * rng.choice((-1, 1))
    vy = SPEED_Y * rng.choice((-1, 1))
    color = rng.randrange(len(COLORS))
    last = time.monotonic()


def set_enabled(on):
    global enabled, x, y
    with lock:
        enabled = on
        if on:
            x = y = None  # start a new run once the geometry is in
        else:
            # Under the same lock as the animation thread's draw, so a frame
            # built just before the toggle cannot land after this clear.
            send(cmd="clear", layer="dvd")
    if on:
        request_layout(force=True)
        send(cmd="toast", text="DVD on", ms=1200)
    else:
        send(cmd="toast", text="DVD off", ms=1200)


def logo_items(now):
    """Move the logo and return the three items that draw it."""
    global x, y, vx, vy, color, last
    dt = min(max(now - last, 0.0), 0.1)
    last = now
    x += vx * dt
    y += vy * dt
    hit_x = hit_y = False
    if x < 0.0:
        x, vx, hit_x = 0.0, -vx, True
    elif x > cols - LOGO_W:
        x, vx, hit_x = cols - LOGO_W, -vx, True
    if y < 0.0:
        y, vy, hit_y = 0.0, -vy, True
    elif y > rows - LOGO_H:
        y, vy, hit_y = rows - LOGO_H, -vy, True
    if hit_x or hit_y:
        color = (color + 1) % len(COLORS)
    if hit_x and hit_y:
        send(cmd="toast", text="DVD corner!", level="good", ms=1500)
    c = COLORS[color]
    return [
        {"type": "rect", "x": x + 0.2, "y": y + 0.15, "w": LOGO_W, "h": LOGO_H,
         "bg": "#000000", "alpha": 0.35},
        # A stepped parallelogram: the DVD logo's slanted shape, one cell per
        # row. The top and bottom rows are one cell shorter than the middle.
        {"type": "rect", "x": x + 1, "y": y, "w": LOGO_W - 1, "h": 1, "bg": c},
        {"type": "rect", "x": x, "y": y + 1, "w": LOGO_W, "h": 1, "bg": c},
        {"type": "rect", "x": x, "y": y + 2, "w": LOGO_W - 1, "h": 1, "bg": c},
        {"text": "DVD", "x": x + 2, "y": y + 1, "fg": "#ffffff", "bold": True},
    ]


def animate():
    """Move the logo while it is on. Nothing here runs during odango's frames."""
    global x, y, cols, rows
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
                if window and cell and cell[0] > 0 and cell[1] > 0:
                    cols = window[0] / cell[0]
                    rows = window[1] / cell[1]
                    if x is None:
                        place(cols, rows)
                    if x is not None:
                        if x > cols - LOGO_W:
                            x = max(0.0, cols - LOGO_W)
                        if y > rows - LOGO_H:
                            y = max(0.0, rows - LOGO_H)
                        # Drawn under `lock`: toggling off clears the layer
                        # under the same lock, so a stale frame cannot follow.
                        send(cmd="draw", layer="dvd", bounds="window", items=logo_items(now))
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
        send(cmd="bind", key="ctrl+alt+d", action="toggle")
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
