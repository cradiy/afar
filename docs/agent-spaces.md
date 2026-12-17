# Agent Spaces

English | [简体中文](zh-CN/agent-spaces.md)

**Status**: Implemented (Control Protocol v1)

This document specifies Afar's Agent Space subsystem: headless, isolated virtual
Wayland workspaces operated by AI agents and automation clients without
disrupting the user's active interactive desktop session. It describes the
runtime architecture, isolation boundaries, human inspection and takeover
modes, space lifecycle and reclamation rules, and the `afar-control` wire
contract and `afar-ctl` interface as currently implemented.

---

## 1. Purpose and Design Goals

Traditional virtual workspaces share a single desktop seat, pointer, keyboard,
clipboard selection, and active-workspace focus, so automated GUI testing
steals focus, overwrites clipboards, or competes with human input.

Agent Spaces address this by giving each automation session its own virtual
output, Wayland seat, selection scope, and dedicated client socket while
allowing optional, bounded human inspection or takeover on demand:

1. **Zero focus and input interference**: Automated pointer, keyboard, and text
   input in an Agent Space never moves the desktop cursor, alters interactive
   keyboard focus, or overwrites the desktop clipboard.
2. **Scoped client visibility**: Processes spawned for an Agent Space connect to
   a dedicated Wayland socket whose global registry filters seats and outputs to
   that space alone.
3. **Human inspection without interruption**: Humans can inspect an Agent Space
   as a live desktop picture-in-picture overlay (`preview`), a read-only
   full-screen view (`observe`), or a shared/exclusive interactive takeover
   (`takeover`), and detach back at any time.
4. **Explicit resource reclamation**: Agent Spaces are reclaimed automatically
   on owner control-connection disconnect or unviewed idle timeout, or removed
   explicitly through `agent.destroy`.

---

## 2. Space Pools and Runtime Architecture

Afar partitions spaces into two pools managed by `afar-core`:

- **Interactive Spaces**: Slotted user workspaces (`SpaceKind::Interactive`)
  displayed on physical or nested host outputs and controlled through desktop
  shortcuts (`space.switch`, `space.step`, `window.move_to_space`).
- **Agent Spaces**: Headless virtual workspaces (`SpaceKind::Agent`) allocated
  outside interactive slot navigation and omitted from interactive
  `state.get.windows` listings.

```mermaid
flowchart TB
    Desktop["Interactive Desktop Session<br/>Host Outputs + Desktop wl_seat + Desktop Clipboard"]
    Ctrl["afar-control Socket (JSON Lines v: 1)<br/>agent.* / state.get / desktop.changed"]
    Agent["Agent Space Runtime (sN)<br/>Virtual Output + Isolated wl_seat + agent-N.sock"]
    View["Human View Overlay<br/>detached / preview / observe / takeover"]

    Ctrl -->|"create, destroy, spawn, input, screenshot, view"| Agent
    Desktop <-->|"isolated selection, seat, and window focus"| Agent
    Agent -->|"offscreen render / PNG export"| Ctrl
    Agent -->|"compositor scene element"| View
    View -->|"preview PiP or full-screen"| Desktop
```

Each active Agent Space owns an `AgentRuntime` containing:

- A dedicated `Output` (`OutputConfiguration` defaulting to `1280x720`, scale
  `1.0`, `60 Hz`) and per-space filtered `OutputGlobal`.
- A dedicated `Seat` named `afar-agent-seat-<space_id>` with its own
  `PointerHandle`, `KeyboardHandle`, `TextInputHandle`
  (`set_compositor_input_method(true)`), and clipboard/primary selection focus.
- A dedicated Unix domain Wayland socket (`agent-<space_id>.sock` under the
  runtime socket directory) registered on the Wayland server loop.
- Client membership, tracked `focused_window`, `InputSerials`, lifetime policy,
  and activity timestamp.

---

## 3. Isolation Model

Client isolation between Interactive Spaces and Agent Spaces is enforced at the
compositor protocol and policy boundaries:

| Resource | Interactive Spaces | Agent Space `sN` |
| --- | --- | --- |
| Wayland socket | Primary compositor `WAYLAND_DISPLAY` | Dedicated `agent-<id>.sock` |
| `wl_output` globals | Host/desktop outputs only | Virtual output for `sN` only |
| `wl_seat` global | Desktop seat | `afar-agent-seat-<id>` only |
| Clipboard & primary selection | Shared across desktop clients | Restricted to clients in `sN`; desktop selection checks reject non-matching space |
| Keyboard & pointer focus | Driven by physical input & interactive policy | Driven by `agent.input` or explicit `takeover` routing |
| Text input (`zwp_text_input_v3`) | Desktop IME routing | Compositor-backed per-seat delivery on `afar-agent-seat-<id>` |
| `state.get.windows` | Interactive windows only | Excluded (queried via `agent.state`) |

When an Agent Space socket accepts a connection, `ClientState` tags that client
with the owning `SpaceId`. Newly mapped windows from that client are placed on
the Agent Space automatically. Desktop clipboard selection validation refuses
agent clients, and agent selection validation verifies that the requestor client
belongs to the same Agent Space and holds a matching seat focus serial.

---

## 4. Human View Modes and Takeover Semantics

Humans can view or control an Agent Space from the desktop session through
`agent.view` or `afar-ctl agent`. At most one Agent Space is viewed at a time.

| Mode | Display Behavior | Physical Human Input | `agent.input` Allowed |
| --- | --- | --- | --- |
| `detached` | Normal interactive desktop | Desktop session | Yes |
| `preview` | Picture-in-picture overlay in `work_area` (or custom `viewport` / `host_window`) | Desktop session (header buttons handle clicks) | Yes |
| `observe` | Non-fullscreen floating stage in `work_area` with dimmed backdrop (or custom `viewport` / `host_window`) | Blocked from Agent Space; desktop, shell layers, `Escape`, outside-click, and header buttons remain usable | Yes |
| `takeover` (`exclusive: true`, default) | Non-fullscreen floating stage in `work_area` (or custom `viewport` / `host_window`) | Pointer inside unoccluded `content_rect` and keyboard (when not blocked by exclusive overlay or another focused window) route to the Agent Space seat | No (`takeover_active`) |
| `takeover` (`exclusive: false`, CLI `--shared`) | Non-fullscreen floating stage in `work_area` (or custom `viewport` / `host_window`) | Pointer inside unoccluded `content_rect` and keyboard route to the Agent Space seat | Yes |

View transitions follow these rules:

- Switching interactive spaces (`space.switch` / `space.step`) clears
  `observe` and `takeover` views back to `detached`, while preserving
  `preview` PiP overlays across workspace switches.
- Pressing `Super+Shift+Escape` detaches any active `agent_view` (including
  `preview`, `observe`, and `takeover`) without stealing `agent.input`
  automation after detach. In `observe`, pressing `Escape` (when focused on the
  stage/host without an exclusive layer surface above) or clicking outside the
  built-in stage also detaches back to `detached`.
- Built-in chrome (`chrome: true`, default when neither `viewport` nor
  `host_window` is provided) renders a header bar with mode indicator, exit
  shortcut hint, a clickable `Observe`/`Takeover` toggle button, and a `×` close
  button.
- External shell integration (`chrome: false` with `viewport` and/or
  `host_window`) renders unhosted views above desktop windows and below `top` /
  `overlay` layer surfaces so shell panels remain visible and clickable; when
  `host_window` is set, content renders inside the host `xdg-shell` window's
  client area and follows its stacking, geometry, and motion. Closing a
  `host_window` detaches `agent_view`; if the control connection owning a
  hosted `viewport` / `host_window` / `chrome: false` view disconnects, Afar
  automatically clears hosting and falls back to built-in `chrome: true`.
- `session_locked` blocks setting a non-detached view (`locked`) and suppresses
  agent input injection. While unlocked, headless Agent Space focus and
  `agent.input` continue operating even if the host desktop VT is paused
  (`active: false`).

---

## 5. Lifecycle, Idle Reclamation, and Teardown

Each Agent Space has a lifetime policy configured at creation time:

- `manual`: Remains alive until destroyed explicitly via `agent.destroy` or
  idle reclamation (if `idle_timeout_secs` is configured).
- `owner_connection`: Bound to the creating `afar-control` connection ID. When
  that control connection closes, the space is retired during compositor
  reclamation.

Optional idle reclamation (`idle_timeout_secs >= 1`):

- Activity timestamps update on Agent Space creation, input injection, focus
  changes, socket connects, and screenshot capture.
- An Agent Space expires when `now - last_activity >= idle_timeout_secs`,
  **provided**:
  - it currently has zero mapped windows, **and**
  - it is not currently attached to a human `agent_view`.

When `destroy_agent_space` runs (via `agent.destroy`, owner disconnect, or idle
expiration):

1. Any active view referencing the space detaches (`agent_view` resets to
   `None`).
2. The bound Wayland listener registration is removed and `agent-<id>.sock` is
   unlinked.
3. The per-space `wl_output` and `wl_seat` globals are retired and disabled, and
   seat selection, keyboard, text-input, and pointer focus are cleared.
4. Any desktop-owned window previously placed in the Agent Space is moved back
   to the active interactive space; agent-socket clients are disconnected and
   retired.
5. Remaining windows owned solely by agent clients are closed/removed and the
   space entry is deleted.

---

## 6. Control Protocol Specification (`v: 1`)

Agent Space control runs over the existing line-delimited JSON `afar-control`
protocol (`protocol: 1` advertised by `hello`).

### 6.1 Discovery and State Extensions

- Top-level `afar-control` v1 methods added for Agent Spaces:
  `agent.create`, `agent.list`, `agent.state`, `agent.destroy`, `agent.spawn`,
  `agent.input`, `agent.screenshot`, `agent.clipboard.get`, `agent.clipboard.set`,
  `agent.window`, `agent.resize`, `agent.view`.
- `hello.actions` advertises interactive workspace actions under
  `command.execute`: `space.switch`, `space.step`, and `window.move_to_space`.
- `state.get` includes:
  - `active_space`: active interactive space handle string (`"s1"`, ...)
  - `agent_view`: active view object (`{ "space", "mode", "exclusive", "chrome", "viewport", "host_window", "content_rect" }`) or
    `null`
  - `spaces`: array of `{ "id", "kind" ("interactive"|"agent"), "name", "slot", "active", "window_count" }`
  - `windows`: interactive windows only, each carrying `"space"`.
- `desktop.changed` emits `spaces.changed` when space inventory, active space,
  or `agent_view` changes.

### 6.2 Space Management Methods

#### `agent.create`

Request params:

| Field | Type | Required | Constraints / Default |
| --- | --- | --- | --- |
| `name` | string | Yes | `1..=128` bytes, no NUL |
| `width` | integer | No | `64..=7680` (default `1280`) |
| `height` | integer | No | `64..=7680` (default `720`) |
| `scale` | number | No | Finite float in `0.5..=4.0` (default `1.0`) |
| `refresh_millihertz` | integer | No | Virtual refresh rate in `1000..=1000000` mHz (`1..=1000` Hz, default `60000`) |
| `lifetime` | string | No | `"manual"` (default) or `"owner_connection"` |
| `idle_timeout_secs` | integer \| null | No | `>= 1`, or `null` (default `null`) |

Result (`agent_space_record`):

```json
{
  "id": "s2",
  "name": "ci",
  "socket": "<runtime-dir>/afar-<session>/agent-2.sock",
  "width": 1280,
  "height": 720,
  "scale": 1.0,
  "refresh_millihertz": 60000,
  "window_count": 0,
  "lifetime": "manual",
  "idle_timeout_secs": null,
  "view_mode": "detached",
  "exclusive": false
}
```

#### `agent.list`

- Request params: `{}` (empty object).
- Result: `{ "spaces": [<agent_space_record>, ...] }`.

#### `agent.state`

- Request params: `{ "space": "<handle>" }`.
- Result: `{ "space": <agent_space_record>, "focused_window": <handle|null>, "windows": [<window_record>, ...], "pointer": { "x": <f64>, "y": <f64>, "popup_grab": <bool> }, "popups": [{ "parent_window": <handle>, "geometry": { "x": <i32>, "y": <i32>, "width": <i32>, "height": <i32> }, "mapped": <bool> }, ...] }`.

#### `agent.destroy`

- Request params: `{ "space": "<handle>" }`.
- Result: `{ "destroyed": true|false }`.

#### `agent.spawn`

- Request params: `{ "space": "<handle>", "argv": [<string>, ...] }` (literal
  argument vector without shell expansion; empty executables or NUL bytes are
  rejected with `invalid_params`).
- Runs on Afar's asynchronous launch worker with an isolated environment: sets
  `WAYLAND_DISPLAY` to the Agent Space's socket path, `XDG_SESSION_TYPE=wayland`,
  `XDG_CURRENT_DESKTOP=Afar`, `XDG_SESSION_DESKTOP=afar`, and removes
  `WAYLAND_SOCKET`, `AFAR_CONTROL_SOCKET`, `DISPLAY`, and `XAUTHORITY` so the
  spawned process cannot reach the desktop Wayland display, desktop control
  socket, or XWayland server.
- Result: `{ "outcome": "accepted", "revision": "<counter>" }`.

### 6.3 Input Injection (`agent.input`)

Request params: `{ "space": "<handle>", "event": <event_object> }`.

Result on dispatch: `{ "applied": <bool>, "focused_window": <handle|null> }`.

If human exclusive takeover is active on `space`, `agent.input` fails with
error code `takeover_active`.

Supported `event.type` variants:

1. **`pointer_motion`**:
   `{ "type": "pointer_motion", "x": <f64>, "y": <f64>, "window"?: <handle|null> }`
   Clamps logical `(x, y)` (offset by `window`'s top-left corner when `"window"` is specified) into the virtual output bounds and updates pointer
   focus/motion.
2. **`pointer_button`**:
   `{ "type": "pointer_button", "button": "left"|"right"|"middle"|<u32>, "state": "pressed"|"released" }`
3. **`pointer_click`**:
   `{ "type": "pointer_click", "x": <f64>, "y": <f64>, "button"?: "left"|"right"|"middle"|<u32>, "count"?: <1..=3>, "window"?: <handle|null> }`
   Moves to `(x, y)` (window-relative when `"window"` is given), focuses any mapped hit window on press, and emits `count`
   (default `1`) press + release pairs for `button` (default `"left"`).
4. **`pointer_drag`**:
   `{ "type": "pointer_drag", "from_x": <f64>, "from_y": <f64>, "to_x": <f64>, "to_y": <f64>, "button"?: "left"|"right"|"middle"|<u32>, "steps"?: <1..=64>, "window"?: <handle|null> }`
   Moves to `(from_x, from_y)` (window-relative when `"window"` is given), presses `button` (default `"left"`), emits
   `steps` (default `8`) linearly interpolated motion events to `(to_x, to_y)`,
   and releases `button`.
5. **`pointer_scroll`**:
   `{ "type": "pointer_scroll", "x"?: <f64>, "y"?: <f64>, "dx"?: <f64>, "dy"?: <f64>, "source"?: "wheel"|"finger"|"continuous", "window"?: <handle|null> }`
   - `x` and `y` must either both be present (finite `f64`) or both be omitted (both are required when `"window"` is given).
   - `dx` and `dy` default to `0.0` (must be finite); at least one must be
     non-zero.
   - `source` defaults to `"wheel"`. When `"wheel"`, discrete `v120` values are
     computed as `(delta * 8.0).round()` alongside continuous axis values.
6. **`key`**:
   `{ "type": "key", "keycode": <u32>, "state": "pressed"|"released" }`
   `keycode` is a Linux evdev keycode (`xkb = evdev + 8`).
7. **`key_combo`**:
   `{ "type": "key_combo", "keys": [<key_name>, ...] }`
   - `keys`: `1..=8` unique key names (case-insensitive) or `"evdev:<u32>"`.
   - Supported named keys include modifiers (`ctrl`/`lctrl`/`rctrl`,
     `shift`/`lshift`/`rshift`, `alt`/`lalt`/`ralt`/`altgr`,
     `super`/`meta`/`lsuper`/`rsuper`), navigation/editing (`esc`/`escape`,
     `enter`/`return`, `tab`, `space`, `backspace`, `delete`/`del`,
     `insert`/`ins`, `home`, `end`, `pageup`/`pgup`, `pagedown`/`pgdn`, `up`,
     `down`, `left`, `right`, `capslock`, `printscreen`), function keys
     (`f1`..`f12`), single ASCII letters `a`..`z`, digits `0`..`9`, and US-QWERTY
     punctuation symbols/names (`minus`, `equal`, `leftbrace`, `rightbrace`,
     `semicolon`, `apostrophe`, `grave`, `backslash`, `comma`, `period`,
     `slash`).
   - Presses keys in array order and releases them in reverse order.
8. **`text`**:
   `{ "type": "text", "text": "<utf8>" }`
   - `text`: `1..=4096` UTF-8 bytes without NUL (`\0`).
   - Requires a live focused window on the Agent Space (`no_focused_window` if
     unfocused).
   - **Delivery strategy**:
     - When the focused window has an active `zwp_text_input_v3` enabled on
       the Agent Space seat, delivers the full UTF-8 string (including non-ASCII
       text) via `commit_string` + `done`.
     - Otherwise falls back to US-QWERTY keyboard events for printable ASCII
       (`0x20..=0x7e`), `'\n'` (Enter, with `\r\n` / `\r` normalized), and `'\t'` (Tab). If any character
       cannot map to US-QWERTY without active `zwp_text_input_v3`, the request
       fails with `unsupported_operation` before emitting any partial
       keystrokes.
9. **`focus_window`**:
   `{ "type": "focus_window", "window": <handle|null> }`
   Updates window activation, keyboard focus, data-device/primary-selection
   focus, and `zwp_text_input_v3` enter/leave state on the Agent Space seat.
10. **`batch`**:
    `{ "type": "batch", "events": [<event_object>, ...], "stop_on_error"?: <bool> }`
    Executes `1..=32` sequential `agent.input` events (excluding nested `batch`)
    and includes `"completed": <usize>` alongside `"applied"` and
    `"focused_window"` in the reply. When `stop_on_error` is `true` (default),
    fails immediately on the first sub-event error; when `false`, continues
    and reports `"applied": false` if any step failed.

### 6.4 Offscreen Capture (`agent.screenshot`)

Request params:

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `space` | string | Yes | Agent Space handle |
| `path` | string | Yes | Non-empty path without NUL where a PNG file is written |
| `advance_frame` | boolean | No | Sends pending frame callbacks on the space before rendering (default `false`) |
| `window` | string | No | Target window handle (`"<wN>"`) mapped inside `space` (mutually exclusive with `region`) |
| `region` | object | No | Logical capture rect `{ "x": i32, "y": i32, "width": 1..=7680, "height": 1..=7680 }` clamped to virtual output bounds (mutually exclusive with `window`) |

Rendering and frame-pacing behavior:

- When a GPU renderer is attached (both nested GLES and connected DRM/GBM
  sessions), `agent.screenshot` imports pending DMA-BUFs (including multi-plane
  buffers) and renders offscreen on the GPU before reading pixels back for PNG
  encoding. Without an attached GPU device, it falls back to Pixman.
- Active Agent Spaces automatically pace pending client frame callbacks at the
  space's configured virtual refresh rate (`refresh_millihertz`, default 60 Hz)
  using fixed-phase scheduling so animations and post-input redraws keep
  advancing without cumulative timer drift. When pending callbacks exist,
  `advance_frame` is `#true`, or input arrived just before the capture,
  `agent.screenshot` pushes frame callbacks immediately and waits briefly
  (non-blocking, up to 150 ms) for the client's next committed frame before
  rendering.

Result: `{ "space": "<handle>", "path": "<path>", "width": <i32>, "height": <i32>, "bytes": <usize> }`.

### 6.5 Isolated Clipboard (`agent.clipboard.set` / `agent.clipboard.get`)

Clipboard operations target only the dedicated `wl_seat` of the given Agent Space and never read or overwrite the interactive desktop clipboard:

- **`agent.clipboard.set`**:
  - Request params: `{ "space": "<handle>", "text": "<utf8>", "mime"?: "<string>" }`.
    - `text`: UTF-8 string up to `49152` bytes without NUL (`\0`).
    - `mime`: optional non-empty MIME type up to `128` bytes without whitespace or NUL; defaults to `"text/plain;charset=utf-8"` (when using the default, `"text/plain"` is also offered alongside `"text/plain;charset=utf-8"`).
  - Rejected with `takeover_active` while exclusive human takeover is active on `space`.
  - Result: `{ "space": "<handle>", "mime": "<string>", "bytes": <usize> }`.
- **`agent.clipboard.get`**:
  - Request params: `{ "space": "<handle>", "mime"?: "<string>" }`. When `mime` is omitted, Afar prefers `"text/plain;charset=utf-8"` and falls back to `"text/plain"`.
  - Result: `{ "space": "<handle>", "mime": <string|null>, "text": <utf8|null>, "available_mimes": ["..."] }`.
  - When no selection exists or no offered MIME matches, returns `"mime": null` and `"text": null` along with `available_mimes`.
  - Client selections exceeding `262144` bytes return `resource_limit`; non-UTF-8 payloads return `unsupported_operation`.

### 6.6 Window Control & Output Resize (`agent.window` / `agent.resize`)

- **`agent.window`**:
  - Request params:
    - `{ "space": "<handle>", "window": "<window_handle>", "action": "close" }`
    - `{ "space": "<handle>", "window": "<window_handle>", "action": "move", "x": <i32>, "y": <i32> }`
    - `{ "space": "<handle>", "window": "<window_handle>", "action": "resize", "width": <1..=7680>, "height": <1..=7680> }`
    - `{ "space": "<handle>", "window": "<window_handle>", "action": "set_mode", "mode": "normal"|"maximized"|"fullscreen" }`
  - Target `window` must be currently mapped inside `space` (`not_found` otherwise). Rejected with `takeover_active` during exclusive takeover. `move`/`resize` require `normal` window mode (`unsupported_operation` otherwise).
  - Result: `{ "space": "<handle>", "window": "<window_handle>", "applied": <bool> }`.
- **`agent.resize`**:
  - Request params: `{ "space": "<handle>", "width": <64..=7680>, "height": <64..=7680>, "scale"?: <0.5..=4.0>, "refresh_millihertz"?: <1000..=1000000> }`.
  - Updates the Agent Space virtual `wl_output` resolution, scale, and optional refresh rate, refreshes surface scale preferences, and reconfigures maximized/fullscreen windows in `space` to match the new output bounds.
  - Result: updated `<agent_space_record>`.

### 6.7 View Control (`agent.view`)

Request params:

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `mode` | string | Yes | `"detached"`, `"preview"`, `"observe"`, or `"takeover"` |
| `space` | string \| null | For non-detached | Agent Space handle |
| `exclusive` | boolean | No | Used by `"takeover"`, default `true` |
| `viewport` | object \| null | No | Custom viewport `{ "x": f64, "y": f64, "width": f64 (>= 64), "height": f64 (>= 64), "output"?: string \| null, "radius"?: 0..=32 }`; output-relative when unhosted or window-local when `host_window` is set |
| `chrome` | boolean \| null | No | Show Afar's built-in header/border chrome; defaults to `true` when neither `viewport` nor `host_window` is provided, and `false` otherwise |
| `host_window` | string \| null | No | Interactive desktop window handle (`"w<N>"`) hosting the Agent Space view |

Result:

```json
{
  "space": "<handle|null>",
  "mode": "<mode>",
  "exclusive": false,
  "chrome": true,
  "viewport": { "x": 0.0, "y": 0.0, "width": 1280.0, "height": 720.0, "output": "DP-1", "radius": 12 },
  "host_window": "w1",
  "content_rect": { "x": 0.0, "y": 0.0, "width": 1280.0, "height": 720.0, "output": "DP-1" }
}
```

### 6.8 Event-Driven Wait (`agent.wait`)

Request params:

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `space` | string | Yes | Agent Space handle |
| `condition` | string | Yes | `"window_mapped"`, `"window_closed"`, `"window_title"`, or `"frame_commit"` |
| `window` | string \| null | No | Filter target window handle (`"w<N>"`); disallowed for `"frame_commit"` |
| `app_id` | string \| null | No | Glob filter (`*`) matched against `window.app_id()`; disallowed for `"frame_commit"` |
| `title` | string \| null | For `"window_title"` | Glob filter (`*`) matched against `window.title()`; disallowed for `"frame_commit"` |
| `timeout_ms` | integer | No | Timeout in `1..=30000` milliseconds (default `5000`) |

Result when satisfied:

```json
{
  "space": "<handle>",
  "satisfied": true,
  "elapsed_ms": 12,
  "commit_generation": 4,
  "window": { "...": "matched window_record (omitted for window_closed / frame_commit)" },
  "windows": [{ "...": "window_record (omitted for frame_commit)" }]
}
```

If `timeout_ms` expires before the condition holds, `agent.wait` fails with error code `timeout`. If the waited Agent Space is destroyed while pending, it fails with `not_found`.

### 6.9 Error Codes

Agent Space handlers report structured `afar-control` error codes:

- `invalid_params`: malformed arguments, out-of-range dimensions/scale, unknown
  fields, duplicate/unknown keys in `key_combo`, invalid `pointer_scroll`
  axes/pairing.
- `not_found`: unknown/non-agent space handle or target window not mapped in
  the Agent Space.
- `timeout`: `agent.wait` expired before its condition became true.
- `takeover_active`: `agent.input` rejected while human exclusive takeover is
  active.
- `no_focused_window`: `agent.input` (`type: "text"`) called with no live
  focused window in the Agent Space.
- `unsupported_operation`: `agent.input` (`type: "text"`) contains non-ASCII or
  unmappable characters and the focused surface has no active `zwp_text_input_v3`.
- `locked`: compositor session is locked (or `inactive` when the host desktop seat is inactive for desktop operations).
- `launch_failed`: subprocess spawning failed for `agent.spawn`.
- `resource_limit`: the application launch worker or pending-wait queue is full.
- `internal_error`: socket bind failure or PNG encode/write failure.

---

## 7. `afar-ctl` CLI Reference

`afar-ctl agent <subcommand>` wraps all Agent Space RPC methods:

- `afar-ctl agent create --name <NAME> [--width 1280] [--height 720] [--scale 1.0] [--refresh-hz <HZ>] [--lifetime manual|owner_connection] [--idle-timeout <SECS>]`
- `afar-ctl agent list`
- `afar-ctl agent state --space <HANDLE>`
- `afar-ctl agent destroy --space <HANDLE>`
- `afar-ctl agent spawn --space <HANDLE> -- <PROGRAM> [ARGS...]`
- `afar-ctl agent screenshot --space <HANDLE> --output <PATH> [--advance-frame] [--window <WINDOW_HANDLE> | --region <X,Y,W,H>]`
- `afar-ctl agent click --space <HANDLE> [--window <WINDOW_HANDLE>] --x <X> --y <Y> [--button left|right|middle] [--count 1..=3]`
- `afar-ctl agent drag --space <HANDLE> [--window <WINDOW_HANDLE>] --from-x <X> --from-y <Y> --to-x <X> --to-y <Y> [--button left|right|middle] [--steps 8]`
- `afar-ctl agent motion --space <HANDLE> [--window <WINDOW_HANDLE>] --x <X> --y <Y>`
- `afar-ctl agent key --space <HANDLE> --keycode <EVDEV> [--state pressed|released]`
- `afar-ctl agent type --space <HANDLE> --text <STRING>`
- `afar-ctl agent combo --space <HANDLE> --keys Ctrl+Shift+t`
- `afar-ctl agent scroll --space <HANDLE> [--window <WINDOW_HANDLE> --x <X> --y <Y>] [--dx <DX>] [--dy <DY>] [--source wheel|finger|continuous]`
- `afar-ctl agent batch --space <HANDLE> (--events-json <JSON_ARRAY> | --stdin) [--continue-on-error]`
- `afar-ctl agent wait --space <HANDLE> --condition window_mapped|window_closed|window_title|frame_commit [--window <WINDOW_HANDLE>] [--app-id <GLOB>] [--title <GLOB>] [--timeout-ms 5000]`
- `afar-ctl agent focus --space <HANDLE> [--window <WINDOW_HANDLE>]`
- `afar-ctl agent clipboard get --space <HANDLE> [--mime <MIME>]`
- `afar-ctl agent clipboard set --space <HANDLE> (--text <STRING> | --stdin) [--mime <MIME>]`
- `afar-ctl agent window close|move|resize|mode --space <HANDLE> --window <WINDOW_HANDLE> ...`
- `afar-ctl agent resize --space <HANDLE> --width <WIDTH> --height <HEIGHT> [--scale <SCALE>] [--refresh-hz <HZ>]`
- `afar-ctl agent preview --space <HANDLE>`
- `afar-ctl agent observe --space <HANDLE>`
- `afar-ctl agent takeover --space <HANDLE> [--shared]`
- `afar-ctl agent detach [--space <HANDLE>]`

Interactive multi-workspace commands via `afar-ctl command`:

- `afar-ctl command space.switch --slot <N>`
- `afar-ctl command space.step --direction prev|next`
- `afar-ctl --target <WINDOW_HANDLE> command window.move_to_space --slot <N>`

---

## 8. Verification Scope and Open Boundaries

- Verified in unit and compositor-in-process test suites:
  - Per-space socket, `wl_output`, `wl_seat`, clipboard/primary-selection, and
    `zwp_text_input_v3` isolation against desktop clients.
  - Offscreen rendering (`render_agent_space_elements`), PNG export,
    `agent_view` scene rendering (`preview`, `observe`, `takeover`), physical
    input rerouting during takeover, and `Super+Shift+Escape` detach.
  - `owner_connection` disconnect cleanup, unviewed empty `idle_timeout_secs`
    expiration, and view-protected non-expiration.
  - `afar-control` RPC validation and `afar-ctl` argument parsing for all
    Agent Space and interactive workspace commands.
- Open design topics explicitly out of current scope:
  - Nested sub-spaces, persisted session restoration across compositor
    restarts, dynamic multi-agent arbitration locks, and XWayland per-Agent-Space
    isolation.
