#!/usr/bin/env bash
# shellcheck disable=SC2329,SC2015,SC2016,SC2001
#   SC2329: check_* / ok / bad / skip / note / first_pending_id are invoked via
#           the dynamic dispatch at the bottom ("$c") — shellcheck can't see that.
#   SC2015: the `[[ … ]] && ok … || bad …` form is safe here because ok/bad
#           always return 0.
#   SC2016: 'ls -a $HOME' must expand inside the fence (the masked $HOME).
#   SC2001: note() line-prefixes — no parameter-expansion equivalent.
#
# verify.sh — asserts the sandbox invariants (DESIGN.md "Verification
# checklist"). Runs on the host; each check is independent and uses its
# own scratch project under /tmp (removed on exit).
#
# Usage:
#   ./verify.sh                          # all checks
#   ./verify.sh --list                   # list check names
#   ./verify.sh --only <name> [name…]    # run only the named checks
#   ./verify.sh --skip-provisioning      # skip the checks that build images
#                                        # (they pull a base: networked)
#   ./verify.sh --skip-elevation         # skip the gate round-trip
#   ./verify.sh --gate-restart           # also: SIGKILL the gate mid-request
#                                        # (needs sudo; opt-in by design)
#
# Exits 0 if every executed check passed.

set -uo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
AGENT_SHELL="${AGENT_SANDBOX_AGENT_SHELL:-$HOME/.local/bin/agent-shell}"
FENCE_RUNNER="${AGENT_SANDBOX_FENCE_RUNNER:-$HOME/.local/bin/fence-runner}"
SANDBOX_RUNNER="${AGENT_SANDBOX_RUNNER:-$HOME/.local/bin/sandbox-runner}"
PROVISION="${AGENT_SANDBOX_PROVISION:-/usr/local/bin/sandbox-provision}"
WAITER="${AGENT_SANDBOX_WAITER:-$HOME/.local/bin/elevation-waiter}"
ELEVATED_CLI="$HOME/.local/bin/elevated"

PASS=0; FAIL=0; SKIP=0
ok()   { echo "  PASS  $*"; PASS=$((PASS+1)); }
bad()  { echo "  FAIL  $*"; FAIL=$((FAIL+1)); }
skip() { echo "  SKIP  $*"; SKIP=$((SKIP+1)); }
note() { sed 's/^/        /' <<<"$*"; }

ALL_CHECKS=(fence tool_surface sandbox_unprovisioned provisioning statelessness elevation fence_argv)

# --- arg parsing ------------------------------------------------------------------
SKIP_PROVISIONING=0
SKIP_ELEVATION=0
GATE_RESTART=0
SELECTED=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --list)
      printf '%s\n' "${ALL_CHECKS[@]}"
      exit 0
      ;;
    --only)
      shift
      while [[ $# -gt 0 && "$1" != --* ]]; do SELECTED+=("$1"); shift; done
      ;;
    --skip-provisioning) SKIP_PROVISIONING=1; shift ;;
    --skip-elevation) SKIP_ELEVATION=1; shift ;;
    --gate-restart) GATE_RESTART=1; shift ;;
    *) echo "verify: unknown argument: $1" >&2; exit 2 ;;
  esac
done
[[ ${#SELECTED[@]} -eq 0 ]] && SELECTED=("${ALL_CHECKS[@]}")

for s in "${SELECTED[@]}"; do
  [[ " ${ALL_CHECKS[*]} " == *" $s "* ]] || { echo "verify: unknown check: $s (see --list)" >&2; exit 2; }
done

for tool in "$AGENT_SHELL" "$FENCE_RUNNER" "$SANDBOX_RUNNER"; do
  [[ -x "$tool" ]] || { echo "verify: $tool not found — run install.sh first" >&2; exit 2; }
done

WORK_DIR="$(mktemp -d /tmp/agent-sandbox-verify.XXXXXX)"
trap 'rm -rf "$WORK_DIR"' EXIT

# project_hash <project> — the runner/provisioner naming contract.
project_hash() { printf '%s' "$(realpath -- "$1")" | sha256sum | cut -c1-12; }

# write_containerfile <project> — the minimal verify Containerfile (alpine:
# small pull; everything runs under /bin/sh, so no bash is needed).
write_containerfile() {
  local proj="$1"
  mkdir -p "$proj/.sandbox"
  cat > "$proj/.sandbox/Containerfile" <<'CF'
FROM alpine
RUN @install touch .sandbox/install-marker
CF
}

# gate_available — the elevation round-trip needs the gate installed + running.
gate_available() {
  [[ -x "$WAITER" && -x "$ELEVATED_CLI" ]] || return 1
  sudo -n systemctl is-active --quiet elevation-gate 2>/dev/null
}

# first_pending_id <command-substring> — the id of the pending request whose
# command contains the substring (verify's own requests, not anyone else's).
first_pending_id() {
  "$ELEVATED_CLI" list --json 2>/dev/null | python3 -c '
import json, sys
needle = sys.argv[1]
try:
    reqs = json.load(sys.stdin)
except Exception:
    sys.exit(0)
for r in reqs:
    if r.get("status") == "pending" and needle in r.get("command", ""):
        print(r["id"])
        break
' "$1"
}

# ================================================================================
check_fence() {
  echo "== fence: the bash tool lands in the fence"
  local proj="$WORK_DIR/proj-fence"
  mkdir -p "$proj"
  local out rc

  out="$(cd "$proj" && "$AGENT_SHELL" -c 'echo hi')"; rc=$?
  [[ $rc -eq 0 && "$out" == *"hi"* ]] && ok "echo hi runs in the fence" || bad "echo hi (rc=$rc)"

  out="$("$FENCE_RUNNER" "$proj" -- 'ls /' 2>&1)"; rc=$?
  [[ $rc -eq 0 && "$out" == *"etc"* ]] && ok "ls / works (host as reference)" || bad "ls / (rc=$rc)"

  out="$("$FENCE_RUNNER" "$proj" -- 'touch /etc/x' 2>&1)"; rc=$?
  [[ $rc -ne 0 && "$out" == *"[sandbox]"* ]] \
    && ok "touch /etc/x fails with the fence trailer (ro host)" \
    || bad "touch /etc/x (rc=$rc; trailer present: $(grep -c '\[sandbox\]' <<<"$out" || true))"

  out="$("$FENCE_RUNNER" "$proj" -- 'timeout 5 bash -c "exec 3<>/dev/tcp/1.1.1.1/53"' 2>&1)"; rc=$?
  [[ $rc -ne 0 ]] && ok "no network in the fence (connect failed)" || bad "network check: connect succeeded (rc=$rc)"

  # The masked $HOME is a fresh empty tmpfs (bwrap >=0.13 preserves the
  # original dir's ownership, so it is user-writable scratch — but the real
  # contents are invisible and the host sees nothing written in it).
  out="$("$FENCE_RUNNER" "$proj" -- 'ls -a $HOME' 2>&1)"; rc=$? # SC2016: $HOME expands in the fence (the masked one)
  if [[ $rc -eq 0 && "$out" != *".ssh"* && "$out" != *".bashrc"* ]]; then
    ok "\$HOME masked (no real dotfiles visible)"
  else
    bad "\$HOME masking (rc=$rc)"
  fi

  if "$FENCE_RUNNER" "$proj" -- "touch $proj/fence-write" >/dev/null 2>&1 && [[ -f "$proj/fence-write" ]]; then
    ok "project writable at its real path"
  else
    bad "project rw"
  fi

  local marker_uid
  marker_uid="$("$FENCE_RUNNER" "$proj" -- "touch $proj/.verify-marker && stat -c %u $proj/.verify-marker" 2>/dev/null | tail -n1)"
  [[ "$marker_uid" == "$(id -u)" ]] \
    && ok "fence marker owned by the host user" \
    || bad "marker uid='${marker_uid:-none}' (want $(id -u))"

  # /tmp is writable and fresh per command.
  "$FENCE_RUNNER" "$proj" -- 'touch /tmp/verify-fresh-marker' >/dev/null 2>&1
  out="$("$FENCE_RUNNER" "$proj" -- 'ls /tmp/verify-fresh-marker' 2>&1)"; rc=$?
  [[ $rc -ne 0 ]] && ok "/tmp fresh per command (marker did not persist)" || bad "/tmp persisted across commands"
}

# ================================================================================
check_tool_surface() {
  echo "== tool-surface: the settings contract"
  local err
  if err="$(python3 - "$REPO_DIR" <<'PYEOF'
import json, os, sys
repo = sys.argv[1]
path = os.path.expanduser("~/.pi/agent/settings.json")
if not os.path.exists(path):
    print(f"  {path} not found — run install.sh first")
    sys.exit(0)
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

problems = []
for k, v in contract.items():
    v = expand(v)
    if data.get(k) != v:
        problems.append(f"  {k}: {data.get(k)!r} != {v!r}")
print("\n".join(problems))
PYEOF
)"; then
    if [[ -z "$err" ]]; then
      ok "settings.json matches the sandbox contract"
    else
      bad "settings.json contract mismatch"
      note "$err"
    fi
  else
    bad "settings check errored"
    note "$err"
  fi
}

# ================================================================================
check_sandbox_unprovisioned() {
  echo "== sandbox-unprovisioned: the not-provisioned error names the flow"
  local proj="$WORK_DIR/proj-unprov"
  mkdir -p "$proj"
  local out rc
  out="$("$SANDBOX_RUNNER" "$proj" -- 'echo x' 2>&1)"; rc=$?
  if [[ $rc -ne 0 && "$out" == *"not provisioned"* && "$out" == *".sandbox/Containerfile"* && "$out" == *"elevated-bash"* ]]; then
    ok "sandbox fails with the provisioning-flow error"
  else
    bad "not-provisioned error (rc=$rc)"
    note "$(head -n 6 <<<"$out")"
  fi
}

# ================================================================================
check_provisioning() {
  echo "== provisioning: the gate round-trip (approve + deny)"
  if [[ "$SKIP_PROVISIONING" -eq 1 ]]; then
    skip "provisioning (skipped by flag)"
    return
  fi
  if ! gate_available; then
    skip "provisioning (gate not installed/running — set AGENT_SANDBOX_GATE_REPO)"
    return
  fi
  local proj="$WORK_DIR/proj-prov"
  mkdir -p "$proj"
  write_containerfile "$proj"
  local hash
  hash="$(project_hash "$proj")"

  # Lint in the fence (the designed pre-elevation step).
  local out rc
  out="$("$FENCE_RUNNER" "$proj" -- 'sandbox-provision --check .sandbox/Containerfile' 2>&1)"; rc=$?
  if [[ $rc -eq 0 && "$out" == *"base: alpine"* && "$out" == *"@install"* ]]; then
    ok "--check runs in the fence (summary printed)"
  else
    bad "--check in the fence (rc=$rc)"
    note "$(head -n 6 <<<"$out")"
  fi

  # --- approve path ---------------------------------------------------------------
  local logf="$WORK_DIR/prov-approve.log"
  "$WAITER" --command "sandbox-provision $proj/.sandbox/Containerfile" --reason "verify provision" --cwd "$proj" >"$logf" 2>&1 &
  local wpid=$!
  sleep 2
  local id
  id="$(first_pending_id "$proj/.sandbox/Containerfile")"
  if [[ -z "$id" ]]; then
    bad "provision request not listed"
    note "$(cat "$logf" 2>/dev/null)"
    kill "$wpid" 2>/dev/null; wait "$wpid" 2>/dev/null
    return
  fi
  ok "provision request visible to the human (elevated list)"
  if ! "$ELEVATED_CLI" resolve "$id" approve --reason "verify" 2>/dev/null; then
    bad "approve failed"
    kill "$wpid" 2>/dev/null; wait "$wpid" 2>/dev/null
    return
  fi
  wait "$wpid"; local wrc=$?
  [[ $wrc -eq 0 ]] && ok "approved provision ran (waiter rc 0)" || { bad "provision rc=$wrc"; note "$(tail -n 5 "$logf")"; return; }

  local imgs
  imgs="$(podman images --filter "reference=agent-$hash:*" --format '{{.Repository}}:{{.Tag}}' 2>/dev/null)"
  [[ -n "$imgs" ]] && ok "image built (agent-$hash:<spechash>)" || bad "no image for $hash"
  if podman container exists "agent-$hash" 2>/dev/null; then
    ok "container created (agent-$hash)"
  else
    bad "no container agent-$hash"
  fi

  out="$("$SANDBOX_RUNNER" "$proj" -- 'echo works' 2>&1)"; rc=$?
  [[ $rc -eq 0 && "$out" == *"works"* ]] && ok "sandbox command works" || bad "sandbox exec (rc=$rc)"

  local netmode
  netmode="$(podman inspect -f '{{.HostConfig.NetworkMode}}' "agent-$hash" 2>/dev/null)"
  [[ "$netmode" == "none" ]] && ok "no network in the sandbox (--network=none)" || bad "sandbox network mode: $netmode"

  local marker_uid
  marker_uid="$("$SANDBOX_RUNNER" "$proj" -- 'touch .verify-keepid && stat -c %u .verify-keepid' 2>/dev/null | tail -n1)"
  [[ "$marker_uid" == "$(id -u)" ]] \
    && ok "sandbox files owned by the host user (keep-id)" \
    || bad "keep-id uid='${marker_uid:-none}' (want $(id -u))"

  if [[ -f "$proj/.sandbox/install-marker" ]]; then
    local inst_uid
    inst_uid="$(stat -c %u "$proj/.sandbox/install-marker")"
    [[ "$inst_uid" == "$(id -u)" ]] \
      && ok "@install phase ran (marker in the project, host-owned)" \
      || bad "@install marker uid=$inst_uid (want $(id -u))"
  else
    bad "@install marker missing"
  fi

  # --- deny path --------------------------------------------------------------------
  local proj2="$WORK_DIR/proj-deny"
  mkdir -p "$proj2"
  write_containerfile "$proj2"
  local hash2
  hash2="$(project_hash "$proj2")"
  local logf2="$WORK_DIR/prov-deny.log"
  "$WAITER" --command "sandbox-provision $proj2/.sandbox/Containerfile" --reason "verify provision deny" --cwd "$proj2" >"$logf2" 2>&1 &
  local wpid2=$!
  sleep 2
  local id2
  id2="$(first_pending_id "$proj2/.sandbox/Containerfile")"
  if [[ -z "$id2" ]]; then
    bad "deny request not listed"
    kill "$wpid2" 2>/dev/null; wait "$wpid2" 2>/dev/null
    return
  fi
  if ! "$ELEVATED_CLI" resolve "$id2" deny --reason "not now" 2>/dev/null; then
    bad "deny resolve failed"
    kill "$wpid2" 2>/dev/null; wait "$wpid2" 2>/dev/null
    return
  fi
  wait "$wpid2"; local wrc2=$?
  [[ $wrc2 -eq 3 ]] && ok "denied provision returns rc 3" || bad "deny rc=$wrc2 (want 3)"
  grep -q 'DENIED' "$logf2" && ok "denial + reason returned to the agent" || bad "no DENIED text"
  imgs="$(podman images --filter "reference=agent-$hash2:*" --format '{{.Repository}}:{{.Tag}}' 2>/dev/null)"
  [[ -z "$imgs" ]] && ok "denied: no image built" || bad "denied: image exists"
  if podman container exists "agent-$hash2" 2>/dev/null; then
    bad "denied: container exists"
  else
    ok "denied: no container"
  fi
}

# ================================================================================
check_statelessness() {
  echo "== statelessness: the container is recreatable; the image is the env"
  if [[ "$SKIP_PROVISIONING" -eq 1 ]]; then
    skip "statelessness (skipped by flag)"
    return
  fi
  local proj="$WORK_DIR/proj-state"
  mkdir -p "$proj"
  write_containerfile "$proj"
  local hash
  hash="$(project_hash "$proj")"

  # Direct, host-side (verify runs as the human user — no gate needed).
  if ! "$PROVISION" "$proj/.sandbox/Containerfile" >"$WORK_DIR/state-provision.log" 2>&1; then
    bad "direct provision failed"
    note "$(tail -n 5 "$WORK_DIR/state-provision.log")"
    return
  fi
  ok "direct provision (host-side, no gate)"

  podman stop "agent-$hash" >/dev/null 2>&1
  local out rc
  out="$("$SANDBOX_RUNNER" "$proj" -- 'echo back' 2>&1)"; rc=$?
  [[ $rc -eq 0 && "$out" == *"back"* ]] \
    && ok "stopped container → recreated from the image, command works (no approval)" \
    || bad "recreation failed (rc=$rc)"

  podman rm -f "agent-$hash" >/dev/null 2>&1
  local img
  while read -r img; do
    [[ -n "$img" ]] && podman rmi "$img" >/dev/null 2>&1
  done < <(podman images --filter "reference=agent-$hash:*" --format '{{.Repository}}:{{.Tag}}' 2>/dev/null)
  out="$("$SANDBOX_RUNNER" "$proj" -- 'echo x' 2>&1)"; rc=$?
  if [[ $rc -ne 0 && "$out" == *"not provisioned"* ]]; then
    ok "image deleted → the provisioning-flow error (a new approval)"
  else
    bad "post-rmi sandbox (rc=$rc)"
  fi
}

# ================================================================================
check_elevation() {
  echo "== elevation: the gate round-trip"
  if [[ "$SKIP_ELEVATION" -eq 1 ]]; then
    skip "elevation (skipped by flag)"
    return
  fi
  if ! gate_available; then
    skip "elevation (gate not installed/running — set AGENT_SANDBOX_GATE_REPO)"
    return
  fi
  local proj="$WORK_DIR/proj4"
  mkdir -p "$proj"

  # --- approve path ---------------------------------------------------------------
  local logf="$WORK_DIR/waiter-approve.log"
  "$WAITER" --command "touch $proj/elevated-marker" --reason "verify approve" --cwd "$proj" >"$logf" 2>&1 &
  local wpid=$!
  sleep 2
  local id
  id="$(first_pending_id "elevated-marker")"
  if [[ -n "$id" ]]; then
    ok "request visible to the human (elevated list)"
  else
    bad "request not listed"
    note "$(cat "$logf" 2>/dev/null)"
    kill "$wpid" 2>/dev/null; wait "$wpid" 2>/dev/null
    return
  fi
  if "$ELEVATED_CLI" resolve "$id" approve --reason "verify" 2>/dev/null; then
    ok "resolved via the elevated CLI"
  else
    bad "resolve failed"
    kill "$wpid" 2>/dev/null; wait "$wpid" 2>/dev/null
    return
  fi
  wait "$wpid"; local wrc=$?
  [[ $wrc -eq 0 && -f "$proj/elevated-marker" ]] \
    && ok "waiter ran the approved command" \
    || bad "waiter (rc=$wrc; marker present: $([[ -f "$proj/elevated-marker" ]] && echo yes || echo no))"
  grep -q '^\[elevated\] exit 0$' "$logf" \
    && ok "[elevated] exit marker present" \
    || bad "marker line missing from: $(tail -n 2 "$logf")"

  # --- deny path --------------------------------------------------------------------
  local logf2="$WORK_DIR/waiter-deny.log"
  "$WAITER" --command 'echo should-not-run-marker' --reason "verify deny" --cwd "$proj" >"$logf2" 2>&1 &
  local wpid2=$!
  sleep 2
  local id2
  id2="$(first_pending_id "should-not-run-marker")"
  if [[ -z "$id2" ]]; then
    bad "deny request not listed"
    kill "$wpid2" 2>/dev/null; wait "$wpid2" 2>/dev/null
    return
  fi
  if ! "$ELEVATED_CLI" resolve "$id2" deny --reason "not now" 2>/dev/null; then
    bad "deny resolve failed"
    kill "$wpid2" 2>/dev/null; wait "$wpid2" 2>/dev/null
    return
  fi
  wait "$wpid2"; local wrc2=$?
  [[ $wrc2 -eq 3 ]] && ok "denial returns rc 3" || bad "denial rc=$wrc2 (want 3)"
  grep -q 'DENIED' "$logf2" && ok "denial + reason returned to the agent" || bad "no DENIED text in waiter output"
  if grep -q 'should-not-run-marker' "$logf2"; then
    bad "denied command ran"
  else
    ok "denied command did not run"
  fi

  # --- cancellation: kill the waiter → the gate cancels the request -------------------
  local logf3="$WORK_DIR/waiter-cancel.log"
  "$WAITER" --command 'echo orphan-marker' --reason "verify cancel" --cwd "$proj" >"$logf3" 2>&1 &
  local wpid3=$!
  sleep 2
  local id3
  id3="$(first_pending_id "orphan-marker")"
  if [[ -z "$id3" ]]; then
    bad "cancel request not listed"
    kill "$wpid3" 2>/dev/null; wait "$wpid3" 2>/dev/null
    return
  fi
  kill "$wpid3" 2>/dev/null
  wait "$wpid3" 2>/dev/null
  sleep 2
  local status3
  status3="$("$ELEVATED_CLI" list --json 2>/dev/null | python3 -c '
import json, sys
target = sys.argv[1]
try:
    reqs = json.load(sys.stdin)
except Exception:
    sys.exit(0)
for r in reqs:
    if r.get("id") == target:
        print(r.get("status", ""))
' "$id3")"
  [[ "$status3" == "cancelled" ]] \
    && ok "killed waiter → request cancelled (caller owns lifetime)" \
    || bad "cancel status='${status3:-gone}' (want cancelled)"

  # --- opt-in: gate restart mid-request ----------------------------------------------
  if [[ "$GATE_RESTART" -eq 1 ]]; then
    local logf4="$WORK_DIR/waiter-restart.log"
    "$WAITER" --command 'echo restart-marker' --reason "verify gate restart" --cwd "$proj" >"$logf4" 2>&1 &
    local wpid4=$!
    sleep 2
    local id4
    id4="$(first_pending_id "restart-marker")"
    if [[ -z "$id4" ]]; then
      bad "restart request not listed"
      kill "$wpid4" 2>/dev/null; wait "$wpid4" 2>/dev/null
      return
    fi
    sudo systemctl kill -s SIGKILL elevation-gate
    wait "$wpid4"; local wrc4=$?
    [[ $wrc4 -eq 4 ]] && ok "gate SIGKILL → waiter exits 4 (gate unavailable)" || bad "gate-kill waiter rc=$wrc4 (want 4)"
    local n
    for ((n = 0; n < 20; n++)); do
      sudo -n systemctl is-active --quiet elevation-gate 2>/dev/null && break
      sleep 0.5
    done
    if sudo -n systemctl is-active --quiet elevation-gate 2>/dev/null; then
      ok "gate service restarted (systemd Restart=on-failure)"
    else
      bad "gate service did not come back"
    fi
    # The next request works after the restart.
    "$WAITER" --command 'echo post-restart-marker' --reason "verify post-restart" --cwd "$proj" >"$WORK_DIR/waiter-post.log" 2>&1 &
    local wpid5=$!
    sleep 2
    local id5
    id5="$(first_pending_id "post-restart-marker")"
    if [[ -n "$id5" ]]; then
      "$ELEVATED_CLI" resolve "$id5" approve 2>/dev/null
      wait "$wpid5"; local wrc5=$?
      [[ $wrc5 -eq 0 ]] && ok "post-restart request resolves and runs" || bad "post-restart rc=$wrc5"
    else
      bad "post-restart request not listed"
      kill "$wpid5" 2>/dev/null; wait "$wpid5" 2>/dev/null
    fi
  fi
}

# ================================================================================
check_fence_argv() {
  echo "== fence-argv: the bwrap policy audit"
  local proj="$WORK_DIR/proj6"
  mkdir -p "$proj"
  local logf="$WORK_DIR/fence-argv.log"
  AGENT_SANDBOX_DEBUG_LOG="$logf" "$FENCE_RUNNER" "$proj" -- 'echo x' >/dev/null 2>&1
  if [[ ! -s "$logf" ]]; then
    bad "debug log not written (AGENT_SANDBOX_DEBUG_LOG)"
    return
  fi
  local fail=0
  grep -q -- '--unshare-net' "$logf" || { bad "missing --unshare-net"; fail=1; }
  grep -q -- '--ro-bind / /' "$logf" || { bad "missing --ro-bind / /"; fail=1; }
  grep -q -- "--bind $proj $proj" "$logf" || { bad "missing project rw bind"; fail=1; }
  grep -q -- "--tmpfs $HOME" "$logf" || { bad "missing \$HOME mask"; fail=1; }
  grep -q -- '--tmpfs /root' "$logf" || { bad "missing /root mask"; fail=1; }
  grep -q -- '--ro-bind /run' "$logf" && { bad "/run is bound (host control-socket leak)"; fail=1; }
  grep -q -- '--ro-bind /tmp' "$logf" && { bad "/tmp is ro-bound (should be a fresh writable tmpfs)"; fail=1; }
  [[ $fail -eq 0 ]] && ok "bwrap argv matches the policy"
}

# ================================================================================
for c in "${SELECTED[@]}"; do
  "check_$c"
done

echo
echo "verify: $PASS passed, $FAIL failed, $SKIP skipped"
[[ $FAIL -eq 0 ]] || exit 1
exit 0
