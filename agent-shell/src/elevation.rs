//! The user/sudo tiers: request → wait for the human's decision → execute.
//!
//! Exit contract: `0` approved + command rc 0 · `N` approved + command rc N
//! · `3` denied · `4` cancelled / gate unavailable.
//!
//! The password never touches this process: sudo runs with `-A` and
//! SUDO_ASKPASS=elevated-askpass, which shows the prompt itself.

use std::process::{Command, ExitCode};

use elevation_protocol::{BUS_NAME, Client, Decision};
use futures_util::StreamExt;

pub async fn run(command: &str, sudo: bool, reason: &str, positional: &[String]) -> ExitCode {
    let client = match Client::connect().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("agent-shell: {e:#} — the user/sudo tiers need the gate (hitl-gate)");
            return ExitCode::from(4);
        }
    };
    let id = match client.request(command, sudo, reason).await {
        Ok(id) => id,
        Err(e) => {
            eprintln!("agent-shell: {e:#}");
            return ExitCode::from(4);
        }
    };
    eprintln!(
        "agent-shell: elevation request {id} registered — waiting for a human decision \
         (elevated list · elevated resolve {id} approve)"
    );

    // Watch the gate's bus name: if the gate dies while we wait, fail fast
    // instead of blocking forever (the Resolved signal would never come).
    let conn = client.connection().clone();
    let decision = tokio::select! {
        res = client.wait_resolved(&id) => match res {
            Ok(r) => r.decision,
            Err(e) => {
                eprintln!("agent-shell: {e:#}");
                return ExitCode::from(4);
            }
        },
        _ = gate_disappeared(&conn) => {
            eprintln!("agent-shell: the gate disappeared while waiting — no decision possible");
            return ExitCode::from(4);
        }
    };

    match decision {
        Decision::Approve => execute(command, sudo, positional),
        Decision::Deny => {
            eprintln!("agent-shell: request {id} denied — the command did not run");
            ExitCode::from(3)
        }
        Decision::Cancelled => {
            eprintln!("agent-shell: request {id} was cancelled — the command did not run");
            ExitCode::from(4)
        }
    }
}

/// Resolves when the gate's bus name loses its owner (gate process died).
async fn gate_disappeared(conn: &zbus::Connection) {
    let Ok(dbus) = zbus::fdo::DBusProxy::new(conn).await else {
        return;
    };
    let Ok(mut stream) = dbus.receive_name_owner_changed().await else {
        return;
    };
    while let Some(msg) = stream.next().await {
        let Some(sig) = zbus::fdo::NameOwnerChanged::from_message(msg) else {
            continue;
        };
        let Ok(args) = sig.args() else {
            continue;
        };
        if args.name.as_str() == BUS_NAME && args.new_owner.is_none() {
            return;
        }
    }
}

fn execute(command: &str, sudo: bool, positional: &[String]) -> ExitCode {
    let status = if sudo {
        let askpass = find_askpass();
        eprintln!("agent-shell: approved — running via sudo (the password prompt will appear)");
        let mut cmd = Command::new("sudo");
        cmd.env("SUDO_ASKPASS", &askpass)
            .arg("-A")
            .arg("bash")
            .arg("-c")
            .arg(command);
        cmd.args(positional);
        cmd.status()
    } else {
        eprintln!("agent-shell: approved — running as the current user");
        let mut cmd = Command::new("bash");
        cmd.arg("-c").arg(command);
        cmd.args(positional);
        cmd.status()
    };
    match status {
        Ok(s) => ExitCode::from(s.code().unwrap_or(1) as u8),
        Err(e) => {
            eprintln!("agent-shell: failed to start the command: {e}");
            ExitCode::from(4)
        }
    }
}

/// elevated-askpass, preferring the directory this binary was started from
/// (cargo install puts both in the same directory), then PATH.
fn find_askpass() -> String {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("elevated-askpass");
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
        }
    }
    "elevated-askpass".to_string()
}
