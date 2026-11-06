# agent-sandbox

> **STALE — tool surface (superseded):** the "Tool surface" table and the `elevated-bash` references below describe the previous three-tool design. The current design is ONE shell with sudo-style tier prefixes (bare = fence, `sandbox`, `user`, `sudo`) — see PLAN.md.

Provisioning repo for the agent sandbox + host-elevation layer, per
[DESIGN.md](DESIGN.md). Zero-build: the scripts come from this repo; the
gate binaries and pi-bolt come from their latest releases, checksum-verified
(pi-bolt: release-signed as well).

## Tool surface

Three tools, all paths to a shell:

| Tool | What it is | Where it runs | Control |
|---|---|---|---|
| `bash` (built-in, via `shellPath`) | the **fenced host shell**: host read-only reference (system files, docs, data disks), project rw at its real path, no network, `$HOME` masked | the host, inside a bwrap fence | the fence (no approval) |
| `sandbox` (extension) | the **project's container**: the approved toolchain, no network, frozen environment | the project's container, via podman exec | the container's isolation + the approved image |
| `elevated-bash` (extension) | the host with **full access** (optional `sudo`) | the host, as the user | the human (the gate) |

There is no `fetch` and no reserved words: the agent's autonomous network
surface is zero. Toolchains and project deps live in the container's image
and in the project's own dirs (node_modules, .venv), baked in at
**provisioning** — an approved, human-reviewed event.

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
3. The agent requests elevation: `elevated-bash { command: "sandbox-provision
   .sandbox/Containerfile", reason: "…" }`. You read the Containerfile and
   decide — desktop notification or the `elevated` CLI.
4. On approval, `sandbox-provision` (host-side, rootless podman, no sudo)
   builds the image — your Containerfile as-is, nothing injected — and
   creates the runtime container `agent-<hash>` (`--network=none`, project
   rw at its real path, keep-id).

The runtime container has **no network** and the environment is **frozen**:
`npm install` / `pip install` fail inside it. A new dependency is a
Containerfile change + re-provision. The container is disposable — if it
dies, `sandbox-runner` recreates it from the image (same approved spec, no
new approval); if the image is gone, the flow starts over (a new approval).

## Install / verify / uninstall

```sh
git clone <this repo> agent-sandbox
cd agent-sandbox
./install.sh        # idempotent; every step is check-then-act
./verify.sh         # asserts the invariants
./uninstall.sh      # removes what install installed
```

Requirements: CachyOS/Arch x86-64, a desktop session (notifications for
elevation). install.sh checks and installs missing packages (podman,
bubblewrap, slirp4netns, git, sudo, jq, dbus, curl).

The sandboxed pi **is your pi**: one agent directory (`~/.pi/agent`), one
session history, one model registry. install.sh writes that directory's
`settings.json` from scratch — the three contract keys
(`pi/settings.json`) and nothing else; an existing file is overwritten —
and installs the extension into the directory's `extensions/` (pi's
standard layout). `pishi` runs the project guard in the cwd, then execs
pi-bolt (or `pi`).

## Trust steps

Neither external component is pinned by version — both come from their
**latest release**, checksum-verified against the release's `SHA256SUMS`.

- **The gate**: install.sh names its GitHub repo (`AGENT_SANDBOX_GATE_REPO`,
  unset until the Rust repo exists — that step is skipped with a notice
  until then; bash and sandbox work, elevated-bash does not). It takes the
  latest release — the artifact + `SHA256SUMS`, checked before install.
  The release must ship four binaries: `elevation-gate`,
  `elevation-waiter`, `elevated-askpass`, `elevated`.
- **pi-bolt**: always the latest release from `opensec-git/Pi-Bolt`. Trust
  comes from the release's own signing: the release's `install.sh` (fetched
  and checksum-verified before it runs) verifies the binary's SHA-256 and
  the release's Ed25519 signature; a signature that does not verify stops
  the install. Re-running install.sh upgrades pi-bolt to the then-latest
  release.

## Troubleshooting

- **`[sandbox] exit N; read-only host …`** after a `bash` command — the
  fence worked; the command tried to write outside the project. Re-run that
  segment via `elevated-bash` with a reason.
- **`sandbox: no container or image for this project`** — not provisioned
  (or the image was deleted). Follow the flow above.
- **`npm install` / `pip install` fail inside the sandbox** — by design
  (no network, frozen environment). Bake the dep into `/deps` in the
  Containerfile (and link it into the project) and re-provision.
- **`elevated-bash` returns rc 4** — the gate service is down (`systemctl
  --user status elevation-gate`); the request was not executed.
- **fence mounts look wrong** — `AGENT_SANDBOX_DEBUG_LOG=/tmp/fence.log`
  and run the `bash` command; the exact bwrap argv is appended to the log.
- **re-provisioning leaves the previous image dangling** — expected;
  `podman image prune` removes it.
