//! The local/root tiers: request → wait for the human's decision → execute.
//!
//! Exit contract: 0/N approved · 3 denied · 4 cancelled / gate unavailable.
//! The password never touches this process: sudo -A + SUDO_ASKPASS.

use std::process::{Command, ExitCode};

use elevation_protocol::{BUS_NAME, Client, Decision};
use futures_util::StreamExt;

pub async fn run(command: &str, root: bool, reason: &str, positional: &[String]) -> ExitCode {
    let client = match Client::connect().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("agent-shell: {e:#} — the local/root tiers need the gate (hitl-gate)");
            return ExitCode::from(4);
        }
    };
    let summary = if reason.is_empty() {
        truncate_chars(command, 80)
    } else {
        reason.to_string()
    };
    let id = match client.request(&summary, command).await {
        Ok(id) => id,
        Err(e) => {
            eprintln!("agent-shell: {e:#}");
            return ExitCode::from(4);
        }
    };
    eprintln!(
        "agent-shell: request {id} registered — waiting for a human decision \
         (hitl list · hitl approve {id})"
    );

    // Fail fast if the gate dies while we wait (the Resolved signal would
    // never come).
    let conn = client.connection().clone();
    let (decision, reason) = tokio::select! {
        res = client.wait_resolved(&id) => match res {
            Ok(r) => (r.decision, r.reason),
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
        Decision::Approve => {
            if !reason.is_empty() {
                eprintln!("agent-shell: approved — note: {reason}");
            }
            execute(command, root, positional)
        }
        Decision::Deny => {
            if reason.is_empty() {
                eprintln!("agent-shell: request {id} denied — the command did not run");
            } else {
                eprintln!("agent-shell: request {id} denied — the command did not run. Note: {reason}");
            }
            ExitCode::from(3)
        }
        Decision::Cancelled => {
            eprintln!("agent-shell: request {id} was cancelled — the command did not run");
            ExitCode::from(4)
        }
    }
}

async fn gate_disappeared(conn: &zbus::Connection) {
    let Ok(dbus) = zbus::fdo::DBusProxy::new(conn).await else {
        std::future::pending::<()>().await;
        return;
    };
    let Ok(mut stream) = dbus.receive_name_owner_changed().await else {
        std::future::pending::<()>().await;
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

/// One-liner for the gate's notification (char-bounded truncation).
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max - 1).collect();
        t.push('…');
        t
    }
}

fn execute(command: &str, root: bool, positional: &[String]) -> ExitCode {
    let status = if root {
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

/// sudo-askpass: next to this binary (cargo install), then PATH.
fn find_askpass() -> String {
    let in_bin_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("sudo-askpass")))
        .filter(|p| p.is_file());
    match in_bin_dir {
        Some(p) => p.to_string_lossy().to_string(),
        None => "sudo-askpass".to_string(),
    }
}
