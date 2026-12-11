#!/usr/bin/env python3
"""odango module example (docs/DESIGN.md §8.11).

- the git branch of the focused pane in the tab bar
- `git.lazygit`: lazygit in a popup over the focused pane's directory
- a desktop notification when a command fails in a pane you're not looking at
  (odango already notifies for long ones; this one is for every failure)

Events arrive on stdin and commands go to stdout, one JSON object per line.
"""

import json
import subprocess
import sys

focused = None


def send(**command):
    print(json.dumps(command), flush=True)


def branch(cwd):
    if not cwd:
        return None
    try:
        out = subprocess.run(
            ["git", "-C", cwd, "branch", "--show-current"],
            capture_output=True, text=True, timeout=1,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if out.returncode != 0:
        return None
    return out.stdout.strip() or None


def show_branch(cwd):
    b = branch(cwd)
    send(cmd="status", text=f" {b}" if b else "")


for line in sys.stdin:
    event = json.loads(line)
    kind = event.get("event")
    if kind == "start":
        # Ask for the panes to find the focused one (`id` gets a reply).
        send(cmd="list", id="startup")
    elif event.get("reply") == "startup" and event.get("ok"):
        for pane in event["result"]["panes"]:
            if pane["focused"]:
                focused = pane["pane"]
                show_branch(pane["cwd"])
    elif kind == "focus_changed":
        focused = event.get("pane")
        show_branch(event.get("cwd"))
    elif kind == "command_finished":
        # `git checkout` may have changed the branch.
        if event.get("pane") == focused:
            send(cmd="list", id="startup")
        status = event.get("status")
        if status not in (0, None) and event.get("pane") != focused:
            send(cmd="notify", title=event.get("title") or "odango",
                 body=f"exit {status}")
    elif kind == "action" and event.get("name") == "lazygit":
        send(cmd="popup", command="lazygit", cwd=event.get("cwd"))
