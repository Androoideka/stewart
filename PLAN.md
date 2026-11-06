# PLAN — the Rust build

Work plan for the Rust side. Design lives in DESIGN.md; this file is what
to build, in what order, and what's still open.

## Settled decisions

- One repo, one Rust workspace, two projects:
  - **agent-shell** — the client: routing + fence + sandbox + elevation
    client, all in-process. Replaces the bash agent-shell and absorbs
    sandbox-runner and the old elevation-waiter.
  - **gate** — the human-in-the-loop service: daemon + `elevated` CLI +
    `elevated-askpass`. Its job is collecting approval/denial (and
    passwords) by whatever means is live: desktop notification first,
    pi-TUI approval too.
- Modes are command prefixes (sudo-style): bare command = fence,
  `sandbox <cmd>`, `elevated --reason "..." [--sudo] <cmd>`. The system
  prompt teaches the grammar; the fence trailer re-teaches it on failure.
- The D-Bus interface is the only seam between the projects. A shared
  `protocol` crate holds the definitions + client helpers.
- The gate is a user service on the session bus (linger); no policy file.
- `elevated-askpass` is a gate client: sudo spawns it, it fetches the
  password from the gate over D-Bus, prints it to stdout. The password
  never touches agent-shell or the agent.
- The pi extension registers no tools: pi's built-in bash reaches
  agent-shell via `shellPath` (settings.json contract unchanged). The
  extension's only job is the TUI approve/deny surface, using the
  `elevated` CLI as its interface (poll `list --json`, call `resolve`).

## Workspace layout

    Cargo.toml        workspace: protocol, agent-shell, gate
    protocol/         lib: org.pi.bolt.elevation definitions + D-Bus client helpers
    agent-shell/      bin: router + fence + sandbox + elevation module
    gate/             bin: elevation-gate (daemon), elevated (CLI), elevated-askpass
                      (existing scaffold; its doc comments are the spec)

Binaries (all → ~/.local/bin): agent-shell, elevation-gate, elevated,
elevated-askpass.

## Phases

### 1. Workspace + protocol
- Cargo workspace at the repo root; the existing gate/ scaffold becomes a member.
- D-Bus stack: zbus (decision, see open items).
- protocol crate: Request, Resolved signal, List, Resolve, plus
  **RequestAuth** (new — the askpass delivery method; same
  pending → provided|cancelled semantics as approvals).

### 2. gate project
- elevation-gate daemon: owns the bus name; in-memory pending + bounded
  history; cancels a request when its caller's connection dies; desktop
  notification on Request; the user unit is already in the repo.
- elevated CLI: `list [--json]`, `resolve <id> approve|deny --reason` —
  the phone-safe surface, and the extension's interface.
- elevated-askpass: argv[1] = prompt → RequestAuth → stdout;
  non-zero exit on cancel so sudo fails cleanly. The user's PAM stack is
  YubiKey presence + PIN (system-auth): askpass carries the PIN, the key
  must be physically in the host, and the gate's UI stays neutral
  ("authentication required" + the prompt, not "enter your password").
  Deliberate: sudo elevation is local-only (key touch) — phone approval
  covers non-sudo commands only; that is the design, not a limitation.
- Tests: state machine, caller-death cancellation, history bound,
  interface contract.

### 3. agent-shell project
- Router: strict-grammar parse of the command string (no eval, no
  word-splitting hazards); malformed input returns a grammar error the
  model self-corrects.
- Fence module: port of the bash fence — mountinfo parse + octal
  unescape, bwrap argv, trailer, AGENT_SANDBOX_DEBUG_LOG. Rust removes
  the quoting class of bugs (String → Vec<String> → exec, no shell layer).
- Sandbox module: port of sandbox-runner (podman launch + streaming).
- Elevation module: the old waiter — Request → block on Resolved →
  execute directly, or via `sudo -A` with SUDO_ASKPASS=elevated-askpass;
  exit contract 0/N/3/4; watch the gate's bus name.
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
  network, $HOME masking, trailer).
- Docs: README (trust steps → the build story), DESIGN.md (component
  list, interface + RequestPassword, waiter → agent-shell module).

## Session scoping

Phases 1–3: the Rust session (provisioned rust container). Phase 4: the
extension session. Phase 5: integration, last.

## Open items

- Install story: local `cargo build` (recommended — the repo is
  first-party, so the release+checksum dance buys nothing) vs. publishing
  releases from this repo and keeping the download path.
- D-Bus stack: zbus (recommended) — confirm in the Rust session.
- pi extension API for TUI prompt/confirm: capability unknown until checked.
- gate/.cargo/config.toml (vendoring): remnant — remove.
