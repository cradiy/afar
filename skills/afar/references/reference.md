# Afar Control Reference

Detailed CLI, wire protocol, key-name, action, and error-code reference for the
`afar` skill.

## 1. `afar-ctl` Command Summary

Global options (before subcommand):

- `--socket <PATH>`: Explicit control Unix socket path (overrides
  `AFAR_CONTROL_SOCKET` and directory discovery).

### Session, Config, Output, Shortcuts

- `afar-ctl hello`
- `afar-ctl state`
- `afar-ctl watch` (streams initial state snapshot plus JSON-lines
  `desktop.changed` events)
- `afar-ctl config check`
- `afar-ctl config reload`
- `afar-ctl config get --source file|runtime`
- `afar-ctl config apply --file <PATH> (--persist | --runtime)`
- `afar-ctl output scale --name <OUTPUT> --scale <F64>`
- `afar-ctl shortcuts check --trigger <CHORD>`
- `afar-ctl shortcuts listen --id <ID> --trigger <CHORD>`
- `afar-ctl [--target <wN|focused>] command <ACTION> [ARGS...]`

### Agent Spaces (`afar-ctl agent ...`)

- `create --name <NAME> [--width 1280] [--height 720] [--scale 1.0] [--lifetime manual|owner_connection] [--idle-timeout <SECS>]`
- `list`
- `state --space <sN>`
- `destroy --space <sN>`
- `spawn --space <sN> -- <PROGRAM> [ARGS...]`
- `screenshot --space <sN> --output <PATH> [--advance-frame]`
- `click --space <sN> --x <F64> --y <F64> [--button left|right|middle]`
- `motion --space <sN> --x <F64> --y <F64>`
- `scroll --space <sN> [--x <F64> --y <F64>] [--dx <F64>] [--dy <F64>] [--source wheel|finger|continuous]`
- `key --space <sN> --keycode <EVDEV_U32> [--state pressed|released]`
- `type --space <sN> --text <STRING>`
- `combo --space <sN> --keys <K1+K2+...>`
- `focus --space <sN> [--window <wN>]` (omit `--window` to clear focus)
- `preview --space <sN>`
- `observe --space <sN>`
- `takeover --space <sN> [--shared]`
- `detach [--space <sN>]`

## 2. Raw `afar-control` v1 Socket (`owner_connection` Pattern)

Use a persistent Unix stream connection to `$AFAR_CONTROL_SOCKET` (one UTF-8
JSON object per LF line, `v: 1`) when you want `"lifetime": "owner_connection"`
auto-cleanup on disconnect:

```json
{"v":1,"id":"c1","method":"agent.create","params":{"name":"ci","width":1280,"height":720,"lifetime":"owner_connection","idle_timeout_secs":300}}
{"v":1,"id":"c2","method":"agent.spawn","params":{"space":"s2","argv":["my-app","--flag"]}}
{"v":1,"id":"c3","method":"agent.state","params":{"space":"s2"}}
{"v":1,"id":"c4","method":"agent.input","params":{"space":"s2","event":{"type":"focus_window","window":"w1"}}}
{"v":1,"id":"c5","method":"agent.input","params":{"space":"s2","event":{"type":"text","text":"hello\n"}}}
{"v":1,"id":"c6","method":"agent.input","params":{"space":"s2","event":{"type":"key_combo","keys":["Ctrl","s"]}}}
{"v":1,"id":"c7","method":"agent.input","params":{"space":"s2","event":{"type":"pointer_scroll","x":100.0,"y":100.0,"dy":-15.0,"source":"wheel"}}}
{"v":1,"id":"c8","method":"agent.screenshot","params":{"space":"s2","path":"/tmp/s2.png","advance_frame":true}}
```

Limits: request frame <= 64 KiB, response/event frame <= 1 MiB, per-connection
ID matches `[A-Za-z0-9._:-]{1,64}` without duplicate object keys.

## 3. Supported `agent.input` Event Schemas

- `{"type": "pointer_motion", "x": f64, "y": f64}`
- `{"type": "pointer_button", "button": "left"|"right"|"middle"|u32, "state": "pressed"|"released"}`
- `{"type": "pointer_click", "x": f64, "y": f64, "button"?: "left"|"right"|"middle"|u32}`
- `{"type": "pointer_scroll", "x"?: f64, "y"?: f64, "dx"?: f64, "dy"?: f64, "source"?: "wheel"|"finger"|"continuous"}`
  (`x`/`y` must both be present or both omitted; `dx`/`dy` finite with at least
  one non-zero)
- `{"type": "key", "keycode": u32, "state": "pressed"|"released"}` (Linux evdev
  keycode)
- `{"type": "key_combo", "keys": [string, ...]}` (`1..=8` unique keys)
- `{"type": "text", "text": string}` (`1..=4096` UTF-8 bytes without `\0`; uses
  active `zwp_text_input_v3` if enabled, otherwise US-QWERTY ASCII `0x20..=0x7e`,
  `\n`, `\t`)
- `{"type": "focus_window", "window": "wN" | null}`

### Accepted `key_combo` Key Names (Case-Insensitive)

- **Modifiers**: `ctrl`/`control`/`lctrl`/`leftctrl`/`control_l` (29),
  `rctrl`/`rightctrl`/`control_r` (97),
  `shift`/`lshift`/`leftshift`/`shift_l` (42), `rshift`/`rightshift`/`shift_r` (54),
  `alt`/`lalt`/`leftalt`/`alt_l` (56), `ralt`/`rightalt`/`alt_r`/`altgr` (100),
  `super`/`meta`/`lsuper`/`leftsuper`/`super_l` (125),
  `rsuper`/`rightsuper`/`super_r` (126)
- **Navigation / Editing**: `esc`/`escape`, `enter`/`return`, `tab`, `space`,
  `backspace`, `delete`/`del`, `insert`/`ins`, `home`, `end`,
  `pageup`/`page_up`/`pgup`, `pagedown`/`page_down`/`pgdn`, `up`, `down`,
  `left`, `right`, `capslock`/`caps_lock`, `printscreen`/`print_screen`/`sysrq`
- **Function Keys**: `f1`..`f12`
- **Letters, Digits, Symbols**: `a`..`z`, `0`..`9`, `-`/`minus`, `=`/`equal`,
  `[`/`leftbrace`, `]`/`rightbrace`, `;`/`semicolon`, `'`/`apostrophe`,
  `` ` ``/`grave`, `\`/`backslash`, `,`/`comma`, `.`/`dot`/`period`, `/`/`slash`
- **Raw Fallback**: `evdev:<u32>` (for example `"evdev:142"`)

## 4. Interactive `command.execute` Actions (28)

- App & Session: `app.spawn`, `session.quit`
- Window: `window.focus`, `window.close`, `window.snap_picker`, `window.move`,
  `window.resize`, `window.set_minimized`, `window.set_mode`,
  `window.toggle_fullscreen`, `window.toggle_maximized`,
  `window.set_floating`, `window.toggle_floating`, `window.set_always_on_top`,
  `window.toggle_always_on_top`, `window.move_to_space`
- Focus & Spaces: `focus.direction`, `focus.cycle`, `space.switch`, `space.step`
- Layout: `layout.move`, `layout.join`, `layout.split`, `layout.set_tabbed`,
  `layout.toggle_tabbed`, `layout.toggle_full_width`, `layout.cycle_width`,
  `layout.center_column`

KDL config notes:
- `bind "<CHORD>" allow-when-locked=#true { app.spawn ...; }` allows `app.spawn` bindings while locked.
- `output "<NAME>"` accepts any unique non-empty combination of `mode "<W>x<H>[@<Hz>]"`, `position x=<i32> y=<i32>`, `transform "<normal|90|180|270|flipped|flipped-90|flipped-180|flipped-270>"`, and `scale <f64>`.

## 5. Error Codes

`invalid_request`, `unsupported_version`, `unknown_method`, `invalid_params`,
`not_found`, `unsupported_operation`, `stale_target`, `no_focused_window`,
`blocked_target`, `busy`, `not_presenter`, `duplicate_shortcut`,
`shortcut_conflict`, `takeover_active`, `launch_failed`, `locked`, `inactive`,
`no_output`, `invalid_config`, `superseded`, `resource_limit`, `internal_error`.
