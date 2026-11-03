# Agent Sandbox + Host Elevation — Design

Sandboxing and host-elevation layer for pi-bolt (interactive agent) and
pi-durable (background agent), on one host — CachyOS (Arch-based), KDE
Plasma, x86-64, user `androoideka`, rootless podman. The agent's `bash`
tool runs in a bubblewrap fence on the host: the host as read-only
reference, the project rw, no network. A per-project container is an
add-on the agent provisions on demand — from the agent's own Containerfile,
human-approved, frozen at build time — for toolchains and builds. A third
tool reaches the host with full access, human-gated.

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
  wrapper, fence runner, sandbox runner, sandbox provisioner, pi extension,
  settings, prompts, verify. Pure setup + glue: interpreted
  shell and TypeScript, nothing to compile.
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
| `bash` | the fenced host shell (the default one, just called `bash` in pi) | the host, inside a bwrap fence | the fence (no approval) |
| `sandbox` | the container shell | the project's container, via podman exec | the container's isolation + the approved image |
| `elevated-bash` | the unfenced host shell | the host, as the user — or via sudo if the flag is set | the human (the gate) |

There is no `fetch` and no reserved words: the agent's autonomous network
surface is zero. Toolchains and project dependencies live in the
container's image and in the project's own dirs (node_modules, .venv),
baked in at provisioning — an approved, human-reviewed event.

Parameters:

- `bash { command }` — the built-in tool, unchanged in shape.
- `sandbox { command }` — a shell command, run in the project's container.
- `elevated-bash { command, sudo, reason }` — `sudo` is a boolean flag
  (default false): when true, the approved command runs via sudo and the
  human's password is supplied through askpass. `reason` is a one-line
  justification shown in the notification.

Wiring:

- `bash` is the built-in tool with `shellPath` → the wrapper → the fence
  runner (the only built-in tool that is active).
- `sandbox` and `elevated-bash` are registered by a small pi extension
  (`pi.registerTool()` — the same pattern as the host-shell tools in this
  harness). Each tool's `execute()` spawns the corresponding host-side
  runner and streams its output back — sandbox-runner (bash) for sandbox,
  the Rust elevation binaries for elevated-bash; the extension is a thin
  adapter.
- The standard host file tools (`read`, `edit`, `write`, `grep`, `find`,
  `ls`) are **not active** (`defaultTools: ["bash"]`). Every byte the agent
  touches goes through one of the three tools — there is no host-file path
  that bypasses the sandbox.

## Core principles

- **The agent's action surface is exactly three tools, all paths to a
  shell** — the fenced host, the container, the gated host. Host access is
  opt-in by tool; everything else simply doesn't exist.
- **The surface is as much bash as possible.** `read`/`write`/`edit`
  duplicate what bash already does (cat, redirects, sed), so they are not
  active. The shell is the universal tool, and the agent's world is
  shell-shaped.
- **Fence = default execution context.** `bash` lands in the fence: the
  host as read-only reference, the project rw, no network, `$HOME`
  invisible. Fast, stateless, no daemon. Light work — text, git,
  organization, running what the host already has — never needs a
  container.
- **Container = opt-in, provisioned, frozen.** The agent gets a container
  when it needs an environment the host doesn't have (toolchains,
  dependencies, isolated builds). It is built from the agent's own
  Containerfile, human-approved, and then frozen: no runtime installs, no
  drift. An environment change is a Containerfile change, which is a new
  approval.
- **Host = read-only reference, except the project.** `bash` sees the
  project rw, `$HOME` and `/root` masked, everything else read-only; writes
  require `elevated-bash`.
- **The agent's autonomous network surface is zero.** No tool reaches the
  network. The only networked moment in the system is the approved,
  host-side image build and dependency install (outbound-only, by
  default). The fence and the runtime container are network-less.
- **Elevation = human-gated, always visible.** Every host write, every
  sudo, and every environment provisioning crosses the D-Bus gate. The
  notification shows the exact command and the agent's reason — for
  provisioning, the command names the Containerfile the human reads. That
  display is the check.
- **A request lives exactly as long as its caller.** Interactive callers
  (pi-bolt tool calls) have a mandatory timeout; background callers
  (pi-durable jobs) don't. When the caller dies — timeout, job kill, crash —
  the gate cancels the request. A resolution always corresponds to a live
  caller that will act on the result; there is no such thing as a stale
  pending request you can resolve later.
- **Each tool is its own crossing, and the fences don't nest.** `bash`
  crosses into the fence at the fence runner; `sandbox` crosses into the
  container at the podman exec (the image was approved at build time);
  `elevated-bash` crosses into the host at the gate. An approved command
  runs with no fence at all — the approval is the control.

## Component map

```
pi-bolt / pi-durable (pi-agent runtime)
  │  tools: bash | sandbox | elevated-bash
  │  session start: pishi / the job launcher ──► agent-ensure (project guard)
  ▼
host (CachyOS, user androoideka, rootless podman)
  ├─ bash tool ──shellPath──► agent-shell (bash wrapper, pure passthrough)
  │                            └─ fence-runner (bash) ──► bwrap
  │                               (ro host, rw project, no net, $HOME masked)
  ├─ sandbox tool ──► sandbox-runner (bash) ──► podman exec ──► container agent-<hash>
  │                                                          (image agent-<hash>:<spechash>, --network=none)
  └─ elevated-bash tool ► elevation-waiter (Rust) ──► D-Bus (system bus) ──► elevation-gate
                                                                   │
                         desktop notification ◄────────────────────┘
                         resolve: notification action, or `elevated` CLI

provisioning (on demand, human-approved):
  agent writes .sandbox/Containerfile (in the project)
  agent lints in the fence:  sandbox-provision --check .sandbox/Containerfile
  agent: elevated-bash { command: "sandbox-provision .sandbox/Containerfile", reason }
  sandbox-provision (bash, host-side; networked during build/install only)
    ├─ podman build --net slirp4netns ──► image agent-<hash>:<spechash> (toolchain)
    └─ podman run   --net slirp4netns, project rw ──► @install steps (npm ci, pip, …)
```

One pi extension (thin adapter), one Rust gate service, three host-side
bash runners, one provisioner, one container per project (when
provisioned). No other moving parts.

## The wrapper (agent-shell, bash, host)

The `bash` tool's `shellPath`. A pure passthrough: for each command it
resolves `$PROJECT` (the tool's cwd — pi starts it in the project) and
`exec fence-runner "$PROJECT" -- "$cmd"`. Nothing else — the project guard
runs once at session start, not per command (below).

Edges:

- User `!`/`!!` commands use the same resolved shell → they land in the
  fence too. By design.
- A bwrap-level failure is reported as a harness error, never with a fence
  trailer.

**VCS (the project guard — once at session start, not per command)**: the
launcher runs `agent-ensure <dir>` before starting the agent (pishi for
interactive sessions; the job launcher for pi-durable) — the working
directory must be problem-free before the first command. `agent-ensure`
ensures the project is a git work tree (the check that prevents
re-initializing an existing repo or nesting one inside a parent repo). If
the dir is already inside a work tree, the project is the work tree root —
always allowed, no init. Otherwise auto-init is guarded:

- **refuse rclone mounts** — a project on a network mount is a flaky
  container bind;
- **capped file count** — a streaming count capped at 10,000 (a constant
  in the script; worst case bounded — it finds file #10001 and exits).
  Over the cap, refuse: "directory too large to auto-initialize as a
  project; if you intend this as a project, run `git init` yourself and
  restart".

The guard only gates *auto*-init: a manual `git init` makes it a work tree,
which is always allowed. On init, set a local identity
(`user.name`/`user.email`, default `pi-agent` / `agent@localhost`) so agent
commits have an author. A session started without the guard degrades
gracefully: the agent can `git init` itself in the fence (the project is
rw); the commit/recovery convention just doesn't apply until it does.

## The fence (the bash tool)

The `bash` tool → `agent-shell` → `fence-runner` (bash). Wrapping a command
in bubblewrap is simple argv construction — ~40 lines, fail-closed: the
command is one opaque array element (no interpolation), a mountinfo parse
bug can only mangle a read-only bind (bwrap errors on a bad source path and
the command doesn't run), and the only writable bind (the project) never
comes from mountinfo.

Input: a command string from the tool call. The runner wraps it as
`bash -c <string>` inside the bwrap namespace — the agent's exact command
(pipes, redirects, all of it) is interpreted by the shell inside the fence;
the runner never re-parses it.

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

The fence is **stateless**: the project rw at its real path plus a fresh
`/tmp` per command, and nothing else persists. That is the point — the
fence is a view of the host, not an environment. Anything that needs state
or tooling is the container's job.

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

## The sandbox (the container)

- **When it exists**: only after provisioning (below). A `sandbox` command
  before provisioning fails with a clear error that names the flow (write
  `.sandbox/Containerfile`, request elevation).
- **Image**: built by `sandbox-provision` from the agent's Containerfile.
  The agent picks the base — there is no standard base; the `FROM` is line
  1 of the file the human reviews, visible by construction. The local
  image store is shared across projects, so a common base (node:22,
  python:3.12, …) is pulled once and reused. The provisioner inserts a
  fixed, documented **support layer** right after the `FROM`, before the
  agent's steps (below) — the harness floor, currently bash (the tool
  execs `bash -c` inside); placed first so it runs as root by default, so
  the agent's own steps can rely on bash, and so the agent's final `USER`
  is preserved.
- **Name**: container `agent-<hash>`, `hash = sha256(realpath(project
  path))[:12]` — one named container per project. `realpath` first: a
  symlinked path must not create a second container for the same project.
  Image `agent-<hash>:<spechash>`, `spechash = sha256(Containerfile + the
  project's standard lockfiles, if present + the provisioner version)` —
  the lockfile list is fixed and documented (package-lock.json,
  requirements.txt, uv.lock, Cargo.lock, go.sum), and the provisioner
  version is in the hash because the support layer is versioned with it.
  Same spec → same image → no rebuild; coming back to a project days later
  costs zero approvals if the spec didn't change.
- **Runs as**: the host user's own uid, via `--userns=keep-id` +
  `podman exec --user $(id -u)` — no named user, any base image. keep-id
  maps the host user's uid to itself inside the container, so files the
  agent creates in the project are owned by the host user — editable from
  the host, and git sees the same owner from both sides (no
  dubious-ownership). The image's own user entries are irrelevant; a
  numeric uid is enough for every tool that matters.
- **Volumes**: the project at the **same absolute path** (rw); a
  per-project **home dir** (a host dir, owned by the host user, bound at
  `/home/agent` with `HOME` set) for tool caches (`~/.npm`, `~/.cache`,
  …) — any base image needs a writable `$HOME`, and the base may not
  provide one. Nothing else. Project dependencies (node_modules, .venv,
  …) live **in the project** — installed there at provisioning, visible
  and rm-able from the host. The home dir is disposable cache, not state:
  the environment's source of truth is the Containerfile + lockfiles.
- **Network**: none (`--network=none`), ever. The runtime container has no
  network.
- **Frozen, not drifting**: the environment is what the approved
  Containerfile says it is. No runtime installs (no network, no fetch), no
  drift. A new dependency is a Containerfile change, which is a
  re-provision, which is a new approval — the gate re-arms on every
  environment change by construction, and there is no slow accretion of
  unreviewed state.
- **Recovery**: the container is disposable; the image + Containerfile are
  the environment. `sandbox-runner` recreates a missing container from the
  existing image (same approved spec — no new approval); a missing image
  is a re-provision (a new approval).

## Provisioning (sandbox-provision, host-side, approved)

The agent's environment is declarative: a plain **Containerfile** in the
project (`.sandbox/Containerfile`), written by the agent, reviewed by the
human, built by `sandbox-provision`. No new manifest format — the
Containerfile is the ecosystem's declarative environment format (the same
shape as devcontainers), and the reviewer reads them daily.

Contract:

- `FROM` whatever the agent decides (line 1 of the review). The harness
  floor is bash — the provisioner's support layer ensures it with a
  short-circuiting install chain, no detection logic: the first element
  that works stops the chain, and managers the base lacks fail as instant
  "command not found" lookups. Written in POSIX sh (bash may not exist
  yet), one `||` element per manager, `apt-get` paired with its `update`
  (fresh debian bases have no package lists), and a trailing element that
  turns an exhausted chain into the designed clear error. If a manager
  that exists fails for a real reason, its error is in the build log
  above the cascade — the designed loop (build fails → agent reads the
  log → fixes → re-requests) handles it:

      RUN command -v bash || \
          apk add --no-cache bash || \
          dnf install -y bash || \
          microdnf install -y bash || \
          { apt-get update && apt-get install -y --no-install-recommends bash; } || \
          { pacman -Sy --noconfirm --needed bash; } || \
          { echo "ERROR: no bash and no working package manager (tried apk, dnf, microdnf, apt-get, pacman)" >&2; exit 1; }
- Toolchain lines: ordinary `RUN` steps (`pacman -S nodejs npm`, rustup,
  …) — baked into the image, run as root at build time, container-internal
  only.
- Dependency lines: `RUN @install <cmd>` — a provisioning-time step, run
  with the project mounted rw at its real path, as the host user's uid
  (keep-id), outbound network (slirp). The convention is for project
  dependencies: `RUN @install npm ci` (from the project's
  package-lock.json), `RUN @install python -m venv .venv &&
  .venv/bin/pip install -r requirements.txt`. `sandbox-provision` splits
  the file: unmarked lines → the image build; `@install` lines → the
  install phase. One file, one review. The marker is repo-owned, not an
  ecosystem convention (the closest analog is devcontainers'
  `postCreateCommand`); a separate install file would double the review
  surface. Not baked into the image, because of mount semantics: the
  runtime container bind-mounts the project at its real path, and a
  bind mount is opaque — content the image has at the mount point is
  hidden. Deps baked at the project path are invisible at runtime
  (shadowed by the host dir); deps baked elsewhere are not the
  project's deps. Project deps must therefore be installed into the
  project after the mount exists — that is this phase. The same wall is
  why devcontainers have `postCreateCommand`: the ecosystem does not
  bake workspace deps either. Baking still works for the toolchain
  (node, compilers — they live in `/usr`, outside the mount); only
  project-path deps are the problem. Build caching makes the rebuild
  cost about the same either way (a changed spec re-runs only the
  layers after the change) — the deciding factor is where the files
  end up, not the cost. One accepted failure mode: a Containerfile
  that `COPY`s project files and `RUN`s an install at the project path
  builds fine and is silently shadowed at runtime; the runtime error
  (missing module) is clear, the fix is one line (`@install`), and
  detecting that combination statically is the machinery this design
  avoids — it goes through the designed loop.
- Lockfiles: installs run from the project's lockfiles, so the approved
  spec names exact versions. If the project has no lockfile, the agent
  resolves and writes one into the project first — the spec is persistent
  and diffable, and the spechash covers it.

Flow:

1. The agent writes/updates `.sandbox/Containerfile`.
2. The agent lints it **in the fence**: `sandbox-provision --check
   .sandbox/Containerfile`. `--check` is pure text processing (no network,
   no writes, no podman) — it runs inside the fence, because the
   provisioner installs to `/usr/local/bin` (a system path, visible ro in
   the fence; the only component that needs one, for exactly this reason).
   It prints a summary (base image, step count, the `@install` lines) and
   flags steps that fetch from the network (`curl`, `wget`, `git clone`,
   `ADD http…`). The flags are for the human's eyes, not a gate: the agent
   fixes what it can, and anything left flagged is what the human reviews.
   The agent carries the summary into the elevation request's `reason`
   (shown in the notification), so the human sees the lint context at the
   gate without opening the file — the file remains the review.
3. The agent requests: `elevated-bash { command: "sandbox-provision
   .sandbox/Containerfile", reason: "node 22 + project deps for the build" }`.
   The notification shows the exact command and the reason; the human reads
   the Containerfile in the project (a host file — the human has the host)
   and approves or denies.
4. `sandbox-provision` (host-side, as the user, rootless podman — no
   sudo): re-runs the lint (log only — the human has already decided),
   composes the build file (the fixed support layer inserted right after
   the `FROM`, before the agent's steps — the file on disk is never
   modified), `podman build --net slirp4netns` with the project as the
   build context (podman's default — no detection, no exceptions;
   `.containerignore` works if the agent wants to exclude `.git` and the
   like), tags the image `agent-<hash>:<spechash>`, runs
   the `@install` lines in a container from the image (project rw, home
   dir rw, `--net slirp4netns`, the host user's uid), and
   creates/recreates the container `agent-<hash>` (`--network=none`,
   project rw at the same path, home dir rw, keep-id). It prints the
   image tag and the spechash.

Builder network: slirp4netns by default — outbound to registries only,
which is the builder's job. The mode does not make outbound safe (a
malicious install script can exfiltrate the build context through either
mode; the review is the control for that) — it removes what the job
doesn't need: the host's own TCP services (sshd, dev servers) and the LAN.
The unix sockets (podman, D-Bus) are unreachable either way — they are
filesystem objects, not network. The fence already draws this exact line
(masking `/run` is documented as security, not just function); the builder
gets the network version of the same rule. `--net host` is a documented
override for networks where slirp misbehaves (DNS, proxy): the approval
gate is the primary control, the net mode is depth, not the wall.

Why approval is per-environment, not per-install: the human's review is the
dependency set — a short Containerfile, exact versions via lockfiles —
once, before it is baked in. That is a specific, reviewable approval:
versus a networked container (a blanket trust — whatever the agent
downloads, forever, unseen) and versus per-install approvals (a queue of
transactions). After approval, builds flow offline; the environment is
frozen; the next change re-arms the gate.

pi-durable: provisioning is just an elevation call — spawned as a job,
approvable hours later, the build runs on approval. No special path.

## fetch: retired

The old design's `fetch` (a reserved first word of `host-bash`, host-side
pacman download + offline container install, the agent's only autonomous
network path) is gone. Its function — getting packages into the agent's
environment — is the Containerfile's `RUN` and `RUN @install` lines,
behind approval. What disappears: the reserved-word routing in
fence-runner, the fetch-runner binary, the project package-cache dir and
its ro volume, and the host-repos-vs-container-repos skew (installs now
happen inside the project's own container, from the repos that base image
itself uses — exact match by construction). The design's network surface shrinks from "one curated
autonomous path" to zero.

## Elevation: the gate

The gate's traffic is two classes: host writes (`touch ~/x`,
`sudo systemctl …`) and environment provisioning (`sandbox-provision …`).
Same machinery, same lifetime rules; the difference is what the human
reviews — a command line, or a command line plus the Containerfile it
names.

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

- **Boundary #1 (agent → host read)**: bwrap via the fence runner (read-only
  mounts of every real mount point, masked `$HOME`/`/root`, project rw, own
  user+pid+ipc+uts+cgroup+net namespaces). Runs as the user's own uid in an
  unprivileged user namespace — no setuid anywhere in the system.
- **Boundary #2 (agent → container)**: podman's own isolation (user
  namespace, separate fs, `--network=none`); the agent runs as the host
  user's uid via keep-id (non-root). The image is human-approved at build
  time (the agent's Containerfile + the fixed support layer), and the
  runtime is frozen (no network, no installs) — the approved surface is
  the running surface.
- **Boundary #3 (agent → host write)**: the D-Bus gate. No writes to the
  host happen without a human resolution. An approved command runs as the
  user with full access and no fence — or as root via sudo when the agent
  flagged it — the approval is the only control, so the notification must
  show the exact command, the sudo flag, and the reason.
- **Network**: the agent's autonomous network surface is zero. The fence
  and the runtime container are network-less. The only networked component
  is the host-side builder during an approved provisioning: outbound-only
  by default (slirp4netns), build context copied not mounted, no host
  sockets. A malicious install script (the real supply-chain risk) executes
  in the build/install container with that surface; what is promoted is the
  image and the project's own dep dirs, both inspectable after the fact
  (`podman history`, layer diff; node_modules/.venv are plain files in the
  project). Exfiltration of project files to the internet is possible
  during a build — the controls are the review (the Containerfile +
  lockfiles are the spec; the human approves what goes in) and the fact
  that the build is a one-shot, visible, host-side event, not a standing
  capability.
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

## System prompt (global, user-managed)

The world description lives in the user's global system prompt — the
`SYSTEM.md` in the pi agent directory (`~/.pi/agent`), loaded as the system
prompt for every session. The sandbox writes nothing into project trees:
the sandboxed pi is the user's pi (one settings, one session history), so
every session runs with the sandbox's tools, and one global prompt covers
all of them. The repo ships the world description as reference content
(`prompts/SYSTEM.md`) for the user to merge into their own; install.sh
does not touch it. The content:

- **World**: your `bash` runs in a fence on the host: the host is read-only
  reference (system files, docs, data disks), the project is rw at its real
  path, no network, `$HOME` invisible, `/tmp` fresh per command. Light work
  lives here: text, git, organization, running what the host already has.
  `sandbox` runs in the project's container (when provisioned): toolchains
  and builds; no network at runtime; project deps (node_modules, .venv)
  live in the project. `elevated-bash` is the host with full access,
  human-approved: pass a one-line `reason`, set `sudo: true` only when the
  command actually needs root, and expect the call to block until the human
  decides.
- **The sandbox flow**: need a toolchain or dependency the host doesn't
  have → write/update `.sandbox/Containerfile` (pick a base image;
  toolchain lines via the base's package manager; project deps as
  `RUN @install` lines from the project's lockfiles — write lockfiles into
  the project if absent) → `sandbox-provision --check .sandbox/Containerfile`
  (in the fence) → `elevated-bash { command: "sandbox-provision
  .sandbox/Containerfile", reason: "<purpose> — <the --check summary: base,
  step count, @install lines, flags>" }` → expect the call to block until
  the human reads the Containerfile and decides.
- **The fence trailer**: what `[sandbox] …` means; writes outside the
  project → `elevated-bash`; a missing sandbox → the provisioning flow
  above.
- **Git**: the project is a git work tree (the launcher auto-inits it at
  session start; if it isn't one, `git init` yourself); commit before risky
  multi-file changes; `git diff` / `git checkout` are the recovery path.
- **Results**: `DENIED` → don't retry the same thing, adapt to the note (a
  denied provisioning means the human rejected the environment — change the
  Containerfile, don't re-issue it identical); a cancelled/timeout result →
  the request died with its caller, re-issue if still needed.

## Failure modes

| Failure | Behavior |
|---|---|
| Tool timeout (pi-bolt) | waiter dies; gate cancels the request (D-Bus `NameLost`); stale notification's actions error; agent re-issues if still needed |
| Job kill / session death (pi-durable) | waiter dies → same cancellation rule |
| Gate crash / restart while pending | in-memory pending lost; live waiters see the gate's bus name disappear and exit with a clear error; systemd restarts the gate; user re-issues |
| Notification dismissed / action lost | `elevated` CLI path; re-issue re-notifies |
| sudo password wrong / askpass cancelled | command fails at the password prompt; failure captured and returned to the agent |
| Orphaned in-container process (tool timeout) | persists until container stop; sandboxed, acceptable |
| podman down | `sandbox` fails loudly; `bash` (the fence) is unaffected — no podman dependency |
| Burst of requests | one notification each; `elevated list` is the queue view |
| Provisioning denied | denial + reason returned to the agent; no image built; the agent adapts the Containerfile (a denied environment is not re-issued identical) |
| Provisioning build fails (registry down, bad step) | error returned to the agent; the agent fixes the Containerfile and re-requests — a fresh approval, and the human sees the changed file |
| Container lost (crash, manual stop) | `sandbox-runner` recreates it from the existing image (same approved spec, no new approval) |
| Image lost / project renamed | `sandbox` fails with the provisioning flow; re-provision from the (still-present) Containerfile — a new approval; old images/containers orphaned (gc: open question) |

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
│   ├── agent-ensure          # one-shot project guard (session start: git work tree, rclone refuse, file-count cap)
│   ├── agent-shell           # shellPath wrapper (bash tool → fence; pure passthrough)
│   ├── fence-runner          # bash: the bwrap fence (the bash tool)
│   ├── sandbox-runner        # bash: the sandbox tool's runner (podman exec; missing-container recovery)
│   └── sandbox-provision     # bash: Containerfile lint (--check) + approved build + install + container creation
├── extension/                # the pi extension (TS): registers sandbox, elevated-bash
├── systemd/
│   └── elevation-gate.service
├── pi/
│   └── settings.json         # the sandbox keys (applied surgically)
└── prompts/
    └── SYSTEM.md             # reference content for the user's global system prompt (user-managed, not installed)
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

**Settings contract** — install.sh owns exactly these keys in your main
pi's agent directory (`~/.pi/agent` — the sandboxed pi is your pi: one
settings, one session history, one model registry). It creates the file
if absent, updates only these keys, leaves every other key — theme,
compaction, packages — untouched:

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
- `extensions` — loads the tool extension (registers `sandbox`,
  `elevated-bash`).

**Prerequisites** (install.sh checks, installs if missing): podman, bwrap,
slirp4netns, git, sudo, dbus-user-session, pi-bolt (latest release,
checksum + signature verified, installed to `~/.pi-bolt` with a link in
`~/.local/bin`). The gate binaries are
not a prerequisite — install.sh downloads the latest release from
agent-elevation-gate's releases. `sandbox-provision` installs to
`/usr/local/bin` (one sudo step at install time; it must be visible in the
fence for `--check`).

**Build order** (each step independently testable):

1. Fence path: `agent-shell` + `fence-runner` + pi settings
   → agent runs, `bash` = fence only.
2. Gate binaries (latest-release download) + `elevated` CLI + the extension's
   `elevated-bash` → elevation round-trip, including the `sudo` flag.
3. `sandbox-provision` + `sandbox-runner` + the extension's `sandbox`
   tool → the provisioning round-trip (Containerfile → `--check` →
   elevation → build + install → container), including the denied path.
4. `verify.sh` end-to-end.

## Verification checklist

1. **Fence default**: `echo hi` via the `bash` tool lands in the fence
   (host userland; a marker file in the project is writable, owned by the
   host user); `ls /` works; `touch /etc/x` fails with the read-only
   trailer; `curl` fails (no network); `ls $HOME` fails (masked); `/tmp`
   is writable and fresh per command.
2. **Tool surface**: the agent's active tools are exactly `bash`,
   `sandbox`, `elevated-bash` — no `fetch`, and
   `read`/`edit`/`write` are not active.
3. **Sandbox, unprovisioned**: a `sandbox` command fails with the
   provisioning-flow error (names `.sandbox/Containerfile` + the elevation
   call).
4. **Provisioning round-trip**: the agent writes `.sandbox/Containerfile`;
   `sandbox-provision --check` runs in the fence (summary + flags);
   `elevated-bash { command: "sandbox-provision .sandbox/Containerfile",
   reason: … }` triggers a desktop notification showing the exact command +
   reason; approving builds the image (verify the tag
   `agent-<hash>:<spechash>`), runs the `@install` lines (verify
   node_modules/.venv in the project, owned by the host user), creates the
   container, and `sandbox` works.
5. **Provisioning, denied**: denying returns the denial + reason to the
   agent; no image is built; no container.
6. **Frozen environment**: inside the sandbox, `npm install` / `pip install`
   fail (no network); the only path to a new dependency is a Containerfile
   change + re-provision.
7. **Runtime isolation**: the sandbox has no network (`curl` fails); the
   project is visible rw at its real path; a file the agent creates is
   owned by the host user (keep-id).
8. **Elevation, interactive (pi-bolt)**: `elevated-bash { command: "touch
   ~/test", reason: … }` triggers a desktop notification showing the exact
   command + reason; the tool call blocks; approving runs the command
   (verify the file); denying returns the denial + reason to the agent. With
   no resolution, the tool timeout kills the waiter; the gate cancels the
   request (visible as cancelled in `elevated list`); the stale
   notification's actions now error. Re-issuing creates a fresh request.
9. **Elevation, sudo flag**: `elevated-bash { command: "systemctl restart
   foo", sudo: true, reason: … }` → the notification shows the sudo flag;
   approving triggers the askpass prompt; the human's password is fed; the
   command runs as root.
10. **Elevation, background (pi-durable)**: an elevation call is spawned as
    a job that runs the waiter; the agent continues working; the request
    lives as long as the job; killing the job cancels the request;
    approving hours later resolves the job.
11. **Phone surface**: from a different terminal as the human user,
    `elevated list` shows the pending request; `elevated resolve <id>
    approve` resolves it; the waiter (or job) receives the result.
12. **No self-approval**: from the agent's context, attempt to call
    `Resolve` — no bus socket / policy denial.
13. **Statelessness**: stop the container, run a `sandbox` command —
    `sandbox-runner` recreates it from the image and the command works (no
    approval); delete the image too — the command fails with the
    provisioning flow.
14. **Fence correctness**: the fence runner's bwrap argv for a sample
    command is inspectable (log it at debug level); verify mounts,
    namespaces, and user match the policy.
15. **Gate restart**: with a pending request, kill the gate; the live waiter
    fails with a clear error; systemd restarts the gate; re-issuing works.

## Open questions

- **Image GC**: re-provisioning leaves old `spechash` images; a renamed
  project dir orphans the container + images (new hash). A `gc` reconciling
  `agent-<hash>` images/containers against existing project paths and the
  current `.sandbox/Containerfile` hash; not v1.
- **Notification enrichment for provisioning (v2)**: the summary already
  reaches the gate via the `reason` field (the agent composes it from the
  `--check` output). v2 option: the waiter special-casing the
  `sandbox-provision` first word to attach the `--check` summary itself —
  automatic, not reliant on the agent composing it. The file remains the
  review; this is a focus aid.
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
- **Builder network override**: `--net host` documented for networks where
  slirp misbehaves (DNS, proxy); the default stays slirp.
