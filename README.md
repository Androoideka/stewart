# agent-sandbox

Provisioning repo for the agent sandbox + host-elevation layer, per
[DESIGN.md](DESIGN.md). Zero-build: scripts come from this repo; the gate
binaries and pi-bolt are pinned prebuilt downloads.

**Tool surface** (what pi sees):

| Tool | What it is | Network | Host writes |
|---|---|---|---|
| `bash` (built-in, via `shellPath`) | the project's **container** (persistent, stateful) | no | no (container) |
| `host-bash` (extension) | the **host, read-only** outside the project, via a bubblewrap fence | no | project only |
| `elevated-bash` (extension) | the host with **full access**, human-approved via `org.pi.bolt.elevation` | yes | yes |

`fetch <pkg> …` (a reserved first word of `host-bash`) installs Arch
packages into the container — the only command that reaches the network.

## Prerequisites

- CachyOS/Arch x86-64, a desktop session (notifications for elevation)
- rootless podman (checked; installed if missing)
- `install.sh` checks and installs if missing: `podman`, `bubblewrap`,
  `git`, `sudo`, `python`, `dbus`, `curl`

## Install / verify / uninstall

```sh
git clone <this repo> agent-sandbox
cd agent-sandbox
./install.sh        # idempotent; every step is check-then-act
./verify.sh         # asserts the invariants (DESIGN.md checklist)
./uninstall.sh      # surgical removal (settings keys only if they match)
```

`install.sh` needs nothing compiled. It does, in order: prerequisites →
rootless `registries.conf` (if absent) → the digest-pinned container image
(rebuilt only when the Dockerfile changes) → scripts + assets → the gate
(pinned binaries + system user + systemd unit + D-Bus policy) → pi-bolt →
the three settings keys (surgical merge into the sandbox's **agent
directory**, `~/.pi/agent-sandbox/settings.json` by default) → the
`pi-sandbox` launcher.

The sandboxed pi runs in its own agent directory (`PI_CODING_AGENT_DIR`),
isolated from any other pi on the machine — a different `settings.json`,
sessions, and auth. To adopt the shared `~/.pi/agent` instead (e.g. if you
are migrating an existing pi over to the sandbox), run install.sh with
`AGENT_SANDBOX_AGENT_DIR="$HOME/.pi/agent"`.

## Running the sandboxed pi

```sh
pi-sandbox            # launches pi (or pi-bolt, once installed) with the
                      # sandbox agent directory; cd into a project first
```

The host needs a `pi` or `pi-bolt` on PATH (the existing distrobox pi works
fine from the host side only if its binary is reachable — the normal setup
is a host install: `npm i -g @earendil-works/pi-coding-agent`, which needs
node on the host). The host pi talks to the same rootless podman and the
same project directories; nothing else is shared with other pi installs.

## Layout

```
container/Dockerfile    the digest-pinned archlinux base image (tools only)
bin/agent-shell         the shellPath wrapper (bash tool → container)
bin/ensure-container    idempotent per-project container + VCS + cache setup
bin/fence-runner        the host-bash fence (bwrap argv, fetch routing, trailer)
bin/fetch-runner        the networked download → offline install
extension/index.ts      the pi extension: host-bash + elevated-bash
systemd/                the gate's unit file
dbus/                   the system-bus policy (only the human user resolves)
pi/settings.json        the settings contract (3 keys)
prompts/AGENTS.md       the agent's "your world" brief (copied per project)
install.sh / uninstall.sh / verify.sh
```

Installed to: `~/.local/bin/` (scripts + `pi-sandbox` + waiter/askpass/elevated/pi-bolt),
`~/.local/share/agent-sandbox/` (extension + prompts),
`~/.pi/agent-sandbox/` (the sandbox's agent dir: settings, sessions, auth),
`~/.cache/agent-sandbox/<hash>/pkgs/` (per-project package cache),
`/usr/local/bin/elevation-gate` + `/etc/systemd/system/` +
`/usr/share/dbus-1/system.d/` (gate, as root).

## PINS

`install.sh`'s PINS block names the two external components (repo + tag);
each is fetched as `<name>-<tag>-x86_64-gnu.tar.gz` plus `SHA256SUMS` from
the GitHub release and checksum-verified before install. Until the pins are
set, those steps are skipped with a notice (host-bash works; elevated-bash
does not). The gate release must ship four binaries: `elevation-gate`,
`elevation-waiter`, `elevated-askpass`, `elevated`.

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

`install.sh` owns exactly three keys in the sandbox's agent directory
(`~/.pi/agent-sandbox/settings.json` by default; every other key untouched,
file-level backup on change):

```json
{
  "shellPath": "~/.local/bin/agent-shell",
  "defaultTools": ["bash"],
  "extensions": ["~/.local/share/agent-sandbox/extension"]
}
```

`defaultTools: ["bash"]` is what makes the standard host file tools
inactive — the agent reaches the host only through the two extension tools.

## Environment knobs

| Variable | Default | Meaning |
|---|---|---|
| `AGENT_SANDBOX_AGENT_DIR` | `~/.pi/agent-sandbox` | the sandboxed pi's agent dir (settings/sessions/auth); set to `~/.pi/agent` to adopt the shared file |
| `AGENT_SANDBOX_IMAGE` | `agent-sandbox/base:local` | the container image name |
| `AGENT_SANDBOX_CACHE_ROOT` | `~/.cache/agent-sandbox` | per-project cache root |
| `AGENT_SANDBOX_FETCH_SOURCE` | `container` | `container` (throwaway networked arch container) or `host` (host pacman, needs the NOPASSWD rule) |
| `AGENT_SANDBOX_FETCH_RUNNER` | `~/.local/bin/fetch-runner` | fetch routing target |
| `AGENT_SANDBOX_FENCE_RUNNER` | `~/.local/bin/fence-runner` | the extension's fence runner |
| `AGENT_SANDBOX_WAITER` | `~/.local/bin/elevation-waiter` | the extension's gate waiter |
| `AGENT_SANDBOX_ENSURE_CONTAINER` | `~/.local/bin/ensure-container` | the wrapper's ensure script |
| `AGENT_SANDBOX_DEBUG_LOG` | unset | fence-runner appends its full bwrap argv here |
| `AGENT_SANDBOX_GATE_REPO` / `_TAG` | unset | the gate's GitHub repo + release tag (install.sh PINS) |
| `AGENT_SANDBOX_PI_BOLT_REPO` / `_TAG` | unset | pi-bolt's GitHub repo + release tag (install.sh PINS) |

## Troubleshooting

- **`[sandbox] exit N; read-only host …`** after a `host-bash` command —
  the fence worked; the command tried to write outside the project. Re-run
  that segment via `elevated-bash` with a reason.
- **`fetch: download failed`** — registry down, or unknown package names.
  The container keeps working with what it has.
- **`elevated-bash` returns rc 4** — the gate service is down (check
  `systemctl status elevation-gate`); the request was not executed.
- **fence mounts look wrong** — `AGENT_SANDBOX_DEBUG_LOG=/tmp/fence.log
  host-bash …` prints the exact bwrap argv.
- **container drift is expected** — state (installed packages, build
  artifacts) persists; recreation is explicit (base image change) or after
  container loss.