# Stewart

Named after Patrick Stewart — a steward looks after what isn't his, and so
does this.

The sandboxing + host-elevation layer for the agent on this host (CachyOS,
KDE Plasma, rootless podman). One Rust workspace, three crates:

- **agent-shell** — the shell: tier router + pen + sandbox + elevation, all in-process
- **hitl-gate** — the approval gate: daemon + `hitl` CLI
- **elevation-protocol** — the shared D-Bus contract

## The shell surface

One tool — the harness's `bash`, with `shellPath` → `agent-shell`
(`agent-shell -c <command>`, cwd = the project). The privilege tier is an
optional command prefix:

| Command | Tier | Control |
|---|---|---|
| `<cmd>` (bare) | **pen**: host read-only reference, project rw at its real path, no network, `$HOME`/`/root` masked | the pen (no approval) |
| `sandbox <cmd>` | the project's container: approved toolchain, no network, frozen | the container's isolation + the approved image |
| `local [--reason <text>] [--] <cmd>` | the host, current user, unfenced | the human (the gate) |
| `root [--reason <text>] [--] <cmd>` | the host, root, via sudo + askpass | the human (the gate) + the local sudo prompt |

Only `local`/`root` parse options (`--reason`, `--`); any other option is
a grammar error — the tier is the privilege. In the pen and sandbox tiers
everything is opaque. The standard host file tools are not active
(`defaultTools: ["bash"]`): every byte the agent touches goes through the
shell.

## The pen

bwrap, fully unshared (user/pid/ipc/uts/cgroup/net), the caller's own uid:

- the project rw at its real path (binds last);
- `$HOME` and `/root` masked with fresh tmpfs;
- everything else read-only: `--ro-bind / /` plus every real mount point
  from `/proc/self/mountinfo` (the scan is load-bearing on this host:
  `/home` is a separate btrfs subvolume);
- `/tmp` a fresh writable tmpfs; `/run*` and network-backed FUSE mounts
  masked; file mount points `--remount-ro`.

On a pen-caused failure (matched on stderr patterns, regardless of exit
code) the shell appends a trailer that teaches the boundary:

    [pen] exit 1; read-only host (project rw) — writes outside the project require local or root

Debug: `STEWART_DEBUG_LOG=<file>` appends the exact bwrap/podman argv.

## The sandbox (the container)

One container per project: `stewart-<sha256(realpath(project))[:12]>`,
`--network=none`, the project rw at the same path, a per-project home dir
at `/home/agent`, `--userns=keep-id` + `exec --user $(id -u)`. The image
is built from the project's `.sandbox/Containerfile` — nothing injected;
commands run via `/bin/sh`.

Provisioning flow (the only way the environment changes):

1. The agent writes `.sandbox/Containerfile` (`FROM` + toolchain `RUN`
   lines + project deps baked at `/deps` from the lockfiles).
2. The agent links the baked dep dirs into the project (`ln -s
   /deps/node_modules node_modules`).
3. The agent requests: `local --reason "…" sandbox-provision
   .sandbox/Containerfile`. The human reads the Containerfile and decides
   (desktop notification or the `hitl` CLI).
4. On approval, `sandbox-provision` builds the image (`podman build --net
   slirp4netns`, the file as-is) and creates the container.

Frozen: no runtime installs (no network). A new dependency is a
Containerfile change + re-provision. The container is disposable — a
missing container is recreated from the image (no new approval); a missing
image is a re-provision.

## The gate

`hitl-gate` is a user systemd service on the session bus
(`org.hitl.elevation`, path `/elevation` ; the names live in the protocol crate). It is a consent layer, not an enforcement layer:
it registers a described action, shows it to the human, records the
decision, and never runs anything. The binding between what was described
and what happens is the caller's responsibility — for agent-shell it is
structural (the approved command string is executed verbatim).

The interface (in the protocol crate):

    Request(summary, detail) -> id     summary: one-liner for the human
                                       detail:  full text of the request
    List() -> entries                  id, summary, age, status
    Resolve(id, approve|deny, reason)
    Resolved(id, decision, reason)     signal

The caller composes the message — agent-shell: summary = the --reason if
given, else the command truncated; detail = the full command. How a
request is presented (notification title, body, urgency, timeout) is the
gate's policy, not the caller's.

A request lives exactly as long as its caller: the gate records the
caller's unique bus name at `Request` and watches the broker's
`NameOwnerChanged` signal — when the caller disconnects (agent killed,
harness timeout), the request is dropped as `cancelled`; while the caller
waits, it waits. The gate never times requests out. It holds pending
requests in memory + a bounded history (100). The session bus is the
per-user boundary (/run/user/UID is 0700); no policy file.

The local/root tiers of agent-shell register the request, block on the
`Resolved` signal (no timeout), and watch the gate's bus name. On approval
the local tier runs the command as the user (no pen — the approval is the
control); the root tier runs it via `SUDO_ASKPASS=sudo-askpass sudo -A`
(kdialog prompt; the password never touches the shell). Two prompts by
design: the gate asks "is this action OK?", sudo asks "prove you are the
admin" — consent and authentication are separate decisions. Exit contract:
`0`/`N` approved · `3` denied · `4` cancelled / gate unavailable.

An approved command can do anything a user (or root) command can —
including resolving another request over the bus. That is by design: the
human approved the exact command, so approving a request from an approved
command is what was approved.

The human's surface:

    hitl list [--json]
    hitl show <id>
    hitl approve <id> [--reason <text>]
    hitl deny <id> [--reason <text>]

Resolution can come from the notification's action buttons or the CLI —
same D-Bus method. Headless: the gate logs and continues; the CLI is the
surface.

## Project guard

`pishi` runs the guard in the cwd before exec'ing pi: the project must be
a git work tree (auto-init is guarded: refuse rclone mounts, capped file
count 10,000); on init a local identity is set.

## Layout

    Cargo.toml           workspace
    elevation-protocol/  the D-Bus contract + client
    agent-shell/         the shell (router, pen, sandbox, elevation, sudo-askpass)
    hitl-gate/           the gate (daemon, hitl CLI)
    systemd/             hitl-gate.service (user unit)
    pi/                  pi settings (shellPath → agent-shell)
    bin/                 pishi (launcher), sandbox-provision (host-side)

Binaries (→ ~/.local/bin): agent-shell, hitl-gate, hitl, sudo-askpass.

## Security notes

- The agent's autonomous network surface is zero; the only networked
  moment is the approved host-side image build (outbound-only by default).
- The pen and the container have no session-bus socket (/run is masked) —
  they cannot reach the gate at all.
- What bwrap does not protect against: a world-writable file outside the
  project (a read-only bug in the host).
- Extensions are trusted host code: the pen and the container control the
  agent's execution, not the harness's extensions.

## Install

No installer: the release artifacts come from GitHub Actions (tag push),
and this section is the whole install. Every line is one you read and
typed; nothing is piped to a shell.

    TAG=v0.1.0   # the tag you are installing
    BASE=https://github.com/<owner>/stewart/releases/download/$TAG
    curl -fLO "$BASE/stewart-$TAG-x86_64-linux.tar.gz"
    curl -fLO "$BASE/SHA256SUMS"
    sha256sum -c SHA256SUMS
    tar xzf "stewart-$TAG-x86_64-linux.tar.gz"
    install -Dm755 stewart/bin/* "$HOME/.local/bin/"
    install -Dm644 stewart/systemd/hitl-gate.service \
        "$HOME/.config/systemd/user/hitl-gate.service"
    systemctl --user daemon-reload
    systemctl --user enable --now hitl-gate

The pi contract (the settings.json where pi runs):

    { "shellPath": "~/.local/bin/agent-shell", "defaultTools": ["bash"] }

Verify — each must pass; together they are the install's exit condition:

    systemctl --user is-active hitl-gate             # active
    busctl --user list | grep org.hitl.elevation     # owned by the gate
    agent-shell -c 'ls'                              # pen round-trip (from a project)

Uninstall: `systemctl --user disable --now hitl-gate`, then remove the
unit and the four binaries. Sandbox containers are per-project
(`stewart-<hash>`); when a project is deleted, `podman rm -f
stewart-<hash>` and `podman image prune -f`.

## Status

- [x] workspace + protocol + grammar + pen (E2E in the dev container)
- [x] hitl-gate (daemon, CLI; E2E on a private session bus)
- [x] sandbox + local/root tiers in agent-shell (E2E on a private session bus)
- [x] install + verify (release workflow + this section; no installer in the repo)
- [ ] sandbox tier E2E on the host (no podman in the dev container)
- [ ] future pi extension: TUI for hitl requests (the shell is wired via settings.json)

Open: pi-durable "approve later" (async tool results — a harness feature),
image GC for deleted projects (manual prune; live projects prune on
provision), confidential dirs (hardcoded `$HOME`/`/root` in v1; config
later).

## Requirements

CachyOS/Arch x86-64, a desktop session (notifications), podman,
bubblewrap, slirp4netns, git, sudo, kdialog, dbus.
