# odango module spec (for agents writing modules)

A self-contained reference for writing an odango module. Everything here
matches the implementation (`crates/odango/src/modules.rs`, `overlay.rs`, `marks.rs`,
`main.rs` `module_command`); the design notes are `docs/DESIGN.md` §8.11,
§8.15, §8.16, §8.26. Protocol version: **3**.

## TL;DR

- A module is **any executable program** in its own directory with a
  `module.toml`. odango runs it as a child process.
- **stdin**: odango → module, one JSON object per line (events, replies).
- **stdout**: module → odango, one JSON object per line (commands).
  **Flush after every line.** Never print anything else to stdout.
- **stderr**: free for logs (goes to odango's stderr).
- Everything is asynchronous. odango never waits for a module; a slow
  module cannot slow typing or rendering.
- The user must opt in: `enable_modules = true` in the config **and** allow
  the module in a dialog (or `odango modules allow NAME`). Any change to a
  file in the module directory revokes that until the user allows it again.

## Minimal module

`~/.config/odango/modules/hello/module.toml`:

```toml
run = "python3 main.py"
events = ["command_finished"]

[actions]
greet = "Say hello"
```

`~/.config/odango/modules/hello/main.py`:

```python
import json, sys

def send(**cmd):
    print(json.dumps(cmd), flush=True)

for line in sys.stdin:
    ev = json.loads(line)
    if ev.get("event") == "action" and ev["name"] == "greet":
        send(cmd="toast", text="hello", level="good")
    elif ev.get("event") == "command_finished" and ev.get("status"):
        send(cmd="toast", text=f"exit {ev['status']}", level="bad")
```

Then: `enable_modules = true` in `config.toml`, open a window, press `a` in
the "Run the module?" dialog, and run `hello: Say hello` from the command
palette (or bind it: `[keys]` `"ctrl+alt+g" = "hello.greet"`).

## Installation and lifecycle

- Location: `modules/<name>/module.toml` next to the config file (normally
  `~/.config/odango/modules/`). `<name>` must match `[a-z0-9_-]+`.
- Modules are discovered when a window opens (and when `enable_modules`
  turns on). A new module needs a new window.
- Working directory: the module directory. Environment adds
  `ODANGO_MODULE` (name), `ODANGO_MODULE_DIR` (directory) and, in a session
  window, `ODANGO_SESSION`.
- The module runs in its own process group; odango sends SIGTERM to the
  group when the window closes or modules get turned off. Child processes
  you spawn are stopped with it.
- Start: with the window if `start = "startup"` **or** `events` is
  non-empty; otherwise lazily, on its first action.
- If the module exits or closes stdout, odango marks it stopped and drops
  what it drew (layers, toasts, status, titles). Its actions and key binds
  stay; the next action starts it again (with a fresh `start` event).
  Event subscribers are not restarted automatically.
- Each window runs its own copy of every module. Two windows = two
  processes. Keep shared state in files under `$XDG_STATE_HOME`, not in
  memory, if it must be shared.

### Do not write into the module directory

odango hashes every file in the module directory (except `.git/` and
`__pycache__/`) and refuses to start the module if the hash differs from the
one the user allowed. Writing a cache or state file there makes the module
stop starting until the user re-approves it. Use
`$XDG_STATE_HOME/<name>/` or `$XDG_CACHE_HOME/<name>/` instead.

## module.toml

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `run` | string or array | required | String: run with `/bin/sh -c`. Array: program and arguments; a program containing `/` is relative to the module directory (`["./main", "-v"]`). |
| `start` | `"lazy"` / `"startup"` | `"lazy"` | `"startup"` starts with the window. Subscribing to any event implies startup. |
| `events` | array of strings | `[]` | Events to receive (see below). Unknown names are warned about and ignored. |
| `enabled` | bool | `true` | `false` keeps it installed but off. |
| `[actions]` | table name → title | — | Actions bindable as `<module>.<action>` and listed in the command palette as `<module>: <title>`. Names: `[a-z0-9_-]+`. |

## Messages: odango → module (stdin)

Every line is an object with either `event` or `reply`.

### Events

| `event` | When | Fields |
| --- | --- | --- |
| `start` | First line of every run (always sent) | `version` (3), `module`, `session` (string or null) |
| `action` | One of its actions ran (palette, key, `action` command) (always sent) | `name`, `pane`, `cwd` (focused pane; `cwd` may be null) |
| `command_finished` | A shell command finished (needs shell integration, OSC 133) | `pane`, `status` (exit code or null), `seconds` (float), `title` |
| `pane_opened` | A pane was created | `pane` |
| `pane_closed` | A pane went away | `pane` |
| `focus_changed` | The focused pane changed | `pane`, `cwd` |
| `bell` | BEL in any pane | — |
| `title_changed` | A tab's own title changed (titles set by modules are not reported, so retitling on this event cannot loop) | `pane`, `title` |
| `copy` | Text was copied | `text`, `primary` (bool: primary selection vs clipboard) |
| `resize` | The window size changed | `width`, `height` (px), `cols`, `rows` (of the terminal area) |
| `key` | A key press that reached the terminal. Shortcuts (config or module binds), paste and mouse actions do not fire it. An IME commit is one event with the whole committed string. | `pane`, `cursor` (`[col, row]` of the cell the key acts on), `key` (config name: `a`, `enter`, `backspace`, `left`, `f1`, …; `ime` for a commit), `text` (the produced text, or `null` for keys like Backspace) |

Only `start` and `action` arrive without subscribing; everything else needs
to be listed in `events`. `key` arrives once per key press that reaches the
terminal (repeats included), so Backspace, Enter, Tab and the arrows are
reported too; it is not sent for shortcuts or paste, so a typing effect
never fires for `Ctrl+Shift+C` or a mouse paste. It carries the text itself
(`text` is null for non-text keys), so a module subscribed to `key` can read
everything typed into a pane, including passwords: allow such a module only
if you trust it (the approval dialog lists the events it asked for).

### Replies

Sent only for commands that carried an `id` (any JSON value):

```json
{"reply": "<your id>", "ok": true, "result": <value or null>}
{"reply": "<your id>", "ok": false, "error": "message"}
```

Commands without `id` get no reply; errors for them are logged to stderr.
Replies may interleave with events. Match replies by `id`, not by order.

## Messages: module → odango (stdout)

`{"cmd": "<name>", ...arguments, "id": <optional>}`. Where a command takes
`pane` (an integer id), omitting it or passing null means **the focused
pane**. Commands run on the main thread between frames, in order.

### Terminal and panes

| `cmd` | Arguments | Result |
| --- | --- | --- |
| `list` | — | `{"panes": [{"pane", "tab", "active", "focused", "title", "cwd"}], "active_tab"}` |
| `send_text` | `pane`, `text` | null. Typed into the pane as if by the user (include `\n` or `\r` to run). |
| `capture` | `pane`, `lines` (scrollback lines to include, default 0) | `{"text": "..."}` |
| `get_selection` | `pane` | `{"text": "..." or null}` |
| `scroll` | `pane`, `lines` (positive = back in history) **or** `to`: `"top"` / `"bottom"` | null |
| `split` | `direction` (`"right"` default / `"down"`), `command`, `cwd` | `{"pane": id}` |
| `new_tab` | `command`, `cwd` | `{"pane": id}` |
| `popup` | `command` (required), `cwd` | `{"pane": id}`. Split right and zoomed; closes when the command exits. |
| `focus` | `pane` | null |
| `close` | `pane` | null |
| `action` | `name`: a built-in action (`split_right`, `new_tab`, …) or `<module>.<action>` | null |
| `get_layout` | — | `{"window": [w, h], "cell": [cw, ch], "scale", "panes": [{"pane", "x", "y", "w", "h", "cols", "rows", "cursor": [col, row], "scrolled"}]}` (pixels; only panes on screen) |

`command` runs with `sh -c` **instead of** the shell; the pane closes when it
exits. `cwd` defaults to the focused pane's directory.

### UI

| `cmd` | Arguments | Result |
| --- | --- | --- |
| `toast` | `text`, `level` (`"info"` default / `"good"` / `"bad"`), `ms` (default 4000) | null. Small notice stacked bottom-right, at most 5 (oldest dropped). |
| `status` | `text` (`""` clears) | null. Text at the right end of the tab bar (visible only when the tab bar is). One per module. |
| `title` | `pane`, `text` (`""` restores) | null. Overrides that pane's tab title. |
| `notify` | `title` (default: module name), `body` | null. Desktop notification. |
| `draw` | see [Drawing](#drawing) | null |
| `clear` | `layer` (omit: all of this module's layers) | null |
| `highlight` | see [Highlighting output](#highlighting-output) | null |
| `unhighlight` | `name` (omit: all of this module's highlight sets) | null |
| `theme` | `name` (a theme name; null or `""` restores the config's colors) | null. Temporary; a config reload also restores. |
| `set_clipboard` | `text`, `which` (`"clipboard"` default / `"primary"`) | null |

### Keys and actions

| `cmd` | Arguments | Result |
| --- | --- | --- |
| `bind` | `key` (`"ctrl+alt+h"`; modifiers `ctrl` `alt` `shift` `super`), `action` (one of **this** module's action names) | null. Checked before the config's key bindings. |
| `unbind` | `key` (omit: all of this module's binds) | null |
| `add_action` | `name`, `title` | null. Appears in the palette; survives module restarts. |
| `remove_action` | `name` | null |

Binds and runtime actions persist across restarts of the module within the
window, so a typical module binds its keys on every `start` (re-binding the
same key just replaces it).

## Drawing

```json
{"cmd": "draw", "layer": "hud", "pane": 3, "z": 0, "ms": 5000,
 "items": [ {...}, {...} ]}
```

- `layer`: name, default `"default"`. Drawing to an existing layer of the
  same module **replaces** it entirely (send the whole picture each time).
- `pane`: attach to a pane (drawn only while that pane is visible, clipped to
  it). Omit for a window-wide layer.
- `bounds`: where a layer without `pane` is placed: `"content"` (default, the
  terminal area inside the padding and below the tab bar) or `"window"`
  (the whole client window, padding and tab bar included). Cannot be
  combined with `pane`; a pane layer is always clipped to its pane.
- `z`: higher draws on top; equal `z` keeps creation order.
- `ms`: remove automatically after this many milliseconds. Omit to keep it
  until cleared or the module stops.
- At most **512 items** per layer. An invalid item rejects the whole command
  (`"items[3]: ..."` error).

Layers draw above the terminal text and below odango's own dialogs. They are
kept as plain data and turned into a few rectangles per frame; drawing costs
nothing while idle. Still, do not redraw at high rates (e.g. > 30 Hz).

### Items

| Field | Meaning |
| --- | --- |
| `type` | `"text"` (default), `"rect"` (filled), `"box"` (1 px frame, alias `"frame"`), `"underline"` |
| `text` | Text for `type: "text"` (newlines become spaces; one line). |
| `bold` | Text only. |
| `x`, `y` | Offset in **cells** (fractions allowed) from the anchor, measured **inward**: for a right anchor, positive `x` moves left; for a bottom anchor, positive `y` moves up. |
| `w`, `h` | Size in cells (default 1). Ignored for text (its size is its width in cells × 1 line). |
| `anchor` | `top-left` (default), `top`, `top-right`, `left`, `center`, `right`, `bottom-left`, `bottom`, `bottom-right`. Center anchors center the item, then apply the offset. |
| `fg` | Text color; frame / underline color (default: the cursor color for frames and underlines, foreground for text). |
| `bg` | Fill: behind text, inside a frame, the color of a `rect`. |
| `alpha` | 0–1 for fills (default 1). Frames' borders are always opaque. |

Colors: `"#rgb"`, `"#rrggbb"`, an integer `0`–`255` (the terminal palette),
or `"foreground"` (`"fg"`), `"background"` (`"bg"`), `"cursor"`,
`"selection"`. Named colors follow the current theme, so prefer them.

Anything outside the layer's area is clipped. Use `get_layout` to learn the
pane's `cols` / `rows` before laying out against the bottom or right edges.

Example (a badge in the focused pane's top-right corner):

```json
{"cmd": "draw", "layer": "badge", "items": [
  {"type": "box", "anchor": "top-right", "x": 0.5, "y": 0.25, "w": 12, "h": 1.5,
   "bg": "background", "alpha": 0.85},
  {"text": " main ✓ ", "anchor": "top-right", "x": 1, "y": 0.5, "fg": "cursor", "bold": true}
]}
```

(With `"pane"` omitted in `draw`, the layer belongs to the terminal content
area, not the focused pane; use `"bounds": "window"` to reach the window
edge. Pass `"pane": <id>` from `action` / `focus_changed` / `list` to stick
to a pane.)

## Highlighting output

Restyle text that programs print by giving odango **rules once**; odango
matches them against what is on screen every time a visible row changes.
The module is not in the output path: it never sees the bytes and cannot
slow them down, and the text and colors in the terminal are not changed
(copying, search and `capture` see the original).

```json
{"cmd": "highlight", "name": "errors", "pane": 3, "rules": [
  {"pattern": "\\b(ERROR|FAIL(ED)?)\\b", "fg": "#ff5f5f", "bold": true},
  {"pattern": "\\bwarn(ing)?\\b", "ignore_case": true, "fg": 3},
  {"pattern": "(\\w+)=", "group": 1, "fg": "cursor", "underline": true}
]}
```

- `name`: the rule set, default `"default"`. Sending a set with the same
  name **replaces** it; an empty or missing `rules` removes it. At most 16
  sets per module, 64 rules per set.
- `pane`: only that pane. Omit for every pane (including ones opened later).
- Rule fields:

| Field | Meaning |
| --- | --- |
| `pattern` | Rust `regex` syntax (no look-around or back-references). Required. |
| `ignore_case` | `true` for case-insensitive (or `(?i)` in the pattern). |
| `group` | Style only this capture group: a number or a `(?P<name>…)` name. Default 0 (the whole match). |
| `fg`, `bg` | Colors as in [Items](#items). Omit to keep the cell's own. |
| `bold`, `italic`, `underline` | `true` to add. |

  A rule must change something (a color or a flag). A bad pattern rejects
  the whole command with an error such as `"rules[1]: regex parse error…"`
  (send an `id` to get it as a reply).
- Matching is per **logical line** (soft-wrapped rows joined), so a match
  can span a wrap. Lines are not joined across hard line breaks; `^` / `$`
  are the start / end of the logical line.
- Where rules overlap, later sets and later rules win for the colors they
  set; flags add up. Search matches, the selection and the cursor draw over
  highlights.
- Highlights follow scrolling and theme changes (named colors follow the
  theme) and go away when the module stops.
- Cost: only the rows on screen are matched, and only again when one of
  them changed. Dozens of simple rules are fine; avoid patterns that are
  slow on long lines.

`examples/modules/hilite` highlights errors, warnings, paths and numbers,
with an action to toggle it.

## Patterns

- **Request / response**: send `{"cmd": "list", "id": "l1"}`, continue the
  work when `{"reply": "l1", ...}` arrives. Use unique ids if several are in
  flight.
- **React to focus**: subscribe to `focus_changed`, keep `pane` / `cwd`,
  redraw your pane layer for the new pane and `clear` it for the old one (or
  draw per pane with distinct layer names).
- **Status in the tab bar**: `status` with short text (a git branch, a
  clock); update only when it changes.
- **Long-running work**: do it in a thread or subprocess of your own; keep
  reading stdin, or odango's writes back up (odango drops the module if its
  stdin pipe breaks).
- **Interactive UI**: use `popup` / `split` with a `command` that runs a
  TUI in a real pane; overlays are for display only (they do not take
  input).

- **Animation**: redraw a layer on a timer, at most ~30 Hz. Keep the
  picture to a few hundred items; odango parses it between frames and
  replaces the layer. Get geometry from `get_layout` (on `resize`,
  `focus_changed` and an occasional poll) rather than every frame, and stop
  drawing (and `clear`) while the effect is off. `examples/modules/rainbow`
  draws a hue-cycling five-ring glow border this way,
  `examples/modules/dvd` a bouncing logo with five items per frame, and
  `examples/modules/boom` a particle burst from each `key`.

## Limits (what modules cannot do)

- Intercept or rewrite keys or program output before they are handled
  (events are notifications after the fact). Output can only be
  **restyled** on screen, by rules (see `highlight`); its text cannot be
  changed.
- Take input inside drawn layers (no clicks, no focus).
- Run without the user's consent (`enable_modules` + per-module approval).
- Rely on files outside the module directory being checked: the approval
  hash covers the module directory only. Ship what you run inside it.

## Checklist before handing a module to the user

1. `module.toml` parses; `run` works from the module directory
   (`cd modules/<name> && <run>` then type `{"event":"start"}` and Enter).
2. Every stdout line is a single JSON object and is flushed.
3. Nothing is written inside the module directory at run time.
4. Event names are in the table above; actions are `[a-z0-9_-]+`.
5. Keys are bound on `start` (they are per window and cleared when modules
   are turned off).
6. Tell the user: set `enable_modules = true`, open a new window, press `a`
   on the prompt (or run `odango modules allow <name>`). `odango modules`
   shows the state.

See `examples/modules/git` (status, popup, actions), `examples/modules/hud`
(draw, toast, bind, get_layout), `examples/modules/rainbow` (an animated
hue-cycling glow border), `examples/modules/dvd` (a bouncing logo) and
`examples/modules/boom` (a particle burst on every `key`).
