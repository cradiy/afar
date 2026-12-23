# Shell Integration

English | [简体中文](zh-CN/shell-integration.md)

## Status and scope

This specification defines the external boundary between Afar and any standalone
desktop shell connecting over Wayland, `afar-control` v1, and D-Bus portals.
The compositor core remains independent of any shell UI toolkit; any external
Wayland client can integrate with Afar over standard Wayland protocols, D-Bus
portals, and `afar-control` v1.

This document specifies only Afar's implemented surface roles, rendering
effects, control interfaces, and portal contracts. Component layouts, launcher
search UI, and service daemons outside Afar belong to the external shell.

## Ownership

| Owner | Responsibilities |
| --- | --- |
| Afar | Managed-window lifecycle, focus and grabs, input routing, layout, output state, layer placement and reservations, session-lock enforcement, control server |
| External shell | Panels, dock/task list, launcher, component activation and visibility, application discovery and icons, presentation settings, desktop-service UI |
| Shell toolkit backend | Standard Wayland connection, surface roles, configure/ack/commit, frame pacing, output scale, pointer/keyboard/text-input integration |
| System/session services | Authentication UI, audio, networking, power, and notifications as independent services |

The shell submits existing window commands. It does not implement a second
window manager, directly mutate compositor state, position normal applications
by manipulating their client surfaces, or infer layout state from rendered pixels.
The compositor must remain operable after the shell disappears.

Afar provides general surface, input, global-binding, observation and window
command interfaces. Shell components adapt to those interfaces. Component names,
activation commands and UI coordination belong to the shell repository; they do
not require a shell action registry or a compositor-to-shell invocation channel.

Shell code stays external to Afar and must not depend on `afar-core` or private
compositor modules. The `afar-control` wire contract is language-neutral
JSON lines over Unix sockets (Rust clients may optionally reuse `afar-control`).
Desktop shell assets and toolkits retain their own licensing and compatibility
requirements independently of Afar.

## Process startup and connections

Shells and input methods connect through the ordinary Wayland listening socket.
Use the standard Wayland client environment and connection handling; neither
service needs a private descriptor, a dedicated startup option, or an app ID that
confers compositor authority. Native connections can bind the implemented desktop
and input-method protocols, including `zwlr_layer_shell_v1` v5.

Afar's KDL configuration accepts repeatable startup commands:

```kdl
spawn-at-startup "shell-executable" "--argument"
spawn-at-startup "input-method-executable"
```

Each command is a literal argument vector, without shell expansion. Commands run
once after the session has an output; with XWayland enabled, they also wait for its
startup result. A failed command is logged without blocking the remaining commands.
Configuration hot reload and output reattachment do not run startup commands again.
Process restart policy belongs to the application or session manager.

Started programs receive `WAYLAND_DISPLAY` for this session and
`AFAR_CONTROL_SOCKET` for its control endpoint. `WAYLAND_SOCKET` is removed;
they run in a new session detached from any controlling terminal with `stdin`,
`stdout`, and `stderr` redirected to `/dev/null`.
With XWayland ready, `DISPLAY` and `XAUTHORITY` identify its server. Native clients
can also connect or reconnect independently using `WAYLAND_DISPLAY`.

Input-method exclusivity, virtual-keyboard ownership, focus, and session-lock
restrictions are enforced by the core for every connection. Process startup does
not grant permission to bypass them.

## Recommended shell surface architecture

An external shell typically runs as one process owning distinct Wayland
surfaces for panels, task lists/docks, launchers, and dialogs, keeping four
responsibilities separate internally:

- Wayland toolkit integration and surface lifecycle.
- `afar-control` I/O and the observed desktop projection.
- Application discovery and launch preparation.
- Component UI and user actions.

Blocking IPC, filesystem scans, and desktop-service calls should stay off the UI
rendering thread, applying each `desktop.changed` batch atomically before
re-rendering component state. Layer-shell toolkits connecting to Afar must honor
`zwlr_layer_shell_v1` configure/ack/commit, dynamic keyboard interactivity,
input regions, and `ext_background_effect_manager_v1` capabilities.

## Wayland surface responsibilities

Shell surfaces use standard Wayland protocols. Do not introduce an Afar-specific
surface-role protocol for these components.

| Component | Proposed surface behavior |
| --- | --- |
| Panel/task list | Layer Shell `top`; anchored to the selected horizontal edge and both side edges; width 0 requests compositor allocation; keyboard interactivity `none` |
| Launcher | Layer Shell `overlay`; exclusive zone 0; keyboard interactivity `exclusive` only while its visible modal interaction is active |
| Wallpaper, when implemented | Layer Shell `background`; no exclusive reservation, no keyboard focus, empty input region |
| Settings, when implemented | Ordinary xdg-shell toplevel with normal window-management behavior |

Panel thickness and its exclusive reservation are logical units. Reserve the
intended panel space through Layer Shell; do not additionally subtract it from
Afar layout padding. Afar already applies layout padding inside the resulting
work area. Maximization uses that work area; true fullscreen uses the whole output.

Afar places passive `top` branches below visible, committed fullscreen branches.
`overlay` remains above them. A `top` surface with exclusive keyboard interactivity,
keyboard focus or an active popup grab remains above fullscreen together with its
popups. Releasing on-demand focus returns it to the passive ordering. A pending
fullscreen request does not change ordering until the client commits it; a
fullscreen column entirely outside the output does not hide a panel. Closing
pictures retain their ordering throughout the fade without retaining input.

Occlusion does not unmap a panel or remove its exclusive reservation. Rendering
and new pointer/touch hits follow the same order; fully occluded panels do not
receive frame callbacks until visible again. Existing grabs retain their normal
lifetime. The shell selects layers and interactivity rather than approximating
compositor visibility from window rectangles.

A panel click sends an explicit-target control command; the panel does not need
keyboard focus to activate an application. A launcher acquires keyboard input
only while open. Escape and dismissal must unmap its surface, release focus and
remove its input coverage. Clear the modal layer before requesting application
focus or launch. A hidden launcher must not remain a transparent input blocker.

Use input regions deliberately. A visible modal launcher may consume outside
clicks to dismiss itself. Non-modal transparent surfaces must not capture the
whole output by accident. Layer popups must attach to their layer parent through
the standard Layer Shell popup association; do not replace menus with unmanaged
helper toplevels that pollute the task list.

Follow configure -> ack_configure -> correctly sized buffer commit. Do not attach
content before the initial configure. Recreate closed layer surfaces after output
removal when a valid output becomes available; a closed surface role is not reused.
Use Wayland output scale information rather than multiplying logical panel metrics
by the IPC framebuffer dimensions.

The first integration targets Afar's current single-output model. Keep component
state associated with the actual output identity, without inventing multi-output
or workspace-switching behavior.

## Desktop background blur

Desktop background blur is a compositor rendering capability. Client-side
backdrop effects sample only a client's own surface content; they do not provide
access to other applications or the desktop behind a shell surface.

Toolkits that request `org_kde_kwin_blur_manager` must adapt to Afar's standard
`ext_background_effect_manager_v1` v1 manager to receive compositor background
blur. Afar does not implement the KDE blur manager protocol.

The nested and direct-display sessions publish the manager before launching the
shell. Its initial capabilities are empty until the GLES renderer has compiled
the blur shaders and provides framebuffer blits and exportable fences. Clients
must observe subsequent capability events. Graphics-device retirement withdraws
Blur; successful replacement restores it without discarding committed regions.
The Pixman renderer does not provide desktop blur.

For each mapped surface that needs background blur:

1. Bind the manager and create one background-effect object with
   `get_background_effect`.
2. Construct a `wl_region` in surface-local logical coordinates and pass it to
   `set_blur_region`. The initial region is empty; there is no implicit full-window
   blur. Region contents are copied, so the `wl_region` can be destroyed afterward.
3. Commit that `wl_surface` to apply the pending region. Update the region
   with the component's logical size and material shape. Use region subtraction
   for holes rather than making unrelated transparent pixels request blur.
4. Set a null region to disable blur, or destroy the effect object. Removal takes
   effect on the next surface commit.

Layer surfaces, managed toplevels, popups and their child subsurfaces can request
blur independently. Each effect samples content below its own position in the
surface tree, including already-painted ancestors and lower siblings. Standard
subsurface position, stacking and synchronization rules apply: a synchronized
child's pending region waits for the ancestor commit that applies its state.
Regions remain surface-local logical coordinates when buffer scale, transform
or viewport size differs; do not add the child's position relative to its parent.
The client remains responsible for effects between elements drawn inside a
single surface.

Afar samples only scene content below the requesting surface, clips the blur to
the committed region and surface bounds, infers independent rounded-rectangle
SDF masks for multi-pill rounded strip regions (such as multi-pill top bars),
and honors compositor rounding, motion and surface opacity. Background damage
also refreshes the filter's sampling margin. GLES uses a cached multi-level
Dual-Kawase pyramid (`1/2 -> 1/4 -> 1/2`, with an automatic `1/8` level for
large blur radii) without CPU readback or waits in the effect path; idle effects
do not schedule frames. Native window opening and closing compose the surface
tree and its effects before applying group opacity. Normal desktop blur and
closing pictures are excluded from the session-lock scene.

Shell code owns its translucent color, material regions and visibility. It must
not capture the desktop to simulate this effect.

### Composable optical backdrops (`afar_backdrop_v1`)

For shells and clients that need customizable cross-window optical materials
beyond `ext-background-effect-v1` (such as Apple-style Liquid Glass edge
refraction, chromatic dispersion, sharp-edge/frosted-center blending, per-corner
or superellipse radii, backdrop color grading/tinting, directional rim sheen and
caustics, or micro-grain), Afar also publishes the MIT-licensed
`afar_backdrop_manager_v1` (v1) protocol:

1. Bind `afar_backdrop_manager_v1` and observe `capabilities` bitflags (`blur`,
   `refraction`, `dispersion`, `color_adjust`, `specular`, `per_corner_radius`,
   `noise`). Capabilities track the same GLES readiness and suspension lifecycle
   as `ext_background_effect_manager_v1` (empty on Pixman or suspended GPU).
2. Create a per-surface controller with `get_backdrop(surface)` and one or more
   reusable descriptors with `create_region()`.
3. Configure geometry (`set_rect`, optional `set_corner_radius`,
   `set_corner_exponent`) and only the optical setters needed (`set_blur`,
   `set_refraction`, `set_dispersion`, `set_color_adjust`, `set_tint`,
   `set_specular`, `set_noise`); unset parameters remain neutral.
4. Call `add_region(region)` (up to 32 per surface; snapshots by value so the
   same `afar_backdrop_region_v1` can be mutated and reused across multiple
   pills) and commit the `wl_surface`. Each commit cycle with `clear` or
   `add_region` atomically replaces the committed region list; ordinary repaint
   commits preserve it.

When a surface commits a non-empty `afar_backdrop_v1` region list, it takes
precedence over `ext-background-effect-v1` on that surface without double
capturing; clearing or destroying it falls back to any committed
`ext-background-effect-v1` blur region. On GLES, lenses that require sharp rim
refraction (`edge_frost < 1.0`, `frost < 1.0`, or `blur_radius = 0`) retain a
1:1 sharp capture alongside the Dual-Kawase blur pyramid and blend both textures
in a single composite pass; pure blur surfaces do not allocate the 1:1 texture.

## Notification ownership

Notification delivery belongs to a shell component or an independent notification
daemon. It owns `org.freedesktop.Notifications` on the session D-Bus and implements
the [Desktop Notifications specification](https://specifications.freedesktop.org/notification/latest-single/).
Notification content travels from applications to that service, not through
Afar's control protocol.

The shell owns notification presentation, expiration, actions, history and
do-not-disturb policy. Notification surfaces use standard Layer Shell placement
and input regions. Passive notifications must not request exclusive keyboard
focus or reserve workspace area. Afar owns surface stacking, input routing and
session-lock exclusion; notification content does not receive a lock-screen
exception. No notification-specific Afar command or event is needed.

An isolated integration run must use a separate session bus if it starts a
notification server, so it does not replace the user's active notification
service. Notification delivery and UI belong to external shell or daemon
implementations and are not provided by Afar.

## Existing control contract

Use `AFAR_CONTROL_SOCKET` exactly. Do not select another running instance by
scanning runtime directories when an explicit endpoint was provided.

The transport is a Unix stream with one UTF-8 JSON object per line, protocol v1.
A request has exactly `v`, `id`, `method` and `params`. Existing limits are 64 KiB
per request, 1 MiB per response/event, and 4 MiB queued output per subscriber.
A slow subscriber can be disconnected instead of retaining unbounded events.

Start with `hello` and check the returned session identity and supported actions:

```json
{"v":1,"id":"shell-hello-1","method":"hello","params":{}}
```

Use a dedicated subscription connection for the desktop model:

```json
{"v":1,"id":"shell-watch-1","method":"events.subscribe","params":{}}
```

Subscription returns the initial snapshot at the subscription boundary. Apply it
before later `desktop.changed` events. Do not fetch `state.get` and subscribe
later as two independent steps; changes could occur between them.

The snapshot contains `revision`, `windows` (interactive spaces only; Agent Space
windows are excluded), `focused_window`, `outputs`, `focused_output`, `active`,
`locked`, `active_space`, `agent_view`, `spaces`, and `configuration`. A window
record contains:

- `id`, `space`, `backend`, `x11_window_id`, `title`, `app_id`, and `parent`.
- `output`: the assigned output name, including while minimized or unplaced, or
  `null` when no output is available.
- `app_menu`: `null` or `{"service_name":"org.example.App","object_path":"/MenuBar"}`.
- `minimized`, `minimized_requested`, and `always_on_top`.
- `geometry`, `mode`, and `pending`.

`backend` is `wayland` or `xwayland`; `mode` is `normal`, `maximized` or
`fullscreen`. Geometry is logical placement plus committed content dimensions,
not interpolated animation geometry. `pending` describes an outstanding mode or
size intent. It is not proof of completed rendering or presentation.

`app_menu` is the session-bus address advertised for the native toplevel's root
surface through KDE AppMenu v2. XWayland records contain `null`. `set_address`
applies without a surface commit; address changes and clearing use the existing
`window.upsert` event. The last setter owns the association: releasing an older
object cannot clear a newer address, while releasing the current object clears
it. Invalid addresses also clear it. The association survives unmap/remap while
its surface and AppMenu object remain alive. Afar does not connect to D-Bus or
read menus; the shell owns service lifetime tracking and menu interaction.

Treat window IDs as opaque handles valid for one mapped lifetime inside one
`hello.session`. A remapped application gets another handle. Do not persist window
handles across sessions or use array indices as identities. The snapshot includes
mapped unplaced and minimized windows and dialogs; task-list grouping is shell
presentation policy. Layer surfaces themselves are not managed toplevel records.

Events use the existing envelope:

```json
{"v":1,"event":"desktop.changed","data":{"revision":"42","changes":[{"type":"focus.changed","focused_window":"w7"}]}}
```

Supported change types are `window.upsert`, `window.remove`, `order.changed`,
`focus.changed`, `outputs.changed`, `focused_output.changed`, `session.changed`,
`spaces.changed`, `configuration.changed`, and
`configuration.finished`. Apply a batch atomically. Revisions are decimal strings
and must advance contiguously. On disconnect, a gap, or an invalid stream, discard
the incomplete projection and establish a fresh subscription snapshot. There is
no approved event replay/resume request. A changed session identity invalidates
all previous handles and cached desktop state.

`outputs` is sorted by output name; `outputs.changed` replaces the entire array.
`focused_output` names the current operation-target output, or is null without
an available output. Its changes use `focused_output.changed`. Window assignment
changes use `window.upsert` in the same batch.

The IPC client owns persistent framing, bounded buffering and event-loop wakeup.
Do not interpret an idle stream as a dead compositor. The current Rust `Client`
is blocking: command exchanges have finite timeouts, while a successful
subscription disables the idle read timeout for `next_event()`. Put the event
reader on an I/O worker and arrange a shutdown wakeup; do not block the UI
thread or add polling to keep an idle subscription alive. A failed or incomplete
exchange does not authorize continuing with a partially decoded frame.

### Task-list actions

Use a separate request connection so a blocked subscription reader cannot delay
button actions. Every task-list command supplies the selected handle explicitly:

```json
{"v":1,"id":"shell-focus-1","method":"command.execute","params":{"action":"window.focus","args":{},"target":"w7"}}
{"v":1,"id":"shell-restore-1","method":"command.execute","params":{"action":"window.set_minimized","args":{"minimized":false},"target":"w7"}}
{"v":1,"id":"shell-close-1","method":"command.execute","params":{"action":"window.close","args":{},"target":"w7"}}
```

To activate a minimized window, restore it and then request focus, checking both
responses. Do not silently retarget a failed action to the currently focused app.
Use the event stream to render the resulting state. An `accepted` outcome can
still require a client commit; `window.close` is a request, not an instruction to
remove the button before the window actually unmaps.

Relevant actions also include `window.set_mode`, `window.toggle_fullscreen`,
`window.toggle_maximized`, `window.toggle_floating`,
`window.toggle_always_on_top`, `space.switch`, `space.step`,
`window.move_to_space`, and the layout actions advertised by `hello`. Interactive
space membership (`space`, `spaces`, `active_space`) is exposed in snapshots and
`spaces.changed`, while floating/tiled membership and per-window icons remain
outside the snapshot; shells should not derive membership from rectangle shape.

### Dock targets and external switcher presenter

External shells can integrate with compositor window-minimize transitions and
window switching using dedicated `afar-control` methods:

- `shell.set_dock_targets`: Publish logical dock/taskbar item bounds
  (`output?`, `windows?: [{id, x, y, width, height}]`,
  `apps?: [{app_id, x, y, width, height}]`) up to 256 combined entries per
  connection so minimize/restore animations target live panel/dock buttons.
- `switcher.set_presenter`: Request or release ownership of the interactive
  window-switcher UI (`{"enabled": true|false}`).
- `switcher.action`: Confirm or cancel an active switcher session owned by the
  presenter (`{"session": "<counter>", "action": "confirm"|"cancel", "window"?: "<foreign_identifier>"}`).

External shells can also inspect or modify configuration and output scaling via
`config.get`, `config.apply`, `config.check`, `config.reload`, and
`output.set_scale`.

### Application launch

Application discovery, display names, search ranking, icons and desktop-entry
handling belong to the shell. Submit an already resolved argument vector through
`app.spawn`; no window target is accepted:

```json
{"v":1,"id":"shell-launch-1","method":"command.execute","params":{"action":"app.spawn","args":{"argv":["example-application","--example-option"]}}}
```

The example names no default application. Do not hardcode a particular terminal
or turn argument arrays into shell command strings. Afar's existing launch worker
sets the application session environment. Preserve literal arguments and avoid
shell expansion when preparing a launch request.
A successful launch does not itself establish an associated window handle.

### Runtime global shortcuts

Shell components own their activation behavior. A running client can register a
shortcut on an ordinary Afar IPC connection and handle its activation event:

```json
{"v":1,"id":"register-launcher","method":"shortcuts.register","params":{"id":"launcher","trigger":"Super+Space"}}
```

The result is `{"id":"launcher","trigger":"Super+Space"}`. A binding belongs to
the registering connection and ends when that connection disconnects. A client
must keep the connection open and read its events. Registration does not change
KDL or start another shell process.

```json
{"v":1,"event":"shortcut.activated","data":{"id":"launcher","timestamp":"123"}}
{"v":1,"event":"shortcut.deactivated","data":{"id":"launcher","timestamp":"150"}}
```

Timestamps are decimal strings containing monotonic milliseconds. Deactivation
also covers cancellation. Ordinary focus changes preserve the physical press;
releases remain consumed after removal or configuration changes. Locking,
inactive input, and effective shortcut inhibition suppress activation without
releasing the reservation.

`shortcuts.unregister` accepts only `{"id":"launcher"}` and returns the same
object. Shortcut IDs contain 1–128 UTF-8 bytes without NUL; IDs are unique within
the registering connection. A connection may own up to 64 bindings; the session
may have up to 256 runtime bindings. Duplicate IDs return `duplicate_shortcut`,
conflicting triggers return `shortcut_conflict`, missing unregister targets return
`not_found`, invalid parameters return `invalid_params`, and exhausted budgets
return `resource_limit`.

The occupancy query uses the same KDL key parser and checks current configuration
bindings, including defaults, and all accepted runtime bindings:

```json
{"v":1,"id":"check-launcher","method":"shortcuts.check","params":{"trigger":"Super+Space"}}
```

It returns `{"trigger":"Super+Space","occupied":false}` when free, or `true`
when reserved. Querying does not reserve a trigger; registration checks conflicts
atomically. `Super+Space` and `Super+space` refer to the same key. IPC stays at
version 1; these methods do not add window command actions.

Configured bindings take precedence. If a hot reload introduces a conflict with
an existing runtime binding, Afar ends any activation, removes that binding, and
sends its owner:

```json
{"v":1,"event":"shortcut.revoked","data":{"id":"launcher","reason":"configuration_conflict"}}
```

The CLI can query a trigger or hold an event connection:

```sh
afar-ctl shortcuts check --trigger Super+Space
afar-ctl shortcuts listen --id launcher --trigger Super+Space
```

`listen` writes the registration result followed by event frames. Exiting closes
the connection and releases its binding. The Rust client exposes
`next_shortcut_event`; clients combining shortcut and desktop notifications on one
connection can use `next_notification`.

### Standard XDG portals (`GlobalShortcuts`, `Settings`, `Inhibit`, `ScreenCast`, and `Screenshot`)

Afar provides two `xdg-desktop-portal` backend services covering five standard
interfaces:

- **`GlobalShortcuts`, `Settings`, & `Inhibit`**
  (`org.freedesktop.impl.portal.desktop.afar`): Runs inside `afar`.
  - `GlobalShortcuts` (v1) shares shortcut trigger validation, occupancy, core
    input routing, and configuration precedence with KDL bindings and
    `shortcuts.*` RPCs. The backend accepts supported `preferred_trigger` values
    in XDG shortcut syntax (e.g. `LOGO+space`) and does not advertise version 2
    `ConfigureShortcuts`.
  - `Settings` (v1) publishes `org.freedesktop.appearance` (`color-scheme`,
    `accent-color`, `contrast`, and `reduced-motion` derived from
    `animations.enabled`) with live `SettingChanged` signals on KDL reload.
  - `Inhibit` implements `Inhibit` (requests containing the `Idle` bit `8` hold
    compositor `ext_idle_notify_v1` idle inhibition until `Request.Close` or
    caller disconnect; non-idle-only requests are rejected with `NotSupported`)
    and `CreateMonitor` / `StateChanged` / `QueryEndResponse` (reporting
    `screensaver-active` from `ext_session_lock_v1` lock state and
    `session-state`).
- **`ScreenCast` & `Screenshot`**
  (`org.freedesktop.impl.portal.desktop.afar.screencast`, provided by
  `afar-portal`):
  - `ScreenCast` (v3) bridges standard Wayland screen capture to PipeWire
    streams, supporting an optional `--access-backend` D-Bus selector for
    shell-provided capture prompts.
  - `Screenshot` (v3) exposes `AvailableTargets = 7` (`Screen` `1` | `Window`
    `2` | `Area` `4`, omitting `Active Window` `8`), implements `Screenshot`
    with optional `target` selection (one-shot PNG capture via
    `ext_image_copy_capture_v1`, `Access` selection for windows/interactive
    mode, and frozen-screen `zwlr_layer_shell_v1` drag-to-crop selection for
    `Area`), and implements `PickColor` (frozen fullscreen overlay with
    `wp_cursor_shape_v1` crosshair cursor and pixel RGB sampling).

Install `data/afar.portal` and `data/afar-screencast.portal` under
`$datadir/xdg-desktop-portal/portals/`, `data/afar-portals.conf` under
`$datadir/xdg-desktop-portal/` (routing `GlobalShortcuts`, `Settings`, and
`Inhibit` to `afar`, `ScreenCast` and `Screenshot` to `afar-screencast`, and
falling back to `default=gtk` for standard portals not implemented by Afar such
as `FileChooser` and `OpenURI`), and
`data/org.freedesktop.impl.portal.desktop.afar.screencast.service` under the
D-Bus session services directory when packaging an Afar desktop session. Test
nested instances with an independent D-Bus session to keep portal routing
separate from any host desktop session.

Compositor KDL remains the authoritative source for bindings, layout, window
rules, and compositor appearance (`config.get`, `config.apply`, `config.reload`).
Shell-local widget layout and preferences belong to the shell.

## Integration validation checkpoints

| Checkpoint | Integration focus | Acceptance criteria |
| --- | --- | --- |
| Layer panel & dock | Connect over Wayland + `afar-control`, reserve exclusive edge work areas, publish `shell.set_dock_targets` | Panel renders cleanly, windows respect work area, minimize/restore targets track dock icons, reconnect drops stale reservations |
| Task list & switcher | Maintain atomic snapshot/event projection, dispatch explicit-target `command.execute` actions, optionally drive `switcher.*` | Open, minimize, restore, close, space switches, and remap/disconnect stay consistent without stale handles |
| Launcher | Show `overlay` surface with on-demand `exclusive` keyboard focus, compose IME input, launch apps via `app.spawn` | IME composition works, apps launch cleanly, dismissal restores focus and leaves zero transparent input blockers |
| Shell restart & locking | Disconnect and reconnect shell processes; lock session with `ext_session_lock_v1` | Compositor stays operable with no shell; replacement client cleanly recovers full state; lock excludes desktop/shell overlays |

## External restart and reattachment

A restarted shell reconnects through `WAYLAND_DISPLAY` and establishes a fresh
`events.subscribe` stream on `AFAR_CONTROL_SOCKET`. Afar retires the previous
connection's surfaces, focus, dock targets, presenter claims, and exclusive
reservations automatically without requiring compositor restarts or private
reattachment handshakes.

## Integration checks

Run real Wayland-client interactions to verify protocol ordering and focus:
panel mapping/unmapping and reservation removal; launcher text composition and
focus return; surface closure on output removal; clean snapshot resubscription;
client disconnect/remap; and continued compositor operation after shell exit.
Verify direct-display KMS presentation separately from nested runs.

## Implementation references

- [Process startup](../crates/afar/src/startup.rs)
- [Application launcher](../crates/afar/src/launch/mod.rs)
- [ScreenCast portal backend](../crates/afar-portal/src/main.rs)
- [Layer surface admission and work areas](../crates/afar-core/src/wayland/layer.rs)
- [Scene ordering](../crates/afar-core/src/wayland/scene.rs)
- [Background-effect integration](../crates/afar-core/src/wayland/background.rs)
- [GPU background blur](../crates/afar-core/src/wayland/background/gles.rs)
- [Background-effect protocol and GPU regressions](../crates/afar-core/src/wayland/tests/shm/render/window/background.rs)
- [Subsurface blur and grouped animation regressions](../crates/afar-core/src/wayland/tests/shm/render/window/background/subsurface.rs)
- [Control snapshots and event production](../crates/afar/src/control.rs)
- [Wire framing and limits](../crates/afar-control/src/protocol.rs)
- [Client subscription handling](../crates/afar-control/src/client.rs)
- [Command payloads](../crates/afar-control/src/command.rs)
- [Layer lifecycle and reconnection tests](../crates/afar-core/src/wayland/tests/shm/render/window/layer.rs)
