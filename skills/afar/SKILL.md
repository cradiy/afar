---
name: afar
description: >-
  Operate an Afar Wayland session and its isolated headless Agent Spaces via
  afar-ctl and afar-control v1. Use when an AI agent needs to launch GUI
  applications without disturbing the user's desktop, drive pointer/keyboard/text
  input, capture PNG screenshots, or coordinate live preview/takeover views.
  Do not use for modifying Afar's compositor Rust source code.
---

# Operating Afar and Agent Spaces

Afar exposes a JSON-lines automation socket (`afar-control` v1) and the
`afar-ctl` CLI. Every GUI automation or application-testing task belongs inside
an isolated **Agent Space** (`SpaceKind::Agent`) so your windows, focus,
keystrokes, and clipboard never interfere with the user's interactive desktop.

## Operating Rules

1. **Always isolate GUI automation in an Agent Space**: Never test apps, send
   keystrokes, or scrape windows on the user's active desktop unless explicitly
   asked to manipulate a desktop window.
2. **Always set an idle timeout and destroy on completion**: Pass
   `--idle-timeout <SECS>` when creating a space, and call
   `afar-ctl agent destroy --space <sN>` when finished. If using a persistent
   control socket client, prefer `"lifetime": "owner_connection"` so disconnect
   cleans up automatically.
3. **Respect human exclusive takeover**: If `agent.input` fails with
   `takeover_active`, the user is interacting with that space directly. Stop
   injecting input and wait until the user detaches (`Super+Shift+Escape` or
   `afar-ctl agent detach`).
4. **Verify UI state visually after significant actions**: Capture PNGs with
   `--advance-frame` and read coordinates (`windows[].geometry`) via
   `agent state` rather than guessing click positions blindly.

## Core Workflow: Isolated GUI Automation

### 1. Discover and verify the running session

```sh
afar-ctl hello
```

If multiple Afar instances are running, pass `--socket <CONTROL_SOCKET>` or set
`AFAR_CONTROL_SOCKET=<CONTROL_SOCKET>`.

### 2. Create an isolated Agent Space

```sh
afar-ctl agent create --name qa --width 1280 --height 720 --idle-timeout 300
```

Record the returned space handle (for example `"id": "s2"`).

### 3. Launch the target application inside the space

```sh
afar-ctl agent spawn --space s2 -- <PROGRAM> [ARGS...]
```

Afar runs `<PROGRAM>` with `WAYLAND_DISPLAY` pointed at `s2`'s isolated socket
and strips desktop `AFAR_CONTROL_SOCKET`, `DISPLAY`, and `XAUTHORITY`. If the
application ignores `WAYLAND_DISPLAY` or connects manually, pass the `"socket"`
path returned by `agent create`.

### 4. Inspect windows and obtain handles

```sh
afar-ctl agent state --space s2
```

Check `windows` for mapped window IDs (`"w1"`, ...) and logical `geometry`
(`x`, `y`, `width`, `height`), and check `focused_window`.

### 5. Focus and drive input

```sh
# Focus a window (updates activation, keyboard, selection, and text-input-v3 focus)
afar-ctl agent focus --space s2 --window w1

# Pointer motion, click, and wheel/touchpad scroll
afar-ctl agent motion --space s2 --x 120 --y 80
afar-ctl agent click --space s2 --x 120 --y 80 --button left
afar-ctl agent scroll --space s2 --x 120 --y 80 --dy -15 --source wheel

# Text input (UTF-8 via text-input-v3 when active; US-QWERTY ASCII fallback otherwise)
afar-ctl agent type --space s2 --text "hello world\n"

# Named key combinations (1..=8 unique keys, pressed in order and released in reverse)
afar-ctl agent combo --space s2 --keys Ctrl+Shift+t

# Raw Linux evdev key event (pressed / released)
afar-ctl agent key --space s2 --keycode 28 --state pressed
afar-ctl agent key --space s2 --keycode 28 --state released
```

### 6. Capture screenshots to verify state

```sh
afar-ctl agent screenshot --space s2 --output /tmp/s2.png --advance-frame
```

Use an absolute output path writable by your agent environment. Pass
`--advance-frame` when testing animations or waiting for a client redraw.

### 7. Optional live human views

```sh
afar-ctl agent preview --space s2            # Non-blocking corner PiP on user desktop
afar-ctl agent observe --space s2            # Full-screen read-only view (AI keeps control)
afar-ctl agent takeover --space s2           # Exclusive human takeover (blocks agent.input)
afar-ctl agent takeover --space s2 --shared  # Collaborative takeover (both human and AI)
afar-ctl agent detach --space s2             # Return user desktop to normal
```

### 8. Clean up

```sh
afar-ctl agent destroy --space s2
```

## Interactive Desktop Commands (User-Requested Only)

Only run interactive desktop mutations when the user explicitly requests them:

```sh
afar-ctl state
afar-ctl watch
afar-ctl command space.switch --slot 2
afar-ctl --target w3 command window.move_to_space --slot 2
afar-ctl config check
```

## Error Recovery

- `no_focused_window`: Run `afar-ctl agent focus --space <sN> --window <wM>`
  (or click inside a mapped window) before calling `agent type`.
- `unsupported_operation`: `agent type` received non-ASCII characters (such as
  CJK text) while the focused surface has no active `zwp_text_input_v3`
  binding; switch to ASCII input or activate an application text field first.
- `takeover_active`: Wait for the user to detach instead of injecting input.
- `not_found`: The space expired/was destroyed or the window unmapped; call
  `afar-ctl agent list` or `afar-ctl agent state --space <sN>` to resync.
- `launch_failed`: Verify executable path and arguments passed after `--`.

## Full Reference

Read [references/reference.md](references/reference.md) when you need:

- Complete `afar-ctl` subcommands and flags
- Persistent JSON-lines `afar-control` v1 client usage (`owner_connection`)
- Full `key_combo` named-key table and `evdev:<u32>` syntax
- Complete list of all 27 `command.execute` actions and error codes
