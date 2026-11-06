# PLAN — the Rust build

Work plan for the Rust side. Design lives in DESIGN.md; this file is what
to build, in what order, and what's still open.

> **Surface change (settled by the human):** the agent's action surface is
> ONE shell, not three tools. The shell mimics bash exactly as the harness
> expects (`agent-shell -c <command>`, cwd = the project) and the privilege
> tier is an optional command prefix, sudo-style. DESIGN.md and README.md
> still describe the old three-tool surface in places — the sections are
> flagged STALE there. This file supersedes the previous revision.

## Settled decisions

- One repo, one Rust workspace, two projects (+ a shared protocol crate):
  - **agent-shell** — the shell: tier router + fence + sandbox + elevation
    client, all in-process. Replaces the bash agent-shell and absorbs
    sandbox-runner and the old elevation-waiter.
  - **gate** — the human-in-the-loop service: daemon + `elevated` CLI +
    `elevated-askpass`. Receives what needs approval, asks the human
    (desktop notification first), and exposes pending approvals to other
    surfaces (pi TUI extension, someday a phone app). Delivers sudo
    passwords to the asker via askpass.
- **The four tiers** (prefix grammar; names other than `sudo` are not
  final — open item 1):

  | Command | Tier | Control |
  |---|---|---|
  | `<cmd>` (bare) | **fence**: bwrap — host ro, project rw at its real path, no network, $HOME//root masked | the fence (no approval) |
  | `sandbox <cmd>` | the project's provisioned container (podman exec, frozen image) | the approved image (approval happens at provisioning, not per call) |
  | `user <cmd>` | host, current user, no fence | the human (the gate) |
  | `sudo <cmd>` | host, root, via `sudo -A` + askpass | the human (the gate) + askpass |

- Harness-agnostic: any harness that starts `shell -c <command>` in the
  project cwd gets the same surface. pi wires it via `shellPath`
  (settings.json contract unchanged: shellPath + defaultTools + the
  extension). The extension registers **no tools** — its only job is the
  TUI approve/deny surface (poll `elevated list --json`, call `resolve`).
- The D-Bus interface is the only seam between the projects. A shared
  `protocol` crate holds the definitions + client helpers.
- The gate is a user service on the session bus (linger); no policy file.
- `elevated-askpass` is a gate client: sudo spawns it, it fetches the
  password from the gate over D-Bus, prints it to stdout. The password
  never touches agent-shell or the agent.
- sudo elevation is local-only (the user's PAM stack is YubiKey presence
  + PIN): askpass carries the PIN, the key must be physically present;
  phone approval covers non-sudo commands only. That is the design, not a
  limitation.

## What changed vs. the old design (for the doc rewrite)

- Old: three harness tools — `bash` (fence), `sandbox` (extension),
  `elevated-bash` (extension, params {command, sudo, reason}).
- New: one shell, four tiers by prefix. The extension's tool registrations
  are deleted; the `reason` tool parameter has no home yet (open item 2).
- The old plan's `elevated --reason "…" [--sudo] <cmd>` prefix is replaced
  by the `user` / `sudo` split.
- STALE in DESIGN.md: "The tool surface" (three-tool table + wiring),
  "Component map" (tool edges), the `elevated-bash` references in the
  elevation and failure-mode sections, "System prompt" section.
- STALE in README.md: "Tool surface" table, provisioning flow step 3
  (the `elevated-bash {…}` invocation), troubleshooting tool names.
- Unchanged and still accurate: the fence policy, the container/provisioning
  model, the gate model + D-Bus interface + CLI surface, security notes
  (modulo tool names).

## Workspace layout

    Cargo.toml        workspace: protocol, agent-shell, gate
    protocol/         lib: org.pi.bolt.elevation definitions + D-Bus client helpers
    agent-shell/      bin: router (strict prefix grammar) + fence + sandbox + elevation module
    gate/             bin: elevation-gate (daemon), elevated (CLI), elevated-askpass
                      (existing scaffold; its doc comments are the spec)

Binaries (all → ~/.local/bin): agent-shell, elevation-gate, elevated,
elevated-askpass.

## Phases

### 1. Workspace + protocol
- Cargo workspace at the repo root; the existing gate/ scaffold becomes a member.
- D-Bus stack: zbus (pure Rust, no libdbus; toolchain confirmed in the dev
  container — rust 1.99 via rustup, gcc via fetch, network up).
- protocol crate: Request, Resolved signal, List, Resolve, plus
  **RequestAuth** (the askpass delivery method; same pending →
  provided|cancelled semantics as approvals).
- Request signature: (command, sudo, reason) — `reason`'s source on the
  new surface is open item 2; the interface keeps the field for now.

### 2. gate project
- elevation-gate daemon: owns the bus name; in-memory pending + bounded
  history; cancels a request when its caller's connection dies; desktop
  notification on Request; the user unit is already in the repo.
- elevated CLI: `list [--json]`, `resolve <id> approve|deny --reason` —
  the phone-safe surface, and the extension's interface.
- elevated-askpass: argv[1] = prompt → RequestAuth → stdout;
  non-zero exit on cancel so sudo fails cleanly. The gate's UI stays
  neutral ("authentication required" + the prompt, not "enter your
  password").
- Tests: state machine, caller-death cancellation, history bound,
  interface contract.

### 3. agent-shell project
- Router: strict-grammar parse of the command string (no eval, no
  word-splitting hazards): trim leading whitespace, first token selects
  the tier (`sandbox` | `user` | `sudo` | anything else = fence). The
  tier applies to the whole string — one privilege level per tool call.
  Malformed input (e.g. `sudo -u …`) returns a grammar error the model
  self-corrects.
- Fence module: port of the bash fence — mountinfo parse + octal
  unescape, bwrap argv, trailer, AGENT_SANDBOX_DEBUG_LOG. Rust removes
  the quoting class of bugs (String → Vec<String> → exec, no shell layer).
  Trailer wording re-teaches the grammar: "…require `user` or `sudo`".
- Sandbox module: port of sandbox-runner (podman launch + streaming).
- Elevation module: the old waiter — Request → block on Resolved →
  execute directly (user tier) or via `sudo -A` with
  SUDO_ASKPASS=elevated-askpass (sudo tier); exit contract 0/N/3/4;
  watch the gate's bus name.
- Tests: grammar fixtures; fence argv against fixture mountinfo (weird
  paths, spaces, newlines); trailer on every exit code.
- Deletions: bin/agent-shell (bash), bin/sandbox-runner (bash).

### 4. Extension (TS)
- Drop the sandbox + elevated-bash tool registrations.
- TUI approval: while an elevated call is in flight, poll
  `elevated list --json`, render the pending request, on decision run
  `elevated resolve`.
- Open: what the pi extension API offers for TUI prompt/confirm —
  investigate before writing this.

### 5. Install / uninstall / verify + docs
- install.sh: `cargo build --release` (rust toolchain as a prerequisite),
  install the four binaries, the user unit. Drop the
  AGENT_SANDBOX_GATE_REPO release dance — the gate is first-party now.
- uninstall.sh: the binary loop already covers the names.
- verify.sh: gate checks (already --user) + elevation client contract
  (grammar errors, rc 3/4 semantics) + fence end-to-end (ro/rw, no
  network, $HOME masking, trailer) + tier routing (each prefix reaches
  the right backend).
- Docs: rewrite the STALE sections listed above; README leads with the
  one-shell surface.

## Session scoping

Phases 1–3: the Rust session (dev container: rust 1.99 via rustup in
~/.cargo/bin — already first on the container's default PATH; gcc 16.2;
network up; no root, but `fetch <pkg>` via host-bash installs Arch
packages into the container without approval). Phase 4: the extension
session. Phase 5: integration, last.

## Open items

1. **Tier names**: `user` for the unfenced-host tier, `sandbox` for the
   container tier — confirm. (`sudo` is fixed: the trained word.)
2. **Reason**: the old surface had a `reason` tool parameter shown in the
   notification. On the command-string surface: optional
   `user|sudo --reason "…" <cmd>` flag, or drop it (the exact command is
   the review)? Affects the notification UI; the D-Bus field stays either
   way.
3. **sudo subcommand flags** (`sudo -u`, `-E`, …): reject with a grammar
   error (leaning: yes — the tier IS the privilege; the error teaches the
   grammar) or support a subset?
4. **sandbox-provision**: keep as bash (not on the agent's tool surface —
   a host-side helper invoked by an approved command) or port to Rust?
   Leaning: keep for v1.
5. **Confidential dirs**: the fence masks $HOME and /root (hardcoded,
   verified on this host). Generalize to a configurable list later?
   v1: keep hardcoded.
6. **D-Bus name**: `org.pi.bolt.elevation` bakes "pi" into a now
   harness-agnostic seam — keep (it's the owner's namespace) or rename?
7. **gate/.cargo/config.toml** (vendoring): remnant — remove.
