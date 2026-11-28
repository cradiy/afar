set shell := ["bash", "-euo", "pipefail", "-c"]

# Show available recipes
default:
    @just --list

# Build release binaries (afar, afar-ctl, afar-portal)
build:
    cargo build --release --bin afar --bin afar-ctl --bin afar-portal

# Build debug binaries (afar, afar-ctl, afar-portal)
build-debug:
    cargo build --bin afar --bin afar-ctl --bin afar-portal

# Build, install system-wide (/usr/local/bin + /usr/share), and initialize startup config
install *args:
    ./scripts/install.sh {{args}}

# Install system-wide with --xwayland enabled in the Wayland session entry
install-xwayland *args:
    ./scripts/install.sh --xwayland {{args}}

# Install debug binaries (useful for local development or staged installs)
install-debug *args:
    ./scripts/install.sh --debug {{args}}

# Uninstall system-wide Afar files (prompts sudo when needed)
uninstall *args:
    ./scripts/install.sh --uninstall {{args}}

# Run Afar directly from Cargo
run *args:
    cargo run --bin afar -- {{args}}

# Validate configuration without starting a display session
check-config *args:
    cargo run --bin afar -- --check-config {{args}}

# Print the built-in default KDL configuration
print-default-config:
    cargo run --bin afar -- --print-default-config

# Run workspace automated tests (skipping host-X11 XWayland tests by default)
test:
    cargo test -p afar-control && cargo test -p afar-core --lib -- --skip wayland::tests::xwayland && cargo test -p afar && cargo test -p afar-portal

# Run workspace Clippy lints
clippy:
    cargo clippy --workspace --all-targets

# Verify third-party dependency licenses
licenses:
    cargo deny --all-features check licenses
