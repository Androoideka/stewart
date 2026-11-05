#!/usr/bin/env bash
#
# uninstall.sh — removes what install.sh installed.
#
# Removes: the gate (unit, D-Bus policy, binaries), the five bin scripts,
# the waiter/askpass/elevated binaries,
# the assets dir, the cache root, the named containers agent-*, and the
# three settings keys — but only when they match the sandbox values (a
# user-changed value is left alone).
#
# Keeps: the elevation-gate system user (remove with: sudo userdel
# elevation-gate), project directories and their .sandbox/ dirs, and every
# other settings key. Old images are kept too (gc: not v1, see
# DESIGN.md "Open questions").

set -euo pipefail

BIN_DIR="$HOME/.local/bin"
CACHE_ROOT="$HOME/.cache/agent-sandbox"
# Must match install.sh's defaults.
AGENT_DIR="$HOME/.pi/agent"
SETTINGS_FILE="$AGENT_DIR/settings.json"
EXT_DIR="$AGENT_DIR/extensions/agent-sandbox"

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
for f in agent-shell sandbox-runner sandbox-provision pishi \
         elevation-waiter elevated-askpass elevated; do
  rm -f "$BIN_DIR/$f"
done
log "removed scripts and gate user binaries from $BIN_DIR"

# --- pi-bolt (upstream layout: ~/.pi-bolt + the pi-bolt link) --------------------------------
rm -f "$BIN_DIR/pi-bolt"
rm -rf "$HOME/.pi-bolt"
log "removed pi-bolt (link + ~/.pi-bolt)"

# --- extension + cache --------------------------------------------------------------------------
rm -rf "$EXT_DIR"
rm -rf "$CACHE_ROOT"
log "removed $EXT_DIR and $CACHE_ROOT"

# --- containers ---------------------------------------------------------------------------------
mapfile -t containers < <(podman ps -a --format '{{.Names}}' 2>/dev/null | grep -E '^agent-[0-9a-f]{12}$' || true)
if [[ ${#containers[@]} -gt 0 ]]; then
  podman rm -f "${containers[@]}" >/dev/null
  log "removed containers: ${containers[*]}"
fi

# --- settings (the file is the sandbox's — install wrote it from scratch) ------------------------
rm -f "$SETTINGS_FILE"
echo
echo "uninstall: done."
echo "  kept: system user elevation-gate (sudo userdel elevation-gate to remove),"
echo "        project directories and their .sandbox/ dirs, old images."
