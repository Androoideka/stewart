# Stewart

Stewart is a specialised shell designed for agent use. It can be hooked into any harness that exposes bash or shell to an agent. The shell allows agent commands that need human trust to be reviewed, while relying on the existing infrastructure of bash parsing and unix permissions.

The workspace contains three crates:

* `agent-shell` — pen, supervisor, shims (`native`, `sudo`, `sandbox`)
* `hitl-gate` — human-in-the-loop approval daemon and `hitl` CLI
* `elevation-protocol` — shared D-Bus contract

## Use

The harness (currently designed for pi) invokes the shell as:

```
agent-shell -c "<command>"
```

### Pen and shims

The command runs through bash in the pen:

Example: `agent-shell -c "ls -la"`

bwrap fence with host read-only, project read-write at its real path, no network, fresh `/tmp` and `/run`.

Shims work like `sudo` in ordinary bash: a shim wraps the command segment that follows it, and only that segment. Prefixing a segment with `native`, `sudo`, or `sandbox` changes where that segment runs, while the rest of the pipeline stays in the pen. Pipes and redirections are handled by the pen bash, so they stay in the pen too. Each shim forwards one argv outside the fence:

* **native**

  Example: `agent-shell -c "native --reason 'fix build' make"`

  Runs on the host as the current user after human approval via the gate.

* **sudo**

  Example: `agent-shell -c "sudo --reason 'restart service' systemctl restart nginx"`

  Runs on the host as root after human approval via the gate and a polkit authentication prompt (`pkexec`). Only the shim's argv is privileged; the rest of the chain stays in the pen.

* **sandbox**

  Example: `agent-shell -c "sandbox npm run build"`

  Runs `podman exec` in the project's provisioned podman container. The container name is `stewart-<first 12 hex of sha256(canonical project path)>`. The shim only execs into a container that's already been configured for the working project, it does not create, rebuild or garbage collect containers. No approval (no privilege).

Shims run one argv directly (no shell). Use `native bash -c '…'`, `sudo bash -c '…'`, or `sandbox sh -c '…'` for shell features. Redirections are performed by the pen bash, so they stay in the pen.

Only `native` and `sudo` accept `--reason <text>`, which sets the one-liner shown to the human (the summary always includes the argv). `--` ends option parsing. Any other option is an error.

Exit codes:
* `0`/`N` — command exit code when approved
* `3` — denied by human
* `4` — cancelled or gate unavailable (native/sudo), or podman missing (sandbox)
* `1` — sandbox container not provisioned

## Pen

The pen is a bwrap invocation:

* unshare user, pid, ipc, uts, cgroup, net
* `--ro-bind / /` — recursive, so every submount comes in read-only
* `--dev /dev`, `--tmpfs /tmp`, `--tmpfs /run` (on the resolved
  target when the destination is a symlink — bwrap cannot mount
  on a symlink destination)
* No `/root` mask: host permissions govern visibility of `/root`
  (0700 by default); a mask there failed the whole pen on symlink
  layouts such as `/root -> var/roothome` on Bazzite
* `fuse.*` mounts from `/proc/self/mountinfo` → `--tmpfs`, outside
  /dev, /tmp and /run: read-only alone still lets the host daemon
  serve reads, bypassing the no-network rule
* shim dir and supervisor socket ro-bound in (see below)
* `--bind <project>` last, project rw
* `--die-with-parent --new-session`

On a fence-caused failure the shell appends a trailer to stderr:
```
[pen] exit N; read-only host (project rw) — writes outside the project require native or sudo
```
For exit 0 it notes a permission error in a pipeline.

`STEWART_DEBUG_LOG=<file>` logs the bwrap argv.

### Configuration

The pen is configured by TOML, merged in order: embedded defaults, then
`$XDG_CONFIG_HOME/stewart/config.toml` (fallback `~/.config`), then
`$XDG_CONFIG_HOME/stewart/projects/<sha256 of the canonical project
path>.toml`. Missing files are fine; a present but invalid file exits 2
and the pen does not start. Config files live outside the project, so
the agent cannot rewrite pen policy between runs.

```toml
root_bind = true
dev = true
fuse_masks = true        # expand fuse.* mounts from live mountinfo
tmpfs = ["/tmp", "/run"]

[unshare]
user = true
pid = true
ipc = true
uts = true
cgroup = true
net = true               # false shares the host network

[[bind]]
source = "~/.cache"
dest = "~/.cache"
mode = "rw"              # ro, rw, ro-try, rw-try

[env]
unset = ["EXAMPLE"]

[env.set]
EXAMPLE = "1"
```

Scalars override, binds/tmpfs merge by dest, env merges by key.
`hostname` requires `unshare.uts = true`. Shim, socket and project
binds plus `--die-with-parent` are runtime injection, not configurable.

### Supervisor

`agent-shell` stays alive for the duration of the `-c` invocation, like bash does: it spawns the pen's bash and waits for it, while its supervisor thread listens on a unix socket ro-bound into the pen at `/run/stewart.sock`. The shims (`native`, `sudo`, `sandbox`) are redirects to the single `elevate` binary, picking their tier from `argv[0]`'s basename.

A shim sends one argv snapshot to the parent and proxies stdin/stdout/stderr; it never executes the command itself. The parent (outside the pen) files the gate request for `native`/`sudo` or `podman exec`s for `sandbox`, then spawns the command outside the pen and streams it back. After approval, `pkexec` runs outside the pen and the session's polkit agent prompts for the admin password. The gate never executes anything either, and Stewart never handles the credential.

## Sandbox

The sandbox shim is exec-only.

* Checks `podman container exists stewart-<hash>`
* Starts the container if stopped
* Runs `podman exec --user $(id -u) -w <cwd> <container> <argv…>` (the shim's cwd when inside the project, else the project root)

If the container is missing the shim prints a message and exits 1. Provisioning, image build and network policy are handled outside this crate.

`STEWART_DEBUG_LOG` logs the podman argv.

## Gate

`hitl-gate` owns `org.hitl.elevation` on the session bus at `/elevation`.

A request contains a summary and the full command detail. The gate:
* assigns a random id `r` + 12 hex
* emits `Requested`
* shows a desktop notification, best-effort with 5 s timeout
* records the caller's bus name and drops the request as `cancelled` when the caller disconnects
* keeps pending in memory and a bounded history of 100

`agent-shell` for native/sudo:
* registers request with summary = argv (plus `--reason`), detail = tier, argv, cwd, reason and the original command
* waits for `Resolved`
* on approve runs the argv directly for native, or via `pkexec --keep-cwd --user root -- <argv…>` for sudo

Human CLI:

```
hitl list [--json]
hitl show <id>
hitl approve <id> [--reason <text>]
hitl deny <id> [--reason <text>]
```

Resolution can come from notification buttons or the CLI.

## Security notes

* The `sudo` tier uses polkit, not sudoers: any approved argv runs as root after admin authentication. Gate approval is the per-command restriction.
* The agent has no autonomous network access. Pen and sandbox have no session bus.
* The gate is consent only. The caller is responsible for binding the described action to the executed command. As the canonical implementation of a caller, agent-shell uses the same argv snapshot for the gate detail and for the spawn, and never re-parses it.
* bwrap does not protect against world-writable files outside the project.

## Dedication

In memory of Patrick Stewart.
