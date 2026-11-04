#!/usr/bin/env bash
#
# Test matrix for bin/sandbox-provision. No podman, no network: the podman
# calls are exercised through a mock that records its arguments (and saves
# the composed build file). Pure-text behavior (--check, compose, hashes)
# is tested directly.
#
# Usage: bash tests/test-sandbox-provision.sh

set -u

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(dirname "$HERE")"
PROV="$ROOT/bin/sandbox-provision"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
MOCKDIR="$WORK/mockbin"
LOG="$WORK/podman.log"
mkdir -p "$MOCKDIR"
: > "$LOG"

# --- mock podman: records args, behavior via env --------------------------------
cat > "$MOCKDIR/podman" <<'MOCK'
#!/usr/bin/env bash
echo "$@" >> "${MOCK_LOG:?}"
cmd="${1:-}"; sub="${2:-}"
case "$cmd" in
  image)
    if [[ "$sub" == "exists" ]]; then exit "${MOCK_IMAGE_EXISTS_RC:-1}"; fi
    exit 0 ;;
  container)
    if [[ "$sub" == "exists" ]]; then exit "${MOCK_CONTAINER_EXISTS_RC:-1}"; fi
    exit 0 ;;
  build)
    # save the composed file (it lives in a temp dir that dies with the run)
    prev=""
    for a in "$@"; do
      if [[ "$prev" == "-f" ]]; then cp "$a" "${MOCK_COMPOSED:?}"; fi
      prev="$a"
    done
    exit "${MOCK_BUILD_RC:-0}" ;;
  run)
    exit "${MOCK_RUN_RC:-0}" ;;
  *)
    exit 0 ;;
esac
MOCK
chmod +x "$MOCKDIR/podman"

PASS=0; FAIL=0
ok()  { PASS=$((PASS+1)); echo "  ok: $1"; }
bad() { FAIL=$((FAIL+1)); echo "  FAIL: $1" >&2; }
has() { grep -qF -- "$2" <<< "$1"; }
hasl() { grep -qF -- "$2" "$1"; }

# run_prov <args...> -> sets RC, OUT, ERR; truncates LOG first
run_prov() {
  : > "$LOG"
  RC=0
  OUT="$(PATH="$MOCKDIR:$PATH" MOCK_LOG="$LOG" MOCK_COMPOSED="$WORK/composed" \
    bash "$PROV" "$@" 2>"$WORK/err")" || RC=$?
  ERR="$(cat "$WORK/err")"
}

# --- fixture project --------------------------------------------------------------
P="$WORK/proj"
mkdir -p "$P/.sandbox"
cat > "$P/.sandbox/Containerfile" <<'CF'
# toolchain: node + python
FROM node:22
RUN apt-get update && apt-get install -y --no-install-recommends python3
RUN curl -fsSL https://sh.rustup.rs | sh
RUN @install npm ci
RUN @install python3 -m venv .venv && \
    .venv/bin/pip install -r requirements.txt
CF
echo '{}' > "$P/package-lock.json"
P_REAL="$(realpath "$P")"
HASH="$(printf '%s' "$P_REAL" | sha256sum | cut -c1-12)"

echo "== --check: summary + flags"
run_prov --check "$P/.sandbox/Containerfile"
[[ $RC -eq 0 ]] && ok "exit 0" || { bad "exit 0 (got $RC: $ERR)"; }
has "$OUT" "base: node:22 (line 2)"        && ok "base line"    || bad "base line: $OUT"
has "$OUT" "steps: 2 toolchain, 2 @install" && ok "step count"   || bad "step count: $OUT"
has "$OUT" "@install (line 5): npm ci"      && ok "@install 1"   || bad "@install 1: $OUT"
has "$OUT" "@install (line 6): python3 -m venv .venv && .venv/bin/pip install -r requirements.txt" \
                                                  && ok "@install 2 (continuation joined)" || bad "@install 2: $OUT"
has "$OUT" "flag: line 4: RUN contains curl (network fetch)" && ok "curl flag" || bad "curl flag: $OUT"
[[ ! -s "$LOG" ]] && ok "--check makes no podman calls" || bad "--check made podman calls: $(cat "$LOG")"

echo "== --check: structural errors"
NPF="$WORK/nofrom/.sandbox/Containerfile"
mkdir -p "$WORK/nofrom/.sandbox"
printf 'RUN echo hi\n' > "$NPF"
run_prov --check "$NPF"
[[ $RC -eq 2 ]] && has "$ERR" "no FROM" && ok "no FROM -> exit 2" || bad "no FROM (rc=$RC: $ERR)"

run_prov --check "$WORK/stray-Containerfile"
[[ $RC -eq 2 ]] && ok "missing file -> exit 2" || bad "missing file (rc=$RC)"

mkdir -p "$WORK/stray"
printf 'FROM alpine\n' > "$WORK/stray/Containerfile"
run_prov --check "$WORK/stray/Containerfile"
[[ $RC -eq 2 ]] && has "$ERR" ".sandbox" && ok "outside .sandbox -> exit 2" || bad "outside .sandbox (rc=$RC: $ERR)"

mv "$P/.sandbox/Containerfile" "$P/.sandbox/Containerfile.real"
printf 'FROM alpine \\\n' > "$P/.sandbox/Containerfile"
run_prov --check "$P/.sandbox/Containerfile"
[[ $RC -eq 2 ]] && has "$ERR" "dangling" && ok "dangling continuation -> exit 2" || bad "dangling (rc=$RC: $ERR)"
mv "$P/.sandbox/Containerfile.real" "$P/.sandbox/Containerfile"

echo "== full: build + @install + container"
run_prov "$P/.sandbox/Containerfile"
[[ $RC -eq 0 ]] && ok "exit 0" || { bad "exit 0 (rc=$RC: $ERR)"; }
hasl "$LOG" "build --net slirp4netns -f" && ok "build with slirp" || bad "build line: $(cat "$LOG")"
hasl "$LOG" "-t agent-$HASH:" && ok "image tag" || bad "image tag: $(cat "$LOG")"
hasl "$LOG" "$P_REAL" && ok "build context is the project" || bad "context: $(cat "$LOG")"
has "$OUT" "image: agent-$HASH:" && ok "prints image tag" || bad "stdout: $OUT"
has "$OUT" "container: agent-$HASH" && ok "prints container" || bad "stdout: $OUT"
TAG="$(grep -oE 'agent-[0-9a-f]{12}:[0-9a-f]{12}' <<< "$OUT" | head -1)"
[[ -n "$TAG" ]] && ok "tag format" || bad "tag format: $OUT"

C="$WORK/composed"
[[ -f "$C" ]] && ok "composed file saved" || bad "composed file missing"
if [[ -f "$C" ]]; then
  hasl "$C" "apk add --no-cache bash" && ok "support layer present" || bad "support layer"
  hasl "$C" "FROM node:22" && ok "FROM present" || bad "FROM"
  ! hasl "$C" "@install" && ok "@install lines removed" || bad "@install leaked into build file"
  hasl "$C" "RUN apt-get update && apt-get install -y --no-install-recommends python3" && ok "agent step present" || bad "agent step"
  # order: FROM, then support layer, then agent steps
  l_from=$(grep -n '^FROM node:22$' "$C" | cut -d: -f1)
  l_sup=$(grep -n 'command -v bash' "$C" | head -1 | cut -d: -f1)
  l_agent=$(grep -n 'no-install-recommends python3' "$C" | cut -d: -f1)
  [[ "$l_from" -lt "$l_sup" && "$l_sup" -lt "$l_agent" ]] \
    && ok "support layer right after FROM" || bad "order: from=$l_from sup=$l_sup agent=$l_agent"
fi

# @install invocations
n_run=$(grep -c '^run --rm' "$LOG")
[[ "$n_run" -eq 2 ]] && ok "two @install runs" || bad "run count: $n_run"
hasl "$LOG" "--network=slirp4netns" && ok "install net slirp" || bad "install net"
hasl "$LOG" "--entrypoint /bin/bash" && ok "install entrypoint" || bad "install entrypoint"
hasl "$LOG" "--user $(id -u)" && ok "install as host uid" || bad "install uid"
hasl "$LOG" "-v $P_REAL:$P_REAL:rw" && ok "install project rw" || bad "install mount"
grep '^run --rm' "$LOG" | head -1 | grep -qF -- "-c npm ci" \
  && ok "first @install cmd" || bad "first cmd: $(grep '^run --rm' "$LOG" | head -1)"
grep '^run --rm' "$LOG" | tail -1 | grep -qF -- "-c python3 -m venv .venv && .venv/bin/pip install -r requirements.txt" \
  && ok "second @install cmd (joined)" || bad "second cmd: $(grep '^run --rm' "$LOG" | tail -1)"

# container creation
hasl "$LOG" "create --name agent-$HASH" && ok "container create" || bad "create: $(cat "$LOG")"
hasl "$LOG" "--network=none" && ok "runtime net none" || bad "runtime net"
hasl "$LOG" "--userns=keep-id" && ok "keep-id" || bad "keep-id"
hasl "$LOG" '--entrypoint /bin/bash' && ok "create entrypoint" || bad "create entrypoint"
hasl "$LOG" '-c trap "exit 0" TERM; sleep infinity & wait' && ok "supervisor cmd (trap idiom)" || bad "supervisor"
hasl "$LOG" "start agent-$HASH" && ok "container start" || bad "start"

echo "== full: image exists -> skip build"
export MOCK_IMAGE_EXISTS_RC=0
run_prov "$P/.sandbox/Containerfile"
! grep -q '^build' "$LOG" && ok "no build call" || bad "build called: $(cat "$LOG")"
hasl "$LOG" "create --name agent-$HASH" && ok "container still created" || bad "no create"
has "$ERR" "skipping build" && ok "skip logged" || bad "skip log: $ERR"
unset MOCK_IMAGE_EXISTS_RC

echo "== full: @install failure"
export MOCK_RUN_RC=1
run_prov "$P/.sandbox/Containerfile"
[[ $RC -eq 1 ]] && ok "exit 1" || bad "exit (rc=$RC)"
has "$ERR" "@install failed at line 5" && ok "names the failing line" || bad "error: $ERR"
! grep -q '^create' "$LOG" && ok "container not recreated" || bad "create called: $(cat "$LOG")"
unset MOCK_RUN_RC

echo "== spechash: stable, and lockfile-sensitive"
run_prov "$P/.sandbox/Containerfile"
T1="$(grep -oE '\-t agent-[0-9a-f]{12}:[0-9a-f]{12}' "$LOG" | head -1)"
run_prov "$P/.sandbox/Containerfile"
T2="$(grep -oE '\-t agent-[0-9a-f]{12}:[0-9a-f]{12}' "$LOG" | head -1)"
[[ -n "$T1" && "$T1" == "$T2" ]] && ok "same spec -> same tag" || bad "tags differ: $T1 vs $T2"
echo 'changed' >> "$P/package-lock.json"
run_prov "$P/.sandbox/Containerfile"
T3="$(grep -oE '\-t agent-[0-9a-f]{12}:[0-9a-f]{12}' "$LOG" | head -1)"
[[ "$T3" != "$T1" ]] && ok "lockfile change -> new tag" || bad "tag unchanged: $T3"

echo "== multi-stage: floor lands in the final stage"
P2="$WORK/proj2"
mkdir -p "$P2/.sandbox"
cat > "$P2/.sandbox/Containerfile" <<'CF'
FROM base-image AS build
RUN echo build
FROM final-image
RUN echo final
CF
run_prov --check "$P2/.sandbox/Containerfile"
has "$OUT" "base: final-image (final stage of 2)" && ok "final-stage base" || bad "base: $OUT"
has "$OUT" "steps: 2 toolchain, 0 @install" && ok "stage step count" || bad "steps: $OUT"
run_prov "$P2/.sandbox/Containerfile"
if [[ -f "$WORK/composed" ]]; then
  l_mid=$(grep -n '^FROM final-image$' "$WORK/composed" | cut -d: -f1)
  l_sup=$(grep -n 'command -v bash' "$WORK/composed" | head -1 | cut -d: -f1)
  l_final=$(grep -n '^RUN echo final$' "$WORK/composed" | cut -d: -f1)
  l_build=$(grep -n '^RUN echo build$' "$WORK/composed" | cut -d: -f1)
  [[ "$l_build" -lt "$l_mid" && "$l_mid" -lt "$l_sup" && "$l_sup" -lt "$l_final" ]] \
    && ok "support layer after the last FROM" || bad "order: build=$l_build mid=$l_mid sup=$l_sup final=$l_final"
fi

echo
echo "pass: $PASS  fail: $FAIL"
[[ $FAIL -eq 0 ]]
