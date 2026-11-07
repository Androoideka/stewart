# agent-sandbox

The sandboxing + host-elevation layer for the agent on this host (CachyOS,
KDE Plasma, rootless podman), per [DESIGN.md](DESIGN.md). The Rust
workspace: `agent-shell` (the shell), `hitl-gate` (the gate + human CLI +
askpass), `elevation-protocol` (the wire contract).

## The shell surface

One tool — the harness's `bash`, with `shellPath` → `agent-shell`. The
privilege tier is an optional command prefix:

| Command | Tier | Control |
|---|---|---|
| `<cmd>` (bare) | **pen**: host read-only reference (system files, docs, data disks), project rw at its real path, no network, `$HOME`/`/root` masked | the pen (no approval) |
| `sandbox <cmd>` | the project's container: approved toolchain, no network, frozen environment | the container's isolation + the approved image |
| `local [--reason <text>] [--] <cmd>` | the host, current user, unfenced | the human (the gate) |
| `root [--reason <text>] [--] <cmd>` | the host, root, via sudo + askpass | the human (the gate) + the local sudo prompt |

There is no other channel to the host or the container: the agent's
autonomous network surface is zero. Toolchains and project deps live in
the container's image and in the project's own dirs (node_modules, .venv),
baked in at **provisioning** — an approved, human-reviewed event.

## The provisioning flow

The container does not exist until you provision it, and it changes only
through this flow:

1. The agent writes `.sandbox/Containerfile` in the project: `FROM`
   whatever base fits the work (line 1 of the review), toolchains as `RUN`
   lines via the base's package manager, project deps baked at `/deps`
   from the project's lockfiles.
2. The agent links the baked dep dirs into the project (one symlink per
   dep dir, same name, project root — `ln -s /deps/node_modules
   node_modules`).
3. The agent requests: `local --reason "…" sandbox-provision
   .sandbox/Containerfile`. You read the Containerfile and decide —
   desktop notification or the `elevated` CLI.
4. On approval, `sandbox-provision` (host-side, rootless podman, no sudo)
   builds the image — your Containerfile as-is, nothing injected — and
   creates the runtime container `agent-<hash>` (`--network=none`, project
   rw at its real path, keep-id).

The runtime container has **no network** and the environment is
**frozen**: `npm install` / `pip install` fail inside it. A new dependency
is a Containerfile change + re-provision. The container is disposable — if
it dies, the sandbox tier recreates it from the image (same approved spec,
no new approval); if the image is gone, the flow starts over (a new
approval).

## Install

The install phase (PLAN.md, phase 5) ships `install.sh` / `uninstall.sh` /
`verify.sh` for the four binaries + `hitl-gate.service`. Requirements:
CachyOS/Arch x86-64, a desktop session (notifications for elevation),
podman, bubblewrap, slirp4netns, git, sudo, kdialog, dbus.

The sandboxed pi **is your pi**: one agent directory (`~/.pi/agent`), one
session history, one model registry. `pishi` runs the project guard in the
cwd, then execs pi-bolt (or `pi`).

## Troubleshooting

- **`[pen] exit N; read-only host …`** after a bare command — the pen
  worked; the command tried to write outside the project. Re-run that
  segment under `local` (or `root`) with a reason.
- **`sandbox: no container or image for this project`** — not provisioned
  (or the image was deleted). Follow the flow above.
- **`npm install` / `pip install` fail inside the sandbox** — by design
  (no network, frozen environment). Bake the dep into `/deps` in the
  Containerfile (and link it into the project) and re-provision.
- **A local/root call returns rc 4** — the gate service is down
  (`systemctl --user status hitl-gate`); the request was not executed.
- **A local/root call returns rc 3** — the human denied it; the command
  did not run. The reason (if any) comes back in the output.
- **Pen mounts look wrong** — `AGENT_SANDBOX_DEBUG_LOG=/tmp/pen.log` and
  run the command; the exact bwrap argv is appended to the log.
- **Re-provisioning leaves the previous image dangling** — expected;
  `podman image prune` removes it.
