//! The agent's shell: one bash-shaped surface, four privilege tiers
//! selected by an optional command prefix (pen, sandbox, local, root).
//!
//! Harness contract: `agent-shell -c <command>`, cwd = the project.
//! Abort: the harness SIGKILLs the process group; the shell is the group
//! leader, so the pen dies with it and the gate connection closes — the
//! request is cancelled.

mod elevation;
mod grammar;
mod pen;
mod sandbox;

use std::process::ExitCode;

/// The interface contract for `--help`. The harness always invokes
/// `agent-shell -c <command>`, so the agent reaches this by running
/// `--help` as the command; a human on the host runs `agent-shell --help`.
const HELP: &str = r#"agent-shell — one bash surface with four privilege tiers

The shell is invoked as `agent-shell -c "<command>"`. The first token of the command picks the tier.

Tiers
* pen <command>
  Default. bwrap fence. Host is read-only, the project is read-write at its real path, no network.
  $HOME and /root are masked with tmpfs, ~/.gitconfig is re-bound read-only. Fresh /tmp per call.
  Example: agent-shell -c "ls -la"

* sandbox <command>
  Runs in the project's provisioned podman container stewart-<hash>. No network.
  The tier only execs; the container must already exist. Provisioning is outside this crate.
  Example: agent-shell -c "sandbox npm run build"

* local [--reason <text>] [--] <command>
  Runs on the host as the current user after human approval via hitl-gate.
  Example: agent-shell -c "local --reason 'install deps' apt update"

* root [--reason <text>] [--] <command>
  Runs on the host as root after human approval and a sudo password prompt.
  Example: agent-shell -c "root --reason 'restart service' systemctl restart nginx"

Local / root notes
* --reason is a one-liner shown to the human. It defaults to the command truncated to 80 chars.
* -- ends option parsing. Required when the command starts with '-'.
* The request blocks until the human decides: hitl list, hitl approve <id>, hitl deny <id>.
* A request lives exactly as long as its caller. If the caller disconnects the request is cancelled.

Exit codes
* 0/N — command exit code when approved
* 3 — denied by human
* 4 — cancelled or gate unavailable

Pen failure signalling
* Fence-caused errors append: [pen] exit N; read-only host (project rw) — writes outside the project require local or root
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

    let parsed = match grammar::parse(command) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("agent-shell: {e}");
            return ExitCode::from(2);
        }
    };

    match parsed.tier {
        grammar::Tier::Pen => pen::run(&project, &parsed.command, positional),
        grammar::Tier::Sandbox => sandbox::run(&project, &parsed.command),
        grammar::Tier::Local | grammar::Tier::Root => {
            let root = parsed.tier == grammar::Tier::Root;
            let reason = parsed.reason.clone().unwrap_or_default();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(elevation::run(&parsed.command, root, &reason, positional))
        }
    }
}
