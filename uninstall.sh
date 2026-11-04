#!/usr/bin/env bash
#
# uninstall.sh — removes what install.sh installed.
#
# Removes: the gate (unit, D-Bus policy, binaries), the five bin scripts,
# /usr/local/bin/sandbox-provision, the waiter/askpass/elevated binaries,
# the assets dir, the cache root, the named containers agent-*, and the
# three settings keys — but only when they match the sandbox values (a
# user-changed value is left alone).
#
# Keeps: the elevation-gate system user (remove with: sudo userdel
# elevation-gate), project directories and their .sandbox/ dirs, and every
# other settings key. Old spechash images are kept too (gc: not v1, see
# DESIGN.md "Open questions").

set -euo pipefail

BIN_DIR="$HOME/.local/bin"
ASSETS_DIR="$HOME/.local/share/agent-sandbox"
CACHE_ROOT="$HOME/.cache/agent-sandbox"
# Must match install.sh's default.
AGENT_DIR="$HOME/.pi/agent"
SETTINGS_FILE="$AGENT_DIR/settings.json"

log() { echo "uninstall: $*"; }

# --- gate ---------------------------------------------------------------------------------
if [[ -f /etc/systemd/system/elevation-gate.service ]]; then
  sudo systemctl disable --now elevation-gate 2>/dev/null || true
  sudo rm -f /etc/systemd/system/elevation-gate.service
  sudo rm -f /usr/share/dbus-1/system.d/org.pi.bolt.elevation.conf
  sudo rm -f /usr/local/bin/elevation-gate
  sudo systemctl daemon-reload
  sudo systemctl restart dbus 2>/dev/null || true
  log "removed gate (unit, D-Bus policy, service binary)"
fi

# --- scripts + binaries ---------------------------------------------------------------------
for f in agent-ensure agent-shell fence-runner sandbox-runner pi-sandbox \
         elevation-waiter elevated-askpass elevated; do
  rm -f "$BIN_DIR/$f"
done
sudo rm -f /usr/local/bin/sandbox-provision
log "removed scripts and gate user binaries from $BIN_DIR; sandbox-provision from /usr/local/bin"

# --- pi-bolt (upstream layout: ~/.pi-bolt + the pi-bolt link) --------------------------------
rm -f "$BIN_DIR/pi-bolt"
rm -rf "$HOME/.pi-bolt"
log "removed pi-bolt (link + ~/.pi-bolt)"

# --- assets + cache ---------------------------------------------------------------------------
rm -rf "$ASSETS_DIR"
rm -rf "$CACHE_ROOT"
log "removed $ASSETS_DIR and $CACHE_ROOT"

# --- containers ---------------------------------------------------------------------------------
mapfile -t containers < <(podman ps -a --format '{{.Names}}' 2>/dev/null | grep -E '^agent-[0-9a-f]{12}$' || true)
if [[ ${#containers[@]} -gt 0 ]]; then
  podman rm -f "${containers[@]}" >/dev/null
  log "removed containers: ${containers[*]}"
fi

# --- settings (surgical: only the sandbox's own values) -------------------------------------------
if [[ -f "$SETTINGS_FILE" ]]; then
  python3 - "$SETTINGS_FILE" <<'PYEOF'
import json, os, sys

path = sys.argv[1]
with open(path) as f:
    data = json.load(f)

SHELL_PATH = os.path.expanduser("~/.local/bin/agent-shell")
EXTENSION = os.path.expanduser("~/.local/share/agent-sandbox/extension")

changed = []
if data.get("shellPath") == SHELL_PATH:
    del data["shellPath"]
    changed.append("shellPath")
if data.get("defaultTools") == ["bash"]:
    del data["defaultTools"]
    changed.append("defaultTools")
exts = data.get("extensions")
if isinstance(exts, list) and EXTENSION in exts:
    exts = [e for e in exts if e != EXTENSION]
    if exts:
        data["extensions"] = exts
    else:
        del data["extensions"]
    changed.append("extensions")

if changed:
    backup = path + ".bak-agent-sandbox-uninstall"
    with open(path) as f:
        content = f.read()
    with open(backup, "w") as f:
        f.write(content)
    with open(path, "w") as f:
        json.dump(data, f, indent=2)
        f.write("\n")
    print(f"uninstall: settings: removed keys: {', '.join(changed)} (backup: {backup})")
else:
    print("uninstall: settings: nothing to remove")
PYEOF
fi

echo
echo "uninstall: done."
echo "  kept: system user elevation-gate (sudo userdel elevation-gate to remove),"
echo "        project directories and their .sandbox/ dirs, old spechash images."
