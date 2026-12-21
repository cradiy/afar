# Configuration, Control, and Layouts

English | [简体中文](zh-CN/configuration-control-layouts.md)

## Status and scope

This specification documents Afar's configuration schema, local `afar-control`
v1 protocol, `afar-ctl` CLI, built-in layout strategies, and unresolved extension
proposals.

- **Implemented**: KDL 2 configuration with atomic hot reload, the
  `afar-control` v1 Unix-socket contract and `afar-ctl` CLI (including runtime
  configuration, output configuration and scaling, global shortcuts,
  switcher/shell integration, 31 `command.execute` actions, and Agent Space
  control), and three built-in in-process layout strategies (`scrolling`,
  `master-stack`, and `floating`).
- **Proposed (Not Yet Implemented)**: Session unlocking/authentication RPCs and
  language-neutral out-of-process plugin providers. Those sections describe
  intended requirements and do not authorize an external protocol or runtime
  interface without separate confirmation.

This specification follows the ownership and approval rules in
[architecture.md](architecture.md), [constraints.md](constraints.md), and
[AGENTS.md](../AGENTS.md). Space isolation and Agent Space RPC details are
specified separately in [agent-spaces.md](agent-spaces.md).

## Ownership and command flow

The compositor event loop remains the sole writer of desktop state. File readers,
control connections, and external plugins submit prepared input or proposals.
They do not mutate windows or publish independent authoritative desktop models.

| Component | Responsibility |
| --- | --- |
| Configuration owner | Select the file, prepare complete candidates, retain the active snapshot and configuration revision |
| Input bindings | Match keyboard/pointer bindings, preserve input ownership, and produce typed commands |
| Command dispatcher | Resolve targets, check authority and operation conditions, and report outcomes |
| Layout strategy | Maintain arrangement state and propose placement, navigation, and viewport changes |
| Core | Own window lifetimes, mapping, membership, focus, grabs, protocol state, and accepted scene geometry |
| Control transport | Frame and validate messages, establish connection authority, and deliver bounded observations |

Keyboard bindings, CLI requests, and future shell controls reach the same command
dispatcher. Layout-dependent commands are interpreted through the selected
strategy. Continuous pointer motion retains a direct typed path; it does not
perform string parsing, registry lookup, or an IPC roundtrip for every event.

Configuration and transport parsing stay outside `afar-core`. Begin with focused
modules in the existing workspace. Introduce a shared control crate when the
server and `afar-ctl` need its message types and client implementation. Do not
create empty layout, plugin, or service crates ahead of their first consumer.

## KDL configuration

### File selection and syntax

Use KDL 2 syntax as defined by the [KDL specification](https://kdl.dev/spec/).
The default file is `$XDG_CONFIG_HOME/afar/config.kdl`, falling back to
`$HOME/.config/afar/config.kdl` when `XDG_CONFIG_HOME` is unset. `--config`
selects an explicit file. Relative explicit paths resolve against the startup
working directory and retain that resolved location for reload.

A missing default file uses built-in defaults. A missing explicit file, unreadable
file, or invalid existing file fails startup with an actionable error. An empty
valid document uses defaults. Diagnostics identify the path, node/property, and
source location where available.

Select a parser with KDL 2 support and review its resolved dependency licenses
before adding it. Use one supported grammar; do not introduce alternate parser
paths or migrations for development configurations.

### Schema and top-level sections

The default built-in configuration (`afar --print-default-config`) defaults to
`"scrolling"` layout and defines bindings, keyboard repeat/operation steps,
pointer/touchpad behavior, window appearance, and switcher settings. The KDL
validator accepts these top-level sections:

- **Repeatable entries**:
  - `include "<PATH>" [optional=#true]`: Modular configuration inclusion.
    Relative paths resolve from the including file's directory; nested includes
    are bounded (depth 16, 64 files) with cycle detection and exact file/line
    error reporting. Included files (including missing `optional=#true` targets)
    are automatically watched for atomic hot reload.
  - `output "<NAME>" { enabled #true|#false; mode "<W>x<H>[@<Hz>]"; position x=<i32> y=<i32>; transform "<name>"; scale <f64>; vrr #false|#true|"on-demand"; allow-tearing #true|#false; }`:
    Per-output display configuration (any unique subset of `enabled`, `mode`,
    `position`, `transform`, `scale`, `vrr`, and `allow-tearing`, with at least
    one setting; `enabled #false` parks and turns off the named KMS head on
    attach or hot reload while preserving runtime `zwlr_output_management_v1`
    toggles across unrelated reloads; transforms: `normal`, `90`, `180`, `270`,
    `flipped`, `flipped-90`, `flipped-180`, `flipped-270`; `vrr` accepts `#false`/`"off"`, `#true`/`"on"`,
    or `"on-demand"` to enable adaptive sync only while a foreground fullscreen
    window occupies that output; `allow-tearing` defaults to `#true` so clients
    explicitly opting in via `wp_tearing_control_v1` can use asynchronous page
    flips when VRR is inactive). `config.get --source runtime` exports
    per-output scales and preserves `output-defaults`, `enabled`, `mode`,
    `position`, `transform`, `vrr`, and `allow-tearing`.
  - `spawn-at-startup "<EXECUTABLE>" ["<ARG>"...]`: Literal startup argument
    vectors launched once after session output readiness.
- **Singleton sections**:
  - `gpu { mode "hybrid"|"integrated"|"discrete"; render-device "<PATH>"; offload "<PATTERN>"...; }`:
    Controls primary render GPU selection and PRIME offload policy. `"hybrid"`
    (default) keeps compositor rendering on the integrated/display GPU so a
    discrete GPU can sleep (RTD3) while automatically injecting PRIME offload
    environment variables (`__NV_PRIME_RENDER_OFFLOAD` / `__GLX_VENDOR_LIBRARY_NAME`
    / `__VK_LAYER_NV_optimus` on NVIDIA or `DRI_PRIME` on Mesa discrete GPUs) for
    applications matching any `offload` glob pattern. `"integrated"` keeps
    rendering on the integrated GPU and disables automatic PRIME offload
    (clearing inherited PRIME variables). `"discrete"` selects the discrete GPU
    as the compositor's primary GLES renderer and Wayland `zwp_linux_dmabuf_feedback_v1`
    `main_device`, transferring composed frames across GPUs to the KMS scanout
    card when display connectors live on another card. Optional `render-device`
    explicitly overrides the render node path; startup CLI flags `--gpu-mode`
    and `--render-device` override the startup selection without editing KDL.
  - `output-defaults { scale <f64>; transform "<name>"; vrr #false|#true|"on-demand"; allow-tearing #true|#false; }`:
    At least one of `scale`, `transform`, `vrr`, and `allow-tearing`. Each
    desktop output, including newly attached outputs, inherits these settings
    unless its named `output` entry specifies that field. A change to an
    output's effective configured scale replaces its temporary runtime scale. An
    unchanged effective scale preserves it.
  - `animations`: `enabled` (`bool`), `speed` (`f64`), `dock` (`"genie"` |
    `"scale"` | `"card"` | `"suck"` | `"fold"` | `"vortex"`, default `"genie"`,
    shared by Dock launch, minimize, and restore animations with automatic
    `Bottom` / `Top` / `Left` / `Right` dock edge adaptation).
  - `appearance`: `corner-radius`, `color-scheme` (`"default"` | `"dark"` |
    `"light"`, optional; defaults from `titlebar.theme` and feeds
    `org.freedesktop.impl.portal.Settings`), `accent-color` (`"#RRGGBB"`,
    optional; defaults from `focus-ring.color`), `contrast` (`"normal"` |
    `"high"`, default `"normal"`), `inactive-dim` (`0.0..=1.0`, optional dark
    scrim over unfocused normal windows, default `0.0`), `focus-ring` (`width`,
    `color`, optional `inactive-color`), `shadow` (`enabled`, `radius`,
    `unfocused-radius`, `spread`, `offset-x`, `offset-y`, `color`,
    `unfocused-color`, `floating-only`), `titlebar` (`enabled`, `height`,
    `theme`, `buttons-side`, `buttons`, `button-style`, `title-align`,
    `show-icon`).
  - `bindings`: `bind "<CHORD>" [allow-when-locked=#true] { <action> ...; }`
    and `unbind "<CHORD>"`. `allow-when-locked=#true` is restricted to
    `app.spawn` commands; KDL bindings also accept `session.quit` for graceful
    compositor shutdown when unlocked, `window.toggle_sticky` /
    `window.set_sticky <bool>` for cross-space floating windows,
    `scratchpad.toggle ["<name>"]` / `window.toggle_scratchpad ["<name>"]`
    (defaulting to `"default"`) for overlay scratchpads, `window.center` to
    center a floating normal window inside its output work area, and
    `focus.output direction="left"|"right"|"up"|"down" | name="<OUTPUT>"` /
    `window.move_to_output direction="..." | name="<OUTPUT>"` for multi-output
    navigation, and `shortcut.trigger app-id="<APP_ID>" id="<ID>"` to bind a
    chord to a `hyprland_global_shortcuts_v1` client shortcut.
  - `keyboard`: `xkb`, `repeat-delay`, `repeat-rate`, `operation` (`step`,
    `fine-step`, `fast-step`).
  - `cursor`: `theme` (Xcursor theme name; secondary cursor shapes fall back to
    the default pointer cursor when missing from a theme), `size` (integer
    `8..=256`), `hide-when-typing` (`bool`, hiding the cursor on non-modifier
    key presses until pointer activity resumes).
  - `input`: Libinput device/touchpad configuration block (`mouse`, `touchpad`,
    and `device "<NAME>"` sections supporting `accel-speed`, `accel-profile`,
    `natural-scroll`, `left-handed`, `middle-emulation`, `scroll-factor` in
    `0.05..=20.0`; `touchpad` and named `device` blocks also accept `tap`,
    `tap-drag`, `disable-while-typing`, and `click-method` as
    `"button-areas"` or `"clickfinger"`).
  - `pointer`: `move-modifier`, `resize-modifier`, `top-edge-maximize`,
    `edge-threshold`, `snap-distance`, `focus-follows-mouse` (hovering across
    windows focuses without raising or fighting keyboard focus changes),
    `warp-mouse-to-focus` (warping the pointer to the center of the newly
    focused window or empty output after keyboard focus/output switches without
    fighting pointer clicks or `focus-follows-mouse`).
  - `switcher`: `wrap`.
  - `gestures`: `enabled`, `fingers`, `threshold`, `natural`.
  - `layout`: `default` (`"scrolling"` | `"master-stack"` | `"floating"`),
    `padding` (`top`, `right`, `bottom`, `left`), `scrolling`
    (`column-width`, `width-presets`, `gap`), `master-stack` (`master-ratio`,
    `gap`).
  - `window-rules`: `rule` matching by `app-id="<GLOB>"` and/or `title="<GLOB>"`
    (supporting `*` wildcards; multiple matching rules merge in declaration
    order), with settings `open-floating`, `open-at-cursor`, `tabbed`,
    `titlebar`,
    `block-out-from` (`"none"` | `"screencast"` | `"screen-capture"`),
    `focus-on-open`, `always-on-top`, `sticky`, `scratchpad` (`#true` |
    `#false` | `"<name>"`), `open-maximized`, `open-fullscreen`,
    `open-on-space` (`1..=9`, preserving the active space unless
    `focus-on-open #true` is set), `open-on-output` (`"<NAME>"`), `opacity`
    (`0.05..=1.0`, live-reloaded per matching window), `focus-color`
    (`"#RRGGBB"` / `"#RRGGBBAA"`, live-reloaded per-window focus ring color
    override), `column-width`, and `floating-size`.
    `open-maximized #true` and `open-fullscreen #true` cannot be combined on the
    same rule; `sticky #true`, `open-at-cursor #true`, and `scratchpad` imply
    floating placement and cannot be combined with `open-floating #false` or
    `column-width`. `open-at-cursor #true` opens floating windows anchored near
    the current cursor on the cursor's output with edge flipping and work-area
    clamping without exposing global cursor coordinates to clients.

```kdl
bindings {
    bind "Super+Q" { window.close; }
    bind "Super+H" { focus.direction direction="left"; }
    bind "Super+Shift+F" { window.toggle_fullscreen; }
    bind "Super+M" { window.toggle_maximized; }
}

keyboard {
    operation {
        step 16
        fine-step 1
        fast-step 64
    }
}

pointer {
    move-modifier "Super"
    resize-modifier "Super"
    top-edge-maximize #true
    edge-threshold 8
}

layout {
    default "scrolling"
}
```

Each `bind` has one chord argument and one command child. Command properties
carry typed arguments and compile to the same operation used by IPC. The schema
has no executable shell strings or implicit shell expansion.

User bindings override built-in defaults. `unbind` explicitly removes a built-in
binding. Duplicate user definitions (including binding and unbinding the same
normalized chord) are rejected. Chords use the physical keyboard's active XKB
symbol/modifier interpretation while preserving consumed-modifier behavior.

Unknown nodes, unknown properties, unsupported actions, and out-of-range values
reject the entire candidate cleanly before activation. `afar --check-config`
validates a configuration file ahead of session startup without starting a
display server, while `config.check`, `config.reload`, `config.get`, and
`config.apply` inspect and update a running session without a second source of
truth.

## Configuration reload

Reload prepares a complete immutable candidate away from input and render
dispatch. Parsing, semantic validation, command compilation, and required resource
preparation finish before activation. The event loop installs the candidate in
one transition and increments the configuration revision only when it changes.

Keep at most one preparation in progress and the latest outstanding file-change
request. Generation ordering prevents an older result from replacing a newer
candidate. A failed candidate preserves the active snapshot and reports its error.
Do not apply a subset of valid settings from an otherwise invalid document.

Monitor the containing directory so editor saves that replace the file by rename
are observed. Track creation of a missing configuration directory from an existing
ancestor. Coalesce a save burst into a reload, and re-read after an inotify queue
overflow; do not use periodic polling or repeated retries to hide watcher errors.
Directory monitoring and inode-based file watches have distinct semantics in the
[inotify documentation](https://man7.org/linux/man-pages/man7/inotify.7.html).

During runtime, deletion, unreadability, or invalid replacement of the selected
file preserves the active configuration and reports the problem. Deletion does
not implicitly reset settings. Manual reload and file monitoring share the same
preparation and activation path. Use `afar --no-config-watch` for sessions that
only need the startup configuration and explicit reloads. If directory monitoring
is denied, Afar uses the readable configuration and keeps explicit reload available.

### Input continuity

- Preserve the original delivery/consumption owner of every held press and its
  release across binding replacement. Never forward an orphan release.
- Retire queued invocations and automatic repetition from the old binding
  generation when activating a new snapshot. A held key does not acquire a new
  binding until a fresh press.
- Defer activation while a window move/resize, window-switch selection, pointer/touch
  grab, or data drag is active. Retain the latest fully prepared candidate and
  activate it on the corresponding end/cancel lifecycle event.
- Do not release a client's grab, synthesize input, cancel text composition, or
  restart desktop services to make a reload succeed.
- If the session is locked or inactive, defer activation until normal desktop
  policy can run. Preparation and validation may still complete.

The reload result distinguishes `applied`, `unchanged`, and `deferred`. A deferred
candidate has an identifier so its later application, rejection, or replacement
can be observed. This is configuration-owner state, not a general background-job
framework. A newer reload request supersedes an older deferred candidate; a
failed newer request must not leave that older candidate to activate later.
Repeated invalid files do not accumulate candidate queues.

Validation checks use `afar --check-config [--config PATH]` before starting
a session, and `afar-ctl config check` / `afar-ctl config reload` /
`afar-ctl config get` / `afar-ctl config apply` on a running session. Both paths
use the same validator.

## Local automation and control (`v: 1`)

### Transport and authority

Propose a local Unix stream socket, separate from the Wayland listening socket,
with newline-delimited UTF-8 JSON messages. Configuration files remain KDL; the
control wire encoding is an independent design choice. Use a per-instance socket
under `XDG_RUNTIME_DIR` and publish its exact path through `AFAR_CONTROL_SOCKET`.
Every Afar session provides automation from startup. Scripts and tools can
connect to a running session directly, without restarting the compositor or
enabling a separate access mode.

Same-user programs are trusted desktop automation clients. Socket permissions
and [SO_PEERCRED](https://man7.org/linux/man-pages/man7/unix.7.html) exclude other
users; unlocked desktop control does not require tokens, application allowlists,
separate grants, or per-command approval. `afar-ctl` discovers a running instance
when the caller has not selected an endpoint.

Automation uses the shared core operations and their lifecycle rules. Session
locking remains enforced, but seat inactivity alone does not disable automation.
Core interaction and modal-focus constraints apply to the affected operation;
do not impose an additional global control lock while the user operates an
unrelated window. The initial command set covers implemented window control,
observations, and configuration. Additional automation capabilities enter the
interface as they are implemented and reviewed.

### Proposed: Session unlocking and authentication (Not Yet Implemented)

Session unlocking describes the intended two-method authentication design (not yet
implemented in `afar-control`):

- **Token:** Request a token while the session is unlocked, then present it for a
  later unlock. The user chooses its lifetime and can revoke it. Token
  issuance while locked requires authentication first; a same-user connection
  alone cannot mint an unlock credential. Tokens identify the account and host
  they authorize, and use unpredictable opaque values. Stored verification data
  must not expose reusable bearer tokens.
- **Password:** Enter the session owner's account password when unlocking.
  Validate it through the system's [PAM authentication](https://man7.org/linux/man-pages/man3/pam_authenticate.3.html)
  and [account checks](https://man7.org/linux/man-pages/man3/pam_acct_mgmt.3.html),
  rather than maintaining another password database. Use a concealed prompt or
  a private credential input channel, not command-line arguments, environment
  variables, KDL files, logs, or ordinary state/event output.

Both methods are available to local and remote clients. A client supplying a
valid credential does not require a second confirmation on the lock screen.
Remote control is one consumer of this session capability: a remote frontend can
run the CLI over SSH or forward the local Unix socket, carrying credentials over
a protected connection.

Successful authentication unlocks the session. An automation client waits for
confirmed unlock completion before submitting ordinary desktop commands. A new
lock is checked again by those commands; earlier authentication cannot silently
remove it.

Credential verification belongs to a trusted authentication service and does not
block input or rendering. The core applies its authoritative unlock transition
only to the session and lock instance authenticated by that request. The active
lock client is coordinated according to the
[session-lock protocol](https://raw.githubusercontent.com/wayland-mirror/wayland-protocols/main/staging/ext-session-lock/ext-session-lock-v1.xml).
A lock-client crash or authentication failure leaves the session locked.

The authentication request schemas, token-management operations, and the private
authentication-service connection require concrete wire definitions before
implementation. The two authentication choices and unlock-before-automation
behavior are product requirements.

### Implemented request families (`v: 1`)

| Method | Purpose |
| --- | --- |
| `hello` | Report protocol revision (`1`), session ID, backend (`"nested"` \| `"direct"`), and `command.execute` actions |
| `state.get` | Return a coherent desktop snapshot and monotonic revision |
| `events.subscribe` | Return the initial snapshot followed by ordered `desktop.changed` batches |
| `command.execute` | Invoke one typed desktop command from the 31 supported actions (`app.spawn` accepts optional `gpu?: "auto"\|"integrated"\|"discrete"`) |
| `window.screenshot` | Capture one mapped window offscreen as PNG (`{target?, path?}` -> `{window, path, width, height, bytes}`) |
| `gpu.get` | Return detected GPUs, active render/display nodes, `cross_gpu`, `configured_mode`, `active_mode`, `restart_required`, and `offload_apps` |
| `gpu.set_mode` | Switch GPU mode (`{"mode": "hybrid"\|"integrated"\|"discrete", "persist"?: bool, "render_device"?: string\|null}`); hot-applies when primary render node is unchanged (`hybrid` ↔ `integrated`), otherwise updates configuration and reports `restart_required: true` |
| `config.check` | Validate the running session's selected KDL file without applying it |
| `config.reload` | Reload the selected file and return `applied`, `unchanged`, or `deferred` |
| `config.get` | Read KDL source from `file` or `runtime` (`{"source": "file"\|"runtime"}`) |
| `config.apply` | Validate and apply supplied KDL (`{"kdl": string, "persist": bool}`) |
| `output.set_scale` | Set output scale (`{"name": string, "scale": number}`) |
| `shortcuts.register` / `shortcuts.unregister` / `shortcuts.check` | Register, unregister, or query connection-scoped runtime global shortcuts |
| `switcher.set_presenter` / `switcher.action` | Claim external switcher UI ownership (`{"enabled": bool}`) and confirm/cancel active switcher sessions |
| `shell.set_dock_targets` | Publish external dock/taskbar target rectangles for minimize/restore animations |
| `agent.create` / `agent.list` / `agent.state` / `agent.destroy` / `agent.spawn` / `agent.input` / `agent.screenshot` / `agent.view` | Manage isolated Agent Spaces (specified in [agent-spaces.md](agent-spaces.md)) |

Example `command.execute` request:

```json
{
  "v": 1,
  "id": "request-1",
  "method": "command.execute",
  "params": {
    "action": "window.set_mode",
    "target": "w12",
    "args": {"mode": "maximized"}
  }
}
```

Requests carry a client correlation ID. Responses distinguish successful results
from structured errors covering invalid arguments, unknown operations, stale
targets, unsupported operations, busy interactions, locked or inactive seats,
permission/ownership failures (`not_presenter`, `duplicate_shortcut`,
`shortcut_conflict`, `takeover_active`), resource limits, launch failures, and
configuration errors.

### Identity, wire framing, and state types (`v: 1`)

External window handles (`"w1"`, `"w2"`, ...) identify one mapped lifetime and
retire on unmap, role replacement, or disconnect. Space handles (`"s1"`, `"s2"`,
...) identify interactive or agent spaces. Handles cannot be confused with raw
Wayland or X11 IDs or carried across compositor restarts.

Command acceptance (`applied`, `unchanged`, `accepted`), changed layout intent,
committed client buffers, and display presentation are distinct stages. Control
requests admit `focused` resolution at the event-loop boundary and serialize per
connection without blocking on asynchronous client commits.

Revisions are canonical decimal strings starting at `"1"`. `events.subscribe`
atomically registers the subscriber and returns the coherent initial snapshot so
subsequent `desktop.changed` events form a contiguous stream without gaps.

#### Endpoint selection and lifetime

- Every Afar instance creates `$XDG_RUNTIME_DIR/afar-<session>/control.sock`
  during normal startup. `<session>` is a fresh 32-character lowercase hexadecimal
  session identifier. Automation is available throughout the running session.
- `--control-socket PATH` selects an absolute path instead. Its parent must exist
  and be writable; Afar does not require a particular parent-directory mode or
  change permissions on a supplied directory.
- Afar creates its own default directory with mode `0700` and the socket with
  mode `0600`. It admits only peers whose kernel-reported UID equals its effective
  UID.
- An occupied endpoint fails startup. Afar does not unlink a pre-existing socket
  or retry another instance. Shutdown removes only its own bound socket and its
  own empty default directory; a replaced path is left alone.
- Print `AFAR_CONTROL_SOCKET=<absolute path>` to startup stdout after binding.
  Pass that value to compositor-launched services and applications. Do not modify
  the parent process or the user's global environment.
- `afar-ctl --socket PATH` takes priority over `AFAR_CONTROL_SOCKET`. Empty
  values are ignored, and when neither is supplied, `afar-ctl` discovers live
  Afar endpoints under `XDG_RUNTIME_DIR` (falling back to `/run/user/<uid>`
  when `XDG_RUNTIME_DIR` is unset, and also checking `control.sock` directly if
  the runtime path points to a single session directory). Use the sole running
  instance automatically. If several are running, list their endpoints and
  request an explicit selection rather than choosing an arbitrary instance.
  Ignore stale entries during discovery while reporting permission-denied
  sockets instead of hiding them as missing; an explicitly selected endpoint
  failure is reported rather than selecting a different instance.

An admitted same-user process can use ordinary control methods on the unlocked
desktop without another authorization step. This endpoint is not a sandbox
between programs running under the same Unix account. Read-only state remains
available while the session is locked. Session unlock uses the user's chosen
token or password authentication, then ordinary desktop mutations proceed after
unlock completion. Shell and input-method services retain their existing
core-owned connection lifecycles.

#### Envelopes and framing

Every frame is one UTF-8 JSON object terminated by LF. JSON string escapes may
represent newlines; a literal newline terminates a frame. A request has exactly
these fields:

```json
{"v":1,"id":"r1","method":"state.get","params":{}}
```

`v` is the integer `1`. `id` matches `[A-Za-z0-9._:-]{1,64}` and must be unique
among that connection's outstanding requests. `method` is one of the six methods
listed above. `params` is always an object. Missing fields, extra fields,
duplicate object keys, wrong types, and unknown parameters are rejected. There
are no aliases or alternate development encodings.

A correlated response has one of `result` or `error`:

```json
{"v":1,"id":"r1","result":{"revision":"7","windows":[],"focused_window":null,"outputs":[],"focused_output":null,"active":true,"locked":false,"active_space":"s1","agent_view":null,"spaces":[{"id":"s1","kind":"interactive","name":"1","slot":1,"active":true,"window_count":0}],"configuration":{"path":"<config-dir>/afar/config.kdl","revision":"1","pending":null}}}
{"v":1,"id":"r2","error":{"code":"stale_target","message":"Window mapping is no longer available","data":null}}
```

An error is `{code: string, message: string, data: null | object}`. Messages are
English diagnostics, not machine identifiers. Error codes include:

| Code | Meaning |
| --- | --- |
| `invalid_request` | Invalid envelope, JSON, UTF-8, duplicate key, or outstanding ID reuse |
| `unsupported_version` | `v` is an integer other than `1` |
| `unknown_method` | Unknown method string |
| `invalid_params` | Wrong, missing, unknown, or out-of-range parameters |
| `not_found` | Target output, shortcut ID, window, or agent space was not found |
| `unsupported_operation` | Recognized operation unavailable for this backend/window/text input |
| `stale_target` | Well-formed explicit window or switcher handle is no longer active |
| `no_focused_window` | Focused-window targeting has no live managed window |
| `blocked_target` | Modal relationships or core authority disallow the target |
| `busy` | Existing interaction or active switcher presenter owns the resource |
| `not_presenter` | Connection attempted `switcher.action` without presenter ownership |
| `duplicate_shortcut` | Shortcut ID already registered on this connection |
| `shortcut_conflict` | Shortcut trigger conflicts with a configured or runtime binding |
| `takeover_active` | `agent.input` blocked because human exclusive takeover is active |
| `launch_failed` | Subprocess launch failed (`app.spawn` / `agent.spawn`) |
| `locked` | Session lock prevents the requested desktop mutation |
| `inactive` | The requested core operation requires an active seat |
| `no_output` | The operation requires an output and none is available |
| `invalid_config` | The selected or submitted configuration cannot be read or validated |
| `superseded` | A newer reload replaced this request before its result was admitted |
| `resource_limit` | A documented frame, connection, binding, dock-target, or work limit was reached |
| `internal_error` | An operational failure prevented this request from completing |

Malformed framing/envelopes, oversized frames, outstanding ID reuse, and
unsupported versions close the affected connection after a best-effort error.
If a valid correlation ID cannot be recovered, that error uses `id: null`.
Unknown methods, invalid parameters (including unknown action names), and ordinary
operation errors preserve the connection. Authentication failures close without sending desktop state.

Requests are admitted in receive order per connection. Different connections
have no prescribed admission order. File preparation is asynchronous, so replies
can arrive out of request order and must be correlated by `id`. A request stops
being outstanding when its one response has been queued. Disconnect cancels its
unadmitted work; an already admitted desktop mutation is not rolled back. A
client must not blindly repeat a mutation after losing its response.

#### Identifiers and state types

Counters use canonical unsigned decimal strings, without leading zeroes except
`"0"`; JSON numbers are not used for revisions or handles. Revision counters
never wrap or reuse a value within a session. A client distinguishes sessions
using `hello`, rather than reusing handles across restarts.

A window handle is `w` followed by a positive counter, such as `"w12"`. It names
one mapped lifetime, independent of Wayland object IDs and X11 IDs. Unmapping,
role replacement, or disconnect retires it. Remapping gets a new handle.
Minimizing, hiding a transient branch, locking, changing output, and changing
focus do not retire an otherwise mapped handle.

The `state.get` snapshot object has these fields:

| Field | Type and meaning |
| --- | --- |
| `revision` | Publication counter starting at `"1"` |
| `windows` | Interactive-space window records in back-to-front scene order (Agent Space windows are omitted) |
| `focused_window` | Managed keyboard-focus handle or `null` |
| `outputs` | Current output records sorted by name; empty array when no output is available |
| `focused_output` | Output name for the current operation target, or `null` |
| `active` | Whether the owner seat accepts normal desktop input |
| `locked` | Whether session locking excludes ordinary desktop control |
| `active_space` | Active interactive space handle (e.g. `"s1"`) |
| `agent_view` | Active `{ "space", "mode", "exclusive" }` view object or `null` |
| `spaces` | All spaces (`{ "id", "kind", "name", "slot", "active", "window_count" }`) |
| `configuration` | Configuration-owner state `{path, revision, pending}` |

Each window record contains:

```json
{"id":"w12","space":"s1","backend":"wayland","x11_window_id":null,"title":"Terminal","app_id":"terminal","parent":null,"output":"DP-1","minimized":false,"minimized_requested":false,"always_on_top":false,"app_menu":null,"geometry":{"x":80,"y":60,"width":640,"height":480},"mode":"normal","pending":null}
```

`backend` is `"wayland"` or `"xwayland"`; `x11_window_id` is `null` for native
clients; `app_menu` is `null` or `{"service_name": string, "object_path": string}`.
`title` and `app_id` are strings or `null`. `parent` is a mapped parent handle
or `null`. `output` is the assigned output name, including for minimized and
unplaced windows, or `null` when no output is available. `minimized` reflects
hiding inherited from a minimized ancestor while `minimized_requested` is this
window's own request. `always_on_top` reports whether always-on-top override is
active. `geometry` holds the logical placement and committed window size (or
`null`); `mode` is `"normal"`, `"maximized"`, or `"fullscreen"`; `pending` is
`null` or `{mode, size}`.

The output record is:

```json
{"name":"afar-nested-0","x":0,"y":0,"pixel_width":1600,"pixel_height":1200,"scale":2.0}
```

Location uses desktop logical units, pixel dimensions describe the framebuffer,
and scale is a finite positive JSON number. Do not round fractional logical
output extents into an invented integer work area. Output removal produces null.
This single-output contract does not decide multi-output/workspace policy.

Configuration state is `{path, revision, pending}`. `path` is the selected absolute
file path. Its revision starts at `"1"` and increments only when a different valid
snapshot becomes active. `pending` is null or
`{candidate: Counter, phase: "preparing" | "deferred"}`. Candidate counters are
session-local and identify watcher requests as well as manual reloads.

#### Methods and results

`hello`, `state.get`, `events.subscribe`, `config.check`, `config.reload`, and
`agent.list` take empty `params`. `hello` returns:

```json
{"protocol":1,"session":"0123456789abcdef0123456789abcdef","backend":"nested","actions":["app.spawn","window.focus","window.close","window.snap_picker","window.move","window.resize","window.set_minimized","window.set_mode","window.toggle_fullscreen","window.toggle_maximized","window.set_floating","window.toggle_floating","window.set_always_on_top","window.toggle_always_on_top","window.move_to_space","focus.direction","focus.cycle","space.switch","space.step","layout.move","layout.join","layout.split","layout.set_tabbed","layout.toggle_tabbed","layout.toggle_full_width","layout.cycle_width","layout.center_column","session.quit"]}
```

`backend` is `"nested"` or `"direct"`. `state.get` returns the coherent state
snapshot.

`command.execute` takes `{action, target?, args}`. `target` is a window handle or
`"focused"`; omission captures managed keyboard focus at admission for
window-targeted actions. All 31 implemented actions:

| Action | `args` | Meaning |
| --- | --- | --- |
| `app.spawn` | `{argv: [string, ...]}` | Launch a literal argument vector via the launch worker (no `target`) |
| `window.focus` | `{}` | Activate target through modal/minimization rules |
| `window.close` | `{}` | Request normal window close |
| `window.snap_picker` | `{}` | Toggle interactive snap-zone picker (no `args` or `target`) |
| `window.move` | `{dx: i32, dy: i32}` | Move floating window by logical delta |
| `window.resize` | `{dx: i32, dy: i32}` | Resize window by logical delta |
| `window.set_minimized` | `{minimized: bool}` | Set minimization intent |
| `window.set_mode` | `{mode: "normal"\|"maximized"\|"fullscreen"}` | Set window mode |
| `window.toggle_fullscreen` | `{}` | Toggle fullscreen mode |
| `window.toggle_maximized` | `{}` | Toggle maximized mode |
| `window.set_floating` | `{floating: bool}` | Set floating override |
| `window.toggle_floating` | `{}` | Toggle floating override |
| `window.set_always_on_top` | `{enabled: bool}` | Set always-on-top override |
| `window.toggle_always_on_top` | `{}` | Toggle always-on-top override |
| `window.move_to_space` | `{slot: 1..=9}` | Move target window to interactive space slot |
| `focus.direction` | `{direction: "left"\|"down"\|"up"\|"right"}` | Focus neighbor in active layout/space |
| `focus.cycle` | `{previous: bool}` | Cycle focus within the active space |
| `space.switch` | `{slot: 1..=9}` | Switch active interactive space (no `target`) |
| `space.step` | `{previous: bool}` | Step to previous/next interactive space (no `target`) |
| `layout.move` | `{direction: "left"\|"down"\|"up"\|"right"}` | Move window/column within layout |
| `layout.join` | `{direction: "left"\|"right"}` | Join window into adjacent scrolling column |
| `layout.split` | `{direction: "left"\|"right"}` | Split window from stacked/tabbed column |
| `layout.set_tabbed` | `{enabled: bool}` | Set tabbed mode on current column |
| `layout.toggle_tabbed` | `{}` | Toggle tabbed mode on current column |
| `layout.toggle_full_width` | `{}` | Toggle full column width in scrolling layout |
| `layout.cycle_width` | `{}` | Cycle configured column-width presets |
| `layout.center_column` | `{}` | Center active scrolling column in viewport |
| `screenshot` | `{}` | Enter interactive region screenshot selection when unlocked (no `target`) |
| `screenshot.screen` | `{}` | Capture the active output fullscreen, save PNG, and copy to clipboard (no `target`) |
| `screenshot.window` | `{}` | Capture the target window offscreen, save PNG, and copy to clipboard |
| `session.quit` | `{}` | Request graceful compositor exit when unlocked (no `target`; returns `locked` when locked) |

Desktop mutations use the existing core checks for locking, live targets, modal
relationships, and action-specific requirements. Seat inactivity is reported in
state and is not a blanket reason to reject automation. An interaction returns
`busy` only when it conflicts with the requested operation; an unrelated drag
does not disable all control methods. Control does not cancel an active user
interaction to force an operation through. A hidden output is distinct from an
absent output. Shortcut inhibition applies to keyboard matching and does not
disable the automation interface.

A successful command result is
`{outcome: "applied" | "unchanged" | "accepted", revision: Counter}`.
`applied` means an immediate authoritative state change; `unchanged` means an
admitted operation already has the requested state or no eligible navigation
candidate. `accepted` means an action/request was admitted but client/focus
handshake work remains. Repeated close requests are accepted requests, not proof
that a window closed. None of these outcomes promises a buffer commit, GPU
completion, or display presentation. Observe later state changes for those
window-state transitions that this contract exposes.

`config.check` validates the selected file off the event loop and returns
`{valid: true}` or `invalid_config`. It never changes active/deferred settings or
creates a reload candidate. `invalid_config.data` is exactly
`{path: string, line: positive integer, column: positive integer}`; the message
contains the read/parse/validation reason. A missing file during runtime is an
error, including when built-in defaults were used at startup.

`config.reload` creates a candidate and supersedes an older pending reload.
Its reply waits for preparation, then returns
`{candidate: Counter, outcome: "applied" | "unchanged" | "deferred", configuration_revision: Counter}`.
An invalid candidate returns `invalid_config`; a candidate replaced before its
reply returns `superseded`. A deferred reply is final for that request and does
not get a second response. Its later completion is a subscription event.
Reload may prepare while locked/inactive, but activation observes the same
interaction deferral rules as file watching. Losing a requester does not revoke
a reload already admitted by the configuration owner.

#### Subscriptions and publication

One `events.subscribe` is allowed per connection; a second returns `invalid_params`.
Its result is the initial state object. Register the subscriber and capture that
state at one owner boundary: its response precedes all later events on the same
connection. No state change can fall between the snapshot and registration.

Events have exactly `{v: 1, event: "desktop.changed", data: {revision, changes}}`.
Each `changes` entry is one of:

| `type` | Other fields |
| --- | --- |
| `window.upsert` | `window`: complete window record |
| `window.remove` | `id`: retired window handle |
| `order.changed` | `windows`: handles in the resulting back-to-front order |
| `focus.changed` | `focused_window`: handle or `null` |
| `outputs.changed` | `outputs`: complete resulting output array, sorted by name |
| `focused_output.changed` | `focused_output`: operation-target output name or `null` |
| `session.changed` | `active`: boolean, `locked`: boolean |
| `spaces.changed` | `active_space`, `agent_view`, `spaces` |
| `configuration.changed` | `configuration`: complete configuration-owner state |
| `configuration.finished` | `candidate`: Counter, `outcome`: `"applied"`, `"unchanged"`, `"rejected"`, or `"superseded"`; `error`: Error or `null` |

Apply a whole batch before resolving references or showing it to a consumer.
All records in a batch describe the resulting coherent state, not intermediate
focus/parent/stacking states. New/reordered/removed windows require `order.changed`
in the same batch. Empty batches are not published. Revision increments once per
published batch; the initial subscription snapshot anchors the client's sequence.
A subscription has no lossy gap mode or replay buffer. Reconnect with a new
subscription and snapshot after any disconnect.

Coalesce unpublished geometry observations at a completed owner-turn boundary.
Do not drop an event after publication, or coalesce away a promised reload
candidate completion. Mutations publish their resulting batch before the
initiating connection's command response. Queries are answered only at coherent
publication boundaries. Asynchronous commits produce later batches. A snapshot
on a connection with a subscription follows its already queued event frames.

Maintain affected-window/state observations incrementally; serialization and
subscriptions must not copy the complete desktop on every pointer or input event.
Only explicit snapshots serialize the full state. Idle consumers do not cause
periodic state polling, frame sampling, or continuous rendering.

#### Concrete limits and failure behavior

These are proposed memory/fairness boundaries, not desktop latency claims:

- At most 64 admitted connections and 64 outstanding requests per connection.
  An excess connection is closed with a best-effort uncorrelated `resource_limit`.
- A request frame including LF is at most 64 KiB. A response/event frame including
  LF is at most 1 MiB. A snapshot that cannot fit returns `resource_limit`; it is
  never truncated. A subscription is not registered if its initial snapshot fails.
- At most 4 MiB of queued encoded output per connection. An oversized event or
  output overflow closes that slow connection; it does not block input or grow
  the queue. No recovery/replay compatibility layer is added.
- At most eight accepted control file-preparation operations globally, including
  active control work. Excess checks/reloads return `resource_limit` without
  superseding an admitted candidate. Watcher preparation retains its existing
  one-active/one-latest coalescing policy and cannot grow a parallel job backlog.
- A control source reads or writes at most 64 KiB and admits at most eight
  complete request frames per event-loop dispatch. Remaining readiness yields to
  other compositor sources. EOF with an unterminated frame discards that frame.
- Failure to construct the session's control endpoint reports a startup error.
  Per-connection parse/I/O/queue failures retire only that connection. The core
  continues enforcing normal window, input, and locking lifecycles.

The CLI uses the same protocol and performs no private second implementation of
window behavior. Supported `afar-ctl` subcommands are `hello`, `state`,
`watch`, `config check|reload|get|apply`, `output scale`, `gpu status|set`,
`shortcuts check|listen`, `command <ACTION>`, `window screenshot`, and
`agent <SUBCOMMAND>`. Successful one-shot
commands print their JSON result and exit 0; server errors print a diagnostic to
stderr and exit 1; `clap` argument errors exit 2. `watch` prints its initial
state and subsequent event envelopes as JSON lines. Connection loss exits 1;
Ctrl+C ends `watch` with exit status 130. No automatic mutation retry occurs.

#### Implementation status and verification notes

Transport framing, authoritative observations, configuration reload/apply, output
scale control, runtime shortcuts, switcher/shell integration, all 31 actions, and
Agent Space handlers are implemented and tested using Unix-socket clients and
in-process compositor servers. Separate hardware/GUI and workload measurements
remain necessary before claiming standalone hardware or performance acceptance;
session-unlock authentication IPC and external provider plugins remain
unimplemented proposals.

## Layout model

### State and proposal boundary

Define the common internal model before introducing a second arrangement
implementation. An internal Rust trait may organize built-ins, but it does not
become an external ABI or require plugins to implement Rust types.

| Model | Contents |
| --- | --- |
| `LayoutView` | Eligible mapped lifetimes, constraints, working area, committed and requested geometry, focus context, interaction state, and input revision |
| `LayoutEvent` | Membership/constraint changes, navigation, movement, resizing, layout selection, and output/work-area changes |
| `LayoutProposal` | Candidate strategy-state changes, placements, viewport/clipping changes, navigation candidates, and applicable tiled-state hints |
| Application result | The changes Core accepted or rejected and the authoritative state needed for the next proposal |

Core validates each proposal against the current mapping lifetimes, membership,
constraints, interaction ownership, and input revision. Commit the accepted policy
state and placement intent coherently. Invalid or stale proposals do not partially
advance strategy state. A client buffer commit is not required to accept a layout
intent; configure/ack/commit and presentation continue asynchronously.

Core owns membership, floating overrides, focus, modes, and actual scene geometry.
The strategy owns layout order, split ratios, column widths, and viewport intent.
Do not maintain a second window lifecycle model inside a layout.

### Management and window modes

Keep layout participation separate from normal/maximized/fullscreen state.
A normal window may be tiled, scrolling, or freely placed. A floating override
opts a window out of the selected managed arrangement; it is not a fullscreen
restore operation. Public terminology must preserve this distinction before a
command schema is approved.

Layout changes preserve mapped identities, valid focus, common window order, and
saved floating geometry. Built-in strategies retain their own live parameters
while selected or inactive, pruning destroyed/unmapped members without pretending
to persist sessions. Switching strategies does not recreate application windows.

Maximization/fullscreen retain enough arrangement state to restore the window to
its previous slot, including windows that map directly into fullscreen or
compositor-requested maximization. In `scrolling` and `master-stack` layouts,
client-initiated maximize requests on non-floating windows are ignored (with a
non-maximized configure reply) so applications that request maximization at
startup adapt to the managed tiling layout; explicit user/rule maximization,
client unmaximize/fullscreen requests, floating windows, and Agent Spaces remain
honored. Minimized windows retain their logical order but do not consume
visible arrangement space. Popups and attached dialogs follow their parent and
core modal rules rather than entering the ordinary tile sequence independently.

### Built-in strategies and interaction

| Strategy | State and operations |
| --- | --- |
| Horizontal scrolling (`scrolling`, default) | Column ordering, tabbed column grouping (`layout.set_tabbed`, `layout.toggle_tabbed`, including toggling stacked mixed-app columns into tabs via `Super+Ctrl+T`), `layout.join`/`layout.split`, width presets (`layout.cycle_width`, `layout.toggle_full_width`), `layout.center_column`, viewport offset, and focus-driven reveal |
| Master-stack tiling (`master-stack`) | Master/stack order, configurable `master-ratio` and gaps, reordering (`layout.move`), and partition adjustments |
| Floating (`floating`) | Freely placed logical geometry, directional/cycle navigation, pointer/keyboard move and resize, edge maximization, and interactive snap-zone picker (`window.snap_picker`) |

Floating geometry operations target floating windows or windows with floating
overrides (`window.set_floating`, `window.toggle_floating`). Managed movement
and resizing operate on the strategy's order or partitions rather than silently
turning a tiled window into a floating window.

Core retains ownership of pointer/keyboard capture and continuous interaction.
Strategies interpret semantic interaction events and propose results. External
strategies must not make input dispatch wait for a response.

Honor committed client minimum/maximum sizes. If a tiling insertion cannot
satisfy constraints, the policy retains a valid arrangement and keeps the window
reachable as floating.

### Scrolling coordinates and visibility

Use distinct content-logical, desktop-logical, and output-physical coordinates.
The strategy proposes a content arrangement and viewport; Core applies the
accepted transform consistently to rendering, clipping, hit-testing, popup
placement, input-method popups, and interactive grabs. Keep visual animation
samples separate from authoritative layout intent.

Focusing an offscreen eligible window requests the viewport change needed to make
it reachable. A late resize commit must not replay an obsolete scroll or focus
decision. Offscreen windows retain their protocol lifetimes, while Core schedules
callbacks and presentation according to actual visibility and protocol duties.
Invisible content must not produce continuous full-scene redraws.

Interactive slots (`1..=9`) hold independent layout state, while headless Agent
Spaces maintain separate virtual outputs and seats (see
[agent-spaces.md](agent-spaces.md)); runtime space nesting and multi-monitor
independent workspace switching remain open design items.

## Proposed: Language-neutral process plugins (Not Yet Implemented)

### Extension surface

Independent processes are the primary external extension mechanism. Developers
can use any language/runtime that implements the data contract, including Python,
JavaScript, Lua, C/C++, Go, and Rust. SDKs are optional conveniences. Built-in
layouts and external layouts follow the same conceptual view/proposal model;
external implementations must not be permanently limited to a reduced layout
model merely because they are out of process.

| Extension kind | Host interaction |
| --- | --- |
| Layout provider | Receive layout views/events and return bounded placement/navigation/viewport proposals |
| Rule provider | Receive defined lifecycle transitions and propose authorized operations |
| Command provider | Register namespaced typed commands and request authorized desktop operations |
| Automation process | Query state, subscribe to changes, and invoke permitted commands |
| Shell component | Present ordinary or separately authorized Wayland surfaces and use approved control operations |

KDL configures Afar. JSON is the proposed process-message encoding; choosing KDL
does not require scripting plugins to use KDL for every message. Specify a
language-neutral schema as the external source of truth instead of exporting
Smithay objects or Rust memory layouts. Do not load Rust shared-library plugins:
the [Rust ABI provides no stability guarantee](https://doc.rust-lang.org/reference/items/external-blocks.html#abi).
WASM may be an additional execution option when a concrete consumer justifies it.

### Lifecycle, authority, and failure

Explicit owner configuration selects executable/argument vectors and grants
capabilities. The host establishes a private process connection and records its
registered providers. A process cannot claim plugin or shell authority merely
by connecting to the ordinary automation socket or choosing an application ID.
Command namespaces and provider registrations retire with their owning process.

Process separation contains crashes; it is not an operating-system sandbox.
Ordinary plugin processes retain the OS authority of their launch user. Host API
permissions limit what Afar accepts, not arbitrary filesystem or network access
outside Afar. Any OS sandbox needs a separate concrete design and validation.

Send changes relevant to the provider and attach an input revision. Accept a
result only for a still-valid input; use the latest authoritative state after
invalidation. Stale replies caused by normal lifecycle changes are superseded
work, not plugin faults. Bound retained requests and proposal size, coalesce
superseded unpublished updates, and never wait synchronously in input or frame processing.
Retain accepted placement while an external calculation is outstanding.

Define handshake, initial state, accepted-result feedback, cancellation,
reconfiguration, shutdown, and process-loss behavior before implementation. A
proposal may suggest navigation but cannot independently grant focus, capture
input, inspect composition, or change lock state.

On a provider crash, invalid response, or expired execution budget, report the
failure and disable that instance. A failed active layout is explicitly replaced
by the built-in floating strategy using current accepted geometry, recovering
reachability as necessary. Core releases owned interactions through normal
lifecycle cleanup. Do not automatically restart the process in an endless loop.

Execution/queue limits and recovery behavior must be agreed and verified against
recorded workloads. Do not promise a latency target or sandbox based only on the
existence of a process boundary. No plugin marketplace, package manager, generic
script framework, or unused runtime is part of this foundation.

The external provider protocol is distinct from ordinary automation. Its exact
schema, transport endpoint, provider selection, state-commit handshake, authority,
and failure limits require their own review after the built-in layout model has
been exercised. Neither the model names nor extension categories above freeze an
external plugin contract.

## Open design items

The remaining unimplemented design work covers the external process-provider
protocol, authenticated session-unlock RPCs, nested spaces, multi-output
switching semantics, and session restoration. Keep unresolved details explicit:

- Authentication request types, token issuance/lifetime/revocation, account
  authentication-service integration, and confirmed session unlock completion.
- External provider handshake, authority grants, serialization, registration,
  reconfiguration, execution limits, and state-commit feedback.
- Independent-output switching versus unified space pools, runtime space
  nesting, and cross-restart workspace/window restoration.
