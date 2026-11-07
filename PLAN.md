# PLAN — the Rust build

The work plan for the Rust side. Design is in DESIGN.md; this file is what
to build, in what order, and what's still open.

> **The surface (settled by the human):** the agent's action surface is
> one shell. The shell mimics bash exactly as the harness expects
> (`agent-shell -c <command>`, cwd = project), and the privilege tier is
> an optional command prefix, sudo-style.

## Settled decisions

- One repo, one Rust workspace, three crates:
  - **agent-shell** — the shell: tier router + pen + sandbox + elevation,
    all in-process.
  - **hitl-gate** — the human-in-the-loop service: daemon + `elevated` CLI
    + `elevated-askpass`. Receives what needs approval, asks the human
    (desktop notification first), exposes pending approvals to other
    surfaces (pi TUI extension, phone app someday).
  - **elevation-protocol** — the shared D-Bus contract (definitions +
    client helpers). The only seam between the projects.
- Repo name: undecided (the directory is `agent-sandbox` until it's
  chosen). The two project names are settled: `agent-shell`, `hitl-gate`.
- **The four tiers** (prefix grammar; all four names settled by the
  human):

  | Command | Tier | Control |
  |---|---|---|
  | `<cmd>` (bare) | **pen**: bwrap — host ro, project rw at real path, no network, $HOME//root masked | the pen (no approval) |
  | `sandbox <cmd>` | the project's provisioned container (podman exec, frozen image) | the approved image (approval at provisioning, not per call) |
  | `local [--reason <text>] [--] <cmd>` | host, current user, no pen | the human (the gate) |
  | `root [--reason <text>] [--] <cmd>` | host, root, via `sudo -A` + askpass | the human (the gate) + the local sudo prompt |

  `--reason` is optional (settled: keep for now, revisit in usage).
  `local`/`root` parse only `--reason` and `--`; any other option is a
  grammar error (the tier is the privilege). In the pen and sandbox tiers
  the rest of the string is opaque. The names are the execution context
  (pen, sandbox, local, root) — deliberately not the mechanism, so the
  word `sudo` stays typeable inside commands.
- **The root tier's password flow (settled by the human, two-step, folded):** the
  notification is the approval. When the human approves a root request
  (notification, TUI, or CLI — including from the phone), the command
  starts and sudo's PAM stack runs: YubiKey presence (touch), then
  `elevated-askpass` shows a `kdialog --password` dialog with the prompt
  and hands the entered PIN to sudo. The human who is approving is
  presumed present to touch the key and type the PIN. Headless: the root
  tier is unusable (accepted) — askpass fails with a clear error; the
  local tier is unaffected.
- Harness-agnostic: any harness that starts `shell -c <command>` in the
  project cwd gets the same surface. Verified against pi's source
  (`packages/coding-agent/src/core/tools/bash.ts`): the spawn is exactly
  `spawn(shellPath, ["-c", command], { cwd, detached, env, stdio:
  [ignore, pipe, pipe] })`; abort/timeout = SIGKILL to the process group
  (agent-shell is the group leader, so children die with it and the D-Bus
  connection closes); the tool timeout is optional with no default
  (DESIGN.md's "mandatory tool timeout" is stale — a pending approval can
  block indefinitely until the human decides or the caller dies).
- The gate is a user service on the session bus (linger); no policy file.
- Caller-death cancellation: the gate watches `NameOwnerChange` (new
  owner empty) on the caller's unique bus name — not `NameLost`, which
  only fires for well-known names.
- `elevated-askpass` is a gate client: sudo spawns it, it shows the prompt
  (kdialog; display self-discovered — sudo's env_reset strips DISPLAY),
  prints the password to stdout. The password never touches agent-shell
  or the agent.
- sudo elevation is local-only (the user's PAM stack is YubiKey presence
  + PIN): askpass carries the PIN, the key must be physically present;
  phone approval covers non-root commands only. That is the design, not a
  limitation.
- D-Bus name: `org.agentsandbox.elevation`. One constant in the protocol
  crate.

## Workspace layout

    Cargo.toml           workspace: elevation-protocol, agent-shell, hitl-gate
    elevation-protocol/  lib: org.agentsandbox.elevation definitions + client helpers
    agent-shell/         bin: router (strict prefix grammar) + pen + sandbox + elevation
    hitl-gate/           bin: hitl-gate (daemon), elevated (CLI), elevated-askpass
    systemd/             hitl-gate.service (user unit)
    pi/                  the extension (TS) + pi settings

Binaries (all → ~/.local/bin): agent-shell, hitl-gate, elevated,
elevated-askpass.

## Phases

### 1. Workspace + protocol + grammar + pen   [DONE]
- Cargo workspace at the repo root; hitl-gate is a member.
- D-Bus stack: zbus (pure Rust, no libdbus).
- protocol crate: Request, Resolved signal, List, Resolve.
- agent-shell: the strict-grammar router (fixture-tested) and the pen
  (mountinfo parse + octal unescape, bwrap argv, trailer,
  AGENT_SANDBOX_DEBUG_LOG). E2E-verified in the dev container (bwrap
  0.13.1 works there).
- E2E found a latent bwrap issue: podman bind-mounts single files as
  their own mounts (/dev/null, /run/.containerenv), and `--tmpfs` on a
  file mount point makes bwrap fail. Non-directory mount points get
  `--remount-ro` (the mount is then hidden by the parent tmpfs mask —
  file invisible, writes contained in the pen's own tmpfs). Also added
  DNS-failure patterns (curl/python) to the trailer heuristics.

### 2. hitl-gate project   [DONE]
- hitl-gate daemon: owns the bus name; in-memory pending + bounded
  history; expires undecided requests after a TTL (10 min, swept on every
  method call and on a 30 s timer); desktop notification on Request
  (Notify + ActionActivated via the freedesktop notifications interface).
- elevated CLI: `list [--json]`, `resolve <id> approve|deny --reason` —
  the phone-safe surface, and the extension's interface.
- elevated-askpass: prompt → kdialog --password (display self-discovered;
  headless → clear error, non-zero exit so sudo fails cleanly).
- Tests: state machine, TTL expiry, history bound, interface contract
  (private session bus in the dev container).
- zbus 5 shapes (differ from the 3.x-era docs): `#[interface]` on the
  service impl, `#[proxy]` on the client trait, async `build()`,
  `fdo::Error` for interface errors, signal fns take the emitter first and
  return `zbus::Result<()>`.
- E2E on a private session bus: request → notification attempt (headless
  degrades to a log line) → resolve → cross-process Resolved signal
  unblocks the waiting client.

### 3. agent-shell: sandbox + elevation tiers   [DONE]
- Sandbox module: podman launch + streaming. Untestable in the dev
  container (no podman) — E2E on the host (open).
- Elevation module: Request → block on Resolved → execute directly
  (local tier) or via `sudo -A` with SUDO_ASKPASS=elevated-askpass
  (root tier); exit contract 0/N/3/4; watch the gate's bus name.
- E2E on a private session bus: local approve (rc 0, command ran),
  local deny (rc 3, did not run), root contract (argv `-A bash -c
  <cmd>`, askpass found next to the binary, prompt attempted, headless
  fails cleanly), gate death while waiting (rc 4 fast-fail).
### 4. Extension (TS)
- Remove the tool registrations from the extension — every tier is now a
  prefix of the built-in shell.
- TUI approval: on tool_execution_start for a bash call whose command
  parses to the local/root tier, poll `elevated list --json`, match the
  pending request by command string, `ctx.ui.confirm(...)`,
  `elevated resolve`. Verified: event handlers get the full
  ExtensionContext (ui.confirm/select/input/notify, hasUI guard).

### 5. Install / uninstall / verify + docs
- Write install.sh / uninstall.sh / verify.sh for the four binaries +
  hitl-gate.service (trust-by-path: the binaries come from this repo's
  build).
- DESIGN.md / README.md: done.

## Session scoping

- S1: this plan.
- S2: phase 1 (workspace, protocol, grammar, pen).
- S3: phase 2 (hitl-gate project).
- S4: phase 3 (sandbox + elevation in agent-shell; host E2E).
- S5: phase 4 (extension) + phase 5 (install/uninstall/verify, docs).

## Open items

1. **Repo name**: undecided (the directory is agent-sandbox until it is).
2. **Confidential dirs**: the pen masks $HOME and /root (hardcoded,
   verified on this host). Generalize to a configurable list later?
   v1: keep hardcoded.
3. **Sandbox host E2E**: the sandbox tier is untested in the dev
   container (no podman). E2E on the host: provision a Containerfile,
   run `sandbox echo hi`, verify recovery + rc 125 trailer.
