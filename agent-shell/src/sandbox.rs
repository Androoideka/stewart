//! The sandbox tier: podman exec into the project's provisioned container
//! (stewart-<sha256(realpath(project))[:12]>). The container is created by
//! sandbox-provision (the approved step, which also builds the image); the
//! tier never creates or rebuilds it, so the container spec has exactly one
//! source of truth. A missing container fails with a pointer to the
//! provisioning flow. Debug: STEWART_DEBUG_LOG appends the podman argv.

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
    let project = match project.to_str() {
        Some(p) => p.to_owned(),
        None => {
            eprintln!("sandbox: project path is not valid UTF-8: {project:?}");
            return ExitCode::from(2);
        }
    };
    let hash = project_hash(Path::new(&project));
    let name = format!("stewart-{hash}");

    let container_exists = match podman_exists("container", &name) {
        Some(b) => b,
        None => return podman_missing(),
    };
    if !container_exists {
        eprintln!("sandbox: container {name} not found — the sandbox is not provisioned.");
        eprintln!("Provision it (approval-gated): local --reason \"...\" sandbox-provision .sandbox/Containerfile");
        return ExitCode::from(1);
    }
    if !is_running(&name) {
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
        &project,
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

fn project_hash(project: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(project.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// podman <kind> exists <name>; None = podman missing.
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

/// Run podman (stdout/stderr inherited); None = podman missing.
fn podman(args: &[&str]) -> Option<i32> {
    if let Ok(log) = std::env::var("STEWART_DEBUG_LOG")
        && !log.is_empty()
    {
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .and_then(|mut f| writeln!(f, "podman {}", args.join(" ")));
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
