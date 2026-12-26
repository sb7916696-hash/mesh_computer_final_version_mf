#!/bin/bash
# Mesh-Compute resident agent installer for macOS.
#
#   ./install-agent.sh --coordinator http://192.168.1.10:8080
#
# Installs:
#   ~/.local/bin/mesh-agent                       the binary
#   ~/Library/LaunchAgents/com.mesh.agent.plist   the LaunchAgent
#   ~/Library/Logs/mesh-agent.log                 stdout and stderr
#   ~/.mesh                                       data dir (identity, journals)
#
# Runs in the user's Aqua session, which is what makes OS notifications work.
# No sudo, no LaunchDaemon, nothing under /Library or /System.
#
# Re-running is safe: binary and plist are replaced, the job is booted out and
# bootstrapped again. The agent's identity.json is never touched.

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)

BINARY="$REPO_ROOT/target/release/mesh-agent"
COORDINATOR=
NO_DONATION=0
VERIFY=1
REQUIRE_HEALTH=0

LABEL=com.mesh.agent
DEST_BIN="$HOME/.local/bin/mesh-agent"
DATA_DIR="$HOME/.mesh"
PLIST_DIR="$HOME/Library/LaunchAgents"
PLIST="$PLIST_DIR/$LABEL.plist"
LOG_DIR="$HOME/Library/Logs"
LOG_FILE="$LOG_DIR/mesh-agent.log"
TEMPLATE="$SCRIPT_DIR/com.mesh.agent.plist"
UID_NUM=$(id -u)

usage() {
    cat <<'EOF'
Usage: install-agent.sh --coordinator <url> [options]

  --coordinator <url>  Room coordinator, e.g. http://192.168.1.10:8080.
                       A bare host:port gets http:// prepended. Required.
  --binary <path>      mesh-agent binary to install.
                       Default: <repo>/target/release/mesh-agent
  --no-donation        Add --no-donation: this device never accepts remote work.
  --no-verify          Do not probe /v1/health after loading the agent.
  --require-health     Exit 1 when the health probe fails (default: warn only).
  -h, --help           This text.

This installs a per-user LaunchAgent. There is no LaunchDaemon variant: a
daemon has no GUI session, so its OS notifications would never be shown.
EOF
}

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
note() { printf '  %s\n' "$*"; }
warn_nonfatal() { printf 'warning: %s\n' "$*" >&2; }

while [ $# -gt 0 ]; do
    case "$1" in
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

[ "$(uname -s)" = "Darwin" ] || die "this installer is for macOS. On Linux use packaging/linux/install-agent.sh; on Windows use packaging/windows/install-agent.ps1."

[ -n "$COORDINATOR" ] || die "--coordinator is required (try --help)."
case "$COORDINATOR" in
    http://*|https://*) : ;;
    *) COORDINATOR="http://$COORDINATOR" ;;
esac

[ -f "$BINARY" ] || die "binary not found: $BINARY (build it with: cargo build --release -p mesh-agent)"
[ -r "$BINARY" ] || die "binary is not readable: $BINARY"

if command -v file >/dev/null 2>&1; then
    file_desc=$(file -b "$BINARY" 2>/dev/null || true)
    case "$file_desc" in
        *Mach-O*) : ;;
        *)
            warn_nonfatal "this does not look like a Mach-O executable: $file_desc"
            warn_nonfatal "a Linux ELF or Windows PE binary cannot run here; build on macOS or cross-compile for $(uname -m)-apple-darwin"
            ;;
    esac
fi

# Paths go into XML. Escape XML first, then sed's replacement metacharacters.
xml_escape() {
    sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g'
}

sed_escape() {
    sed -e 's/[\\&|]/\\&/g'
}

replace_token() {
    file=$1
    token=$2
    value=$3
    escaped=$(printf '%s' "$value" | xml_escape | sed_escape)
    sed -i '' -e "s|$token|$escaped|g" "$file"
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

printf '==> Installing mesh-agent (LaunchAgent)\n'

[ -f "$TEMPLATE" ] || die "plist template not found: $TEMPLATE"

mkdir -p "$(dirname "$DEST_BIN")" "$DATA_DIR" "$PLIST_DIR" "$LOG_DIR"
chmod 700 "$DATA_DIR"

src_path="$(cd "$(dirname "$BINARY")" && pwd)/$(basename "$BINARY")"
dest_path="$(cd "$(dirname "$DEST_BIN")" && pwd)/$(basename "$DEST_BIN")"
if [ "$src_path" = "$dest_path" ]; then
    printf '==> Binary already at %s\n' "$DEST_BIN"
else
    install -m 0755 "$BINARY" "$DEST_BIN"
    printf '==> Installed binary: %s\n' "$DEST_BIN"
fi

# Gatekeeper: a binary that arrived by browser, AirDrop, curl-with-quarantine or
# a zip carries com.apple.quarantine, and launchd will refuse to exec it with
# "Operation not permitted" rather than a quarantine prompt. Removing the
# attribute is the documented step for a binary the operator chose to install.
if xattr -p com.apple.quarantine "$DEST_BIN" >/dev/null 2>&1; then
    printf '==> Removing Gatekeeper quarantine attribute from the installed copy\n'
    xattr -d com.apple.quarantine "$DEST_BIN" 2>/dev/null \
        || warn_nonfatal "could not remove com.apple.quarantine; run: xattr -d com.apple.quarantine \"$DEST_BIN\""
else
    note "no com.apple.quarantine attribute on the binary"
fi

tmp="$PLIST.new.$$"
cp "$TEMPLATE" "$tmp"
replace_token "$tmp" "__MESH_BINARY__" "$DEST_BIN"
replace_token "$tmp" "__MESH_DATA_DIR__" "$DATA_DIR"
replace_token "$tmp" "__MESH_COORDINATOR__" "$COORDINATOR"
replace_token "$tmp" "__MESH_LOG__" "$LOG_FILE"

if [ "$NO_DONATION" -eq 1 ]; then
    replace_token "$tmp" "__MESH_EXTRA_ARG__" "--no-donation"
else
    sed -e '/__MESH_EXTRA_ARG__/d' "$tmp" > "$tmp.2"
    mv "$tmp.2" "$tmp"
fi

if grep -q '__MESH_' "$tmp"; then
    rm -f "$tmp"
    die "rendered plist still contains a template token"
fi

chmod 0644 "$tmp"
mv "$tmp" "$PLIST"
printf '==> Wrote plist: %s\n' "$PLIST"

plutil -lint "$PLIST" || die "plutil rejected $PLIST"

# bootout is expected to fail on a first install. Ignore that specific failure;
# bootstrap below is the step whose error matters.
launchctl bootout "gui/$UID_NUM/$LABEL" >/dev/null 2>&1 || true

if ! launchctl bootstrap "gui/$UID_NUM" "$PLIST"; then
    warn_nonfatal "launchctl bootstrap failed; retrying after an explicit bootout"
    launchctl bootout "gui/$UID_NUM/$LABEL" >/dev/null 2>&1 || true
    launchctl bootstrap "gui/$UID_NUM" "$PLIST"
fi

# RunAtLoad already starts it; kickstart -k makes a re-run pick up the new binary.
launchctl kickstart -k "gui/$UID_NUM/$LABEL" >/dev/null 2>&1 || true

if launchctl print "gui/$UID_NUM/$LABEL" >/dev/null 2>&1; then
    printf '==> LaunchAgent is loaded\n'
else
    warn_nonfatal "launchctl print does not see $LABEL. Check: launchctl print gui/$UID_NUM/$LABEL"
fi

# ---------------------------------------------------------------- verify

health_status=2
if [ "$VERIFY" -eq 1 ]; then
    if check_health 9797; then
        health_status=0
    else
        health_status=$?
    fi
else
    printf 'health: skipped (--no-verify)\n'
fi

if [ "$health_status" -eq 1 ]; then
    warn_nonfatal "the LaunchAgent was loaded, but /v1/health did not answer."
    note "logs: tail -n 50 \"$LOG_FILE\""
    note "the agent binds 127.0.0.1:9797 only after its first telemetry sample, so a slow"
    note "first start can still be fine. If it never answers, read the log lines above."
fi

# ---------------------------------------------------------------- summary

rollback="launchctl bootout gui/$UID_NUM/$LABEL; rm -f \"$PLIST\"; rm -f \"$DEST_BIN\""

printf '\n'
printf 'Mesh-Compute agent installed.\n'
printf '  mode        : LaunchAgent (Aqua session, notifications available)\n'
printf '  label       : %s\n' "$LABEL"
printf '  plist       : %s\n' "$PLIST"
printf '  binary      : %s\n' "$DEST_BIN"
printf '  data dir    : %s\n' "$DATA_DIR"
printf '  identity    : %s/identity.json (created on first start)\n' "$DATA_DIR"
printf '  coordinator : %s\n' "$COORDINATOR"
printf '  control API : http://127.0.0.1:9797 (loopback only)\n'
printf '  log         : %s\n' "$LOG_FILE"
printf '  status      : launchctl print gui/%s/%s\n' "$UID_NUM" "$LABEL"
printf '\n'
printf 'Rollback (stops the agent, removes the plist and the binary; data dir is kept):\n'
printf '  %s\n' "$rollback"
printf '\n'
printf 'Gatekeeper note: if you copy the binary to another Mac with a browser or AirDrop,\n'
printf 'remove the quarantine attribute on the installed copy before launchd can exec it:\n'
printf '  xattr -d com.apple.quarantine "%s"\n' "$DEST_BIN"
printf '\n'
printf 'The data dir is never deleted by this installer. Remove %s yourself to forget the node id.\n' "$DATA_DIR"

if [ "$health_status" -eq 1 ] && [ "$REQUIRE_HEALTH" -eq 1 ]; then
    exit 1
fi

exit 0
