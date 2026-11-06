# Architecture

## Status and purpose

This document defines Elara's intended architecture. The Cargo workspace currently
contains the `elara-core` lifecycle library, not a running compositor. Its verified
scope is described below; other components and gates remain planned work.

Elara is a Linux Wayland compositor and window manager with XWayland support.
It provides a keyboard-first interaction model and aims to offer a familiar,
fully mouse-accessible desktop through its default shell. Layout choice must not
determine the entire compositor architecture.

This document establishes responsibilities and internal design constraints. It
does not define or approve public commands, IPC messages, protocol versions, or
configuration schemas. The approval rules in [constraints.md](constraints.md)
apply before those contracts are implemented.

## System boundaries

```mermaid
flowchart TB
    Clients[Wayland applications] --> Core
    XClients[X11 applications] --> XW[XWayland and XWM integration]
    XW --> Core
    Input[Keyboard, pointer, touch] --> Core
    Policy[Interaction policies and layouts] <-->|Internal typed operations| Core
    Shell[Replaceable GPUI shell] <-->|Wayland and approved control API| Core
    CLI[CLI and automation] <-->|Approved control API| Core
    Core[Compositor core and authoritative desktop state] --> Scene[Scene, effects, and rendering]
    Scene --> Backend[Output and presentation backend]
```

The core, built-in policies, scene integration, and backend initially live in one
compositor process. The shell is a separate Wayland client process. XWayland is
a separate server process managed by compositor integration. Future external
extensions are not part of the initial implementation.

Logical modules should follow the boundaries below. They are not a mandate to
create one crate per row or to scaffold empty packages.

| Area | Responsibility | Must not own |
| --- | --- | --- |
| Backend | Session/device access, output discovery, input events, rendering and presentation resources | Workspace or layout policy |
| Protocol integration | Wayland objects, request validation, pending/committed protocol state | A second desktop window model |
| Desktop state | Window identity and lifecycle, space membership, focus, stacking, output assignment | Shell widget state |
| Interaction policy | Layout state, navigation choices, binding modes, rule proposals | Raw client resources or security authority |
| Command handling | Resolve intent and targets, authorize, apply operations, expose outcomes | A separate window-operation implementation for each caller |
| Scene and effects | Visual composition, damage, clipping, animation samples, hit-test transforms | Independent logical window ownership |
| XWayland integration | X server lifecycle and X window-manager responsibilities, translated into core operations | A parallel workspace/focus system |
| Shell | Panels, launcher, task UI, notifications UI, settings UI | Authoritative desktop state or direct device access |

## Foundation and backend scope

Use Smithay as the compositor foundation. It supplies backend, Wayland, and
XWayland building blocks; Elara supplies desktop state and interaction policy.
Its documented event-loop model supports a central mutable state driven by
sequential callbacks. See the [Smithay documentation](https://smithay.github.io/smithay/smithay/).
The lifecycle library pins Smithay 0.7.0 with default features disabled and only
`wayland_frontend` enabled. Resolved dependencies are recorded in `Cargo.lock`.

### Current lifecycle foundation

The workspace has one member, `crates/elara-core`, with dependencies and lints
managed in the root manifest. It provides `WaylandServer`, which owns an isolated
Wayland display and dispatch state, accepts connected Unix streams, and exposes
its poll descriptor for integration with the compositor event loop.

Its protocol baseline is standard `wl_compositor` v5 and `wl_subcompositor` v1,
plus backend-managed `wl_display` and `wl_registry`. It introduces no Elara wire
protocol. Surface commits are handled by Smithay's protocol state; this layer does
not render content or signal presentation.

Per-client compositor state belongs to backend-managed client data. Elara indexes
live surfaces by backend `ObjectId`, preserving client identity and object
generation instead of using a reusable numerical protocol ID. Destruction removes
the index entry. Smithay owns the surface tree and its parent cleanup; Elara does
not duplicate those relationships.

Real Wayland connections over Unix socket pairs verify explicit destruction,
numerical-ID reuse, disconnect isolation, parent/child/role destruction ordering,
protocol-error cleanup, disconnects with unprocessed requests, repeated tree
creation/disconnection, and display shutdown. These are protocol integration
checks, not graphical or output-backend acceptance. This foundation precedes G0;
it does not complete G0.

Two execution environments serve different purposes:

- Nested Wayland: run inside an existing Wayland session for isolated early
  development. The host controls physical devices and final presentation.
- Direct display: use DRM/KMS, session/device management, and libinput for a
  standalone desktop. This is necessary for actual desktop acceptance.

Both environments share the desktop model and policy implementation. Do not add
an X11 host backend. Select nested backend features explicitly rather than
allowing a general windowing dependency to choose X11 implicitly.

Start with a renderer supported by the selected Smithay backend. GPUI renders
shell client content; it is not the core renderer. Multi-GPU handling, explicit
synchronization, color management, and direct scanout require separate scoped
designs and hardware validation before being advertised.

## State ownership

The compositor event loop is the sole writer of authoritative desktop state.
Protocol dispatch, input, backend notifications, and authorized control requests
enter this loop. Workers return results; they do not mutate live windows or
publish their own authoritative snapshots.

| State | Owner | Relevant distinction |
| --- | --- | --- |
| Client surface and role state | Protocol integration | A protocol object is not necessarily a mapped desktop window |
| Managed window identity and mapping | Desktop state | Unmapping and destruction are separate transitions |
| Space membership and output relationships | Desktop state | Display hardware identity is not space identity |
| Keyboard focus, pointer focus, grabs, text-input focus | Core input state | Related focus states must not be collapsed into one variable |
| Layout ordering, ratios, floating geometry, scroll offset | Selected layout policy | Policy state is separate from client buffer dimensions |
| Current accepted placement and stacking | Desktop state | Requested geometry may differ from committed client content |
| Damage, render resources, presentation tracking | Scene/backend | Submission is not completed presentation |
| Launcher query, open settings view, widget interaction | Shell | Reconstructible after shell reconnect |
| Compositor settings | Core configuration owner | The settings UI submits changes instead of keeping another source of truth |

Use internal identities that cannot accidentally refer to a different object
after destruction and reuse. Keep protocol object references at the integration
boundary where practical. Do not replace explicit ownership with a shared global
lock covering the whole desktop.

A logical desktop transition updates related ownership, focus, and placement
state coherently before publishing observations. Client acknowledgement, buffer
commit, GPU work, and presentation remain asynchronous. Never block the event loop
waiting for a client to finish resizing.

## Windows and surfaces

The window lifecycle must distinguish creation, initial configuration, mapping,
updates, unmapping, remapping, and destruction. A client can disconnect during any
of these phases. Cleanup belongs to the owner of each relationship and must not
depend on receiving a graceful sequence from the client.

For native desktop windows, honor the xdg-shell configure/acknowledge/commit
sequence and distinguish window geometry from surface buffer dimensions.
See the [xdg-shell specification](https://raw.githubusercontent.com/wayland-mirror/wayland-protocols/main/stable/xdg-shell/xdg-shell.xml).
Model requested placement and committed content separately rather than assuming
that a command synchronously produces a buffer of the requested size.

Toplevels, subsurfaces, dialogs, and popups have different relationships. Only
appropriate managed toplevels participate directly in layouts. Focus and stacking
must preserve applicable parent, transient, and grab relationships.

## Input and commands

Input processing resolves the active session state, target, grabs, bindings, and
text-input state before routing an event. The implementation must define routing
for each supported combination instead of relying on a universal rule such as
"the compositor always consumes keys first."

Binding modes are explicit interaction state. Track consumed press/release pairs,
modifier transitions, cancellation, and focus changes so neither an application
nor the shell receives stuck keys. Shortcut inhibition and application grabs
need explicit policy when their protocols are introduced. Input-method behavior
must be verified with actual text composition, not only shortcut tests.

Discrete user intent uses shared typed command handling. The same operation
invoked by a binding, button, or automation request reaches the same validation
and application path. Resolve implicit targets against a defined context; an
asynchronous request must not silently retarget after focus changes.

Interactive move/resize has begin, update, complete, and cancel phases. Its
continuous path can use direct typed updates without registry lookup, string
parsing, or IPC on every pointer event. Command acceptance, state application,
and visible presentation are different outcomes; exact external reporting is a
pending protocol decision.

Application launching and desktop service calls must not block input dispatch.
Assign their asynchronous work to the appropriate shell/service or worker while
keeping window lifecycle independent of the launcher's lifetime.

## Spaces and layouts

The minimum internal model needs a unit that groups managed windows and carries
layout state. This document calls that unit a space. It does not settle whether
the user-facing product uses persistent spaces, dynamic workspaces, or another
presentation. Numbered desktops remain a possible simple interface.

Keep space identity independent of output identity so output removal does not
destroy logical window membership. Concrete activation, migration, and multi-screen
switching behavior must be decided before implementing multi-output space policy.

Built-in floating and scrolling layouts are the initial product targets. Keep
them in-process and trusted initially. A policy consumes a coherent view of
eligible windows, available area, constraints, and interaction state, then
proposes placements and navigation results. The core checks the proposal against
current identities, lifecycle, and permissions before applying it.

Policy integration must account for window insertion/removal, constraints,
interactive operations, focus navigation, and output changes. A single stateless
rectangle arrangement function is insufficient for a scrolling layout.
Fullscreen, maximization, floating overrides, and layout switching need explicit
transitions. Decide which state survives a layout switch before implementing it.

Do not specify a stable Rust plugin ABI. External layouts, WASM, scripts, nested
spaces, window groups, and session snapshots are future design topics. Built-in
policy code shares the compositor's failure domain; separation by module does
not provide crash isolation.

## Scene, coordinates, and presentation

Keep logical placements separate from visual animation state. Effects sample
accepted transitions; they do not independently change membership or keyboard
focus. Rendering and hit-testing must agree on stacking, clipping, and the
currently interactive transform. Do not animate pixels while leaving pointer
targets at unrelated positions.

Represent buffer, surface-local, desktop-logical, and output-physical coordinates
explicitly. Centralize conversions, scale/transform handling, and rounding at
their boundaries. Output scale and transform changes invalidate the affected
geometry, damage, and presentation resources together.

Schedule output work from damage, interaction, animations, and backend events.
An idle desktop should not require continuous full-scene redraw. Track frame
callbacks and presentation feedback according to their distinct contracts;
completion of CPU rendering alone establishes neither GPU completion nor display.

Output removal must release backend resources and leave managed windows
reachable. Adding an output must not require restarting clients. General
multi-output policy is pending, but these lifecycle requirements apply to any
eventual choice.

## XWayland

XWayland is a required application compatibility path. Elara must own the XWM
integration and translate X window lifecycle, activation, transient relationships,
geometry, and state requests into the same core model used by native windows.
Classify override-redirect windows and other auxiliary surfaces appropriately
instead of placing every X surface in a workspace layout.

XWayland startup, shutdown, and unexpected exit need explicit ownership. Native
Wayland clients must remain managed if the X server exits; affected X windows
must be removed coherently. Do not promise transparent X application restoration.

Clipboard, drag-and-drop, scaling, and input-method behavior across the X11
boundary need their own acceptance cases. Native text-input support does not
establish X11/XIM support. The exact input-method bridge remains a design decision.
Do not claim isolation between X clients sharing an X server.

## Shell and desktop services

The default shell uses GPUI and presents ordinary floating-window controls,
launcher, task UI, and settings. Add panels, notifications, and quick settings as
bounded capabilities. Keep shell components independently replaceable where their
responsibilities permit it; this does not require one process per widget.

Use existing Wayland mechanisms for surfaces and approved control APIs for
desktop operations. Select a concrete protocol set before implementation;
layer surfaces or privileged operations are not granted merely because an
application identifies itself as the shell.

The compositor must remain operable when the shell exits. A replacement shell
can query current state and subscribe to subsequent changes without taking
ownership of windows. Reconnection consistency, event ordering, and subscription
limits are requirements for the future control protocol, not approved schemas.

Service responsibilities such as notifications, audio, networking, power,
authentication, and portals must be assigned explicitly as they enter scope.
Reuse system interfaces where appropriate instead of putting all service logic
inside the compositor. A lock screen is a security role, not a normal overlay.

## Configuration, automation, and extensions

Configuration is intended to cover bindings, layout parameters, rules, and theme
choices. TOML is a candidate format; no schema is approved. Load and validate a
complete proposed update before replacing active configuration. A rejected update
keeps the previous valid state and reports its error; do not apply half of it.

The CLI and shell share approved operations and observations. Keep control
transport outside the core model. Transport, authentication, permissions, event
ordering, errors, and resource limits must be reviewed together before exposing
an endpoint. Same-user access alone must not imply capture or input-injection
authority.

Automation rules should react to defined state transitions. Later external
extensions require permissions and execution limits. Never run unbounded external
code synchronously inside input or frame processing.

Templates describe how to construct an environment; snapshots record selected
state at a point in time. Neither is an application-memory checkpoint. Restoration
identity, application launch behavior, and partial failure remain open design work.

## Development gates

These gates define bounded implementation work, not completed milestones or a
commitment to scaffold every component immediately. Define the specific supported
protocol subset and test environment for each gate before coding it.

| Gate | Capability | Required evidence |
| --- | --- | --- |
| G0: nested lifecycle | One native client displayed inside a nested Wayland session; map, resize, unmap, reconnect, and compositor shutdown | Real client interaction, correct cleanup, no host-session replacement |
| G1: usable native windows | Multiple floating windows, keyboard and pointer operations, correct focus, popups, and native text composition | Interactive operation and lifecycle regressions with real applications and an input method |
| G2: standalone backend | Direct-display output, physical input, session activation/deactivation, and output lifecycle | Authorized direct-session run on recorded hardware; nested success is insufficient |
| G3: X11 applications | XWayland windows share core focus, stacking, and window operations | Native/X11 interaction, auxiliary windows, server exit, and boundary-specific input/data-transfer checks |
| G4: policy replacement | Agreed space semantics, floating/scrolling switching, typed commands and bindings | Window reachability, preserved agreed state, and keyboard/mouse operation across transitions |
| G5: replaceable shell | Minimal approved control API and a useful GPUI shell | Shell exit/reconnect, consistent observations, shared command behavior, permission checks |
| G6: configurable desktop | Configuration updates, scoped rules, and automation | Rejected-update behavior, event-driven operations, and bounded control workloads |

G2 and G3 may be ordered according to available hardware and the next agreed task.
Security-sensitive features have additional gates in [constraints.md](constraints.md).
Session locking is required before claiming a usable secure desktop session;
extensions, snapshots, and advanced effects need separate later milestones.

## Open decisions

Resolve each decision before the implementation that depends on it. Independent
foundation work can proceed without settling all future product choices.

| Decision | Needed before |
| --- | --- |
| Space lifetime, identity, and persistence | User-facing workspace/space management |
| Independent-screen versus whole-environment switching; unplug/reattach placement policy | Multi-output space management |
| Window grouping and any runtime nesting semantics | Grouped/nested operations |
| Floating defaults, focus policy, navigation, maximize/fullscreen transitions | Corresponding interaction capability |
| Initial protocol set and dependency revision | Protocol integration baseline |
| X11 input-method bridge and supported application expectations | Claiming X11 composition support |
| Shell surface roles and privileged service responsibilities | Shell integration |
| External control transport, schemas, authority, and event consistency | IPC, external commands, and subscriptions |
| Configuration schema and settings ownership details | Persistence and settings UI |
| Default decorations and complete mouse-accessible controls | Traditional desktop acceptance |
| Secure lock integration and authentication ownership | Secure standalone desktop acceptance |
| Renderer capabilities and target hardware | Hardware-specific performance or compatibility claims |
