#!/bin/sh
# Mesh-Compute resident agent installer for Linux (systemd only).
#
#   sh install-agent.sh --coordinator http://192.168.1.10:8080
#       installs a systemd USER unit: ~/.config/systemd/user/mesh-agent.service
#       binary in ~/.local/bin/mesh-agent, data in ~/.mesh
#       Runs inside the user session, so OS toast notifications work.
#
#   sudo sh install-agent.sh --system --coordinator http://192.168.1.10:8080
#       installs /etc/systemd/system/mesh-agent.service
#       binary in /usr/local/bin/mesh-agent, data in /var/lib/mesh
#       Headless donor. NO notifications: a system unit has no session D-Bus.
#
# Re-running is safe: the binary and the unit are replaced and the service is
# restarted. The agent's identity.json is never touched by this script.
#
# This script does not download anything and does not create the "mesh" system
# account. It prints the exact useradd command if that account is missing.

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)

MODE=user
BINARY="$REPO_ROOT/target/release/mesh-agent"
COORDINATOR=
NAME=
PORT=9797
NO_DONATION=0
VERIFY=1
REQUIRE_HEALTH=0

usage() {
    cat <<'EOF'
Usage: install-agent.sh --coordinator <url> [options]

  --coordinator <url>  Room coordinator, e.g. http://192.168.1.10:8080.
                       A bare host:port gets http:// prepended. Required.
  --binary <path>      mesh-agent binary to install.
                       Default: <repo>/target/release/mesh-agent
  --name <label>       Display name shown to other devices.
  --port <n>           Loopback control port (default 9797).
  --no-donation        Add --no-donation: this device never accepts remote work.
  --system             Install a system unit (root) instead of a user unit.
  --no-verify          Do not probe /v1/health after starting the service.
  --require-health     Exit 1 when the health probe fails (default: warn only).
  -h, --help           This text.

User mode (default) needs no root and runs in your session so notifications work.
System mode needs root and cannot show notifications.
EOF
}

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
warn() { printf 'warning: %s\n' "$*" >&2; }
note() { printf '  %s\n' "$*"; }

while [ $# -gt 0 ]; do
    case "$1" in
        --system)
            MODE=system
            ;;
        --binary)
            [ $# -ge 2 ] || die "--binary needs a path"
            BINARY=$2
            shift
            ;;
        --coordinator)
            [ $# -ge 2 ] || die "--coordinator needs a URL"
            COORDINATOR=$2
            shift
            ;;
        --name)
            [ $# -ge 2 ] || die "--name needs a label"
            NAME=$2
            shift
            ;;
        --port)
            [ $# -ge 2 ] || die "--port needs a number"
            PORT=$2
            shift
            ;;
        --no-donation)
            NO_DONATION=1
            ;;
        --no-verify)
            VERIFY=0
            ;;
        --require-health)
            REQUIRE_HEALTH=1
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        --)
            shift
            break
            ;;
        *)
            usage >&2
            die "unknown option: $1"
            ;;
    esac
    shift
done

# ---------------------------------------------------------------- validation

[ -n "$COORDINATOR" ] || die "--coordinator is required (try --help). Without a room the agent has nothing to donate to."
case "$COORDINATOR" in
    http://*|https://*) : ;;
    *) COORDINATOR="http://$COORDINATOR" ;;
esac

case "$PORT" in
    *[!0-9]*) die "--port must be a number, got: $PORT" ;;
esac
[ -n "$PORT" ] || die "--port must be a number, got an empty value"
[ "$PORT" -ge 1 ] && [ "$PORT" -le 65535 ] || die "--port must be 1-65535, got: $PORT"

# Values are written into a systemd unit file. A newline or a quote would let a
# label break the unit (or inject a directive), so reject them instead of
# quoting them and hoping. A backslash is rejected because systemd reads it as
# a C-style escape inside ExecStart; % and $ are escaped by unit_escape below.
for value_name in COORDINATOR NAME; do
    eval "value=\$$value_name"
    if [ -n "$value" ]; then
        case "$value" in
            *'
'*) die "$value_name must not contain a newline" ;;
            *'"'*) die "$value_name must not contain a double quote" ;;
            *\\*) die "$value_name must not contain a backslash" ;;
        esac
        if printf '%s' "$value" | LC_ALL=C grep -q '[[:cntrl:]]'; then
            die "$value_name must not contain control characters"
        fi
    fi
done

[ -f "$BINARY" ] || die "binary not found: $BINARY (build it with: cargo build --release -p mesh-agent)"
[ -r "$BINARY" ] || die "binary is not readable: $BINARY"

if command -v file >/dev/null 2>&1; then
    file_desc=$(file -b "$BINARY" 2>/dev/null || true)
    case "$file_desc" in
        *ELF*) : ;;
        *) warn "this does not look like an ELF executable: $file_desc" ;;
    esac
fi

command -v systemctl >/dev/null 2>&1 \
    || die "systemctl not found. This installer supports systemd only; on another init system run the binary from your own supervisor."

if [ "$MODE" = system ]; then
    [ "$(id -u)" -eq 0 ] || die "--system installs /etc/systemd/system/mesh-agent.service and needs root. Re-run with: sudo sh $0 --system ..."
    if ! id -u mesh >/dev/null 2>&1; then
        printf 'error: the service account "mesh" does not exist.\n' >&2
        printf '  create it, then re-run this installer:\n' >&2
        printf '    useradd --system --home-dir /var/lib/mesh --shell /usr/sbin/nologin mesh\n' >&2
        exit 1
    fi
    DEST_BIN=/usr/local/bin/mesh-agent
    DATA_DIR=/var/lib/mesh
    UNIT_DIR=/etc/systemd/system
    UNIT="$UNIT_DIR/mesh-agent.service"
    TEMPLATE="$SCRIPT_DIR/mesh-agent-system.service"
else
    DEST_BIN="$HOME/.local/bin/mesh-agent"
    DATA_DIR="$HOME/.mesh"
    UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
    UNIT="$UNIT_DIR/mesh-agent.service"
    TEMPLATE="$SCRIPT_DIR/mesh-agent.service"
fi

if ! { [ -d /run/systemd/system ] || [ -d /run/systemd/user ]; }; then
    warn "systemd does not appear to be the running init (no /run/systemd). systemctl may fail."
fi

# ---------------------------------------------------------------- helpers

sed_escape() {
    printf '%s' "$1" | sed -e 's/[\\&|]/\\&/g'
}

# systemd expands % specifiers and $ variables inside ExecStart. Doubling them
# makes the value literal, so a label such as "build-50%-lab" or "a$b" reaches
# the agent unchanged instead of being rejected by systemd or expanded.
unit_escape() {
    printf '%s' "$1" | sed -e 's/%/%%/g' -e 's/\$/$$/g'
}

# Keep %h in the unit rather than expanding $HOME, so the same unit reads well
# and survives a renamed home directory.
home_relative() {
    case "$1" in
        "$HOME"/*) printf '%%h/%s' "${1#"$HOME"/}" ;;
        *) printf '%s' "$1" ;;
    esac
}

run_systemctl() {
    if [ "$MODE" = system ]; then
        systemctl "$@"
    else
        systemctl --user "$@"
    fi
}

render_unit() {
    template=$1
    dest=$2
    exec_line=$3

    [ -f "$template" ] || die "unit template not found: $template"

    esc_exec=$(sed_escape "$exec_line")
    esc_coord=$(sed_escape "$COORDINATOR")
    tmp="$dest.new.$$"

    sed -e "s|__MESH_COORDINATOR__|$esc_coord|g" \
        -e "s|^ExecStart=.*$|ExecStart=$esc_exec|" \
        "$template" > "$tmp"

    if grep -q '__MESH_' "$tmp"; then
        rm -f "$tmp"
        die "unit still contains an unrendered token; template and installer disagree"
    fi

    chmod 0644 "$tmp"
    mv "$tmp" "$dest"
}

check_health() {
    port=$1
    if ! command -v curl >/dev/null 2>&1; then
        printf 'health: skipped (curl is not installed, so /v1/health was not probed)\n'
        return 2
    fi
    elapsed=0
    while [ "$elapsed" -lt 10 ]; do
        if curl -fsS --max-time 2 "http://127.0.0.1:$port/v1/health" >/dev/null 2>&1; then
            printf 'health: OK (http://127.0.0.1:%s/v1/health answered after %ss)\n' "$port" "$elapsed"
            return 0
        fi
        elapsed=$((elapsed + 1))
        sleep 1
    done
    printf 'health: FAILED (no answer on http://127.0.0.1:%s/v1/health within 10s)\n' "$port"
    return 1
}

# ---------------------------------------------------------------- install

printf '==> Installing mesh-agent (%s mode)\n' "$MODE"

mkdir -p "$(dirname "$DEST_BIN")"
src_path="$(cd "$(dirname "$BINARY")" && pwd)/$(basename "$BINARY")"
dest_path="$(cd "$(dirname "$DEST_BIN")" && pwd)/$(basename "$DEST_BIN")"
if [ "$src_path" = "$dest_path" ]; then
    printf '==> Binary already at %s\n' "$DEST_BIN"
else
    install -m 0755 "$BINARY" "$DEST_BIN"
    printf '==> Installed binary: %s\n' "$DEST_BIN"
fi

if [ "$MODE" = user ]; then
    mkdir -p "$DATA_DIR"
    chmod 700 "$DATA_DIR"
    mkdir -p "$UNIT_DIR"
else
    printf '==> Data dir: %s (created by StateDirectory=mesh on first start)\n' "$DATA_DIR"
fi

if [ "$MODE" = system ]; then
    bin_spec=$DEST_BIN
    data_spec=$DATA_DIR
else
    bin_spec=$(home_relative "$DEST_BIN")
    data_spec=$(home_relative "$DATA_DIR")
fi

# --control-port is always passed, even for 9797: agent.json is read before the
# flags, so without the flag a previously saved port would win and the health
# probe below (and `mesh`) would look at the wrong port.
exec_line="$bin_spec --data-dir \"$data_spec\" --coordinator \"$(unit_escape "$COORDINATOR")\" --control-port $PORT"
if [ -n "$NAME" ]; then
    exec_line="$exec_line --name \"$(unit_escape "$NAME")\""
fi
if [ "$NO_DONATION" -eq 1 ]; then
    exec_line="$exec_line --no-donation"
fi

render_unit "$TEMPLATE" "$UNIT" "$exec_line"
printf '==> Wrote unit: %s\n' "$UNIT"
note "ExecStart=$exec_line"

if ! run_systemctl daemon-reload; then
    die "systemctl daemon-reload failed. For a user unit this usually means there is no user manager in this session; run the installer as the logged-in desktop user, or check XDG_RUNTIME_DIR and 'loginctl enable-linger'."
fi

run_systemctl enable mesh-agent.service \
    || die "systemctl enable failed for $UNIT"

# 'enable --now' would start it on a fresh install; 'restart' is what makes a
# re-run pick up a changed unit or a new binary. Restart also starts a stopped
# unit, so it covers both cases in one command.
run_systemctl restart mesh-agent.service \
    || die "systemctl restart failed; inspect it with 'systemctl status mesh-agent.service' (add --user for the user unit)"

if [ "$MODE" = system ]; then
    printf '==> Service state: '
    systemctl is-active mesh-agent.service || true
else
    printf '==> Service state: '
    systemctl --user is-active mesh-agent.service || true
fi

# ---------------------------------------------------------------- verify

health_status=2
if [ "$VERIFY" -eq 1 ]; then
    if check_health "$PORT"; then
        health_status=0
    else
        health_status=$?
    fi
else
    printf 'health: skipped (--no-verify)\n'
fi

if [ "$health_status" -eq 1 ]; then
    if [ "$MODE" = system ]; then
        warn "the service was enabled and started, but /v1/health did not answer."
        note "logs: journalctl -u mesh-agent -n 50 --no-pager"
    else
        warn "the service was enabled and started, but /v1/health did not answer."
        note "logs: journalctl --user -u mesh-agent -n 50 --no-pager"
    fi
    note "the agent binds 127.0.0.1:$PORT only after it has taken its first telemetry"
    note "sample, so a slow first start can still be fine. If it never answers, read the"
    note "journal lines above instead of re-running this installer."
fi

# ---------------------------------------------------------------- summary

if [ "$MODE" = system ]; then
    rollback="sudo systemctl disable --now mesh-agent.service && sudo rm -f /etc/systemd/system/mesh-agent.service && sudo systemctl daemon-reload && sudo rm -f /usr/local/bin/mesh-agent"
else
    rollback="systemctl --user disable --now mesh-agent.service && rm -f \"$UNIT\" && systemctl --user daemon-reload && rm -f \"$DEST_BIN\""
fi

printf '\n'
printf 'Mesh-Compute agent installed.\n'
printf '  mode        : %s unit\n' "$MODE"
printf '  unit        : %s\n' "$UNIT"
printf '  binary      : %s\n' "$DEST_BIN"
printf '  data dir    : %s\n' "$DATA_DIR"
printf '  identity    : %s/identity.json (created on first start)\n' "$DATA_DIR"
printf '  coordinator : %s\n' "$COORDINATOR"
printf '  control API : http://127.0.0.1:%s (loopback only)\n' "$PORT"
if [ "$MODE" = system ]; then
    printf '  notifications: UNAVAILABLE (system unit, no user session bus)\n'
    printf '  status      : systemctl status mesh-agent.service\n'
    printf '  logs        : journalctl -u mesh-agent -n 50 --no-pager\n'
else
    printf '  notifications: available while the user session is active\n'
    printf '  status      : systemctl --user status mesh-agent.service\n'
    printf '  logs        : journalctl --user -u mesh-agent -n 50 --no-pager\n'
fi
printf '\n'
printf 'Rollback (stops the agent, removes the unit and the binary; data dir is kept):\n'
printf '  %s\n' "$rollback"
printf '\n'
printf 'The data dir is never deleted by this installer. Remove %s yourself to forget the node id.\n' "$DATA_DIR"

if [ "$health_status" -eq 1 ] && [ "$REQUIRE_HEALTH" -eq 1 ]; then
    exit 1
fi

exit 0
