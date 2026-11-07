//! The sandbox tier: podman exec into the project's provisioned container.
//!
//! Container name = `agent-<sha256(realpath(project))[:12]>`. A missing
//! container is recovered from the approved image (re-creation is not a new
//! approval); a missing image fails with the provisioning flow.
//!
//! Debug: AGENT_SANDBOX_DEBUG_LOG appends the exact podman argv.

use std::{
    io::Write,
    path::Path,
    process::{Command, ExitCode},
};

const PODMAN_MISSING: u8 = 4;

pub fn run(project: &Path, command: &str) -> ExitCode {
    let project = match std::fs::canonicalize(project) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("sandbox: cannot resolve project path: {e}");
            return ExitCode::from(2);
        }
    };
    let hash = project_hash(&project);
    let name = format!("agent-{hash}");
    let home_root = std::env::var("AGENT_SANDBOX_HOME_ROOT")
        .ok()
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| format!("{h}/.cache/agent-sandbox"))
        })
        .unwrap_or_default();
    let home_dir = format!("{home_root}/{hash}/home");

    let container_exists = match podman_exists("container", &name) {
        Some(b) => b,
        None => return podman_missing(),
    };
    if !container_exists {
        let image_exists = match podman_exists("image", &name) {
            Some(b) => b,
            None => return podman_missing(),
        };
        if !image_exists {
            eprintln!(
                "sandbox: no container or image for this project — the sandbox is not provisioned."
            );
            eprintln!("Provision it:");
            eprintln!(
                "  1. write .sandbox/Containerfile in the project (base image; toolchain RUN lines;"
            );
            eprintln!(
                "     project deps baked at /deps from the project's lockfiles) and link the baked"
            );
            eprintln!("     dep dirs into the project (ln -s /deps/node_modules node_modules, …)");
            eprintln!(
                "  2. request elevation: user --reason \"…\" sandbox-provision .sandbox/Containerfile"
            );
            return ExitCode::from(1);
        }
        eprintln!(
            "sandbox: recreating container {name} from image {name} (same approved spec — no new approval)"
        );
        if let Err(e) = std::fs::create_dir_all(&home_dir) {
            eprintln!("sandbox: cannot create {home_dir}: {e}");
            return ExitCode::from(PODMAN_MISSING);
        }
        // Must stay in sync with sandbox-provision's container creation.
        // PID 1 idiom: trap TERM so podman stop is instant (plain sleep as
        // PID 1 ignores it and pays the stop timeout), and sh wait reaps
        // orphans.
        let create = podman(&[
            "create",
            "--name",
            &name,
            "--userns=keep-id",
            "--network=none",
            "--entrypoint",
            "/bin/sh",
            "-v",
            &format!("{}:{}:rw", project.display(), project.display()),
            "-v",
            &format!("{home_dir}:/home/agent:rw"),
            "-e",
            "HOME=/home/agent",
            "-w",
            project.to_str().unwrap_or("/"),
            &name,
            "-c",
            "trap \"exit 0\" TERM; sleep infinity & wait",
        ]);
        if create != Some(0) {
            eprintln!("sandbox: podman create failed (rc {create:?})");
            return ExitCode::from(PODMAN_MISSING);
        }
        match podman(&["start", &name]) {
            Some(0) => {}
            _ => {
                eprintln!("sandbox: podman start failed");
                return ExitCode::from(PODMAN_MISSING);
            }
        }
    } else if !is_running(&name) {
        eprintln!("sandbox: starting existing container {name}");
        match podman(&["start", &name]) {
            Some(0) => {}
            _ => {
                eprintln!("sandbox: podman start failed");
                return ExitCode::from(PODMAN_MISSING);
            }
        }
    }

    let uid = match uid() {
        Some(u) => u,
        None => {
            eprintln!("sandbox: cannot determine the user id");
            return ExitCode::from(PODMAN_MISSING);
        }
    };
    let rc = podman(&[
        "exec",
        "--user",
        &uid.to_string(),
        "-w",
        project.to_str().unwrap_or("/"),
        &name,
        "sh",
        "-c",
        command,
    ]);
    if rc == Some(125) {
        eprintln!(
            "[sandbox] podman failure (rc 125) — container or podman problem, not a command failure"
        );
    }
    ExitCode::from(rc.unwrap_or(PODMAN_MISSING as i32) as u8)
}

fn podman_missing() -> ExitCode {
    eprintln!("sandbox: podman is not available — the sandbox tier needs podman");
    ExitCode::from(PODMAN_MISSING)
}

/// sha256 of the project's real path, first 12 hex chars.
fn project_hash(project: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(project.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// `podman <kind> exists <name>` — true/false; None = podman missing.
fn podman_exists(kind: &str, name: &str) -> Option<bool> {
    let out = Command::new("podman")
        .args([kind, "exists", name])
        .output()
        .ok()?;
    Some(out.status.success())
}

fn is_running(name: &str) -> bool {
    let out = match Command::new("podman")
        .args(["inspect", "-f", "{{.State.Running}}", name])
        .output()
        .ok()
    {
        Some(o) => o,
        None => return false,
    };
    String::from_utf8_lossy(&out.stdout).trim() == "true"
}

/// Run podman with stdout/stderr inherited; returns the exit code.
/// None = podman itself failed to start (missing/broken).
fn podman(args: &[&str]) -> Option<i32> {
    if let Ok(log) = std::env::var("AGENT_SANDBOX_DEBUG_LOG") {
        if !log.is_empty() {
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)
                .and_then(|mut f| writeln!(f, "podman {}", args.join(" ")));
        }
    }
    Command::new("podman")
        .args(args)
        .status()
        .ok()
        .map(|s| s.code().unwrap_or(PODMAN_MISSING as i32))
}

fn uid() -> Option<u32> {
    let out = Command::new("id").arg("-u").output().ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_stable_and_12_chars() {
        let h1 = project_hash(Path::new("/home/user/projects/foo"));
        let h2 = project_hash(Path::new("/home/user/projects/foo"));
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 12);
        assert_ne!(h1, project_hash(Path::new("/home/user/projects/bar")));
    }
}
