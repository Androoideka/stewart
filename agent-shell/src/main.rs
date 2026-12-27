//! The agent's shell: a bash surface with `native`,
//! `sudo` and `sandbox` shims inside the pen that ask the parent to run
//! one argv outside the fence (native/sudo via the gate, sandbox via
//! podman exec). Harness contract: `agent-shell -c <command>`, cwd =
//! the project. Abort: the harness SIGKILLs the process group; the shell
//! is the group leader, so the pen dies with it and the supervisor
//! socket closes — pending gate requests are cancelled.

use std::process::ExitCode;

use agent_shell::pen;
use agent_shell::supervisor::Supervisor;

/// The interface contract for `--help`. The harness always invokes
/// `agent-shell -c <command>`, so the agent reaches this by running
/// `--help` as the command; a human on the host runs `agent-shell --help`.
const HELP: &str = r#"agent-shell — a bash surface with shims

The harness invokes `agent-shell -c "<command>"`. The command runs
through bash in the pen (a bwrap fence): host read-only, the project
read-write at its real path, no network, fresh /tmp and /run.
Fresh /tmp per call.

Shims work like `sudo` in ordinary bash: prefixing a segment with
native, sudo, or sandbox changes where that segment runs, while the
rest of the pipeline stays in the pen. A shim only forwards one argv
and its stdin/stdout/stderr to the supervisor outside the pen, which
does the actual work.
* native [--reason <text>] [--] <command>
  Runs on the host as the current user after human approval via hitl-gate.
  Example: agent-shell -c "native --reason 'build on host' make"

* sudo [--reason <text>] [--] <command>
  Runs on the host as root after human approval and a polkit
  authentication prompt. Only this one command is privileged; the rest
  of the chain stays in the pen. Inside the pen, `sudo` is the shim
  (first on PATH), not /usr/bin/sudo; after approval the supervisor
  runs `pkexec` outside the pen.
  Example: agent-shell -c "sudo --reason 'restart service' systemctl restart nginx"

* sandbox <command>
  Runs in the project's provisioned podman container stewart-<hash>.
  No approval (no privilege), but the container must already exist.
  Example: agent-shell -c "sandbox npm run build"

Shims run one argv directly (no shell). Use `native bash -c '…'`,
`sudo bash -c '…'`, or `sandbox sh -c '…'` for shell features.
Redirections are performed by the pen bash, so they stay in the pen.
--reason is a one-liner shown to the human. It defaults to the argv.
-- ends option parsing. Only native/sudo accept --reason. Any other option is an error.

Exit codes
* 0/N — command exit code (3 denied, 4 cancelled/gate unavailable for
  native/sudo segments; 1 sandbox not provisioned, 4 podman missing)

Pen failure signalling
* Fence-caused errors append: [pen] exit N; read-only host (project rw) — writes outside the project require native or sudo
* Exit 0 can still mean an earlier command in a pipeline hit a permission error.

Configuration
* The pen is configured by TOML, merged in order: embedded defaults,
  then $XDG_CONFIG_HOME/stewart/config.toml (fallback ~/.config),
  then $XDG_CONFIG_HOME/stewart/projects/<sha256 of the canonical
  project path>.toml. Missing files are fine; a present but invalid
  file exits 2 and the pen does not start. Config files live outside
  the project, so the agent cannot rewrite pen policy between runs.
* Fields: [unshare] user/pid/ipc/uts/cgroup/net, root_bind, dev,
  fuse_masks (expand fuse.* mounts from live mountinfo), hostname,
  tmpfs = [...], [[bind]] source/dest/mode (ro, rw, ro-try, rw-try),
  [env] unset = [...] and [env.set]. Scalars override, binds/tmpfs
  merge by dest, env merges by key. Shim, socket and project binds
  plus --die-with-parent are runtime injection, not configurable.

Debug
* STEWART_DEBUG_LOG=<file> logs the bwrap and podman argv.
"#;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first().map(String::as_str);
    let is_help = matches!(first, Some("--help") | Some("-h"))
        || (first == Some("-c")
            && args
                .get(1)
                .is_some_and(|c| c.trim() == "--help" || c.trim() == "-h"));
    if is_help {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let (command, positional) = match args.as_slice() {
        [c, cmd, rest @ ..] if c == "-c" => (cmd.as_str(), rest),
        _ => {
            eprintln!("usage: agent-shell -c <command> (see --help)");
            return ExitCode::from(2);
        }
    };

    // The project is the cwd (the harness starts the shell in the project).
    let project = match std::env::current_dir().and_then(|d| std::fs::canonicalize(&d)) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("agent-shell: cannot resolve project path: {e}");
            return ExitCode::from(2);
        }
    };

    let config = match agent_shell::config::load(&project) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };

    let supervisor = match Supervisor::start(&project, command) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };
    let code = pen::run(&project, command, positional, &supervisor, &config);
    supervisor.stop();
    code
}
