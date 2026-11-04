#!/usr/bin/env bash
#
# provision-gate.sh — the networked provision step for the gate.
#
# Run this ON THE HOST (where you have network + cargo). The dark container
# has neither, so it can't do this step itself. The artifacts land in the
# project (shared with the container), so the container can see them after.
#
# What it does:
#   1. checks cargo is available
#   2. vendors the gate's crates      -> gate/vendor/  + gate/Cargo.lock
#   3. builds the gate offline        -> gate/target/release/
#
# Supply-chain anchor: gate/Cargo.lock (pinned versions + checksums).
# Audit THAT, not the image. .cargo/config.toml already routes crates-io to
# the local vendor/ dir, so the offline build below uses only vendored
# crates (fail-closed: a missing crate fails the build, not a silent fetch).
#
# Usage:  bash provision-gate.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GATE_DIR="$SCRIPT_DIR/gate"

[[ -f "$GATE_DIR/Cargo.toml" ]] || { echo "ERROR: $GATE_DIR/Cargo.toml not found" >&2; exit 1; }

# --- 1. cargo -----------------------------------------------------------------
if ! command -v cargo >/dev/null 2>&1; then
  echo "ERROR: cargo not found. Install it first, e.g.:" >&2
  echo "  pacman:  sudo pacman -S --needed rust cargo" >&2
  echo "  rustup:  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh" >&2
  exit 1
fi
echo "==> cargo: $(cargo --version)"

cd "$GATE_DIR"

# --- 2. vendor (the networked step) -------------------------------------------
echo "==> Vendoring crates into gate/vendor/ (this hits crates.io) ..."
cargo vendor
PKGS="$(grep -c '^name = ' Cargo.lock)"
echo "==> Vendored $PKGS packages. Supply-chain anchor: gate/Cargo.lock"

# --- 3. build offline (verifies the vendoring is complete) --------------------
echo "==> Building the gate offline (uses only gate/vendor/) ..."
cargo build --release --offline

echo
echo "==> Done. Artifacts (all in the shared project):"
echo "    gate/vendor/           vendored crates"
echo "    gate/Cargo.lock        pinned versions + checksums (audit this)"
echo "    gate/target/release/   built binaries:"
ls -1 target/release/elevat* 2>/dev/null | sed 's/^/      /' || true
echo
echo "The container can now see all of these."
