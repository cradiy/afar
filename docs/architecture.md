# Architecture

English | [简体中文](zh-CN/architecture.md)

## Status and purpose

This document describes Afar's architecture and runtime boundaries as
implemented across the five crates in the Cargo workspace (`afar-core`, `afar`,
`afar-control`, `afar-protocols`, and `afar-portal`).

Afar is a Linux Wayland compositor and window manager with optional XWayland
support. It provides a keyboard-first interaction model while keeping window and
shell controls accessible with a pointer and touch input. Layout selection does
not dictate the rest of the compositor architecture.

This document establishes module responsibilities, ownership invariants, and
architectural boundaries. Exact wire contracts and schemas are specified in
[configuration-control-layouts.md](configuration-control-layouts.md),
[shell-integration.md](shell-integration.md), and
[agent-spaces.md](agent-spaces.md); governance and protocol-approval rules live
in [constraints.md](constraints.md).

## System boundaries

```mermaid
flowchart TB
    Clients["Wayland Applications"] --> Core
    XClients["X11 Applications"] --> XW["XWayland and XWM Integration"]
    XW --> Core
    Input["Keyboard, Pointer, Touch, Tablet"] --> Core
    Policy["Interaction Policy, Layouts, Bindings, Spaces"] <-->|"Internal Typed Operations"| Core
    Ctrl["afar-control v1 Server and afar-ctl"] <-->|"JSON Lines over Unix Socket"| Policy
    Agent["Agent Space Runtimes (Isolated Outputs and Seats)"] <-->|"Virtual Output, Isolated Seat, agent-N.sock"| Core
    Shell["External Desktop Shell"] <-->|"Wayland and afar-control v1"| Core
    Portal["Portal Backends (GlobalShortcuts and afar-portal)"] <-->|"D-Bus and Standard Wayland"| Core
    Core["Compositor Core and Authoritative Desktop State (afar-core)"] --> Scene["Scene, Appearance Effects, and Rendering"]
    Scene --> Backend["Output and Presentation Backend (Nested / DRM)"]
```

Core state management, built-in policies and layouts, scene composition, control
handling, and display backends run in the compositor process (`afar` +
`afar-core`). External desktop shells run as separate Wayland client processes.
XWayland runs as an optional child server managed by compositor integration.
`ScreenCast` D-Bus requests run in the companion `afar-portal` binary using
standard Wayland capture interfaces and PipeWire.

| Area | Responsibility | Must not own |
| --- | --- | --- |
| Backend | Session/device access, output discovery, physical input events, rendering and presentation resources | Workspace or layout policy |
| Protocol integration | Wayland objects, request validation, pending/committed protocol state | A second desktop window model |
| Desktop state | Window identity and lifecycle, space membership, focus, stacking, output assignment | Shell widget state |
| Interaction policy | Layout state, navigation choices, binding modes, configuration settings, workspace transitions | Raw client resources or security authority |
| Command handling | Resolve intent and targets, authorize, apply operations, expose outcomes | A separate window-operation implementation per caller |
| Scene and effects | Visual composition, damage, clipping, titlebars, background blur, animation samples, hit-test transforms | Independent logical window ownership |
| Agent Spaces | Per-space virtual outputs, isolated Wayland seats/sockets, offscreen capture, view/takeover overlays, lifetime reclamation | Direct mutation of interactive desktop focus or clipboard |
| XWayland integration | X server lifecycle and X window-manager responsibilities, translated into core operations | A parallel workspace/focus system |
| Shell & portals | Panels, docks, launchers, notification UI, D-Bus desktop portals | Authoritative desktop state or direct device access |

## Workspace structure and protocol baseline

The Cargo workspace contains five member crates:

- `crates/afar-core`: Wayland display server (`WaylandServer`), state/window/
  space lifecycle, input/focus/grab routing, scene composition (Pixman and GLES
  appearance/blur renderers), DRM/libinput/libseat/Winit backend helpers,
  XWayland/XWM integration, and Agent Space runtimes.
- `crates/afar`: Main compositor executable (`afar`), KDL 2 configuration loader
  and atomic hot-reload owner, built-in layout/navigation policy, `afar-control`
  v1 server, non-blocking application launch worker, and
  `org.freedesktop.impl.portal.GlobalShortcuts`,
  `org.freedesktop.impl.portal.Settings`, and
  `org.freedesktop.impl.portal.Inhibit` backends.
- `crates/afar-control`: Shared `afar-control` v1 protocol framing, action
  definitions, client implementation, and `afar-ctl` CLI binary.
- `crates/afar-protocols`: Wayland protocol bindings generated via
  `wayland-scanner` (`appmenu`, `afar-appmenu-v1`, `afar-always-on-top-v1`,
  `afar-backdrop-v1`, `xdg-session-management-v1`, `hyprland-focus-grab-v1`,
  `hyprland-global-shortcuts-v1`).
- `crates/afar-portal`: Standalone `org.freedesktop.impl.portal.ScreenCast` and
  `org.freedesktop.impl.portal.Screenshot` (including `PickColor`) service over
  standard Wayland protocols and PipeWire.

### Backend modes and rendering

Afar uses Smithay building blocks alongside Afar-owned desktop state, scene
composition, and policy across two execution environments:

- **Nested Wayland**: Runs inside an existing Wayland session via the Winit
  Wayland backend for isolated development and testing. Host devices and final
  composition remain under the host compositor.
- **Standalone direct display**: Uses DRM/KMS, GBM, udev, libseat, and libinput
  for direct hardware outputs and physical input devices.

Both environments share the core desktop model, scene graph, and policy code.
No X11 compositor host backend is supported.

Rendering supports Pixman software composition and GLES hardware rendering
(including rounded corners, focus rings, drop shadows, server-side titlebars,
grouped transitions, multi-level Dual-Kawase desktop background blur, and
composable optical backdrop effects such as dual-texture refractive liquid glass
when supported by the GLES backend). Direct-display outputs also support decoupled render/scanout GPU selection
(`gpu { mode "hybrid" | "integrated" | "discrete"; render-device ... }` with
linear DMA-BUF cross-GPU scanout transfer and CPU fallback when the render GPU
differs from the KMS display card), DRM hardware cursor planes, DRM overlay
plane promotion for unobstructed DMA-BUF surfaces above the composited primary
plane (validated per frame via atomic `TEST_ONLY` with per-surface `ZeroCopy`
presentation feedback and automatic GLES fallback; bypassed during cross-GPU
transfer), single-surface fullscreen direct scanout validated via atomic
`TEST_ONLY` (paired with per-surface `zwp_linux_dmabuf_feedback_v1` `SCANOUT`
preference tranches and automatic GLES fallback; bypassed during cross-GPU
transfer), per-output adaptive sync (VRR via `VRR_ENABLED` in always-on or
fullscreen `on-demand` modes), DRM connector `"content type"` signaling from
`wp_content_type_v1` hints on foreground fullscreen surfaces, and atomic
asynchronous page flips (`DRM_MODE_PAGE_FLIP_ASYNC`) when requested by
fullscreen clients through `wp_tearing_control_v1`. Multi-card simultaneous KMS
scanout, real-hardware multi-GPU performance/sync acceptance, and wide-gamut/HDR
color conversion remain outside current advertised guarantees until explicitly
verified on target hardware.

### Implemented Wayland and XWayland baseline

`WaylandServer` exposes standard and scoped protocols cleanly partitioned by
client connection:

- **Core surfaces & shells**: `wl_compositor`, `wl_subcompositor`, `wl_shm`,
  `wl_output`, `wl_seat`, `xdg-shell`, `zwlr_layer_shell_v1`,
  `xdg-decoration`, `xdg-dialog`, `xdg-foreign`, `xdg-activation`,
  `xdg-session-management-v1`, `zwlr_foreign_toplevel_management_v1`,
  `xdg_toplevel_icon_v1`, `xdg_toplevel_tag_v1`, KDE `org_kde_kwin_appmenu`
  (plus Afar-scoped appmenu / always-on-top integration bindings).
- **Input & text**: Keyboard/pointer/touch seats, `ext_transient_seat_v1`,
  `zwp_text_input_v3`, `zwp_text_input_v1`,
  `zwp_input_method_v2`, `zwp_virtual_keyboard_v1`, `zwlr_virtual_pointer_v1`,
  `zwp_pointer_constraints_v1`, `zwp_relative_pointer_v1`, `wp_pointer_warp_v1`,
  `zwp_pointer_gestures_v1`, `zwp_tablet_v2`, `zwp_keyboard_shortcuts_inhibit_v1`,
  `zwp_input_timestamps_v1`, `hyprland_focus_grab_v1`,
  `hyprland_global_shortcuts_v1`.
- **Session, idle, effects & presentation**: `ext_session_lock_v1`,
  `ext_idle_notify_v1`, `kde_idle`, `wp_security_context_v1`,
  `ext_background_effect_manager_v1`, `afar_backdrop_manager_v1`,
  `wp_color_management_v1` (v2, verified
  sRGB subset: `perceptual`, `parametric`, `srgb` primaries, `gamma22` transfer
  function), `wp_color_representation_v1`
  (`premultiplied_electrical` + `identity`/`full`), `wp_viewporter`,
  `wp_fractional_scale_v1`,
  `wp_presentation`, `wp_commit_timing_v1`, `wp_fifo_v1`,
  `wp_tearing_control_manager_v1` (advertised on DRM devices reporting
  `AtomicASyncPageFlip`), `zwp_linux_dmabuf_v1`, `wp_linux_drm_syncobj_v1`.
- **Capture & output management**: `zwlr_screencopy_manager_v1`,
  `ext_image_copy_capture_manager_v1`, `zwlr_export_dmabuf_manager_v1`,
  `zwlr_output_management_v1` (v4, including `make`/`model`/`serial_number`,
  `release`, and `adaptive_sync`), `zwlr_output_power_management_v1`,
  `zwlr_gamma_control_manager_v1`, `wp_drm_lease_device_v1` (direct primary
  DRM devices, exposing connected `non-desktop` connectors to unrestricted
  clients while excluding leased CRTCs from desktop planning).
- **Selection & Bell**: `wl_data_device`, `zwp_primary_selection_v1`,
  `xdg_system_bell_v1`.

Per-client surface identities are tracked by backend `ObjectId` (preserving client
identity and generation against numerical ID reuse) rather than bare numeric
IDs.

## State ownership

The compositor event loop is the sole writer of authoritative desktop state.
Protocol dispatch, input, backend notifications, configuration candidates, and
control requests apply transitions at well-defined loop boundaries. Workers (file
reload preparation, process launching) prepare results off-thread without
mutating live windows or publishing independent desktop state.

| State | Owner | Relevant distinction |
| --- | --- | --- |
| Client surface and role state | Protocol integration | A protocol object is not necessarily a mapped desktop window |
| Managed window identity and mapping | Desktop state | Unmapping and destruction are separate transitions |
| Space membership and output relationships | Desktop state | Display hardware identity is not space identity |
| Keyboard focus, pointer focus, grabs, text-input focus | Core input state | Related focus states must not be collapsed into one variable |
| Layout ordering, column widths, master ratios, floating geometry, scroll offset | Built-in layout policy | Policy state is separate from client buffer dimensions |
| Current accepted placement and stacking | Desktop state | Requested geometry may differ from committed client content |
| Damage, render resources, presentation tracking | Scene/backend | CPU/GPU submission is not completed display presentation |
| Launcher query, task bar, dock targets UI, widget state | External shell | Reconstructible after shell reconnect |
| Compositor settings and revisions | Configuration owner | Settings clients submit KDL/reload requests instead of mutating live policy directly |

Logical desktop transitions update ownership, focus, and placement coherently
before publishing `desktop.changed` batches to subscribers. Client configure
acknowledgement, buffer commits, and presentation remain asynchronous so the
compositor never stalls waiting on an application resize.

## Windows and surfaces

Window lifecycles distinguish surface creation, initial configure, mapping,
buffer updates, unmapping, remapping, minimization (independent vs ancestor
inherited), and destruction. A client can disconnect during any phase; cleanup
is owned by each relationship and never relies on graceful teardown messages.

For native clients, Afar enforces `xdg-shell` configure/acknowledge/commit
ordering and distinguishes logical window geometry from surface buffer extents.
Toplevels, dialogs/transients, subsurfaces, popups, and layer-shell surfaces obey
distinct placement, stacking, focus, and modal-grab rules.

## Input and commands

Input processing evaluates session-lock state, active seat status, grabs, global
shortcuts, binding chords, and text-input focus explicitly before routing
events:

- Consumed shortcut/binding presses track per-key ownership until release so
  applications never receive orphan releases or stuck modifiers across focus,
  inhibition, or configuration changes.
- Discrete desktop actions from keyboard bindings, pointer actions, shell dock
  interactions, and `afar-control` requests share the same typed command
  dispatcher (`Action` / policy execution).
- Continuous interactive move/resize operations run on a direct typed path
  without IPC serialization or string parsing per pointer motion event.
- Application launches (`spawn-at-startup`, `app.spawn`, `agent.spawn`) execute
  on an asynchronous launch worker without blocking input dispatch or frame
  callbacks.

## Spaces and layouts

Afar separates spaces into two explicit pools:

1. **Interactive Spaces (`SpaceKind::Interactive`)**: Slotted user workspaces
   (`1..=9`) switched via `space.switch` / `space.step` (`Super+1..9`,
   `Super+Page_Up` / `Super+Page_Down`, `window.move_to_space`). Switching
   spaces preserves per-space layout state and focus while hiding non-active
   interactive windows cleanly.
2. **Agent Spaces (`SpaceKind::Agent`)**: Headless virtual workspaces with
   isolated virtual outputs, isolated `wl_seat` instances (with
   compositor-backed `zwp_text_input_v3`), isolated clipboard/primary-selection
   scopes, dedicated Unix Wayland sockets, offscreen PNG capture, and explicit
   human view/takeover modes. See [agent-spaces.md](agent-spaces.md).

Built-in interactive layout strategies run in-process:

- `scrolling` (default): Horizontal scrolling columns with configurable
  column-width presets, column joining/splitting, tabbed columns, viewport
  centering, and offscreen reveal on focus.
- `master-stack`: Master/stack split arrangement with configurable ratio and
  gaps.
- `floating`: Freely placed logical geometry with directional/cycle focus,
  snap-zone picker, edge-maximize, and keyboard/pointer move/resize.

Windows can also carry per-window floating overrides (`window.toggle_floating`,
`window.set_floating`) and always-on-top overrides independently of maximizing
or fullscreen modes. Nested sub-spaces, multi-output independent workspace
switching, external out-of-process layouts, and session-wide window restoration
remain unresolved open design topics.

## XWayland

XWayland runs as an optional managed child X server (`--xwayland`). XWM
integration translates X11 window lifecycles, activation, transient stacking,
hints, and geometry requests into Afar's core window model, classifying
override-redirect surfaces separately from managed layout windows. Native
Wayland clients remain isolated and manageable if XWayland exits unexpectedly.

Clipboard/selection sharing and input across the X11 boundary are isolated per
compatibility path; X11 clients sharing one XWayland server do not gain native
Wayland client isolation, and X11/XIM composition acceptance remains distinct
from native `zwp_text_input_v3`. Agent Spaces do not currently expose isolated
XWayland instances.

## Shell, portals, and control integration

External shells connect as ordinary Wayland clients alongside the `afar-control`
v1 Unix socket (see [shell-integration.md](shell-integration.md)). The
compositor remains fully operable if the shell disconnects or restarts, and a
reconnecting shell restores its projection atomically via `events.subscribe`.

Desktop portal integration uses standard `xdg-desktop-portal` interfaces:

- `org.freedesktop.impl.portal.GlobalShortcuts`,
  `org.freedesktop.impl.portal.Settings`, and
  `org.freedesktop.impl.portal.Inhibit` run in `afar`, sharing the shortcut
  parser/precedence engine, live KDL appearance settings (`color-scheme`,
  `accent-color`, `contrast`, `reduced-motion`), compositor idle inhibition, and
  `ext_session_lock_v1` lock monitoring.
- `org.freedesktop.impl.portal.ScreenCast` and
  `org.freedesktop.impl.portal.Screenshot` v3 (`Screen`, `Window`, `Area`, and
  `PickColor`) run in `afar-portal` over standard Wayland capture/layer-shell
  protocols and PipeWire.

Notifications, audio/network/power UI, and lock-screen visual authentication
surfaces are external to the compositor core; `ext_session_lock_v1` enforcement
remains strictly inside `afar-core`.

## Configuration, automation, and extensions

- **Configuration**: Handled by the KDL 2 configuration owner in `crates/afar`,
  supporting startup validation, directory-aware file watching, atomic candidate
  swap, and `config.check` / `config.reload` / `config.get` / `config.apply`.
- **Control (`v: 1`)**: Exposed on `$XDG_RUNTIME_DIR/afar-<session>/control.sock`
  for same-user automation, `afar-ctl`, external shells, and Agent Space
  drivers. See [configuration-control-layouts.md](configuration-control-layouts.md).
- **Proposed extensions**: Language-neutral external layout/rule/command
  provider plugins and authenticated session-unlock IPC remain unimplemented
  proposals requiring separate wire-contract confirmation.

## Open architectural decisions

The following capabilities remain unresolved design work and are not part of
the current implementation:

| Decision | Scope / Dependency |
| --- | --- |
| Multi-output space policy | Independent-output switching vs unified space sets, and hotplug/unplug migration rules |
| Nested spaces & window groups | Arbitrary space nesting and persistent cross-session workspace restoration |
| Session unlock authentication protocol | IPC schemas and authentication-service handshakes for `token` / PAM-backed unlock |
| External process provider protocol | Wire schemas, registration, execution budgets, and commit handshakes for out-of-process layout/rule plugins |
| X11/XIM input-method bridge | End-to-end X11 text composition acceptance |
| Hardware & performance baselines | Direct-display multi-head benchmarks, explicit sync/VRR/color management, and direct scanout verification |
