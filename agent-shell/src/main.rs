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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, positional) = match args.as_slice() {
        [c, cmd, rest @ ..] if c == "-c" => (cmd.as_str(), rest),
        _ => {
            eprintln!("usage: agent-shell -c <command>");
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
