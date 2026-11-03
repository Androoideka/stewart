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
#   1. prerequisites (podman, bwrap, git, sudo, python3, dbus, curl)
#   2. rootless podman registries.conf (if absent)
#   3. container image (digest-pinned; rebuilt only when the Dockerfile changes)
#   4. scripts → ~/.local/bin, assets (extension, prompts) → ~/.local/share/agent-sandbox
#   5. gate: latest-release binaries + system user + systemd unit + D-Bus policy
#   6. pi-bolt: the latest release (installer + binary checksum-verified,
#      release Ed25519-signed — see README "Trust steps")
#   7. provider coalesce: sync models.json + inherit default provider/model
#      from ~/.pi/agent (only if present; the sandbox can override afterwards)
#   8. settings: the three sandbox keys, applied surgically to the agent
#      directory — shared with your main pi by default (backup kept)

set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="$HOME/.local/bin"
ASSETS_DIR="$HOME/.local/share/agent-sandbox"
IMAGE="${AGENT_SANDBOX_IMAGE:-agent-sandbox/base:local}"
# The agent directory holds settings/auth/sessions for pi. By default it's
# your main pi's dir (~/.pi/agent) — the sandboxed pi IS your pi: one config,
# one session history. Set AGENT_SANDBOX_AGENT_DIR to an isolated dir instead.
AGENT_DIR="${AGENT_SANDBOX_AGENT_DIR:-$HOME/.pi/agent}"
SETTINGS_FILE="$AGENT_DIR/settings.json"
# The main pi's agent dir — the provider coalesce (step 7) inherits from it
# (a no-op in the default shared-dir mode).
MAIN_AGENT_DIR="${PI_AGENT_DIR:-$HOME/.pi/agent}"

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
check_prereq podman   podman
check_prereq bwrap    bubblewrap
check_prereq git      git
check_prereq sudo     sudo
check_prereq python3  python
check_prereq curl     curl
[[ -S /run/dbus/system_bus_socket ]] || missing_pkgs+=(dbus)
if [[ -n "${XDG_RUNTIME_DIR:-}" && ! -S "$XDG_RUNTIME_DIR/bus" ]] && ! command -v dbus-run-session >/dev/null 2>&1; then
  missing_pkgs+=(dbus-user-session)
fi
if [[ ${#missing_pkgs[@]} -gt 0 ]]; then
  log "installing missing prerequisites: ${missing_pkgs[*]}"
  sudo pacman -S --needed --noconfirm "${missing_pkgs[@]}"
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

# --- 2b. sudo rule for the host fetch source (only if opted in) ----------------------
if [[ "${AGENT_SANDBOX_FETCH_SOURCE:-container}" == "host" ]]; then
  SUDOERS_DROPIN=/etc/sudoers.d/agent-sandbox-fetch
  if ! sudo -n -l 2>/dev/null | grep -q 'pacman -S --noconfirm --downloadonly'; then
    log "creating the NOPASSWD sudo rule for host fetch (pacman --downloadonly)"
    echo "$(whoami) ALL=(root) NOPASSWD: /usr/bin/pacman -S --noconfirm --downloadonly *" | sudo tee "$SUDOERS_DROPIN" >/dev/null
    sudo chmod 440 "$SUDOERS_DROPIN"
    sudo visudo -cf "$SUDOERS_DROPIN" >/dev/null || die "sudoers validation failed"
  else
    log "sudo rule for host fetch present"
  fi
fi

# --- 3. container image -------------------------------------------------------------
dockerfile_sha="$(sha256sum "$REPO_DIR/container/Dockerfile" | cut -d' ' -f1)"
current_label="$(podman inspect -f '{{index .Config.Labels "agent-sandbox.dockerfile.sha"}}' "$IMAGE" 2>/dev/null || true)"
if [[ "$current_label" != "$dockerfile_sha" ]]; then
  log "building $IMAGE (first build or Dockerfile changed)"
  podman build --label "agent-sandbox.dockerfile.sha=$dockerfile_sha" -t "$IMAGE" "$REPO_DIR/container/"
else
  log "image $IMAGE up to date"
fi

# --- 4. scripts + assets ---------------------------------------------------------------
mkdir -p "$BIN_DIR"
install -m 755 \
  "$REPO_DIR/bin/agent-shell" \
  "$REPO_DIR/bin/ensure-container" \
  "$REPO_DIR/bin/fence-runner" \
  "$REPO_DIR/bin/fetch-runner" \
  "$BIN_DIR/"
log "installed scripts to $BIN_DIR"

rm -rf "$ASSETS_DIR"
mkdir -p "$ASSETS_DIR"
cp -r "$REPO_DIR/prompts" "$ASSETS_DIR/prompts"
cp -r "$REPO_DIR/extension" "$ASSETS_DIR/extension"
if command -v npm >/dev/null 2>&1; then
  (cd "$ASSETS_DIR/extension" && npm install --omit=dev --no-audit --no-fund)
  log "installed extension to $ASSETS_DIR/extension (with node_modules)"
else
  log "installed extension to $ASSETS_DIR/extension (no npm on host — pi resolves typebox from its own install)"
fi

# --- 5. gate: latest-release binaries + system user + unit + D-Bus policy -----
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
          | python3 -c 'import json,sys; print(json.load(sys.stdin)["tag_name"])')" \
    || die "gate: could not resolve the latest release of ${GATE_REPO}"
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

# --- 6. pi-bolt (always the latest release) ---------------------------------------------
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

# --- 7. provider coalesce (inherit from the main pi, if present) -----------------
# The sandboxed pi gets the main pi's model registry via a symlink (single
# source of truth — edits to the main models.json are picked up immediately),
# and — until the user overrides them in the sandbox settings — its default
# provider/model/thinking level. If the sandbox already has its own
# models.json, it wins. auth.json stays per-directory (the local gateway
# uses a dummy key, so both are empty today).
if [[ "$AGENT_DIR" == "$MAIN_AGENT_DIR" ]]; then
  log "provider: shared agent dir — nothing to coalesce"
elif [[ -e "$AGENT_DIR/models.json" || -L "$AGENT_DIR/models.json" ]]; then
  log "provider: sandbox has its own models.json — leaving it"
elif [[ -f "$MAIN_AGENT_DIR/models.json" ]]; then
  ln -s "$MAIN_AGENT_DIR/models.json" "$AGENT_DIR/models.json"
  log "provider: linked models.json from $MAIN_AGENT_DIR"
else
  warn "provider: no $MAIN_AGENT_DIR/models.json — the sandboxed pi starts with no models (/login or /models)"
fi

# --- 8. settings (surgical merge) -----------------------------------------------------------
python3 - "$REPO_DIR" "$SETTINGS_FILE" "$MAIN_AGENT_DIR" <<'PYEOF'
import json, os, sys

repo, path, main_agent_dir = sys.argv[1], sys.argv[2], sys.argv[3]
data = {}
if os.path.exists(path):
    with open(path) as f:
        data = json.load(f)
with open(os.path.join(repo, "pi", "settings.json")) as f:
    contract = json.load(f)

def expand(v):
    if isinstance(v, str) and v.startswith("~"):
        return os.path.expanduser(v)
    if isinstance(v, list):
        return [os.path.expanduser(x) if isinstance(x, str) and x.startswith("~") else x for x in v]
    return v

changed = []
for k, v in contract.items():
    v = expand(v)
    if data.get(k) != v:
        data[k] = v
        changed.append(k)

# Inherit provider defaults from the main agent dir — only if unset here, so
# the sandbox can override them afterwards without install.sh clobbering.
main_settings = os.path.join(main_agent_dir, "settings.json")
if os.path.exists(main_settings):
    with open(main_settings) as f:
        main = json.load(f)
    for k in ("defaultProvider", "defaultModel", "defaultThinkingLevel"):
        if k in main and k not in data:
            data[k] = main[k]
            changed.append(k + " (inherited)")

os.makedirs(os.path.dirname(path), exist_ok=True)
if changed:
    backup = None
    if os.path.exists(path):
        backup = path + ".bak-agent-sandbox"
        with open(path) as f:
            content = f.read()
        with open(backup, "w") as f:
            f.write(content)
    with open(path, "w") as f:
        json.dump(data, f, indent=2)
        f.write("\n")
    suffix = f" (backup: {backup})" if backup else ""
    print(f"install: settings: updated keys: {', '.join(changed)}{suffix}")
else:
    print("install: settings: already up to date")
PYEOF

# --- 9. launcher (pi-sandbox) ----------------------------------------------------------------
# Runs pi with the sandbox's agent directory (your main ~/.pi/agent by default).
# Prefers pi-bolt once it is installed; plain pi works too.
cat > "$BIN_DIR/pi-sandbox" <<EOF
#!/usr/bin/env bash
# pi-sandbox — launch pi with the sandbox's agent directory.
export PI_CODING_AGENT_DIR="$AGENT_DIR"
if command -v pi-bolt >/dev/null 2>&1; then exec pi-bolt "\$@"; fi
exec pi "\$@"
EOF
chmod 755 "$BIN_DIR/pi-sandbox"
log "installed launcher $BIN_DIR/pi-sandbox (PI_CODING_AGENT_DIR=$AGENT_DIR)"

# --- summary -------------------------------------------------------------------------------
echo
echo "install: done."
echo "  run the sandboxed pi:   pi-sandbox"
echo "  tool surface: bash (container) | host-bash (fenced) | elevated-bash (human-gated)"
echo "  next: ./verify.sh"
if [[ -z "$GATE_REPO" ]]; then
  echo "  note: elevation not installed yet (gate repo unset) — host-bash works, elevated-bash will not."
fi