//! agent-shell — the agent's shell: one bash-shaped surface, four
//! privilege tiers selected by an optional command prefix.
//!
//! The harness contract (what pi's bash tool does, and what any harness
//! using `shell -c <command>` gives):
//!
//!     agent-shell -c <command>     cwd = the project directory
//!
//! Tiers:
//!   <command>                          the pen (bwrap; no approval)
//!   sandbox <command>                  the project's provisioned container
//!   user  [--reason <text>] [--] <c>   the host, current user (the gate)
//!   sudo  [--reason <text>] [--] <c>   the host, root (the gate + sudo)
//!
//! Abort semantics: the harness SIGKILLs the shell's process group; the
//! shell is the group leader and bwrap is its child, so the pen dies with
//! it and the D-Bus connection to the gate closes — the gate cancels the
//! request on the disconnect.

mod elevation;
mod fence;
mod grammar;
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
        grammar::Tier::Pen => fence::run(&project, &parsed.command, positional),
        grammar::Tier::Sandbox => sandbox::run(&project, &parsed.command),
        grammar::Tier::User | grammar::Tier::Sudo => {
            let sudo = parsed.tier == grammar::Tier::Sudo;
            let reason = parsed.reason.clone().unwrap_or_default();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(elevation::run(&parsed.command, sudo, &reason, positional))
        }
    }
}
