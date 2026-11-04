# agent-sandbox

Provisioning repo for the agent sandbox + host-elevation layer, per
[DESIGN.md](DESIGN.md). Zero-build: scripts come from this repo; the gate
binaries and pi-bolt come from their latest releases, checksum-verified
against the release's SHA256SUMS (pi-bolt: release-signed as well).

**Tool surface** (what pi sees) — three tools, all paths to a shell:

| Tool | What it is | Where it runs | Control |
|---|---|---|---|
| `bash` (built-in, via `shellPath`) | the **fenced host shell**: host read-only reference (system files, docs, data disks), project rw at its real path, no network, `$HOME` masked | the host, inside a bwrap fence | the fence (no approval) |
| `sandbox` (extension) | the **project's container**: the approved toolchain, no network, frozen environment | the project's container, via podman exec | the container's isolation + the approved image |
| `elevated-bash` (extension) | the host with **full access** (optional `sudo`) | the host, as the user | the human (the gate) |

There is no `fetch` and no reserved words: the agent's autonomous network
surface is zero. Toolchains and project deps live in the container's image
and in the project's own dirs (node_modules, .venv), baked in at
**provisioning** — an approved, human-reviewed event.

## How the environment works

The container does not exist until you provision it, and it changes only
through the provisioning flow:

1. The agent writes `.sandbox/Containerfile` in the project: `FROM`
   whatever base fits the work (line 1 of the review), toolchains as `RUN`
   lines via the base's package manager, project deps as `RUN @install`
   lines that install from the project's lockfiles.
2. The agent lints it in the fence: `sandbox-provision --check
   .sandbox/Containerfile` — pure text processing (no network, no podman,
   no writes); prints the summary (base, step count, the @install lines)
   and flags steps that fetch from the network.
3. The agent requests elevation: `elevated-bash { command: "sandbox-provision
   .sandbox/Containerfile", reason: "…" }`. You read the Containerfile and
   decide — desktop notification or the `elevated` CLI.
4. On approval, `sandbox-provision` (host-side, rootless podman, no sudo):
   - **builds the image** — your Containerfile + a fixed support layer that
     guarantees bash (inserted after the last `FROM`, `@install` lines
     removed; the file on disk is never modified), `--net slirp4netns`, the
     project as build context (`.containerignore` works), tagged
     `agent-<hash>:<spechash>`;
   - **runs the `@install` lines** in a throwaway networked container
     (project rw, the host user's uid) — this is where node_modules/.venv
     land, in the project, host-owned;
   - **creates the runtime container** `agent-<hash>` (`--network=none`,
     project rw at its real path, keep-id).

`<hash>` = sha256 of the project's real path (first 12 hex); `<spechash>` =
sha256 of the Containerfile + the standard lockfiles (if present) + the
provisioner version (first 12 hex).

The runtime container has **no network** and the environment is **frozen**:
`npm install` / `pip install` fail inside it. A new dependency is a
Containerfile change + re-provision. The container is disposable — if it
dies, `sandbox-runner` recreates it from the image (same approved spec, no
new approval); if the image is gone, the flow starts over (a new approval).

## Prerequisites

- CachyOS/Arch x86-64, a desktop session (notifications for elevation)
- rootless podman (checked; installed if missing)
- `install.sh` checks and installs if missing: `podman`, `bubblewrap`,
  `slirp4netns`, `git`, `sudo`, `python`, `dbus`, `curl`

## Install / verify / uninstall

```sh
git clone <this repo> agent-sandbox
cd agent-sandbox
./install.sh        # idempotent; every step is check-then-act
./verify.sh         # asserts the invariants (DESIGN.md checklist)
./uninstall.sh      # surgical removal (settings keys only if they match)
```

`install.sh` needs nothing compiled. It does, in order: prerequisites →
rootless `registries.conf` (if absent) → scripts (`agent-ensure`,
`agent-shell`, `fence-runner`, `sandbox-runner` → `~/.local/bin`;
`sandbox-provision` → `/usr/local/bin`, so the fence sees it for `--check`)
+ the extension → the gate (latest-release binaries + system user + systemd
unit + D-Bus policy) → pi-bolt (the **latest release**, see Trust steps) →
the three settings keys (surgical merge into the **agent directory** — your
main `~/.pi/agent` by default) → the `pi-sandbox` launcher.

The sandboxed pi **is your pi**: it uses your main agent directory
(`~/.pi/agent`) — one `settings.json`, one session history, one model
registry, no duplicated setup. install.sh adds the three contract keys to
your `settings.json` (surgical, file-level backup on change); everything
else that is yours — packages, theme, provider config — is untouched.
`pi-sandbox` just sets `PI_CODING_AGENT_DIR` to that dir and execs pi-bolt.

**Your system prompt is yours too**: `prompts/SYSTEM.md` is reference
content for the world description (the three tools, the sandbox flow, the
fence trailer, git, results). Merge it into your global `SYSTEM.md`
(`~/.pi/agent/SYSTEM.md`) however you like — install.sh does not touch it.

## Running the sandboxed pi

```sh
pi-sandbox            # launches pi-bolt (installed by install.sh) with the
                      # sandbox's agent dir (your main ~/.pi/agent by default);
                      # cd into a project first
```

pi-bolt is the AOT-compiled pi — one native executable, no node needed on
the host. The host pi-bolt talks to the same rootless podman and the same
project directories; nothing else is shared with other pi installs.
A plain `pi` (node) also works if you prefer it — `pi-sandbox` uses
pi-bolt when present, otherwise `pi`.

## Layout

```
DESIGN.md                 the design (canonical)
bin/agent-ensure          one-shot project guard (session start: git work tree,
                          rclone refuse, file-count cap)
bin/agent-shell           shellPath wrapper (bash tool → fence; pure passthrough)
bin/fence-runner          the bwrap fence (the bash tool)
bin/sandbox-runner        the sandbox tool's runner (podman exec; recovery)
bin/sandbox-provision     Containerfile lint (--check) + approved build +
                          @install + container creation
extension/index.ts        the pi extension: sandbox + elevated-bash
systemd/                  the gate's unit file
dbus/                     the system-bus policy (only the human user resolves)
pi/settings.json          the settings contract (3 keys)
prompts/SYSTEM.md         reference content for your global system prompt
                          (user-managed, not installed)
install.sh / uninstall.sh / verify.sh
```

Installed to: `~/.local/bin/` (scripts + `pi-sandbox` + waiter/askpass/elevated
+ the `pi-bolt` link), `/usr/local/bin/` (`sandbox-provision` +
`elevation-gate`), `~/.local/share/agent-sandbox/` (extension),
`~/.pi/agent/` (your main agent dir — install.sh adds the three contract
keys to its settings.json), `~/.cache/agent-sandbox/<hash>/home/`
(per-project container home: tool caches, disposable), `~/.pi-bolt/`
(pi-bolt, from its own release installer),
`/etc/systemd/system/` + `/usr/share/dbus-1/system.d/` (gate, as root).

## Trust steps

Neither external component is pinned by version — both come from their
**latest release**, checksum-verified against the release's `SHA256SUMS`.

The gate: `install.sh` names its GitHub repo in the config section
(`AGENT_SANDBOX_GATE_REPO`, unset until the Rust repo exists); install.sh
then takes its latest release automatically — the artifact
`agent-elevation-gate-<tag>-x86_64-gnu.tar.gz` plus `SHA256SUMS`, checked
before install. Until the repo exists, that step is skipped with a notice
(bash and sandbox work; elevated-bash does not). The gate release must ship
four binaries: `elevation-gate`, `elevation-waiter`, `elevated-askpass`,
`elevated`. Once its releases carry a signature, the gate gets the same
signature check pi-bolt has.

pi-bolt is deliberately **not** pinned — install.sh always takes the latest
release from `opensec-git/Pi-Bolt`. Trust comes from the release's own
signing instead: the release's `install.sh` (fetched and checksum-verified
against the release's `SHA256SUMS` before it runs) verifies the binary's
SHA-256 and the release's Ed25519 signature; a signature that does not
verify stops the install. Re-running install.sh upgrades pi-bolt to the
then-latest release (the upstream installer handles upgrades + rollback).

## Gate binary contract

This repo defines the CLI surface the Rust repo (agent-elevation-gate)
must implement. `verify.sh` tests exactly this.

**`elevation-waiter`** (one per elevated-bash call, runs as the user):

```
elevation-waiter --command <cmd> --reason <reason> [--sudo] [--cwd <dir>]
```

- registers the request via `org.pi.bolt.elevation.Request` on the **system
  bus** (command, sudo flag, reason)
- emits a desktop notification on the **session bus** (NotificationDaemon2):
  the exact command, a "will run with sudo" line if flagged, the reason,
  Approve/Deny actions that call `org.pi.bolt.elevation.Resolve`. If there
  is no session bus or notification daemon: print the notification text to
  stderr and continue (headless-friendly)
- blocks on the `Resolved` signal (**no timeout** — the human decides when)
- if the gate's bus name disappears: exit 4, "elevation gate unavailable"
- on approval: run `bash -c <cmd>` with cwd as the user; with `--sudo`:
  `SUDO_ASKPASS=<…>/elevated-askpass sudo -A bash -c <cmd>`
- output: the command's output, then a final line `[elevated] exit N`
  (approved) or `DENIED: <reason>` (denied)
- exit codes: `0` approved + command rc 0 · `N` approved + command rc N ·
  `3` denied · `4` cancelled / gate unavailable

**`elevated`** (the human's CLI, system bus):

```
elevated list [--json]
elevated resolve <id> approve [--reason <text>]
elevated resolve <id> deny [--reason <text>]
elevated history [--json]
```

- `list --json` → JSON array:
  `[{"id":"…","command":"…","sudo":false,"age":12,"status":"pending"}]`
  (status: `pending` | `approved` | `denied` | `cancelled`)
- exit 0 on success; 1 for unknown id / not pending

**`elevation-gate`** (systemd service, runs as user `elevation-gate`):
no arguments; owns `org.pi.bolt.elevation` on the system bus; keeps pending
requests + a bounded history (50) in memory; cancels a request when its
waiter's bus name disappears (the caller owns the request's lifetime).

**`elevated-askpass`** (standard askpass contract): sudo invokes it with the
prompt on argv; it shows the prompt to the human (notification or Secret
Service — the Rust repo's choice), prints the password to stdout, exit 0;
cancel → non-zero. Never stores the password.

## Settings contract

`install.sh` owns exactly three keys in the agent directory (your main
`~/.pi/agent/settings.json` by default; every other key untouched,
file-level backup on change):

```json
{
  "shellPath": "~/.local/bin/agent-shell",
  "defaultTools": ["bash"],
  "extensions": ["~/.local/share/agent-sandbox/extension"]
}
```

`defaultTools: ["bash"]` is what makes the standard host file tools
inactive — the agent reaches the host only through the three tools above.

## Environment knobs

| Variable | Default | Meaning |
|---|---|---|
| `AGENT_SANDBOX_HOME_ROOT` | `~/.cache/agent-sandbox` | per-project container home root (tool caches; disposable) |
| `AGENT_SANDBOX_RUNNER` | `~/.local/bin/sandbox-runner` | the extension's sandbox runner |
| `AGENT_SANDBOX_WAITER` | `~/.local/bin/elevation-waiter` | the extension's gate waiter |
| `AGENT_SANDBOX_FENCE_RUNNER` | `~/.local/bin/fence-runner` | (verify.sh) the fence runner |
| `AGENT_SANDBOX_AGENT_SHELL` | `~/.local/bin/agent-shell` | (verify.sh) the shellPath wrapper |
| `AGENT_SANDBOX_PROVISION` | `/usr/local/bin/sandbox-provision` | (verify.sh) the provisioner |
| `AGENT_SANDBOX_DEBUG_LOG` | unset | fence-runner appends its full bwrap argv here |
| `AGENT_SANDBOX_GATE_REPO` | unset | the gate's GitHub repo (the Rust repo, once it exists); install.sh takes its latest release |

## Troubleshooting

- **`[sandbox] exit N; read-only host …`** after a `bash` command —
  the fence worked; the command tried to write outside the project. Re-run
  that segment via `elevated-bash` with a reason.
- **`sandbox: no container or image for this project`** — the sandbox is
  not provisioned (or the image was deleted). Follow the flow: write
  `.sandbox/Containerfile`, `--check`, request elevation.
- **`npm install` / `pip install` fail inside the sandbox** — by design
  (no network, frozen environment). Add a `RUN @install` line to the
  Containerfile and re-provision.
- **`elevated-bash` returns rc 4** — the gate service is down (check
  `systemctl status elevation-gate`); the request was not executed.
- **fence mounts look wrong** — `AGENT_SANDBOX_DEBUG_LOG=/tmp/fence.log`
  and run the `bash` command; the exact bwrap argv is appended to the log.
- **re-provisioning leaves old `spechash` images behind** — expected;
  image GC is not v1 (DESIGN.md "Open questions").
