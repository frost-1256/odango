#!/usr/bin/env python3
"""odango module example: drawing over the terminal (docs/DESIGN.md §8.15).

- a toast when a command finishes: green when it worked, red when not
- `hud.toggle` (also bound to Ctrl+Alt+H at run time): a small box in the
  top-right corner of the focused pane with its size and cursor position
- a toast with the size of what was copied

Everything here is asynchronous: odango never waits for this program, so
it cannot slow typing down however slow it is.
"""

import json
import sys

hud = False
focused = None


def send(**command):
    print(json.dumps(command), flush=True)


def draw_hud():
    if not hud:
        send(cmd="clear", layer="hud")
        return
    # The reply to get_layout (id "layout") draws the box.
    send(cmd="get_layout", id="layout")


for line in sys.stdin:
    event = json.loads(line)
    kind = event.get("event")
    if kind == "start":
        send(cmd="bind", key="ctrl+alt+h", action="toggle")
    elif kind == "action" and event.get("name") == "toggle":
        hud = not hud
        focused = event.get("pane")
        draw_hud()
    elif kind == "focus_changed":
        focused = event.get("pane")
        draw_hud()
    elif kind == "command_finished":
        status = event.get("status")
        secs = event.get("seconds") or 0
        title = event.get("title") or "command"
        ok = status == 0
        send(
            cmd="toast",
            text=f"{'✓' if ok else '✗'} {title} ({secs:.1f}s)" + ("" if ok else f" exit {status}"),
            level="good" if ok else "bad",
            ms=3000,
        )
        draw_hud()
    elif kind == "copy":
        send(cmd="toast", text=f"Copied {len(event.get('text', ''))} characters", ms=1500)
    elif event.get("reply") == "layout" and event.get("ok") and hud:
        for pane in event["result"]["panes"]:
            if pane["pane"] != focused and focused is not None:
                continue
            x, y = pane["cursor"]
            text = f" {pane['cols']}×{pane['rows']}  {x + 1}:{y + 1} "
            send(
                cmd="draw",
                layer="hud",
                pane=pane["pane"],
                items=[
                    {"type": "box", "anchor": "top-right", "x": 0.5, "y": 0.25,
                     "w": len(text) + 1, "h": 1.5, "bg": "background", "alpha": 0.85},
                    {"text": text, "anchor": "top-right", "x": 1, "y": 0.5, "fg": "cursor", "bold": True},
                ],
            )
            break
