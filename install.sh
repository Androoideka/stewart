#!/usr/bin/env bash
#
# install.sh — idempotent top-level installer for agent-sandbox.
#
# Zero-build: nothing is compiled. Scripts come from this repo; the gate
# binaries and pi-bolt come from their latest releases, checksum-verified
# against the release's SHA256SUMS (pi-bolt: release-signed as well).
#
# Usage:  ./install.sh          (re-runnable; every step is check-then-act)
#
# Run from the repo checkout. The steps:
#   1. prerequisites (podman, bwrap, slirp4netns, git, sudo, jq, dbus, curl)
#   2. rootless podman registries.conf (if absent)
#   3. scripts → ~/.local/bin, extension → the agent directory's extensions/
#   4. gate: latest-release binaries + system user + systemd unit + D-Bus policy
#   5. pi-bolt: the latest release (installer + binary checksum-verified,
#      release Ed25519-signed — see README "Trust steps")
#   6. settings: the three contract keys, written from scratch to your
#      main pi's agent directory (~/.pi/agent)

set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="$HOME/.local/bin"
# The agent directory is your main pi's dir (~/.pi/agent) — the sandboxed
# pi IS your pi: one config, one session history, one model registry.
AGENT_DIR="$HOME/.pi/agent"
SETTINGS_FILE="$AGENT_DIR/settings.json"
# The extension lives in the agent directory's extensions/ — pi's standard
# layout (settings at the root, extensions below it).
EXT_DIR="$AGENT_DIR/extensions/agent-sandbox"

# External components — latest release + SHA256SUMS-verified (README "Trust steps"):
GATE_REPO="${AGENT_SANDBOX_GATE_REPO:-}"  # the Rust gate repo; unset until it exists (that step is skipped)
PI_BOLT_REPO="opensec-git/Pi-Bolt"        # upstream; always the latest release

log()  { echo "install: $*"; }
warn() { echo "install: WARNING: $*" >&2; }
die()  { echo "install: ERROR: $*" >&2; exit 1; }

# --- sanity -------------------------------------------------------------------
[[ "$(uname -s)" == "Linux" ]] || die "Linux only"
[[ "$(uname -m)" == "x86_64" ]] || die "x86_64 only (the gate binaries are x86-64-gnu)"
[[ "$(id -u)" -ne 0 ]] || die "run as the normal user (rootless podman), not root"

# --- 1. prerequisites -----------------------------------------------------------
# <binary> <pacman package>
missing_pkgs=()
check_prereq() {
  local bin="$1" pkg="$2"
  command -v "$bin" >/dev/null 2>&1 || missing_pkgs+=("$pkg")
}
check_prereq podman      podman
check_prereq bwrap       bubblewrap
check_prereq slirp4netns slirp4netns
check_prereq git         git
check_prereq sudo        sudo
check_prereq jq          jq
check_prereq curl        curl
[[ -S /run/dbus/system_bus_socket ]] || missing_pkgs+=(dbus)
if [[ -n "${XDG_RUNTIME_DIR:-}" && ! -S "$XDG_RUNTIME_DIR/bus" ]] && ! command -v dbus-run-session >/dev/null 2>&1; then
  missing_pkgs+=(dbus-user-session)
fi
if [[ ${#missing_pkgs[@]} -gt 0 ]]; then
  log "installing missing prerequisites: ${missing_pkgs[*]}"
  sudo pacman -S --needed --noconfirm "${missing_pkgs[*]}"
else
  log "prerequisites present"
fi

# --- 2. rootless podman registries.conf -------------------------------------------
REGISTRIES_CONF="$HOME/.config/containers/registries.conf"
if [[ ! -f "$REGISTRIES_CONF" ]]; then
  log "creating minimal $REGISTRIES_CONF (rootless short-name resolution)"
  mkdir -p "$(dirname "$REGISTRIES_CONF")"
  cat > "$REGISTRIES_CONF" <<'EOF'
unqualified_search_registries = ["docker.io"]
EOF
else
  log "registries.conf present"
fi

# --- 3. scripts + extension -----------------------------------------------------------
mkdir -p "$BIN_DIR"
install -m 755 \
  "$REPO_DIR/bin/agent-shell" \
  "$REPO_DIR/bin/pishi" \
  "$REPO_DIR/bin/sandbox-runner" \
  "$REPO_DIR/bin/sandbox-provision" \
  "$BIN_DIR/"
log "installed scripts to $BIN_DIR"

rm -rf "$EXT_DIR"
mkdir -p "$(dirname "$EXT_DIR")"
cp -r "$REPO_DIR/pi/extensions/agent-sandbox" "$EXT_DIR"
if command -v npm >/dev/null 2>&1; then
  (cd "$EXT_DIR" && npm install --omit=dev --no-audit --no-fund)
  log "installed extension to $EXT_DIR (with node_modules)"
else
  log "installed extension to $EXT_DIR (no npm on host — pi resolves typebox from its own install)"
fi
# prompts/SYSTEM.md is reference content for your global system prompt —
# user-managed, not installed (merge it into ~/.pi/agent/SYSTEM.md yourself).

# --- 4. gate: latest-release binaries + system user + unit + D-Bus policy -----
fetch_verified() {
  # <artifact-url> <sha256sums-url> <dest-file>
  local url="$1" sums_url="$2" dest="$3"
  curl -fsSL --retry 3 -o "$dest" "$url"
  curl -fsSL --retry 3 -o "$dest.sums" "$sums_url"
  (cd "$(dirname "$dest")" && grep -F "$(basename "$dest")" "$(basename "$dest").sums" | sha256sum -c -) \
    || die "checksum verification failed for $(basename "$dest")"
}

install_gate() {
  if [[ -z "$GATE_REPO" ]]; then
    warn "gate: skipped — set AGENT_SANDBOX_GATE_REPO once the Rust repo exists (see README 'Trust steps')"
    return 0
  fi
  local base tag
  base="https://github.com/${GATE_REPO}/releases/latest/download"
  tag="$(curl -fsSL --retry 3 "https://api.github.com/repos/${GATE_REPO}/releases/latest" \
          | jq -r .tag_name)" \
    || die "gate: could not resolve the latest release of ${GATE_REPO}"
  [[ -n "$tag" ]] || die "gate: no tag_name in the release response"
  local artifact="agent-elevation-gate-${tag}-x86_64-gnu.tar.gz"
  local tmp
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' RETURN
  log "downloading gate ${GATE_REPO} (latest release: ${tag})"
  fetch_verified "$base/$artifact" "$base/SHA256SUMS" "$tmp/$artifact"
  tar -xzf "$tmp/$artifact" -C "$tmp"
  sudo install -m 755 -o root -g root "$tmp/elevation-gate" /usr/local/bin/elevation-gate
  install -m 755 "$tmp/elevation-waiter" "$tmp/elevated-askpass" "$tmp/elevated" "$BIN_DIR/"
  log "installed gate binaries (elevation-gate → /usr/local/bin, waiter/askpass/elevated → $BIN_DIR)"

  if ! getent passwd elevation-gate >/dev/null; then
    sudo useradd --system --user-group --home-dir /var/lib/elevation-gate --shell /usr/sbin/nologin elevation-gate
    log "created system user elevation-gate"
  fi
  sudo install -m 644 "$REPO_DIR/systemd/elevation-gate.service" /etc/systemd/system/elevation-gate.service
  sed "s/@UID@/$(id -u)/" "$REPO_DIR/dbus/org.pi.bolt.elevation.conf" \
    | sudo tee /usr/share/dbus-1/system.d/org.pi.bolt.elevation.conf >/dev/null
  sudo systemctl daemon-reload
  sudo systemctl enable --now elevation-gate
  # System-bus policy files are read at daemon start.
  sudo systemctl restart dbus || warn "could not restart dbus (the new policy applies on next boot)"
  log "gate service enabled and running; D-Bus policy installed"
}
install_gate

# --- 5. pi-bolt (always the latest release) ---------------------------------------------
# Delegated to the installer shipped in the release itself: it resolves
# "latest", auto-selects the CPU variant (AVX2 vs baseline), verifies the
# binary's SHA-256 against the release's SHA256SUMS and the release's
# Ed25519 signature, and handles upgrades with rollback. We verify the
# installer script against the same SHA256SUMS before running it.
install_pi_bolt() {
  local tmp base
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' RETURN
  base="https://github.com/${PI_BOLT_REPO}/releases/latest/download"
  log "pi-bolt: fetching the latest release installer ($PI_BOLT_REPO)"
  curl -fsSL --retry 3 -o "$tmp/install.sh" "$base/install.sh" \
    || die "pi-bolt: could not download the release installer"
  curl -fsSL --retry 3 -o "$tmp/SHA256SUMS" "$base/SHA256SUMS" \
    || die "pi-bolt: could not download the release checksums"
  (cd "$tmp" && grep -F " install.sh" SHA256SUMS | sha256sum -c -) \
    || die "pi-bolt: installer checksum verification failed"
  log "pi-bolt: installing (or updating) pi-bolt from the latest release"
  PIBOLT_YES=1 PIBOLT_EXTENSIONS=no sh "$tmp/install.sh"
}
install_pi_bolt

# --- 6. settings (written from scratch) ---------------------------------------------------------
# The agent directory's settings file is the sandbox's: the three contract
# keys, nothing else. An existing file is overwritten.
mkdir -p "$(dirname "$SETTINGS_FILE")"
sed "s|\"~|\"$HOME|g" "$REPO_DIR/pi/settings.json" > "$SETTINGS_FILE"
log "wrote $SETTINGS_FILE (the three contract keys, from scratch)"

# --- summary -------------------------------------------------------------------------------
echo
echo "install: done."
echo "  run the sandboxed pi:   pishi"
echo "  tool surface: bash (fence) | sandbox (container) | elevated-bash (human-gated)"
echo "  next: ./verify.sh"
if [[ -z "$GATE_REPO" ]]; then
  echo "  note: elevation not installed yet (gate repo unset) — bash and sandbox work, elevated-bash will not."
fi
