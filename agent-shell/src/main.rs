//! The agent's shell: one bash surface, pen by default, with `host`,
//! `sudo` and `sandbox` shims inside the pen that ask the parent to run
//! one argv outside the fence (host/sudo via the gate, sandbox via
//! podman exec). Harness contract: `agent-shell -c <command>`, cwd =
//! the project. Abort: the harness SIGKILLs the process group; the shell
//! is the group leader, so the pen dies with it and the supervisor
//! socket closes — pending gate requests are cancelled.

use std::process::ExitCode;

use agent_shell::pen;

/// The interface contract for `--help`. The harness always invokes
/// `agent-shell -c <command>`, so the agent reaches this by running
/// `--help` as the command; a human on the host runs `agent-shell --help`.
const HELP: &str = r#"agent-shell — one bash surface, pen by default

The shell is invoked as `agent-shell -c "<command>"`. The command runs in
the bwrap pen: host read-only, the project read-write at its real path,
no network, $HOME and /root masked (tmpfs), ~/.gitconfig re-bound
read-only. Fresh /tmp per call.

Shims inside the pen run one argv outside the fence:
* host [--reason <text>] [--] <command>
  Runs on the host as the current user after human approval via hitl-gate.
  Example: agent-shell -c "host --reason 'install deps' apt update"

* sudo [--reason <text>] [--] <command>
  Runs on the host as root after human approval and a sudo password
  prompt. Only this one command is privileged; the rest of the chain
  stays in the pen.
  Example: agent-shell -c "sudo --reason 'restart service' systemctl restart nginx"

* sandbox <command>
  Runs in the project's provisioned podman container stewart-<hash>.
  No approval (no privilege), but the container must already exist.
  Example: agent-shell -c "sandbox npm run build"

Shims run one argv directly (no shell). Use `host bash -c '…'`,
`sudo bash -c '…'`, or `sandbox sh -c '…'` for shell features.
Redirections are performed by the pen bash, so they stay in the pen.
--reason is a one-liner shown to the human. It defaults to the argv.
-- ends option parsing. Only host/sudo accept options.

Exit codes
* 0/N — command exit code (3 denied, 4 cancelled/gate unavailable for
  host/sudo segments; 1 sandbox not provisioned, 4 podman missing)

Pen failure signalling
* Fence-caused errors append: [pen] exit N; read-only host (project rw) — writes outside the project require host or sudo
* Exit 0 can still mean an earlier command in a pipeline hit a permission error.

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

    pen::run(&project, command, positional)
}
