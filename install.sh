#!/usr/bin/env bash
#
# install.sh — zero-build install. Never compiles; in order:
#   1. host + prerequisite packages (installs missing ones)
#   2. scripts → ~/.local/bin, extension → the agent directory's extensions/
#   3. the gate from the latest release of the gate repo (checksum-verified)
#   4. pi-bolt — always the latest release (the release's own install.sh
#      verifies the binary against SHA256SUMS + the release's Ed25519
#      signature; install.sh verifies that install.sh before running it)
#   5. writes the agent directory's settings.json from scratch (the contract)
# Idempotent: every step is check-then-act.


set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="$HOME/.local/bin"
AGENT_DIR="$HOME/.pi/agent"
SETTINGS_FILE="$AGENT_DIR/settings.json"
EXT_DIR="$AGENT_DIR/extensions/agent-sandbox"

GATE_REPO="${AGENT_SANDBOX_GATE_REPO:-}"
PI_BOLT_REPO="opensec-git/Pi-Bolt"

log()  { echo "install: $*"; }
warn() { echo "install: WARNING: $*" >&2; }
die()  { echo "install: ERROR: $*" >&2; exit 1; }

# --- sanity -------------------------------------------------------------------
[[ "$(uname -s)" == "Linux" ]] || die "Linux only"
[[ "$(uname -m)" == "x86_64" ]] || die "x86_64 only (the gate binaries are x86-64-gnu)"
[[ "$(id -u)" -ne 0 ]] || die "run as the normal user (rootless podman), not root"

# --- 1. prerequisites -----------------------------------------------------------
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
# The gate is a user service on the user bus; the bus daemon is the dbus package.
command -v dbus-daemon >/dev/null 2>&1 || missing_pkgs+=(dbus)
if [[ ${#missing_pkgs[@]} -gt 0 ]]; then
  log "installing missing prerequisites: ${missing_pkgs[*]}"
  sudo pacman -S --needed --noconfirm "${missing_pkgs[*]}"
else
  log "prerequisites present"
fi

# --- 2. scripts + extension -----------------------------------------------------------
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
log "installed extension to $EXT_DIR (its package.json declares typebox; pi installs the extension's deps itself)"

# --- 3. gate: latest-release binaries + user unit --------------------------------
fetch_verified() {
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
  install -m 755 "$tmp/elevation-gate" "$tmp/elevation-waiter" "$tmp/elevated-askpass" "$tmp/elevated" "$BIN_DIR/"
  log "installed gate binaries to $BIN_DIR"

  # User service: linger keeps it up without a login; the session bus is the
  # broker and /run/user/UID is 0700, so no policy file is needed.
  mkdir -p "$HOME/.config/systemd/user"
  install -m 644 "$REPO_DIR/systemd/elevation-gate.service" "$HOME/.config/systemd/user/elevation-gate.service"
  if [[ -n "${XDG_RUNTIME_DIR:-}" && -S "$XDG_RUNTIME_DIR/bus" ]]; then
    systemctl --user daemon-reload
    systemctl --user enable --now elevation-gate
    log "gate user service enabled and running"
  else
    warn "user bus not running — the unit is installed but not enabled; enable linger (loginctl enable-linger $(id -un)) and re-run"
  fi
}
install_gate

# --- 4. pi-bolt (always the latest release) ---------------------------------------------
# Delegated to the release's own installer (README "Trust steps"); we verify
# it against SHA256SUMS before running it.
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

# --- 5. settings (written from scratch) ---------------------------------------------------------
mkdir -p "$(dirname "$SETTINGS_FILE")"
sed "s|\"~|\"$HOME|g" "$REPO_DIR/pi/settings.json" > "$SETTINGS_FILE"
log "wrote $SETTINGS_FILE (the three contract keys, from scratch)"

echo
echo "install: done."
echo "  run the sandboxed pi:   pishi"
echo "  tool surface: bash (fence) | sandbox (container) | elevated-bash (human-gated)"
echo "  next: ./verify.sh"
if [[ -z "$GATE_REPO" ]]; then
  echo "  note: elevation not installed yet (gate repo unset) — bash and sandbox work, elevated-bash will not."
fi
