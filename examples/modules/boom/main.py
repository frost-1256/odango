#!/usr/bin/env python3
"""odango module example: an explosion wherever you type.

It listens for the `key` event (protocol 3) and draws a short burst of
particles from the cell the character will appear in. Backspace, Delete,
Enter and Tab fire a bigger burst too; Backspace bursts where the character
was deleted. Ctrl+Alt+E toggles it.

Particles live for less than a second, so the animation only runs while you
type. Each frame is one layer per pane with a few dozen small rectangles,
well below the 512-item limit; nothing runs after the last particle dies.
"""

import json
import math
import os
import random
import sys
import threading
import time
from collections import namedtuple

FPS = 30.0
PARTICLES = 16
SPARKS = 10
STRONG_PARTICLES = 10
STRONG_SPARKS = 6
MAX_PARTICLES = 320
GRAVITY = 6.0  # rows per second squared
DEFAULT_ASPECT = 0.45  # cell width / height, until get_layout answers
COLORS = ("#fff3b0", "#ffd166", "#ff9f1c", "#ff6b35", "#e63946")
# Editing keys that have no text: Backspace bursts where the character was.
SPECIAL = {"backspace", "delete", "enter", "tab"}

Particle = namedtuple("Particle", "pane x y vx vy size born life color")

lock = threading.Lock()
out_lock = threading.Lock()
wake = threading.Event()
enabled = True
cell = None
layout_asked = 0.0
particles = []
drawn = set()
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
    """Ask for the cell size, at most five times a second."""
    global layout_asked
    now = time.monotonic()
    if not force and now - layout_asked < 0.2:
        return
    layout_asked = now
    send(cmd="get_layout", id="layout")


def cell_aspect():
    if cell and cell[0] > 0 and cell[1] > 0:
        return max(0.2, min(1.0, cell[0] / cell[1]))
    return DEFAULT_ASPECT


def burst(pane, cursor, text, strong=False):
    with lock:
        if not enabled:
            return
        aspect = cell_aspect()
        x0, y0 = cursor[0] + 0.5, cursor[1] + 0.5
        now = time.monotonic()
        # A longer IME commit gets a slightly bigger burst.
        count = PARTICLES + 2 * min(max(len(text) - 1, 0), 3)
        sparks = SPARKS
        if strong:
            count += STRONG_PARTICLES
            sparks += STRONG_SPARKS
        for _ in range(count):
            angle = rng.uniform(0.0, math.tau)
            speed = rng.uniform(3.0, 13.0)
            particles.append(
                Particle(
                    pane,
                    x0,
                    y0,
                    math.cos(angle) * speed,
                    math.sin(angle) * speed * aspect,
                    rng.uniform(0.35, 0.75),
                    now,
                    rng.uniform(0.45, 0.8),
                    rng.choice(COLORS),
                )
            )
        # A handful of faster, smaller sparks.
        for _ in range(sparks):
            angle = rng.uniform(0.0, math.tau)
            speed = rng.uniform(12.0, 26.0)
            particles.append(
                Particle(
                    pane,
                    x0,
                    y0,
                    math.cos(angle) * speed,
                    math.sin(angle) * speed * aspect,
                    rng.uniform(0.18, 0.35),
                    now,
                    rng.uniform(0.25, 0.45),
                    rng.choice(COLORS),
                )
            )
        # A bright flash, then a wider, slower one on top.
        particles.append(
            Particle(pane, x0, y0, 0.0, 0.0, 1.4, now, 0.1, "#fff3b0")
        )
        particles.append(
            Particle(pane, x0, y0, 0.0, 0.0, 2.2, now, 0.18, "#ffd166")
        )
        if strong:
            particles.append(
                Particle(pane, x0, y0, 0.0, 0.0, 3.0, now, 0.22, "#ffffff")
            )
        if len(particles) > MAX_PARTICLES:
            del particles[: len(particles) - MAX_PARTICLES]
    wake.set()


def set_enabled(on):
    global enabled
    with lock:
        enabled = on
        particles.clear()
        panes = list(drawn)
        drawn.clear()
        for pane in panes:
            send(cmd="clear", layer=f"boom-{pane}")
    send(
        cmd="toast",
        text="Explosions on" if on else "Explosions off",
        ms=1200,
    )
    wake.set()


def animate():
    """Draw live particles. Nothing here runs while there are none."""
    next_tick = time.monotonic()
    while True:
        now = time.monotonic()
        if now < next_tick:
            # A key may add particles at any moment; wake up for it instead
            # of making the first explosion wait for the idle timeout.
            if wake.wait(min(next_tick - now, 0.1)):
                wake.clear()
                next_tick = time.monotonic()
            continue
        with lock:
            aspect = cell_aspect()
            by_pane = {}
            alive = []
            for p in particles:
                age = now - p.born
                if age >= p.life:
                    continue
                alpha = max(0.0, 1.0 - age / p.life) ** 1.4
                if alpha <= 0.02:
                    continue
                w = p.size
                h = p.size * aspect
                x = p.x + p.vx * age - w / 2.0
                y = p.y + p.vy * age + 0.5 * GRAVITY * age * age - h / 2.0
                by_pane.setdefault(p.pane, []).append(
                    {
                        "type": "rect",
                        "x": round(x, 3),
                        "y": round(y, 3),
                        "w": round(w, 3),
                        "h": round(h, 3),
                        "bg": p.color,
                        "alpha": round(alpha, 3),
                    }
                )
                alive.append(p)
            particles[:] = alive
            panes = set(by_pane)
            for pane, items in by_pane.items():
                send(cmd="draw", layer=f"boom-{pane}", pane=pane, z=5, items=items)
            for pane in drawn - panes:
                send(cmd="clear", layer=f"boom-{pane}")
            drawn.clear()
            drawn.update(panes)
            idle = not particles
        next_tick = max(now + 0.001, next_tick + 1.0 / FPS)
        if idle:
            next_tick = time.monotonic() + 0.1


def handle(event):
    global cell
    kind = event.get("event")
    if kind == "start":
        # Re-binding on every start is the intended pattern (it also covers
        # the module being restarted after a crash).
        send(cmd="bind", key="ctrl+alt+e", action="toggle")
        request_layout(force=True)
    elif kind == "action" and event.get("name") == "toggle":
        with lock:
            on = not enabled
        set_enabled(on)
    elif kind == "key":
        name = event.get("key") or ""
        text = event.get("text") or ""
        special = name in SPECIAL
        # Control keys without text only fire for the editing keys above.
        if not special and not any(ch.isprintable() for ch in text):
            return
        pane, cursor = event.get("pane"), event.get("cursor")
        if pane is None or not isinstance(cursor, list) or len(cursor) != 2:
            return
        if name == "backspace":
            # The cursor is after the character it deletes; burst there.
            cursor = [max(0, cursor[0] - 1), cursor[1]]
        burst(pane, cursor, text, strong=special)
    elif kind == "pane_closed":
        pane = event.get("pane")
        with lock:
            particles[:] = [p for p in particles if p.pane != pane]
            drawn.discard(pane)
    elif kind == "resize":
        request_layout()
    elif event.get("reply") == "layout" and event.get("ok"):
        with lock:
            cell = (event.get("result") or {}).get("cell")


def main():
    threading.Thread(target=animate, daemon=True).start()
    for line in sys.stdin:
        try:
            handle(json.loads(line))
        except (ValueError, KeyError, TypeError):
            continue


if __name__ == "__main__":
    main()
