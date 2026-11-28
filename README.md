# Afar

English | [简体中文](README.zh-CN.md)

Afar is a Linux Wayland compositor and window manager with XWayland support,
designed for keyboard-first speed, full pointer and touch accessibility, modular
desktop shells, and isolated workspaces for AI agents and GUI automation.

## Highlights

- **Multi-Layout Window Management**: Horizontal scrolling columns (with tabbed
  groups and width presets), master-stack tiling, and free floating windows—plus
  floating overrides, always-on-top, snap-zone picker, window switcher,
  overview, and numbered workspaces (`1..=9`).
- **Isolated Agent Spaces**: Headless virtual workspaces with independent
  display, input, and clipboard isolation so AI agents and GUI tests can launch
  apps, type text, send key combos, scroll, and capture screenshots without
  interrupting your desktop.
- **Live Preview & Human Takeover**: Inspect any Agent Space on demand via
  picture-in-picture (`preview`), full-screen observation (`observe`), or
  interactive `takeover` (shared or exclusive), and detach anytime with
  `Super+Shift+Escape`.
- **Modern Desktop Visuals**: Native rounded corners, focus rings, drop shadows,
  server-side titlebars, smooth window transitions, and compositor background
  blur.
- **KDL Configuration & Built-In Control**: Clean KDL configuration with live
  reload, paired with a JSON control interface and `afar-ctl` CLI for scripting
  and automation.
- **Modular Shell & Broad Compatibility**: Works with external Wayland panels,
  docks, and launchers, ships `GlobalShortcuts` and `ScreenCast` desktop
  portals, supports X11 apps via XWayland, and runs both nested and standalone.

## Project Goals

- **Fast for keyboards, natural with mouse and touch**: Make every window,
  workspace, and layout operation reachable through composable keyboard
  bindings while keeping full titlebar, drag-snap, and gesture ergonomics.
- **Decoupled compositor, layout, and shell layers**: Keep core lifecycle and
  security enforcement independent of any single layout policy or shell UI
  toolkit.
- **First-class human–AI collaboration**: Treat headless isolated workspaces and
  on-demand human preview/takeover as core compositor primitives rather than
  fragile scripts or screen-scraping workarounds.
- **Planned roadmap direction** *(open design work not yet implemented)*:
  multi-output workspace switching policies, authenticated session unlocking over
  IPC, and language-neutral out-of-process layout and rule plugins.

## Quick Start

### Build

```sh
cargo build --release --workspace
```

### Local Install

Build as the current user, install Afar system-wide (`/usr/local/bin` for
binaries; `/usr/share` for Wayland session entry, XDG portals, and D-Bus
service so display managers discover Afar automatically; requests `sudo` when
writing system paths), and initialize a validated startup configuration at
`~/.config/afar/config.kdl` (with session environment sync and detected
terminal/launcher bindings if no config exists yet):

```sh
just install
# Or without just:
./scripts/install.sh
```

Enable or disable XWayland explicitly in the installed session entry, or
uninstall later:

```sh
just install-xwayland
just uninstall
```

Run `./scripts/install.sh --help` for custom `--prefix`, `--bindir`,
`--datadir`, `--sessiondir`, `--destdir`, `--no-init-config`, and `--dry-run`
options (`just --list` for all recipes).

### Run

Start nested inside an existing Wayland session or standalone on DRM/KMS:

```sh
afar [--config <PATH>] [--xwayland]
```

Inspect or validate configuration:

```sh
afar --print-default-config
afar --check-config [--config <PATH>]
```

### Control a Session with `afar-ctl`

```sh
# Query session state and subscribe to live desktop events
afar-ctl state
afar-ctl watch

# Switch interactive workspaces and configure outputs
afar-ctl command space.switch --slot 2
afar-ctl output scale --name <OUTPUT> --scale 1.5

# Create and operate an isolated Agent Space
afar-ctl agent create --name qa --width 1280 --height 720
afar-ctl agent spawn --space s2 -- foot
afar-ctl agent type --space s2 --text "ls -la\n"
afar-ctl agent combo --space s2 --keys Ctrl+Shift+t
afar-ctl agent screenshot --space s2 --output capture.png --advance-frame
afar-ctl agent preview --space s2
afar-ctl agent destroy --space s2
```

## Documentation

- [Architecture](docs/architecture.md) — System boundaries, runtime ownership,
  and supported Wayland/XWayland protocol surface
- [Configuration, Control, and Layouts](docs/configuration-control-layouts.md)
  — KDL 2 configuration schema, `afar-control` v1 specification, built-in
  layouts, and open extension proposals
- [Agent Spaces](docs/agent-spaces.md) — Isolated AI workspace architecture,
  human preview/takeover semantics, and control API
- [Shell Integration](docs/shell-integration.md) — Wayland, `afar-control`, and
  `xdg-desktop-portal` contracts for external desktop shells
- [Constraints](docs/constraints.md) — Engineering, security, and verification
  principles
- [AI Agent Skill](skills/afar/SKILL.md) — Instructions and reference for AI
  agents operating Afar and isolated Agent Spaces

## License

Afar is licensed under the [MIT License](LICENSE).
