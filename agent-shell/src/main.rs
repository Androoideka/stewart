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
const HELP: &str = r#"agent-shell — one bash-shaped surface; the first token selects the privilege tier

TIERS
  <command>                          pen: bwrap fence — host ro, project rw at its real path,
                                     no network, $HOME and /root masked (global gitconfig
                                     readable), fresh /tmp per call
  sandbox <command>                  the project's provisioned container (podman, stewart-<hash>)
  local [--reason <text>] [--] <command>
                                     host as the current user, human-approved (hitl-gate)
  root  [--reason <text>] [--] <command>
                                     host as root, human-approved + sudo password prompt

LOCAL/ROOT
  --reason <text>   one-liner the human sees (optional; defaults to the command)
  --                end of options; required when the command starts with '-'
  blocks until the human decides: hitl list · hitl approve <id> · hitl deny <id>
  a request lives exactly as long as its caller (abort = cancelled)

EXIT CODES
  0/N   the command's own exit code
  3     denied by the human
  4     cancelled / gate unavailable

FENCE TRAILER (pen only, on a fence-caused failure)
  [pen] exit N; read-only host (project rw) — writes outside the project require local or root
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
