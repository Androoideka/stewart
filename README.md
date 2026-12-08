# Stewart

Stewart is a specialised shell designed for agent use. It can be hooked into any harness that exposes bash or shell to an agent. The shell allows agent commands that need human trust to be reviewed, while relying on the existing infrastructure of bash parsing and unix permissions.

The workspace contains three crates:

* `agent-shell` — tier router, pen, sandbox exec, elevation
* `hitl-gate` — human-in-the-loop approval daemon and `hitl` CLI
* `elevation-protocol` — shared D-Bus contract

## Use

The harness (currently designed for pi) invokes the shell as:

```
agent-shell -c "<command>"
```

### Tiers

* **pen** — default, no prefix

  Example: `agent-shell -c "ls -la"`

  bwrap fence with host read-only, project read-write at its real path, no network. `$HOME` and `/root` are masked with tmpfs. `~/.gitconfig` is re-bound read-only so agent commits keep user identity.

* **sandbox**

  Example: `agent-shell -c "sandbox npm run build"`

  Executes in the project's provisioned podman container. The container name is `stewart-<first 12 hex of sha256(canonical project path)>`. The tier only execs into a container that's already been configured for the working project, it does not create, rebuild or garbage collect containers.

* **local**

  Example: `agent-shell -c "local --reason 'fix build' make"`

  Runs on the host as the current user after human approval via the gate.

* **root**

  Example: `agent-shell -c "root --reason 'restart service' systemctl restart nginx"`

  Runs on the host as root after human approval via the gate and a sudo password prompt.

Only `local` and `root` accept options. `--reason <text>` sets the one-liner shown to the human. `--` ends option parsing. Any other option is a grammar error.

Exit codes:
* `0`/`N` — command exit code when approved
* `3` — denied by human
* `4` — cancelled or gate unavailable

## Pen

The pen is a bwrap invocation:

* unshare user, pid, ipc, uts, cgroup, net
* `--ro-bind / /` plus per-mount binds from `/proc/self/mountinfo`
* `--tmpfs /tmp`, `--tmpfs /run`
* $HOME is masked with tmpfs, with ~/.gitconfig re-bound read-only if it exists
* `--tmpfs /root`
* `--bind <project>` last, project rw
* `--die-with-parent --new-session`

Mount rules:
* non-directory mounts → `--remount-ro`
* `/dev/*`, `/tmp/*`, `/run/*` → `--tmpfs`
* `fuse.*` mounts → `--tmpfs`
* everything else → `--ro-bind`

On a fence-caused failure the shell appends a trailer to stderr:
```
[pen] exit N; read-only host (project rw) — writes outside the project require local or root
```
For exit 0 it notes a permission error in a pipeline.

`STEWART_DEBUG_LOG=<file>` logs the bwrap argv. bwrap args are not configurable yet.

## Sandbox

The sandbox tier is exec-only.

* Checks `podman container exists stewart-<hash>`
* Starts the container if stopped
* Runs `podman exec --user $(id -u) -w <project> <container> sh -c "<command>"`

If the container is missing the tier prints a message and exits 1. Provisioning, image build and network policy are handled outside this crate.

`STEWART_DEBUG_LOG` logs the podman argv.

## Gate

`hitl-gate` owns `org.hitl.elevation` on the session bus at `/elevation`.

A request contains a summary and the full command detail. The gate:
* assigns a random id `r` + 12 hex
* emits `Requested`
* shows a desktop notification, best-effort with 5 s timeout
* records the caller's bus name and drops the request as `cancelled` when the caller disconnects
* keeps pending in memory and a bounded history of 100

`agent-shell` for local/root:
* registers request with summary = `--reason` or truncated command, detail = full command
* waits for `Resolved`
* on approve runs the command directly for local, or via `SUDO_ASKPASS=sudo-askpass sudo -A` for root

Human CLI:

```
hitl list [--json]
hitl show <id>
hitl approve <id> [--reason <text>]
hitl deny <id> [--reason <text>]
```

Resolution can come from notification buttons or the CLI.

## Security notes

* The agent has no autonomous network access. Pen and sandbox have no session bus.
* The gate is consent only. The caller is responsible for binding the described action to the executed command. As the canonical implementation of a caller, agent-shell treats the command after the first token as opaque and forwards it to the gate and then to bash without any parsing.
* bwrap does not protect against world-writable files outside the project.

## Dedication

In memory of Patrick Stewart.
