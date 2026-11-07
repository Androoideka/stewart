# Agent Sandbox + Host Elevation — Design

Sandboxing and host-elevation layer for pi-bolt (interactive agent) and
pi-durable (background agent), on one host — CachyOS (Arch-based), KDE
Plasma, x86-64, rootless podman. The agent's entire action surface is one
shell (`agent-shell`), started by the harness as `agent-shell -c
<command>` with cwd = the project. The privilege tier is an optional
command prefix: bare commands run in the **pen** (a bubblewrap fence: the
host as read-only reference, the project rw, no network), `sandbox` runs
in the project's provisioned container, and `local`/`root` reach the real
host — human-gated.

A per-project container is an add-on the agent provisions on demand — from
the agent's own Containerfile, human-approved, frozen at build time — for
toolchains and builds.

**pi-bolt** (interactive): an elevation tier blocks the tool call until
the human decides; if the harness's tool timeout fires, the shell's
process group is SIGKILLed, the D-Bus connection closes, and the request
expires. **pi-durable** (background): the same, as a runtime job — the
request lives as long as the job. Both embed the same pi-agent runtime;
this design is product-agnostic.

This repo is the Rust workspace — `agent-shell`, `hitl-gate`,
`elevation-protocol` — plus the host-side glue (`pishi`,
`sandbox-provision`).

## The shell surface

The agent's entire action surface is exactly one harness tool — a path to
a shell. There is no other channel to the host or the container — no
in-container clients, no sockets, no magic command names:

| Command | Tier | Where it runs | Control |
|---|---|---|---|
| `<cmd>` (bare) | **pen** | the host, inside a bwrap fence | the pen (no approval) |
| `sandbox <cmd>` | the container | the project's container, via podman exec | the container's isolation + the approved image |
| `local [--reason <text>] [--] <cmd>` | the host, current user | the host, unfenced | the human (the gate) |
| `root [--reason <text>] [--] <cmd>` | the host, root | the host, unfenced, via sudo | the human (the gate) + the local sudo prompt |

Wiring: the tool is the built-in `bash` with `shellPath` → agent-shell.
`local`/`root` parse only `--reason` and `--`; any other option is a
grammar error (the tier is the privilege). In the pen and sandbox tiers
the rest of the string is opaque. The standard host file tools (`read`,
`edit`, `write`, `grep`, `find`, `ls`) are **not active**
(`defaultTools: ["bash"]`) — every byte the agent touches goes through the
shell.

## Core principles

- **The surface is as much bash as possible.** `read`/`write`/`edit`
  duplicate what bash already does (cat, redirects, sed), so they are not
  active. The shell is the universal tool, and the agent's world is
  shell-shaped.
- **Pen = default execution context.** A bare command lands in the pen:
  fast, stateless, no daemon. Light work — text, git, organization,
  running what the host already has — never needs a container.
- **Container = opt-in, provisioned, frozen.** Built from the agent's own
  Containerfile, human-approved, then frozen: no runtime installs, no
  drift. An environment change is a Containerfile change, which is a new
  approval.
- **Host = read-only reference, except the project.** Writes outside the
  project require the `local` or `root` tier.
- **The agent's autonomous network surface is zero.** No tier reaches the
  network. The only networked moment in the system is the approved,
  host-side image build (outbound-only, by default).
- **Elevation = human-gated, always visible.** Every host write, every
  root command, and every provisioning crosses the gate. The notification
  shows the exact command and the agent's reason — for provisioning, the
  command names the Containerfile the human reads. That display is the
  check.
- **A request dies with its caller.** When the caller dies — timeout, job
  kill, crash — the request expires. There is no such thing as a stale
  pending request you can resolve later.
- **The pen doesn't nest.** Each call is its own crossing; an approved
  command runs unfenced — the approval is the control.

## Component map

```
pi-bolt / pi-durable (pi-agent runtime)
  │  one tool: bash → shellPath → agent-shell (Rust)
  │  session start: the launcher runs the project guard, then execs pi-bolt
  ▼
host (CachyOS, rootless podman)
  ├─ pen tier ──► bwrap
  │               (ro host, rw project, no net, $HOME//root masked)
  ├─ sandbox tier ──► podman exec ──► container agent-<hash>
  │                                (image agent-<hash>, --network=none)
  └─ local/root tier ──► D-Bus (session bus) ──► hitl-gate
                                             │
            desktop notification ◄──────────┘
            resolve: notification action, or `elevated` CLI
            root: on approval → sudo -A + elevated-askpass (kdialog)

provisioning (on demand, human-approved):
  agent writes .sandbox/Containerfile (in the project)
  agent links the baked dep dirs into the project (symlinks, in the pen)
  agent: local --reason "…" sandbox-provision .sandbox/Containerfile
  sandbox-provision (host-side; networked during the build only)
    └─ podman build --net slirp4netns ──► image agent-<hash> (toolchain + deps at /deps)
```

## The project guard (in the launcher, once at session start)

The launcher runs the guard in the working directory before starting the
agent (inlined in pishi for interactive sessions; the job launcher for
pi-durable does the same) — the directory must be problem-free before the
first command. The guard ensures the project is a git work tree (the check
that prevents re-initializing an existing repo or nesting one inside a
parent repo). If the dir is already inside a work tree, the project is the
work tree root — always allowed, no init. Otherwise auto-init is guarded:

- **refuse rclone mounts** — a project on a network mount is a flaky
  container bind;
- **capped file count** — a streaming count capped at 10,000 (a constant
  in the script; worst case bounded — it finds file #10001 and exits).

The guard only gates *auto*-init: a manual `git init` makes it a work
tree, which is always allowed. On init, set a local identity
(`user.name`/`user.email`, default `pi-agent` / `agent@localhost`) so
agent commits have an author. A session started without the guard degrades
gracefully: the agent can `git init` itself in the pen (the project is
rw).

## The pen (the default tier)

The pen is the default tier of agent-shell. The harness starts the
configured shellPath as `agent-shell -c <command>` with cwd = the project;
the project is resolved from the cwd (realpath first), and user `!`/`!!`
commands use the same resolved shell — they land in the pen too. The
command runs as `bash -c <command>` inside the bwrap namespace — the
agent's exact command (pipes, redirects, all of it) is interpreted by the
shell inside the pen; the shell never re-parses it.

Policy (hardcoded):

- bind the project directory rw at its real path;
- mask `$HOME` and `/root` with fresh tmpfs, *before* the project bind
  (bwrap layers: the project bind lands last, so the project appears at its
  real absolute path while the rest of the home is invisible);
- everything else: read-only (the host as reference: system files, docs,
  data disks) — `--ro-bind / /` plus every real mount point found in
  `/proc/self/mountinfo` (data disks, etc.) bound ro at its real path.
  The mountinfo scan is load-bearing on this host: `/home` is a separate
  btrfs subvolume, so a bare `--ro-bind / /` gives the pen an *empty*
  /home (verified). Excluded from the ro bind list:
  - `/tmp` — replaced by a fresh writable `--tmpfs /tmp` (a separate tmpfs
    on this host; read-only would break every tool that needs temp space);
  - `/run*` — the podman, D-Bus, Wayland and ssh-agent sockets live in
    `/run/user/1000`; a "no net" pen that can reach them has a host
    control channel. Security, not just function;
  - pseudo-filesystems: sysfs, cgroup2, devpts, tracefs, securityfs, …
- `--unshare-user --unshare-pid --unshare-ipc --unshare-uts --unshare-cgroup
  --unshare-net` (fully isolated; no network in the pen);
- user: the caller's own uid — bwrap's unprivileged user namespace maps it
  into the namespace; no setuid binary anywhere in the system.

The pen is **stateless**: the project rw at its real path plus a fresh
`/tmp` per command, and nothing else persists. That is the point — the
pen is a view of the host, not an environment. Anything that needs state
or tooling is the container's job.

Output: the command's stdout/stderr and exit code, plus a one-line trailer
when stderr shows a pen-caused failure — matched on the stderr pattern
**regardless of exit code**, so a permission failure mid-chain (where a
later command succeeds and rc ends up 0) still gets flagged:

```
[pen] exit 1; read-only host (project rw) — writes outside the project require local or root
```

Mid-chain variant wording: "an earlier command in the chain hit a
permission error; later commands may not have run." The trailer teaches the
model the boundary instead of leaving it to discover raw EROFS errors.
Patterns: `Read-only file system`, `Permission denied`, `Operation not
permitted`, `Network is unreachable`, `Seccomp`, `AppArmor`, exit code 126.

Fail-closed: the command is one opaque argv element (no interpolation); a
mountinfo parse bug can only mangle a read-only bind (bwrap errors on a bad
source path and the command doesn't run); the only writable bind (the
project) never comes from mountinfo.

## The sandbox (the container)

- **When it exists**: only after provisioning (below). A `sandbox` command
  before provisioning fails with a clear error that names the flow.
- **Image**: built by `sandbox-provision` from the agent's Containerfile.
  The agent picks the base — there is no standard base; the `FROM` is line
  1 of the file the human reviews, visible by construction. The local image
  store is shared across projects, so a common base (node:22, python:3.12,
  …) is pulled once and reused. **Nothing is injected**: the image is
  exactly what the Containerfile says. The harness invokes commands via
  `/bin/sh` (the one shell that exists on every base); if the agent's work
  needs bash, that is a line in the Containerfile the human reviews.
- **Name**: container `agent-<hash>`, `hash = sha256(realpath(project
  path))[:12]` — one named container per project. `realpath` first: a
  symlinked path must not create a second container for the same project.
  Image `agent-<hash>` — the same name, one image per project, retagged on
  every build. The build always runs: podman's layer cache is
  content-aware (a COPY layer hashes the file's content), so a changed
  Containerfile or lockfile re-runs exactly the layers that depend on it,
  and an unchanged spec is all cache hits — the cache is the staleness
  control, and there is no spec hash to keep in sync with the build inputs.
- **Runs as**: the host user's own uid, via `--userns=keep-id` +
  `podman exec --user $(id -u)` — no named user, any base image. keep-id
  maps the host user's uid to itself inside the container, so files the
  agent creates in the project are owned by the host user — editable from
  the host, and git sees the same owner from both sides (no
  dubious-ownership).
- **Volumes**: the project at the **same absolute path** (rw); a
  per-project **home dir** (a host dir, owned by the host user, bound at
  `/home/agent` with `HOME` set) for tool caches (`~/.npm`, `~/.cache`,
  …) — any base image needs a writable `$HOME`, and the base may not
  provide one. Nothing else. Project dependencies (node_modules, .venv,
  …) live **in the project** — baked at provisioning, visible and rm-able
  from the host. The home dir is disposable cache, not state: the
  environment's source of truth is the Containerfile + lockfiles.
- **Network**: none (`--network=none`), ever.
- **Frozen, not drifting**: no runtime installs (no network), no drift. A
  new dependency is a Containerfile change, which is a re-provision, which
  is a new approval — the gate re-arms on every environment change by
  construction, and there is no slow accretion of unreviewed state.
- **Recovery**: the container is disposable; the image + Containerfile are
  the environment. The sandbox tier recreates a missing container from the
  existing image (same approved spec — no new approval); a missing image
  is a re-provision (a new approval).

## Provisioning (sandbox-provision, host-side, approved)

The agent's environment is declarative: a plain **Containerfile** in the
project (`.sandbox/Containerfile`), written by the agent, reviewed by the
human, built by `sandbox-provision`. No new manifest format — the
Containerfile is the ecosystem's declarative environment format (the same
shape as devcontainers), and the reviewer reads them daily.

Contract:

- `FROM` whatever the agent decides (line 1 of the review). **No
  injection, no detection**: the image is exactly what the file says. The
  harness invokes commands via `/bin/sh` — the one shell that exists on
  every base — so nothing about the harness depends on what the
  Containerfile installs.
- Toolchain lines: ordinary `RUN` steps (`pacman -S nodejs npm`, rustup,
  …) — baked into the image, run as root at build time, container-internal
  only.
- Dependency lines: ordinary `RUN` steps that bake the project's deps at
  `/deps` from the project's lockfiles: `COPY package-lock.json /deps/` +
  `RUN cd /deps && npm ci` (→ `/deps/node_modules`), `RUN python -m venv
  /deps/.venv && /deps/.venv/bin/pip install -r requirements.txt` (→
  `/deps/.venv`). Baking at `/deps` — not the project path — is what the
  mount semantics require: the runtime container bind-mounts the project at
  its real path, and a bind mount is opaque — content the image has at the
  mount point is hidden. Deps baked at the project path are invisible at
  runtime (shadowed by the host dir); `/deps` is outside the mount point,
  so it survives. The bridge is one symlink per baked dep dir, same name,
  in the project root (`node_modules → /deps/node_modules`, `.venv →
  /deps/.venv`) — created by the agent in the pen (the project is
  writable), versioned in git like the rest of the spec. The container
  resolves them through the project mount; on the host they dangle
  (accepted: the host never executes the deps). A real dep dir already in
  the project wins (the host dir is what the mount exposes; the symlink is
  not created). One accepted failure mode: a Containerfile that `COPY`s
  project files and `RUN`s an install at the project path builds fine and
  is silently shadowed at runtime; the runtime error (missing module) is
  clear, the fix is to move the install to `/deps` and add the symlink,
  and detecting that combination statically is the machinery this design
  avoids — it goes through the designed loop.
- Lockfiles: installs run from the project's lockfiles, so the approved
  spec names exact versions. If the project has no lockfile, the agent
  resolves and writes one into the project first — the spec is persistent
  and diffable.

Flow:

1. The agent writes/updates `.sandbox/Containerfile`.
2. The agent requests: `local --reason "node 22 + project deps for the
   build" sandbox-provision .sandbox/Containerfile`. The notification
   shows the exact command and the reason; the human reads the
   Containerfile in the project (a host file — the human has the host) and
   approves or denies.
3. `sandbox-provision` (host-side, as the user, rootless podman — no
   sudo): `podman build --net slirp4netns` of the file as-is (the file on
   disk is never modified; nothing is injected or removed) with the
   project as the build context (podman's default — no detection, no
   exceptions; `.containerignore` works if the agent wants to exclude
   `.git` and the like), tags the image `agent-<hash>`, and
   creates/recreates the container `agent-<hash>` (`--network=none`,
   project rw at the same path, home dir rw, keep-id). It prints the image
   tag and the container name.

Builder network: slirp4netns by default — outbound to registries only,
which is the builder's job. The mode does not make outbound safe (a
malicious install script can exfiltrate the build context through either
mode; the review is the control for that) — it removes what the job
doesn't need: the host's own TCP services (sshd, dev servers) and the LAN.
The unix sockets (podman, D-Bus) are unreachable either way — they are
filesystem objects, not network. The pen already draws this exact line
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
approvable within the request's lifetime, the build runs on approval. No
special path.

## Elevation: the gate

The gate's traffic is two classes: host writes (`touch ~/x`, `root
systemctl …`) and environment provisioning (`sandbox-provision …`). Same
machinery, same lifetime rules; the difference is what the human reviews —
a command line, or a command line plus the Containerfile it names.

### Model

An elevation request is a *named, human-resolvable* event, not a blocking
syscall.

- **hitl-gate** (user systemd service, session bus; linger keeps it up
  without a login): owns `org.agentsandbox.elevation`; holds pending
  requests in memory plus a bounded history (last 100); expires undecided
  requests after a TTL (10 min, swept on every method call and on a 30 s
  timer). Per-request state machine: `pending → approved | denied |
  cancelled`. It never runs agent commands. No policy file: /run/user/UID
  is 0700, so the session bus is the per-user boundary.
- **The local/root tiers of agent-shell** (in-process): register the
  request with the gate (session bus), block awaiting the `Resolved`
  signal — no timeout, that's the point — and watch the gate's bus name,
  failing fast if the gate dies. On approval the local tier runs the
  command directly as the user (cwd: the project) — **no pen, full access;
  the human approval is the only control** — and the root tier runs it via
  `SUDO_ASKPASS=elevated-askpass sudo -A bash -c <cmd>` (the human's
  password comes from askpass, never from the agent). Exit contract: `0`
  approved + command rc 0 · `N` approved + command rc N · `3` denied ·
  `4` cancelled / gate unavailable.
- **elevated** (the human's CLI): list pending requests, resolve
  (`approve` / `deny`) with a reason, show history. The phone-safe
  surface, and the pi extension's interface.
- **elevated-askpass** (standard askpass contract): sudo invokes it with
  the prompt on argv; it shows the prompt to the human (kdialog), prints
  the password to stdout, exit 0; cancel → non-zero. Never stores the
  password.

The notification shows the **exact command**, a prominent root marker when
the tier is root, and the **agent's reason**. Resolution can come from the
notification's action buttons or from the `elevated` CLI — both hit the
same D-Bus method. Headless (no notification daemon): the gate logs and
continues; the `elevated` CLI is the surface.

### Why TTL instead of caller-death cancellation

zbus 5's service interface does not expose the caller's unique bus name to
method implementations, so the gate cannot watch a specific caller for
`NameOwnerChanged`. Pending requests instead expire after the TTL
(decision `cancelled`); the `Resolved` signal unblocks the waiting shell.
The shell-side watch of the gate's bus name covers the other direction
(gate death fails the wait fast).

### Request lifetime: the caller owns the deadline

The unit of elevation is not the command, it's the command *at a point in
the agent's plan*. Once the agent has moved past that point, a late
approval would execute a command in a state the agent no longer assumes.
So a request must die with its caller:

- **pi-bolt (interactive)**: the tool call blocks in the shell. If the
  harness's tool timeout fires, the shell's process group is SIGKILLed;
  the D-Bus connection closes; the request expires (TTL). The stale
  notification becomes inert — its actions return "request no longer
  pending." If the command is still wanted, the agent re-issues. The cost
  of a timeout is one re-issue; the cost of a zombie approval is an
  unexpected side effect in a stale state.
- **pi-durable (background)**: the runtime spawns the elevation call as a
  job. The user can approve from the desktop or (someday) the phone within
  the request's lifetime. Killing the job kills the shell → the request
  expires, same rule as interactive.

There is no on-disk store, no id-hash machinery: the gate's in-memory
pending set is the whole state, and every pending request has a live
caller or a ticking TTL.

### D-Bus interface (org.agentsandbox.elevation, path /elevation, session bus)

- `Request(command: s, root: b, reason: s) -> id: s` — register; the gate
  records the command, the root flag, and the reason and returns a fresh
  id. No coalescing: every request is independent, even for identical
  commands.
- `Resolved(id: s, decision: s, reason: s)` — signal, emitted on resolve
  (including TTL expiry, decision `cancelled`). The shell awaits this;
  there is no timeout on the wait.
- `List() -> [(id, command, root, age, status)]` — pending + recent
  history; what `elevated list` shows.
- `Resolve(id: s, decision: s, reason: s)` — the only way to decide.
  Errors if the request is not pending.

### CLI surface

```
elevated list [--json]
elevated resolve <id> approve [--reason <text>]
elevated resolve <id> deny [--reason <text>]
elevated history [--json]
```

- `list --json` → JSON array:
  `[{"id":"…","command":"…","root":false,"age":12,"status":"pending"}]`
  (status: `pending` | `approved` | `denied` | `cancelled`)
- `elevated` exit 0 on success; 1 for unknown id / not pending

### Gate internals

- pending requests held in memory; a bounded history (last 100) for
  `elevated list` / `elevated history`;
- TTL sweep on every method call and on a 30 s timer; expired requests
  emit `Resolved` (decision `cancelled`);
- **Gate restart**: pending requests are in-memory, so a gate restart
  (update, reboot) drops them. Live shells notice the gate's bus name
  disappear and exit with a clear error ("elevation gate unavailable");
  systemd restarts the gate; the user re-issues. Persistence across
  restarts is a small future addition; not v1.

## Security notes

- **Network**: the agent's autonomous network surface is zero; the pen and
  the runtime container are network-less. The only networked component is
  the host-side builder during an approved provisioning: outbound-only by
  default (slirp4netns), build context copied not mounted, no host
  sockets. A malicious install script (the real supply-chain risk)
  executes in the build container with that surface; what is promoted is
  the image and the project's own dep dirs, both inspectable after the
  fact (`podman history`, layer diff; node_modules/.venv are plain files in
  the project). Exfiltration of project files is possible during a build —
  the controls are the review (the Containerfile + lockfiles are the spec)
  and the fact that the build is a one-shot, visible, host-side event, not
  a standing capability.
- **Self-approval**: the pen and the container have no session-bus socket
  (/run is masked), so they cannot reach the gate at all. The local/root
  tiers run unfenced and *do* have the bus — an approved command could
  technically call `Resolve`. The control is that every local/root command
  is shown to the human verbatim in the notification, so a self-approval
  attempt is itself a visible, deniable request. Hardening (caller
  identification for `Resolve`) is an open item.
- **What bwrap does NOT protect against**: a malicious agent that finds a
  world-writable file outside the project (a read-only bug in the host).
  The gate's unit hardening (NoNewPrivileges, ProtectSystem=strict,
  AF_UNIX only) limits the blast radius of a compromised gate to D-Bus
  access to its interface.
- **Extensions are trusted host code.** The pen and the container control
  the agent's execution, not the harness's extensions: any other extension
  loaded in the pi setup runs on the host with full access, and its
  subprocesses are not fenced.

## System prompt (global, user-managed)

The world description (the shell surface, the sandbox flow, the pen
trailer, git, results) lives in the user's global system prompt — the
`SYSTEM.md` in the pi agent directory (`~/.pi/agent`), loaded for every
session. The sandboxed pi is the user's pi (one settings, one session
history), so one global prompt covers all sessions; the install does not
touch it.

## Failure modes

| Failure | Behavior |
|---|---|
| Tool timeout (pi-bolt) | the shell's process group is SIGKILLed; the request expires (TTL); the stale notification's actions error; the agent re-issues if still needed |
| Job kill / session death (pi-durable) | the shell dies → same expiry rule |
| Gate crash / restart while pending | in-memory pending lost; live shells see the gate's bus name disappear and exit with a clear error; systemd restarts the gate; the user re-issues |
| Notification dismissed / action lost | `elevated` CLI path; re-issue re-notifies |
| sudo password wrong / askpass cancelled | command fails at the password prompt; failure captured and returned to the agent |
| Orphaned in-container process (tool timeout) | persists until container stop; sandboxed, acceptable |
| podman down | `sandbox` fails loudly; the pen is unaffected — no podman dependency |
| Burst of requests | one notification each; `elevated list` is the queue view |
| Provisioning denied | denial + reason returned to the agent; no image built; the agent adapts the Containerfile (a denied environment is not re-issued identical) |
| Provisioning build fails (registry down, bad step) | error returned to the agent; the agent fixes the Containerfile and re-requests — a fresh approval, and the human sees the changed file |
| Container lost (crash, manual stop) | the sandbox tier recreates it from the existing image (same approved spec, no new approval) |
| Image lost / project renamed | `sandbox` fails with the provisioning flow; re-provision from the (still-present) Containerfile — a new approval; old images/containers orphaned (gc: open question) |

## Verification

The invariants to verify end-to-end: pen semantics (ro writes, mid-chain
detection, trailer), the shell surface (grammar, all four tiers), the
provisioning round-trip (including the denied path), the frozen
environment, keep-id ownership, the elevation round-trip (local + root,
deny + cancel paths), statelessness/recovery, and gate restart. The Rust
crates carry unit tests (grammar, mountinfo parse, gate state machine,
interface contract on a private session bus); the install phase ships the
end-to-end verification script. Two invariants it cannot check headless:
pi-durable's background elevation and the phone surface (`elevated list` /
`resolve` from another terminal).

## Open questions

- **Image GC**: re-provisioning retags `agent-<hash>`, leaving the
  previous image dangling (`podman image prune` removes it); a renamed
  project dir orphans the container + image (new hash). A `gc` reconciling
  `agent-<hash>` images/containers against existing project paths; not v1.
- **TTL vs. background jobs**: the 10-minute TTL bounds interactive waits;
  pi-durable's "approve later" needs either a longer TTL or a re-issue.
  Open.
- **Self-approval hardening**: caller identification for `Resolve` (the
  notification-visibility control is v1). Open.
- **Notification enrichment for provisioning (v2)**: the `reason` field
  carries the purpose; the Containerfile is the review. If the
  notification gets noisy, the reason carries the Containerfile's path (it
already does) and the human opens it.
