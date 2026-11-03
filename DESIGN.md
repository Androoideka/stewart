# Agent Sandbox + Host Elevation — Design

Sandboxing and host-elevation layer for pi-bolt (interactive agent) and
pi-durable (background agent), on one host — CachyOS (Arch-based), KDE
Plasma, x86-64, user `androoideka`, rootless podman. The agent's `bash` tool
runs in a per-project container; two further harness tools reach the host —
one fenced, one human-gated.

Products:

- **pi-bolt** — the interactive agent. Its tools go through the same surface;
  elevation calls block the tool call with a synchronous waiter, bounded by
  pi-bolt's mandatory tool timeout (timeout kills the waiter → the gate
  cancels the request).
- **pi-durable** — the background agent. Same tools; elevation calls are
  spawned as runtime jobs that run the waiter (asynchronous, no deadline);
  the request lives as long as the job.
- **pi-agent** — the runtime both products embed; this design is
  product-agnostic.

Repos (two, split by build need):

- **agent-sandbox** (this repo): the provisioning repo — install.sh,
  wrapper, fence runner, fetch runner, pi extension, container image,
  settings, prompts, verify. Pure setup + glue: interpreted shell and
  TypeScript, nothing to compile.
- **agent-elevation-gate** (Rust repo): the human-in-the-loop elevation
  core (gate service, waiter, askpass, CLI) — one crate, multiple
  binaries. Built into release binaries by GitHub CI/CD; install.sh never
  compiles (it takes the latest release, checksum-verified).

## The tool surface

The agent's entire action surface is exactly three harness tools — and all
three are paths to a shell. There is no other channel to the host or the
container — no in-container clients, no sockets, no magic command names
inside the container shell:

| Tool | What it is | Where it runs | Control |
|---|---|---|---|
| `bash` | the sandbox shell (the default one, just called `bash` in pi) | the container, via podman exec | the container's isolation |
| `host-bash` | the fenced host shell | the host, inside a bwrap fence | the fence (no approval) |
| `elevated-bash` | the unfenced host shell | the host, as the user — or via sudo if the flag is set | the human (the gate) |

`fetch` is not a tool — it is a reserved first word of `host-bash` (see the
fetch section).

Parameters:

- `bash { command }` — the built-in tool, unchanged in shape.
- `host-bash { command }` — a shell command, run inside the fence.
- `elevated-bash { command, sudo, reason }` — `sudo` is a boolean flag
  (default false): when true, the approved command runs via sudo and the
  human's password is supplied through askpass. `reason` is a one-line
  justification shown in the notification.

Wiring:

- `bash` is the built-in tool with `shellPath` → the wrapper (the only
  built-in tool that is active).
- `host-bash` and `elevated-bash` are registered by a small pi extension
  (`pi.registerTool()` — the same pattern as the host-shell tools in this
  harness). Each tool's `execute()` spawns the corresponding host-side
  runner and streams its output back — fence-runner (bash) for host-bash,
  the Rust elevation binaries for elevated-bash; the extension is a thin
  adapter.
- The standard host file tools (`read`, `edit`, `write`, `grep`, `find`,
  `ls`) are **not active** (`defaultTools: ["bash"]`). Every byte the agent
  touches goes through one of the three tools — there is no host-file path
  that bypasses the sandbox.

## Core principles

- **The agent's action surface is exactly three tools, all paths to a
  shell** — the container, the fenced host, the gated host. Host access is
  opt-in by tool; everything else simply doesn't exist.
- **The surface is as much bash as possible.** `read`/`write`/`edit`
  duplicate what bash already does (cat, redirects, sed), so they are not
  active; even `fetch` is a shell command, not a tool. The shell is the
  universal tool, and the agent's world is shell-shaped.
- **Container = default execution context.** `bash` lands in the container;
  the agent gets the sandbox by default.
- **Host = read-only reference, except the project.** `host-bash` sees the
  project rw, `$HOME` and `/root` masked, everything else read-only; writes
  require `elevated-bash`.
- **The agent's autonomous network surface is exactly `fetch`** — a
  reserved first word of `host-bash`, routed to a host-side runner, curated
  package repos only (fixed, trusted infrastructure). Anything with an
  agent-chosen peer (arbitrary URLs, git clones) requires `elevated-bash`.
- **Elevation = human-gated, always visible.** Every host write (and every
  sudo) crosses the D-Bus gate. The notification shows the exact command,
  the sudo flag, and the agent's reason — that display is the check.
- **A request lives exactly as long as its caller.** Interactive callers
  (pi-bolt tool calls) have a mandatory timeout; background callers
  (pi-durable jobs) don't. When the caller dies — timeout, job kill, crash —
  the gate cancels the request. A resolution always corresponds to a live
  caller that will act on the result; there is no such thing as a stale
  pending request you can resolve later.
- **Each tool is its own crossing, and the fences don't nest.** `bash`
  crosses into the container at the wrapper; `host-bash` crosses into the
  host at the fence runner; `elevated-bash` crosses into the host at the
  gate. An approved command runs with no fence at all — the approval is the
  control.

## Component map

```
pi-bolt / pi-durable (pi-agent runtime)
  │  tools: bash | host-bash | elevated-bash
  ▼
host (CachyOS, user androoideka, rootless podman)
  ├─ bash tool ──shellPath──► agent-shell (bash wrapper)
  │                            └─ podman exec --user agent ──► container agent-<hash>
  ├─ host-bash tool ──► fence-runner (bash) ──► bwrap
  │                        └─ first word "fetch" ─► fetch-runner (bash) ──► pacman download ──► offline install
  └─ elevated-bash tool ► elevation-waiter (Rust) ──► D-Bus (system bus) ──► elevation-gate
                                                                    │
                            desktop notification ◄──────────────────┘
                            resolve: notification action, or `elevated` CLI
```

One pi extension (thin adapter), one Rust gate service, one container per
project. No other moving parts.

## The wrapper (agent-shell, bash, host)

The `bash` tool's `shellPath`. For each command:

1. resolves `$PROJECT` (the tool's cwd — pi starts it in the project);
2. `ensure-container` (idempotent create/start; VCS setup on first run);
3. `podman exec --user agent -w "$PROJECT" "agent-<hash>" bash -lc "$cmd"`.

Edges:

- User `!`/`!!` commands use the same resolved shell → they land in the
  container too. By design.
- A podman failure (rc 125) is reported as a harness error, never with a
  fence trailer.

## The container

- **Image**: pinned **archlinux** base (the official image, matching the
  host; rolling, so pinned by digest in the Dockerfile) + git, ripgrep,
  pacman, python + pip + user `agent` (uid/gid 1000, home `/home/agent`,
  shell `/bin/bash`). Toolchains (base-devel, cmake, node, cargo, …)
  arrive via `fetch` at runtime and persist with the container.
- **Name**: `agent-<hash>`, `hash = sha256(realpath(project path))[:12]` —
  one named, persistent container per project. `realpath` first: a
  symlinked path must not create a second container for the same project.
- **Runs as**: the image's `agent` user (uid/gid 1000), via
  `--userns=keep-id` + `podman exec --user agent`. keep-id maps the host
  user's uid to itself inside the container, so files the agent creates in
  the project are owned by the host user (uid 1000) — editable from the
  host, and git sees the same owner from both sides (no dubious-ownership).
  Container root (mapped to a host subuid) is used only for the fetch
  install step, which touches only container-internal paths. Assumption:
  the host user is uid 1000 (true on this host); if not, `ensure-container`
  falls back to `--user $(id -u)` — keep-id still makes ownership correct,
  just without a named user.
- **Volumes**: the project at the **same absolute path** (rw); the project's
  package cache (a host dir, ro, at `/var/cache/agent-pkgs`); nothing else.
- **Network**: none (`--network=none`). The agent's only autonomous network
  path is `fetch`; other network access requires `elevated-bash`.
- **Lifecycle / drift**: `ensure-container` is idempotent and called per
  command. The container is persistent, not disposable: its state is allowed
  to **drift** (installed packages, build artifacts, experiments) — that is
  the rationale for per-project named containers. Reproducing a project's
  environment is the project's concern (its own manifests), not the
  system's; the system pins only the base image and this repo. Recreation is
  explicit (base image change) or after container loss.
- **VCS**: before the project's first command, `ensure-container` ensures
  the project is a git work tree (the check that prevents re-initializing an
  existing repo or nesting one inside a parent repo). If the cwd is already
  inside a work tree, the project is the work tree root — always allowed,
  no init. Otherwise auto-init is guarded:
  - **refuse rclone mounts** — a project on a network mount is a flaky
    container bind;
  - **capped file count** — a streaming count capped at 10,000 (a constant
    in the script; worst case bounded — it finds file #10001 and exits).
    Over the cap, refuse: "directory too large to auto-initialize as a
    project; if you intend this as a project, run `git init` yourself and
    restart".
  The guard only gates *auto*-init: a manual `git init` makes it a work
  tree, which is always allowed. On init, set a local identity
  (`user.name`/`user.email`, default `pi-agent` / `agent@localhost`) so
  agent commits have an author.

## host-bash: the fence runner (bash)

The `host-bash` tool → `fence-runner` (bash). Wrapping a command in
bubblewrap is simple argv construction — ~40 lines, fail-closed: the command
is one opaque array element (no interpolation), a mountinfo parse bug can
only mangle a read-only bind (bwrap errors on a bad source path and the
command doesn't run), and the only writable bind (the project) never comes
from mountinfo. The Rust repo stays named after the mechanism; the fence
isn't the mechanism.

Input: a command string from the tool call. The runner wraps it as
`bash -c <string>` inside the bwrap namespace — the agent's exact command
(pipes, redirects, all of it) is interpreted by the shell inside the fence;
the runner never re-parses it.

**Reserved first word: `fetch`.** If the command's first word is `fetch`,
the fence-runner does not invoke bwrap — it execs the fetch-runner
(host-side, networked) with the remaining words. `fetch` never enters the
namespace, and the routing is one line in the fence-runner. This is what
keeps the harness surface at three shell tools while `fetch` stays the only
autonomous network path: the fence itself has no network
(`--unshare-net`), so `curl`, `wget`, `git clone` from `host-bash` all die
— only the routed `fetch` reaches the network. Only a bare leading `fetch`
routes; `sudo fetch …` or `cd x && fetch …` land in the fence and fail
(fail-closed).

Policy (hardcoded):

- bind the project directory rw at its real path;
- mask `$HOME` and `/root` with fresh tmpfs, *before* the project bind
  (bwrap layers: the project bind lands last, so the project appears at its
  real absolute path while the rest of the home is invisible);
- everything else: read-only (the host as reference: system files, docs,
  data disks) — `--ro-bind / /` plus every real mount point found in
  `/proc/self/mountinfo` (data disks, etc.) bound ro at its real path;
  that mountinfo→argv step is the security-critical part (a bad source
  path makes bwrap error before the command runs — fail-closed). The
  mountinfo scan is load-bearing on this host: `/home` is a separate
  btrfs subvolume, so a bare `--ro-bind / /` gives the fence an *empty*
  /home (verified). Excluded from the ro bind list:
  - `/tmp` — replaced by a fresh writable `--tmpfs /tmp` (it is a separate
    tmpfs on this host; read-only would break every tool that needs temp
    space);
  - `/run*` — the podman, D-Bus, Wayland and ssh-agent sockets live in
    `/run/user/1000`; a "no net" fence that can reach them has a host
    control channel. Security, not just function;
  - pseudo-filesystems: sysfs, cgroup2, devpts, tracefs, securityfs, …
- `--unshare-user --unshare-pid --unshare-ipc --unshare-uts --unshare-cgroup
  --unshare-net` (fully isolated; no network in the fence);
- user: the caller's own uid — bwrap's unprivileged user namespace maps it
  into the namespace; no setuid binary anywhere in the system.

Output: the command's stdout/stderr and exit code, plus a one-line trailer
when stderr shows a fence-caused failure — matched on the stderr pattern
**regardless of exit code**, so a permission failure mid-chain (where a
later command succeeds and rc ends up 0) still gets flagged:

```
[sandbox] exit 1; read-only host (project rw) — writes outside the project require elevated-bash
```

Mid-chain variant wording: "an earlier command in the chain hit a
permission error; later commands may not have run." The trailer teaches the
model the boundary instead of leaving it to discover raw EROFS errors.
Patterns: `Read-only file system`, `Permission denied`, `Operation not
permitted`, `Network is unreachable`, `Seccomp`, `AppArmor`, exit code 126.

## fetch: package installs (a host-bash command, host-side)

The agent runs `fetch jq` from `host-bash`; the fence-runner routes it to
`fetch-runner` (bash), which downloads host-side, autonomously (no
approval), into the project's package cache (a host dir mounted **ro** into
the container at `/var/cache/agent-pkgs`), then installs **offline** in the
container. One call, end to end:

`fetch <pkg> [<pkg> …]` → host-side `pacman -S --downloadonly`
(signature-verified) into the cache → `podman exec --user root … pacman -U
--noconfirm <exact files just downloaded>` (container root for the package
DB; touches only container-internal paths, never the project). Install the
exact file list fetch downloaded, not the whole cache — rolling versions
can skew, and a stale file in the cache would conflict.

Package names are opaque args to pacman — no shell interpretation at any
step, so a hostile name is just a pacman failure. After `fetch jq`, `jq`
is available in the agent's `bash`. Python packages: most are in the Arch
repos as `python-<name>` (same command); a PyPI-only package is
`elevated-bash` territory (pip with network, approved).

`fetch` is the agent's only **autonomous** network path, and it is
deliberately narrow: the distro's curated package repos only (Arch) —
fixed, trusted infrastructure, not agent-chosen peers. Curated registries
are a reasonable trust boundary for unattended operation: a malicious agent
can't point `fetch` at untrusted code the way it could with an arbitrary
URL. (Honest caveat: registry supply-chain risk is reduced, not eliminated —
a compromised package or dependency can still land.)

Everything else that needs network — downloading a tarball, `git clone`,
`curl` to an arbitrary host — is **not** `fetch`. Those go through
`elevated-bash`: approved, host-side, full network, full access. A git clone
lands in the project (the shared rw volume) so the container can use it.

Pre-provisioning a container (before the agent starts) runs `fetch-runner`
directly on the host — it is a host-side script, no separate CLI.

## Elevation: the gate

### Model

An elevated request is a *named, human-resolvable* event, not a blocking
syscall. The components:

- **elevation-gate** (systemd service, its own system user, system bus):
  holds pending requests in memory. Receives resolutions (from the
  notification action or the `elevated` CLI) and wakes the waiting caller.
  Watches each waiter's D-Bus connection and **cancels the request when the
  caller dies.** Per-request state machine:
  `pending → approved | denied | cancelled`. It never runs agent commands
  and never touches the session bus — its service account exists only to
  isolate the coordinator.
- **elevation-waiter** (Rust, one per elevated-bash call, runs as the user):
  registers the request with the gate (system bus), emits the desktop
  notification (session bus — the only component that touches it), then
  blocks awaiting the `Resolved` signal — no timeout, that's the point. It
  also watches the gate's bus name and exits with an error if the gate dies.
  On approval it runs the command directly as the user (cwd: the project) —
  **no bwrap, full access; the human approval is the only control** — or,
  when the `sudo` flag is set, via
  `SUDO_ASKPASS=elevated-askpass sudo -A bash -c <cmd>` (the human's
  password comes from askpass, never from the agent). It prints a one-line
  marker (`[elevated] exit N`) plus the command's output, or the denial +
  reason, to the agent, then exits. Synchronous in pi-bolt (killed by the
  tool timeout); the job's process in pi-durable (lives as long as the job).
- **elevated** (Rust CLI, the human's tool): list pending requests, resolve
  (`approve` / `deny`) with a reason, show history. This is the phone-safe
  surface.
- **elevated-askpass** (Rust, the human's tool): presents a password prompt
  (D-Bus Secret Service, or a notification with a reply path) and feeds the
  answer to sudo. Its primary use case is the `sudo` flag.
- **notification integration**: desktop notification on new request (the
  wake-up path) — showing the **exact command**, a prominent **"will run
  with sudo"** line when flagged, and the **agent's reason**. Resolution can
  come from the notification's action buttons or from the `elevated` CLI —
  both hit the same D-Bus method.

### Request lifetime: the caller owns the timeout

The unit of elevation is not the command, it's the command *at a point in the
agent's plan*. Once the agent has moved past that point, a late approval would
execute a command in a state the agent no longer assumes — an unexpected
side effect. So a request must die with its caller:

- **pi-bolt (interactive, synchronous waiter)**: the tool call blocks on the
  waiter; pi-bolt's tool timeout is mandatory. On timeout the waiter dies;
  the gate detects the disconnection (D-Bus `NameLost` for the waiter's bus
  name) and **cancels** the request. The stale notification becomes inert —
  its actions return "request no longer pending." If the command is still
  wanted, the agent re-issues: new request, new notification. The cost of a
  timeout is one re-issue; the cost of a zombie approval is an unexpected
  side effect in a stale state.
- **pi-durable (background, asynchronous waiter)**: the runtime spawns the
  elevation call as a job whose work is "run the waiter to completion." The
  waiter blocks on the `Resolved` signal with no timeout; the job completes
  when the waiter exits. The agent keeps working on other tasks; the user can
  approve hours later, from the desktop or (someday) the phone. Killing the
  job (or the agent session dying) kills the waiter → the request is
  cancelled, same rule as interactive.

There is no on-disk store, no TTL, no id-hash machinery: the gate's in-memory
pending set is the whole state, and every pending request has a live caller.

A request is **approved** (the waiter runs the command now, as the user or
via sudo, no fence) or **denied** (return the denial + reason to the agent).
There is no queue, no batching, no "pending" state beyond the gate's own
pending set.

### D-Bus interface (org.pi.bolt.elevation, path /elevation, system bus)

- `Request(command: s, sudo: b, reason: s) -> id: s` — register; the gate
  records the command, the sudo flag, the reason, and the caller's unique
  bus name and returns a fresh id. No coalescing: every request is
  independent, even for identical commands.
- `Resolved(id: s, decision: s, reason: s)` — signal, emitted on resolve.
  The waiter awaits this; there is no timeout on the wait.
- `List() -> [(id, command, sudo, age, status)]` — pending + recent history;
  what `elevated list` shows. (Not polled by jobs — jobs block on the
  signal.)
- `Resolve(id: s, decision: s, reason: s)` — the only way to decide. Allowed
  for the human user only; the agent has no path to this method at all (the
  tools expose only `Request`), and the container has no system-bus socket
  to begin with. Errors if the request is not pending (already resolved or
  cancelled).

### Gate internals

- pending requests held in memory; a bounded history (e.g. last 50) for
  `elevated list` / `elevated history`;
- on `Request`: create id (counter), store command + sudo flag + reason +
  caller's unique bus name. (The desktop notification is emitted by the
  waiter on the session bus: NotificationDaemon2 with `id`, `command`, the
  sudo flag, and the reason, plus Approve/Deny actions that call
  `elevated resolve`);
- on `Resolve`: write decision, emit the `Resolved` signal, mark resolved;
- on waiter disconnection (D-Bus `NameLost` for a recorded caller name):
  cancel that caller's pending requests, mark cancelled;
- **Gate restart**: pending requests are in-memory, so a gate restart
  (update, reboot) drops them. Live waiters notice the gate's bus name
  disappear and exit with a clear error ("elevation gate unavailable");
  systemd restarts the gate; the user re-issues. Persistence across restarts
  (dump pending to a state file) is a small future addition; not v1.

## Security notes

- **Boundary #1 (agent → container)**: podman's own isolation (user
  namespace, separate fs, `--network=none`); the agent runs as a non-root
  container user (`agent`, keep-id). The wrapper is the only door; the
  standard host file tools are not active, so no tool bypasses the
  container.
- **Boundary #2 (agent → host read)**: bwrap via the fence runner (read-only
  mounts of every real mount point, masked `$HOME`/`/root`, project rw, own
  user+pid+ipc+uts+cgroup+net namespaces). Runs as the user's own uid in an
  unprivileged user namespace — no setuid anywhere in the system.
- **Boundary #3 (agent → host write)**: the D-Bus gate. No writes to the
  host happen without a human resolution. An approved command runs as the
  user with full access and no fence — or as root via sudo when the agent
  flagged it — the approval is the only control, so the notification must
  show the exact command, the sudo flag, and the reason.
- **Network**: the agent's autonomous network surface is exactly `fetch`
  (a reserved first word of `host-bash`, routed to a host-side runner,
  curated repos only). The container and the fence are network-less. Any
  other network access (arbitrary URLs, git clones) goes through
  `elevated-bash` — approved, host-side, full network.
- **The agent cannot self-approve**: the tools expose only `Request`;
  `Resolve` is a separate method restricted by system-bus policy to the
  human user; the container has no system-bus socket. The only way to
  resolve a request is a human at the terminal or the notification.
- **What bwrap does NOT protect against**: a malicious agent that finds a
  world-writable file outside the project (a read-only bug in the host).
  The gate's own service account limits the blast radius of a compromised
  gate to D-Bus access to its interface.
- **Extensions are trusted host code.** The sandbox controls the agent's
  tools, not the harness's extensions: any other extension loaded in the
  pi setup runs on the host with full access, and its subprocesses are not
  fenced. The settings contract installs only the tool extension; auditing
  which pre-existing extensions stay installed is the user's decision.

## System prompt (AGENTS.md)

`ensure-container` writes a per-project `AGENTS.md` into the project if
absent (never overwritten). It teaches the model the world:

- **World**: your `bash` runs in a container with the same paths; no
  network. `host-bash` is the host, read-only outside the project, no
  network, `$HOME` invisible — a command that needs `$HOME` or writes
  outside the project must go through `elevated-bash`. `elevated-bash` is
  the host with full access, human-approved: pass a one-line `reason`, set
  `sudo: true` only when the command actually needs root, and expect the
  call to block until the human decides. `fetch <packages>` (run via
  `host-bash`) installs packages from the Arch repos without approval — it
  is the only command that reaches the network.
- **The fence trailer**: what `[sandbox] …` means; re-run the failing
  segment via `elevated-bash` with a reason.
- **Git**: the project is a git work tree (auto-initialized); commit before
  risky multi-file changes; `git diff` / `git checkout` are the recovery
  path.
- **Results**: `DENIED` → don't retry the same thing, adapt to the note; a
  cancelled/timeout result → the request died with its caller, re-issue if
  still needed.

## Failure modes

| Failure | Behavior |
|---|---|
| Tool timeout (pi-bolt) | waiter dies; gate cancels the request (D-Bus `NameLost`); stale notification's actions error; agent re-issues if still needed |
| Job kill / session death (pi-durable) | waiter dies → same cancellation rule |
| Gate crash / restart while pending | in-memory pending lost; live waiters see the gate's bus name disappear and exit with a clear error; systemd restarts the gate; user re-issues |
| Notification dismissed / action lost | `elevated` CLI path; re-issue re-notifies |
| sudo password wrong / askpass cancelled | command fails at the password prompt; failure captured and returned to the agent |
| Orphaned in-container process (tool timeout) | persists until container stop; sandboxed, acceptable |
| podman down | wrapper fails loudly; no fence trailer |
| Burst of requests | one notification each; `elevated list` is the queue view |
| Fetch fails (registry down, version gone) | agent reports it; container keeps working with what it has |

## Provisioning: two repos, zero-build install

**agent-sandbox** (this repo) — pure setup + glue, all interpreted (shell +
TypeScript), nothing to compile:

```
agent-sandbox/
├── DESIGN.md
├── README.md                 # quickstart: prerequisites, install, verify, uninstall
├── install.sh                # idempotent top-level installer (zero-build: downloads latest-release binaries)
├── uninstall.sh
├── verify.sh                 # asserts the invariants; CI-runnable
├── bin/
│   ├── agent-shell           # shellPath wrapper (bash tool → container)
│   ├── ensure-container      # container + VCS (with guards) + cache-dir lifecycle
│   ├── fence-runner          # bash: the bwrap fence (host-bash tool); routes first word "fetch"
│   └── fetch-runner          # bash: pacman download + offline install (the fetch command)
├── extension/                # the pi extension (TS): registers host-bash, elevated-bash
├── systemd/
│   └── elevation-gate.service
├── container/
│   └── Dockerfile            # pinned archlinux digest + stock tools + user agent (uid 1000)
├── pi/
│   └── settings.json         # the sandbox keys (applied surgically)
└── prompts/
    └── AGENTS.md             # per-project system prompt template
```

**agent-elevation-gate** (Rust repo) — the human-in-the-loop elevation core:
one crate, multiple `[[bin]]` targets — `elevation-gate` (the service),
`elevation-waiter`, `elevated-askpass`, `elevated` (the human CLI). GitHub
CI builds on tag → x86-64-gnu artifacts → GitHub release with SHA256SUMS.
(Dynamic gnu is fine: one target host, and older-glibc binaries run on
newer glibc.)

**Zero-build ethos**: install.sh never compiles. Everything it uses is
ready when used — scripts from this repo, and prebuilt binaries downloaded
with verification: the gate binaries from agent-elevation-gate's
**latest release** (artifact + SHA256SUMS, checked before install — no pin
by decision: it's our tool, and the checksum binds each release to what its
author actually published), and pi-bolt from the **latest release** of
opensec-git/Pi-Bolt
(no pin by decision: trust comes from the release's own signing — the
binary's SHA-256 and the release's Ed25519 signature, checked by the
release's installer, which is itself fetched from the release and
checksum-verified against the same SHA256SUMS before it runs; a signature
that does not verify stops the install).

**Settings contract** — install.sh owns exactly these keys in the
sandbox's agent directory (`~/.pi/agent-sandbox/settings.json` by default;
the dir is isolated via `PI_CODING_AGENT_DIR` so an existing pi install is
untouched — `AGENT_SANDBOX_AGENT_DIR="$HOME/.pi/agent"` adopts the shared
file instead). It creates the file if absent, updates only these keys,
leaves every other key — theme, compaction, extensions — untouched:

```json
{
  "shellPath": "~/.local/bin/agent-shell",
  "defaultTools": ["bash"],
  "extensions": ["~/.local/share/agent-sandbox/extension"]
}
```

- `defaultTools: ["bash"]` — only the built-in `bash` is active; the
  standard host file tools (`read`, `edit`, `write`, `grep`, `find`, `ls`)
  are off, so no host-file path bypasses the sandbox.
- `extensions` — loads the tool extension (registers `host-bash`,
  `elevated-bash`).

**Provider coalesce** — one deliberate exception to the isolation: the
sandboxed pi gets the main pi's `models.json` (the model registry, from
`~/.pi/agent` by default, overridable via `PI_AGENT_DIR`) **by symlink** —
single source of truth, so edits to the main registry are picked up
immediately; if the sandbox already has its own `models.json`, it wins.
install.sh also inherits `defaultProvider` / `defaultModel` /
`defaultThinkingLevel` from the main `settings.json` **only if unset** in
the sandbox's — so the sandbox can later pin its own model without
install.sh clobbering it. With a local gateway (llama-swap) that means
`pi-sandbox` works out of the box: same models, no `/login`. `auth.json`
stays per-directory; with the local gateway both are empty (`apiKey:
"local"` lives in `models.json`).

**Prerequisites** (install.sh checks, installs if missing): podman, bwrap,
git, sudo, dbus-user-session, pi-bolt (latest release, checksum +
signature verified, installed to `~/.pi-bolt` with a link in
`~/.local/bin`). The gate binaries are
not a prerequisite — install.sh downloads the latest release from
agent-elevation-gate's releases.

**Build order** (each step independently testable):

1. Container image + `ensure-container` + `agent-shell` + pi settings +
   `AGENTS.md` → agent runs sandboxed, `bash` only.
2. Extension + `fence-runner` → `host-bash` works (ro `/`, rw project, no
   net, trailer).
3. Gate binaries (latest-release download) + `elevated` CLI + the extension's
   `elevated-bash` → elevation round-trip, including the `sudo` flag.
4. `fetch` routing in fence-runner + `fetch-runner` (host-side download +
   offline install).
5. `verify.sh` end-to-end.

## Verification checklist

1. **Container default**: `echo hi` via the `bash` tool lands in the
   container (verify with a marker file in the project; confirm the command
   did not touch the host; the marker file is owned by the host user —
   keep-id).
2. **Tool surface**: the agent's active tools are exactly `bash`,
   `host-bash`, `elevated-bash` — no `fetch` tool, and
   `read`/`edit`/`write` are not active.
3. **host-bash**: `ls /` works; `touch /tmp/x` fails with the read-only
   trailer; `curl` fails (no network); `ls $HOME` fails (ENOENT or empty);
   the project is visible at its real path and writable.
4. **fetch**: `host-bash "fetch jq"` downloads into the project's cache and
   the container installs it offline; `jq` works in the `bash` tool (the
   only autonomous network path); `host-bash "curl …"` fails (fence has no
   network); `host-bash "sudo fetch jq"` fails (only a bare leading
   `fetch` routes).
5. **Elevation, interactive (pi-bolt)**: `elevated-bash { command: "touch
   ~/test", reason: … }` triggers a desktop notification showing the exact
   command + reason; the tool call blocks; approving runs the command
   (verify the file); denying returns the denial + reason to the agent. With
   no resolution, the tool timeout kills the waiter; the gate cancels the
   request (visible as cancelled in `elevated list`); the stale
   notification's actions now error. Re-issuing creates a fresh request.
6. **Elevation, sudo flag**: `elevated-bash { command: "systemctl restart
   foo", sudo: true, reason: … }` → the notification shows the sudo flag;
   approving triggers the askpass prompt; the human's password is fed; the
   command runs as root.
7. **Elevation, background (pi-durable)**: an elevation call is spawned as a
   job that runs the waiter; the agent continues working; the request lives
   as long as the job; killing the job cancels the request; approving hours
   later resolves the job.
8. **Phone surface**: from a different terminal as the human user,
   `elevated list` shows the pending request; `elevated resolve <id>
   approve` resolves it; the waiter (or job) receives the result.
9. **No self-approval**: from the agent's context, attempt to call
   `Resolve` — no bus socket / policy denial.
10. **Statelessness**: kill the container, run any command —
    `ensure-container` recreates it and the command works.
11. **Fence correctness**: the fence runner's bwrap argv for a sample
    command is inspectable (log it at debug level); verify mounts,
    namespaces, and user match the policy.
12. **Gate restart**: with a pending request, kill the gate; the live waiter
    fails with a clear error; systemd restarts the gate; re-issuing works.

## Open questions

- **Host repos vs container repos**: the host is CachyOS (Arch-based, but
  its own repos and build flags); the container is the official archlinux
  image. Host-side `pacman -S --downloadonly` pulls from the host's repos —
  verify that CachyOS-built packages install cleanly into the archlinux
  container (same package format and dependency names; different CPU build
  flags). If they don't, download via a throwaway networked archlinux
  container (same image as the real container, exact repo/DB match) instead.
- **askpass mechanism**: D-Bus Secret Service vs a notification with a reply
  path vs kdialog. v1 picks one; askpass itself is v1 (the `sudo` flag needs
  it).
- **Notification testing**: the waiter emits via NotificationDaemon2 on the
  session bus. Open: how to test headless (a mock notification daemon, or an
  env flag that makes the waiter print instead of notify).
- **Phone surface (someday)**: the `elevated` CLI is already the phone-safe
  surface (it's just a CLI). A mobile app would talk to the same D-Bus
  interface over a tunnel (e.g. tailscale + a small D-Bus-over-HTTP shim).
  Not v1.
- **Support tools** (in-container editor, etc.): intentionally deferred —
  build them when it's clear the agent needs them.
- **Renamed project dir**: orphans the container + cache (new hash). A
  `gc` reconciling `agent-<hash>` containers and cache dirs against
  existing project paths; not v1.