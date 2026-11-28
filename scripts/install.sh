#!/usr/bin/env bash
set -euo pipefail

# System-wide installer for Afar (compositor, afar-ctl CLI, afar-portal, XDG portals,
# D-Bus activation service, Wayland session entry, and ready-to-use initial KDL config).
# Compiles unprivileged, elevates with sudo/doas only for system paths, and prepares
# user startup config unprivileged with validation via `afar --check-config`.

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"

PREFIX=""
PREFIX_SET=0
BINDIR=""
DATADIR=""
SESSIONDIR=""
DESTDIR="${DESTDIR:-}"
PROFILE="release"
SKIP_BUILD=0
XWAYLAND_MODE="auto"
SESSION_ENTRY=1
INIT_CONFIG=1
UNINSTALL=0
DRY_RUN=0

PRIV=()
TEMP_FILES=()

cleanup_temps() {
    local f
    for f in "${TEMP_FILES[@]+"${TEMP_FILES[@]}"}"; do
        if [[ -n "$f" ]]; then
            rm -f "$f"
        fi
    done
    return 0
}
trap cleanup_temps EXIT

make_temp() {
    local f
    f="$(mktemp)"
    TEMP_FILES+=("$f")
    printf '%s' "$f"
}

usage() {
    cat <<'EOF'
Usage: scripts/install.sh [OPTIONS]

Build as the current user, install Afar system-wide (using sudo when needed),
and initialize a validated startup configuration under $XDG_CONFIG_HOME/afar/config.kdl
if one does not already exist.

Defaults:
  binaries:  /usr/local/bin/{afar,afar-ctl,afar-portal}
  data:      /usr/share/{xdg-desktop-portal,dbus-1/services}
  session:   /usr/share/wayland-sessions/afar.desktop (--xwayland auto-detected)
  config:    $XDG_CONFIG_HOME/afar/config.kdl (created if missing; never overwritten)

Options:
  --prefix <DIR>        Override both bindir (<prefix>/bin) and datadir (<prefix>/share)
  --bindir <DIR>        Binary installation directory (default: /usr/local/bin)
  --datadir <DIR>       Shared data directory for portals and D-Bus (default: /usr/share)
  --sessiondir <DIR>    Wayland session directory (default: <datadir>/wayland-sessions)
  --destdir <DIR>       Staging root prefix (default: $DESTDIR)
  --profile <MODE>      Cargo build profile: release or debug (default: release)
  --debug               Shorthand for --profile debug
  --skip-build          Skip cargo build and install prebuilt binaries from target/<profile>
  --xwayland            Always enable --xwayland in wayland-sessions/afar.desktop
  --no-xwayland         Do not enable --xwayland in wayland-sessions/afar.desktop
  --no-session-entry    Do not install afar.desktop in wayland-sessions
  --init-config         Initialize default config if missing (enabled by default)
  --no-init-config      Skip initializing $XDG_CONFIG_HOME/afar/config.kdl
  --uninstall           Remove system files installed by this script (preserves user config)
  --dry-run             Print planned operations without modifying any files
  -h, --help            Show this help message and exit

Examples:
  # Build, install system-wide, and prepare startup config (prompts sudo if needed)
  ./scripts/install.sh

  # Preview every step without changing any files
  ./scripts/install.sh --dry-run

  # Uninstall system files (user config is preserved)
  ./scripts/install.sh --uninstall
EOF
}

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

strip_trailing_slash() {
    local p="$1"
    while [[ "$p" != "/" && "$p" == */ ]]; do
        p="${p%/}"
    done
    printf '%s' "$p"
}

nearest_existing_dir() {
    local dir="$1"
    while [[ ! -d "$dir" && "$dir" != "/" ]]; do
        dir="$(dirname -- "$dir")"
    done
    printf '%s' "$dir"
}

resolve_priv() {
    PRIV=()
    if [[ ${EUID:-$(id -u)} -eq 0 ]]; then
        return 0
    fi
    local bin_parent data_parent session_parent
    bin_parent="$(nearest_existing_dir "$TARGET_BINDIR")"
    data_parent="$(nearest_existing_dir "$TARGET_DATADIR")"
    session_parent="$(nearest_existing_dir "$TARGET_SESSIONDIR")"
    if [[ -w "$bin_parent" && -w "$data_parent" && -w "$session_parent" ]]; then
        return 0
    fi
    if command -v sudo >/dev/null 2>&1; then
        PRIV=(sudo)
    elif command -v doas >/dev/null 2>&1; then
        PRIV=(doas)
    else
        die "writing to '${TARGET_BINDIR}' / '${TARGET_DATADIR}' / '${TARGET_SESSIONDIR}' requires elevated privileges, and neither 'sudo' nor 'doas' was found"
    fi
}

ensure_auth() {
    if [[ $DRY_RUN -eq 0 && ${#PRIV[@]} -gt 0 && "${PRIV[0]}" == "sudo" ]]; then
        printf 'Elevated permissions required for %s and %s; requesting sudo...\n' "$TARGET_BINDIR" "$TARGET_DATADIR"
        sudo -v
    fi
}

run_cmd() {
    if [[ $DRY_RUN -eq 1 ]]; then
        printf '[dry-run]'
        printf ' %q' "$@"
        printf '\n'
    else
        "$@"
    fi
}

run_priv() {
    if [[ $DRY_RUN -eq 1 ]]; then
        printf '[dry-run]'
        if [[ ${#PRIV[@]} -gt 0 ]]; then
            printf ' %q' "${PRIV[@]}"
        fi
        printf ' %q' "$@"
        printf '\n'
    else
        if [[ ${#PRIV[@]} -gt 0 ]]; then
            "${PRIV[@]}" "$@"
        else
            "$@"
        fi
    fi
}

require_value() {
    local opt="$1"
    [[ $# -ge 2 && -n "$2" ]] || die "option $opt requires a non-empty argument"
}

first_command() {
    local cmd
    for cmd in "$@"; do
        if command -v "$cmd" >/dev/null 2>&1; then
            printf '%s' "$cmd"
            return 0
        fi
    done
    return 1
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix)
            require_value "$1" "${2:-}"
            PREFIX="$2"
            PREFIX_SET=1
            shift 2
            ;;
        --bindir)
            require_value "$1" "${2:-}"
            BINDIR="$2"
            shift 2
            ;;
        --datadir)
            require_value "$1" "${2:-}"
            DATADIR="$2"
            shift 2
            ;;
        --sessiondir)
            require_value "$1" "${2:-}"
            SESSIONDIR="$2"
            shift 2
            ;;
        --destdir)
            [[ $# -ge 2 ]] || die "option --destdir requires an argument"
            DESTDIR="$2"
            shift 2
            ;;
        --profile)
            require_value "$1" "${2:-}"
            PROFILE="$2"
            shift 2
            ;;
        --debug)
            PROFILE="debug"
            shift
            ;;
        --skip-build)
            SKIP_BUILD=1
            shift
            ;;
        --xwayland)
            XWAYLAND_MODE="yes"
            shift
            ;;
        --no-xwayland)
            XWAYLAND_MODE="no"
            shift
            ;;
        --no-session-entry)
            SESSION_ENTRY=0
            shift
            ;;
        --init-config)
            INIT_CONFIG=1
            shift
            ;;
        --no-init-config)
            INIT_CONFIG=0
            shift
            ;;
        --uninstall)
            UNINSTALL=1
            shift
            ;;
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "unknown option: $1 (run with --help for usage)"
            ;;
    esac
done

case "$PROFILE" in
    release|debug) ;;
    *) die "invalid --profile '$PROFILE' (expected 'release' or 'debug')" ;;
esac

if [[ $PREFIX_SET -eq 1 ]]; then
    PREFIX="$(strip_trailing_slash "$PREFIX")"
    [[ -n "$BINDIR" ]] || BINDIR="${PREFIX}/bin"
    [[ -n "$DATADIR" ]] || DATADIR="${PREFIX}/share"
else
    [[ -n "$BINDIR" ]] || BINDIR="/usr/local/bin"
    [[ -n "$DATADIR" ]] || DATADIR="/usr/share"
fi
BINDIR="$(strip_trailing_slash "$BINDIR")"
DATADIR="$(strip_trailing_slash "$DATADIR")"
if [[ -z "$SESSIONDIR" ]]; then
    SESSIONDIR="${DATADIR}/wayland-sessions"
else
    SESSIONDIR="$(strip_trailing_slash "$SESSIONDIR")"
fi
if [[ -n "$DESTDIR" ]]; then
    DESTDIR="$(strip_trailing_slash "$DESTDIR")"
fi

XWAYLAND_ENABLED=0
case "$XWAYLAND_MODE" in
    yes) XWAYLAND_ENABLED=1 ;;
    no) XWAYLAND_ENABLED=0 ;;
    auto)
        if command -v Xwayland >/dev/null 2>&1 || [[ -x /usr/bin/Xwayland ]]; then
            XWAYLAND_ENABLED=1
        fi
        ;;
esac

TARGET_BINDIR="${DESTDIR}${BINDIR}"
TARGET_DATADIR="${DESTDIR}${DATADIR}"
TARGET_SESSIONDIR="${DESTDIR}${SESSIONDIR}"
TARGET_DIR="${REPO_ROOT}/target/${PROFILE}"

BINARIES=(afar afar-ctl afar-portal)
PORTAL_FILES=(
    "${REPO_ROOT}/data/afar.portal:${TARGET_DATADIR}/xdg-desktop-portal/portals/afar.portal"
    "${REPO_ROOT}/data/afar-screencast.portal:${TARGET_DATADIR}/xdg-desktop-portal/portals/afar-screencast.portal"
    "${REPO_ROOT}/data/afar-portals.conf:${TARGET_DATADIR}/xdg-desktop-portal/afar-portals.conf"
)
DBUS_SERVICE_SRC="${REPO_ROOT}/data/org.freedesktop.impl.portal.desktop.afar.screencast.service"
DBUS_SERVICE_DST="${TARGET_DATADIR}/dbus-1/services/org.freedesktop.impl.portal.desktop.afar.screencast.service"
SESSION_DST="${TARGET_SESSIONDIR}/afar.desktop"

resolve_priv

if [[ $UNINSTALL -eq 1 ]]; then
    printf 'Uninstalling Afar from:\n  bindir:     %s\n  datadir:    %s\n  sessiondir: %s\n' \
        "$TARGET_BINDIR" "$TARGET_DATADIR" "$TARGET_SESSIONDIR"
    ensure_auth
    for bin in "${BINARIES[@]}"; do
        if [[ -e "${TARGET_BINDIR}/${bin}" || -L "${TARGET_BINDIR}/${bin}" || $DRY_RUN -eq 1 ]]; then
            run_priv rm -f "${TARGET_BINDIR}/${bin}"
        fi
    done
    for mapping in "${PORTAL_FILES[@]}"; do
        dst="${mapping#*:}"
        if [[ -e "$dst" || -L "$dst" || $DRY_RUN -eq 1 ]]; then
            run_priv rm -f "$dst"
        fi
    done
    if [[ -e "$DBUS_SERVICE_DST" || -L "$DBUS_SERVICE_DST" || $DRY_RUN -eq 1 ]]; then
        run_priv rm -f "$DBUS_SERVICE_DST"
    fi
    if [[ -e "$SESSION_DST" || -L "$SESSION_DST" || $DRY_RUN -eq 1 ]]; then
        run_priv rm -f "$SESSION_DST"
    fi
    printf 'Uninstall complete. User configuration under XDG_CONFIG_HOME is preserved.\n'
    exit 0
fi

# Build unprivileged before elevating for system installation.
if [[ $SKIP_BUILD -eq 0 ]]; then
    command -v cargo >/dev/null 2>&1 || die "'cargo' was not found in PATH"
    build_args=(build --manifest-path "${REPO_ROOT}/Cargo.toml")
    if [[ "$PROFILE" == "release" ]]; then
        build_args+=(--release)
    fi
    build_args+=(--bin afar --bin afar-ctl --bin afar-portal)
    run_cmd cargo "${build_args[@]}"
fi

if [[ $DRY_RUN -eq 0 ]]; then
    for bin in "${BINARIES[@]}"; do
        [[ -x "${TARGET_DIR}/${bin}" ]] || die "missing built binary '${TARGET_DIR}/${bin}'; run without --skip-build or match --profile"
    done
fi

[[ -f "$DBUS_SERVICE_SRC" ]] || die "missing repository D-Bus service template '$DBUS_SERVICE_SRC'"

ensure_auth

for bin in "${BINARIES[@]}"; do
    run_priv install -Dm755 "${TARGET_DIR}/${bin}" "${TARGET_BINDIR}/${bin}"
done

for mapping in "${PORTAL_FILES[@]}"; do
    src="${mapping%%:*}"
    dst="${mapping#*:}"
    [[ -f "$src" ]] || die "missing repository data file '$src'"
    run_priv install -Dm644 "$src" "$dst"
done

if [[ $DRY_RUN -eq 1 ]]; then
    if [[ ${#PRIV[@]} -gt 0 ]]; then
        printf '[dry-run] %s install -Dm644 <rendered-dbus-service> %q (Exec=%s/afar-portal)\n' "${PRIV[*]}" "$DBUS_SERVICE_DST" "$BINDIR"
    else
        printf '[dry-run] install -Dm644 <rendered-dbus-service> %q (Exec=%s/afar-portal)\n' "$DBUS_SERVICE_DST" "$BINDIR"
    fi
    if [[ $SESSION_ENTRY -eq 1 ]]; then
        if [[ ${#PRIV[@]} -gt 0 ]]; then
            printf '[dry-run] %s install -Dm644 <rendered-session-entry> %q (Exec=%s/afar%s)\n' \
                "${PRIV[*]}" "$SESSION_DST" "$BINDIR" "$([[ $XWAYLAND_ENABLED -eq 1 ]] && echo ' --xwayland' || true)"
        else
            printf '[dry-run] install -Dm644 <rendered-session-entry> %q (Exec=%s/afar%s)\n' \
                "$SESSION_DST" "$BINDIR" "$([[ $XWAYLAND_ENABLED -eq 1 ]] && echo ' --xwayland' || true)"
        fi
    fi
else
    tmp_service="$(make_temp)"
    replaced=0
    while IFS= read -r line || [[ -n "$line" ]]; do
        if [[ "$line" == Exec=* ]]; then
            printf 'Exec=%s/afar-portal\n' "$BINDIR" >>"$tmp_service"
            replaced=1
        else
            printf '%s\n' "$line" >>"$tmp_service"
        fi
    done <"$DBUS_SERVICE_SRC"
    if [[ $replaced -eq 0 ]]; then
        printf 'Exec=%s/afar-portal\n' "$BINDIR" >>"$tmp_service"
    fi
    run_priv install -Dm644 "$tmp_service" "$DBUS_SERVICE_DST"

    if [[ $SESSION_ENTRY -eq 1 ]]; then
        tmp_session="$(make_temp)"
        exec_line="${BINDIR}/afar"
        if [[ $XWAYLAND_ENABLED -eq 1 ]]; then
            exec_line="${exec_line} --xwayland"
        fi
        cat >"$tmp_session" <<EOF
[Desktop Entry]
Name=Afar
Comment=Afar Wayland compositor
Exec=${exec_line}
Type=Application
DesktopNames=Afar
EOF
        run_priv install -Dm644 "$tmp_session" "$SESSION_DST"
    fi
fi

CONFIG_STATUS="skipped"
CONFIG_PATH=""
TERMINAL_CMD=""
LAUNCHER_CMD=""

if [[ $INIT_CONFIG -eq 1 ]]; then
    if [[ -n "$DESTDIR" ]]; then
        CONFIG_STATUS="skipped (--destdir set)"
    elif [[ ${EUID:-$(id -u)} -eq 0 && -n "${SUDO_USER:-}" ]]; then
        CONFIG_STATUS="skipped (run without sudo so user config is not owned by root)"
    else
        config_home="${XDG_CONFIG_HOME:-${HOME}/.config}"
        config_file="${config_home}/afar/config.kdl"
        CONFIG_PATH="$config_file"
        if [[ -e "$config_file" ]]; then
            CONFIG_STATUS="preserved existing"
        else
            TERMINAL_CMD="$(first_command ghostty kitty alacritty foot wezterm kgx konsole gnome-terminal ptyxis tilix terminator xfce4-terminal urxvt st xterm || true)"
            LAUNCHER_CMD="$(first_command fuzzel rofi wofi tofi bemenu-run || true)"
            has_dbus_env=0
            if command -v dbus-update-activation-environment >/dev/null 2>&1; then
                has_dbus_env=1
            fi
            if [[ $DRY_RUN -eq 1 ]]; then
                CONFIG_STATUS="would initialize (terminal=${TERMINAL_CMD:-none}, launcher=${LAUNCHER_CMD:-none})"
                printf '[dry-run] render and validate %q via afar --check-config\n' "$config_file"
            else
                afar_bin="${TARGET_BINDIR}/afar"
                if [[ ! -x "$afar_bin" ]]; then
                    afar_bin="${TARGET_DIR}/afar"
                fi
                tmp_config="$(make_temp)"
                if [[ $has_dbus_env -eq 1 ]]; then
                    if [[ $XWAYLAND_ENABLED -eq 1 ]]; then
                        printf 'spawn-at-startup "dbus-update-activation-environment" "--systemd" "WAYLAND_DISPLAY" "XDG_CURRENT_DESKTOP" "XDG_SESSION_DESKTOP" "XDG_SESSION_TYPE" "AFAR_CONTROL_SOCKET" "DISPLAY" "XAUTHORITY"\n\n' >>"$tmp_config"
                    else
                        printf 'spawn-at-startup "dbus-update-activation-environment" "--systemd" "WAYLAND_DISPLAY" "XDG_CURRENT_DESKTOP" "XDG_SESSION_DESKTOP" "XDG_SESSION_TYPE" "AFAR_CONTROL_SOCKET"\n\n' >>"$tmp_config"
                    fi
                fi
                while IFS= read -r line || [[ -n "$line" ]]; do
                    printf '%s\n' "$line" >>"$tmp_config"
                    if [[ "$line" == "bindings {" ]]; then
                        if [[ -n "$TERMINAL_CMD" ]]; then
                            printf '    bind "Super+Return" { app.spawn "%s"; }\n' "$TERMINAL_CMD" >>"$tmp_config"
                        fi
                        if [[ -n "$LAUNCHER_CMD" ]]; then
                            printf '    bind "Super+D" { app.spawn "%s"; }\n' "$LAUNCHER_CMD" >>"$tmp_config"
                        fi
                        printf '    bind "Super+Shift+E" { session.quit; }\n' >>"$tmp_config"
                        if command -v wpctl >/dev/null 2>&1; then
                            printf '    bind "XF86AudioRaiseVolume" allow-when-locked=#true { app.spawn "wpctl" "set-volume" "@DEFAULT_AUDIO_SINK@" "5%%+"; }\n' >>"$tmp_config"
                            printf '    bind "XF86AudioLowerVolume" allow-when-locked=#true { app.spawn "wpctl" "set-volume" "@DEFAULT_AUDIO_SINK@" "5%%-"; }\n' >>"$tmp_config"
                            printf '    bind "XF86AudioMute" allow-when-locked=#true { app.spawn "wpctl" "set-mute" "@DEFAULT_AUDIO_SINK@" "toggle"; }\n' >>"$tmp_config"
                            printf '    bind "XF86AudioMicMute" allow-when-locked=#true { app.spawn "wpctl" "set-mute" "@DEFAULT_AUDIO_SOURCE@" "toggle"; }\n' >>"$tmp_config"
                        fi
                        if command -v brightnessctl >/dev/null 2>&1; then
                            printf '    bind "XF86MonBrightnessUp" allow-when-locked=#true { app.spawn "brightnessctl" "set" "5%%+"; }\n' >>"$tmp_config"
                            printf '    bind "XF86MonBrightnessDown" allow-when-locked=#true { app.spawn "brightnessctl" "set" "5%%-"; }\n' >>"$tmp_config"
                        fi
                    fi
                done < <("$afar_bin" --print-default-config)

                "$afar_bin" --check-config --config "$tmp_config" >/dev/null || die "generated configuration failed validation"
                install -Dm644 "$tmp_config" "$config_file"
                CONFIG_STATUS="initialized and validated (terminal=${TERMINAL_CMD:-none}, launcher=${LAUNCHER_CMD:-none})"
            fi
        fi
    fi
fi

printf '\nInstalled Afar successfully:\n'
printf '  Binaries:      %s/{afar,afar-ctl,afar-portal}\n' "$TARGET_BINDIR"
printf '  Portals:       %s/xdg-desktop-portal/\n' "$TARGET_DATADIR"
printf '  D-Bus service: %s\n' "$DBUS_SERVICE_DST"
if [[ $SESSION_ENTRY -eq 1 ]]; then
    printf '  Session entry: %s (xwayland=%s)\n' "$SESSION_DST" "$([[ $XWAYLAND_ENABLED -eq 1 ]] && echo enabled || echo disabled)"
fi
if [[ -n "$CONFIG_PATH" ]]; then
    printf '  User config:   %s [%s]\n' "$CONFIG_PATH" "$CONFIG_STATUS"
else
    printf '  User config:   [%s]\n' "$CONFIG_STATUS"
fi

if [[ -z "$DESTDIR" ]]; then
    case ":${PATH:-}:" in
        *":${BINDIR}:"*) ;;
        *)
            printf '\nHint: %s is not in PATH. Add it to your shell profile to invoke afar and afar-ctl directly.\n' "$BINDIR"
            ;;
    esac
    if [[ "$DATADIR" != "/usr/share" && "$DATADIR" != "/usr/local/share" ]]; then
        printf 'Hint: For session portal discovery under %s, ensure XDG_DATA_DIRS includes %s.\n' "$DATADIR" "$DATADIR"
    fi
fi

exit 0
