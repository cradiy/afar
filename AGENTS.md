# Afar Agent Rules

Read [architecture.md](docs/architecture.md) and
[constraints.md](docs/constraints.md) before implementation. Treat their open
decisions as unresolved; the documents do not approve a public protocol.

## Scope and language

- Afar targets Linux as a Wayland compositor, with XWayland support for X11
  applications. Do not add an X11 compositor backend or unrelated platform
  portability layers unless the user explicitly changes this scope.
- Write project documentation, agent instructions, code comments, and commit
  messages in English. Use UTF-8 and Unix LF line endings.
- Treat current documentation as development documentation. Maintain the
  relevant existing documents when needed; create additional documents only
  when explicitly requested or confirmed by the user. Do not automatically add
  project overviews, user guides, progress reports, summaries, or roadmap files.
- Describe current behavior and usage accurately. Keep proposals distinct from
  implemented features; do not write documentation as a changelog.
- A discussion is not authorization to implement every idea mentioned in it.
  Space nesting, multi-monitor switching semantics, plugins, and session
  restoration remain design questions until agreed with the user.

## Dependency licensing

- Afar-owned code is licensed under MIT. Dependencies must permit Afar's own
  code to remain under MIT in the intended linking and distribution model.
- Before adding or updating a dependency, feature, or Git revision, review the
  resolved direct, transitive, build, and development dependencies. Run
  `cargo deny --all-features check licenses` with the repository's `deny.toml`.
- Keep the license allowlist limited to reviewed permissive licenses. Do not
  add an exception merely to silence a failed check. Resolve incompatible or
  unknown terms before introducing the dependency.
- Also review native libraries, external programs, generated code, and bundled
  assets; Cargo license checks do not cover them. Keep upstream licenses,
  attribution, notices, and applicable source or relinking obligations intact.
  An MIT project declaration does not relicense third-party material.

## Architectural boundaries

- Prefer existing Linux and Wayland protocols for external integration. Introduce
  Afar-specific contracts only for concrete capabilities those interfaces cannot
  express, after user confirmation.
- Keep compositor mechanics, interaction policies, and the desktop shell
  separate. Do not make the compositor core depend on GPUI to composite client
  surfaces. GPUI may be used for the shell.
- Keep authoritative window lifecycle, focus, input routing, output state, and
  security enforcement in the core. Layout strategies propose arrangements;
  the core validates and applies them.
- Route user operations from shortcuts, shell controls, and automation through
  shared command handling. Keep continuous input processing appropriate to its
  hot path; do not turn every pointer event into a string command.
- Preserve text input and input-method behavior when adding keyboard modes or
  global bindings. Define event consumption and focus transitions explicitly.
- Extensions must not bypass core lifecycle or permission rules. Introduce
  extension mechanisms only when a concrete requirement justifies them.

## Custom protocol changes require user confirmation

- Do not introduce or change Afar-specific protocol definitions, versions,
  request or event schemas, serialization, or externally observable custom
  contract semantics without explicit user confirmation. This includes Afar IPC
  and custom Wayland extensions.
- Implementing or adapting existing Linux and Wayland protocols within the
  project's scope does not require separate confirmation. Advertise only the
  standard versions and behavior that have been implemented and verified.
- Before a custom protocol change, present the exact proposed contract change, its reason,
  affected consumers, and validation plan. Wait for confirmation before editing
  the contract or implementing the change. Never silently bundle it into a
  refactor, bug fix, or dependency upgrade.
- Submit the initial design of a new externally exposed custom protocol for user
  confirmation before implementing it.
- Fixing implementation behavior to comply with an unchanged approved protocol
  is ordinary development, not a protocol redesign. Do not alter the contract
  to accommodate an implementation defect.

## Keep development direct

- Use a Cargo workspace. Manage shared dependency versions and features in the
  root manifest; add member crates only for capabilities being implemented.
- Do not preserve uncommitted or superseded development designs through aliases,
  adapters, duplicate paths, version negotiation, or migration scaffolding.
  Update the current implementation and its callers together within the
  approved contract.
- Implement compatibility only for an explicit, supported requirement. Do not
  invent hypothetical clients, old releases, or alternate backends to support.
- Prefer explicit ownership and small, concrete abstractions. Do not build a
  generic plugin framework, configuration system, or service layer ahead of a
  demonstrated need.
- Validate untrusted client data and real resource boundaries. Inside trusted
  code, express invariants through types and ownership instead of repeating
  checks at every layer.
- Do not hide broken invariants with arbitrary defaults, swallowed errors,
  catch-all recovery, speculative retries, or silent no-ops. Handle expected
  failures at the boundary that owns them and report actionable errors.
- Treat normal client disconnects and output removal as supported lifecycle
  events. Their cleanup is required behavior, not optional defensive code.
- Keep allocation, blocking work, and logging out of frame and input hot paths
  unless justified. Measure performance changes with representative workloads.
- Use `clap` when a command-line interface is needed.

## Tests and evidence

- Add tests only for meaningful behavior, important invariants, or concrete
  regression risks. State what failure a new test would catch.
- Do not add trivial assertions, getter or constructor checks without meaningful
  behavior, redundant cases, source-text matching tests, or tests that merely
  reproduce the implementation's own calculation.
- Prefer a small behavioral regression test over large mock infrastructure.
  Use a real Wayland client/compositor interaction when the failure depends on
  protocol ordering, focus, surface lifecycle, or presentation.
- Run the smallest relevant checks. Documentation-only changes need document
  review and formatting checks, not invented runtime tests.
- Distinguish compilation, unit tests, nested compositor runs, direct display
  runs, screenshots, and interactive validation. Report what actually ran and
  what remains unverified; never substitute one kind of evidence for another.

## Working practice

- Inspect the current files and, when Git is initialized, the working-tree diff
  before editing. Preserve unrelated user changes and keep changes scoped.
- Build one bounded capability at a time with concrete acceptance criteria.
  Do not expand a narrow task into a complete desktop scaffold.
- Commit each verified milestone and continue to the next bounded foundation
  step without waiting for another instruction. Do not push Afar unless asked.
  Verified changes to the Smithay and Winit forks may be committed and pushed
  automatically; pin Afar to their resulting Git commits.
- Do not replace, restart, or deploy over the user's active compositor, shell,
  or input method without authorization. Prefer an isolated nested Wayland
  session for early runtime work and state its verification limits.
- Report the changed behavior, checks performed, and material limitations.
  Do not claim GUI, input-method, performance, or device acceptance from static
  inspection alone.
