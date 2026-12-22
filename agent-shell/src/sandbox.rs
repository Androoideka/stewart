//! The project's provisioned podman container: name derivation and
//! ensure-running checks, used by the sandbox shim path.

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::Command;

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

fn project_hash(project: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(project.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn ensure_container(project: &Path) -> Result<(String, u32), (u8, String)> {
    let project = fs::canonicalize(project).map_err(|e| (2u8, format!("sandbox: cannot resolve project path: {e}")))?;
    let project_str = project.to_str().ok_or((2u8, "sandbox: project path is not valid UTF-8".to_string()))?.to_owned();
    let name = format!("stewart-{}", project_hash(Path::new(&project_str)));
    let exists = match podman_exists("container", &name) {
        Some(b) => b,
        None => return Err((4, "sandbox: podman is not available — the sandbox shim needs podman".into())),
    };
    if !exists {
        return Err((
            1,
            format!(
                "sandbox: container {name} not found — the sandbox is not provisioned.\nProvision it (approval-gated): native --reason \"...\" sandbox-provision .sandbox/Containerfile"
            ),
        ));
    }
    if !is_running(&name) {
        eprintln!("sandbox: starting existing container {name}");
        match podman(&["start", &name]) {
            Some(0) => {}
            _ => return Err((4, "sandbox: podman start failed".into())),
        }
    }
    let uid = uid().ok_or((4u8, "sandbox: cannot determine the user id".into()))?;
    Ok((name, uid))
}

fn podman_exists(kind: &str, name: &str) -> Option<bool> {
    let out = Command::new("podman").args([kind, "exists", name]).output().ok()?;
    Some(out.status.success())
}

fn is_running(name: &str) -> bool {
    let out = match Command::new("podman").args(["inspect", "-f", "{{.State.Running}}", name]).output().ok() {
        Some(o) => o,
        None => return false,
    };
    String::from_utf8_lossy(&out.stdout).trim() == "true"
}

fn podman(args: &[&str]) -> Option<i32> {
    if let Ok(log) = std::env::var("STEWART_DEBUG_LOG") && !log.is_empty() {
        let _ = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .and_then(|mut f| writeln!(f, "podman {}", args.join(" ")));
    }
    Command::new("podman").args(args).status().ok().map(|s| s.code().unwrap_or(4))
}

fn uid() -> Option<u32> {
    let out = Command::new("id").arg("-u").output().ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}
