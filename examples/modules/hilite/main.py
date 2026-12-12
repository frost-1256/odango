#!/usr/bin/env python3
"""odango module example: highlight errors, warnings, paths and numbers in
whatever programs print.

The rules are sent once with `highlight`; odango matches them against the
rows on screen whenever they change. This module does nothing after that
(it never sees the output), so it cannot slow the terminal down.

Toggle it with Ctrl+Alt+H or "hilite: Highlight output: toggle" in the
command palette.
"""

import json
import os
import sys

RULES = [
    # Later rules win where they overlap, so the general ones go first.
    {"pattern": r"\b\d+(\.\d+)?\b", "fg": 5},
    {"pattern": r"(?:^|\s)((?:~|\.{1,2})?/[\w.\-/]+)", "group": 1, "underline": True},
    {"pattern": r"\b(warn(ing)?|deprecated)\b", "ignore_case": True, "fg": 3, "bold": True},
    {"pattern": r"\b(error|fail(ed|ure)?|panic(ked)?|fatal)\b", "ignore_case": True,
     "fg": "#ff5f5f", "bold": True},
    {"pattern": r"\b(ok|pass(ed)?|success)\b", "ignore_case": True, "fg": 2},
]

enabled = True


def send(**command):
    try:
        sys.stdout.write(json.dumps(command, separators=(",", ":")) + "\n")
        sys.stdout.flush()
    except BrokenPipeError:
        os._exit(0)


def apply():
    if enabled:
        send(cmd="highlight", name="hilite", rules=RULES, id="rules")
    else:
        send(cmd="unhighlight", name="hilite")


def main():
    global enabled
    for line in sys.stdin:
        try:
            event = json.loads(line)
        except ValueError:
            continue
        kind = event.get("event")
        if kind == "start":
            send(cmd="bind", key="ctrl+alt+h", action="toggle")
            apply()
        elif kind == "action" and event.get("name") == "toggle":
            enabled = not enabled
            apply()
        elif event.get("reply") == "rules" and not event.get("ok"):
            print(f"hilite: {event.get('error')}", file=sys.stderr)


if __name__ == "__main__":
    main()
