# Constraints

English | [简体中文](zh-CN/constraints.md)

## Status and authority

These constraints govern Afar's compositor implementation, `afar-control` v1
interface, and all planned extensions across the repository. The
[architecture](architecture.md) describes component responsibilities;
[AGENTS.md](../AGENTS.md) governs agent work. Neither a roadmap entry nor a
design example authorizes adding or modifying an external contract without
explicit confirmation.

## Platform and product

- Target Linux as a Wayland compositor. Support X11 applications through
  XWayland; do not build an X11 compositor backend or unrelated platform layers.
- Make keyboard operation a primary path while preserving complete pointer
  access to the default desktop's everyday window and shell operations.
- Keep layout selection, command invocation, and shell presentation separable.
  A layout must not dictate the whole desktop experience.
- Use English for documentation, agent instructions, code comments, and commit
  messages. Use UTF-8 and LF. English is the default UI language.
- Document implemented capabilities and proposed designs distinctly. Do not
  describe planned protocol, hardware, or application support as available.

## Protocol and public-contract control

- Obtain explicit user confirmation before introducing an Afar public protocol
  or changing protocol definitions, versions, schemas, serialization, or contract
  semantics specific to Afar. This applies to IPC, externally exposed custom
  commands/events, and custom Wayland extensions.
- Existing Linux and Wayland protocol support and adaptation may proceed without
  separate confirmation within the project's scope. Advertise only implemented
  and verified standard versions and behavior.
- Review each custom protocol change, its reason, affected consumers, and validation
  together. Do not implement it first and request approval afterward.
- Existing standard protocol implementations must follow their specifications.
  Correct implementation defects within the approved contract instead of
  changing client obligations to fit the defect.
- Record the intended standard protocol subset and advertised versions before
  exposing them. Advertise only implemented behavior. Library availability does
  not establish compositor support.
- Internal Rust types and module refactors may evolve within approved semantics.
  They must not silently alter external behavior. Keep example command names,
  schemas, and plugin interfaces out of implementation until agreed.

## Ownership and lifecycle invariants

- Authoritative desktop state has one mutation owner. Other processes and
  workers submit operations or results, not direct window-state mutations.
- A live managed window has one authoritative identity and defined membership.
  Stale references must not resolve to a newly created object with a reused ID.
- Surface lifetime, mapped-window lifetime, and parent relationships are distinct.
  A disconnect or destruction must retire the relationships it invalidates.
- Focus and grabs must refer to eligible live targets. Target removal must
  resolve focus and active interactions coherently; no stuck input or dangling
  operation may depend on the client sending a final event.
- Requested geometry, committed content, scene placement, and presentation are
  distinct states. Do not assume client compliance is synchronous.
- Output disappearance must not destroy logical spaces or lose access to windows.
  Output policy must define recoverable placement, including the no-output case.
- Valid client disconnects, unmaps, output removal, and session deactivation are
  normal transitions. Handle them deliberately rather than through broad retry
  loops or process-wide panic recovery.

## Security boundaries

- Treat Wayland/X11 client messages, IPC payloads, configuration, and asynchronous
  external results as boundary input. Check ownership, permissions, dimensions,
  resource use, and object validity where the input is accepted.
- A layout proposal cannot grant focus, inject input, capture content, or change
  security state outside core authorization. Built-in in-process policies remain
  trusted code, not a sandbox.
- Native clients use the ordinary Wayland listener for desktop and input-method
  protocols. Do not assign service identity from app IDs, window titles, or layer
  namespaces. Enforce input-method ownership, session lock, and capture restrictions
  in the core independently of how a process was started.
- Session lock enforcement belongs to the compositor. Normal shell surfaces and
  ordinary window commands cannot bypass it. A lock-client crash must not unlock
  the session or expose normal desktop content. See the
  [session-lock specification](https://raw.githubusercontent.com/wayland-mirror/wayland-protocols/main/staging/ext-session-lock/ext-session-lock-v1.xml).
- Do not advertise secure session locking before lock establishment, new outputs,
  client failure, input exclusion, and capture behavior have been verified.
  Until then, do not claim the compositor is ready for secure daily use.
- X clients sharing an XWayland server do not gain native Wayland client isolation.
  Permission claims must account for the X11 boundary.
- Trace input routing and protocol lifecycle without recording typed text,
  surrounding text, clipboard contents, or credentials by default.

## Implementation discipline

- Implement one necessary capability at a time. Keep module boundaries clear
  without pre-creating empty crates, service frameworks, or plugin infrastructure.
- No compatibility adapters, aliases, parallel implementations, or migrations
  for uncommitted development designs. Update callers with their implementation
  inside the approved contract. XWayland is an explicit supported requirement.
- Add compatibility for a concrete supported consumer only. Do not invent old
  versions, alternate backends, or speculative recovery modes.
- Prefer types, ownership, and explicit transitions over redundant internal
  validation. Boundary validation and normal lifecycle cleanup remain necessary.
- Do not swallow errors, use arbitrary geometry defaults to hide invalid state,
  or add unconditional retries and silent no-ops. Handle failures at their owner
  with enough context to diagnose the actual operation.
- Keep standard protocol behavior independent of individual application names.
  Any application-specific exception needs evidence, a defined scope, and review.
- Use `clap` for a CLI when needed. Keep parser/transport concerns outside desktop
  policy. Do not add a second implementation of operations for the CLI or shell.

## Performance and resources

- Input dispatch and frame scheduling must not wait for disk I/O, process launch,
  service replies, external policies, or client rendering.
- Keep per-event work proportional to the affected state. Avoid cloning the
  complete desktop, rebuilding all layouts, or broadcasting full snapshots on
  every input or animation tick.
- Damage and animation scheduling must allow idle outputs to stop unnecessary
  redraw. Effects cannot make windows unreachable or invalidate hit-testing.
- Bound retained queues, diagnostic buffers, event subscriptions, and submitted
  work. Define overflow/backpressure behavior when introducing each facility;
  do not accumulate unlimited work from a slow client.
- Preserve protocol obligations when coalescing internal work. Do not drop an
  externally required event merely because it resembles an earlier event.
- Measure performance changes with repeatable workloads: idle desktop, interactive
  move/resize, multiple updating clients, window churn, layout changes, and shell
  subscriptions as those capabilities exist. Include relevant scale/output cases.
- Separate event-loop/CPU cost, GPU work, callback timing, and actual presentation.
  A synthetic layout benchmark is not end-to-end desktop performance. Numerical
  budgets require a recorded workload and hardware baseline; do not invent them.

## Verification and acceptance

- Define the behavior, failure case, and acceptance evidence for each bounded
  task before implementing it. Report the supported environment and known gaps.
- Add tests for observable behavior, important invariants, or demonstrated
  regressions. Avoid implementation-mirroring calculations, source-string tests,
  trivial assertions, redundant cases, and mock frameworks without a concrete need.
- Use focused automated tests for internal state transitions and constraints.
  Use real clients for protocol ordering, input-method, lifecycle, and rendering
  behavior. Neither kind replaces the other where both risks exist.
- Run relevant formatting, build, lint, and behavioral checks once a Rust package
  exists. Do not invent commands or claim checks for nonexistent code.
- Documentation-only work needs document and formatting review, not runtime tests.
- Record whether runtime evidence came from a nested Wayland compositor or a
  direct-display session. Nested results do not verify physical input, KMS,
  session switching, hardware presentation, or standalone output hotplug.
- A screenshot establishes a visible result at one moment. It does not establish
  input correctness, timing stability, reconnect behavior, or the absence of races.
- Native Wayland and XWayland need separate input, window-state, and data-transfer
  acceptance. Test real text composition before claiming input-method support.
- Prefer isolated nested runs for early work. Replacing or restarting the user's
  live compositor, shell, or input method requires authorization.
- Keep acceptance claims narrow: no full desktop, security, hardware, performance,
  or application-compatibility claims based only on compilation or unit tests.
