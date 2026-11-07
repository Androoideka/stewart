//! The pen: the default tier. A bwrap fence around the command — the host
//! as a read-only reference, the project rw at its real path, no network,
//! $HOME and /root masked. A port of bin/agent-shell (bash); the bwrap
//! argv order is identical to the tested bash fence.
//!
//! Debug: AGENT_SANDBOX_DEBUG_LOG=<file> appends the exact bwrap argv.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// stderr patterns that indicate a fence-caused failure (matched regardless
/// of exit code — a mid-chain permission failure can end with rc 0).
const FENCE_PATTERNS: &[&str] = &[
    "Read-only file system",
    "Permission denied",
    "Operation not permitted",
    "Network is unreachable",
    "Could not resolve host",
    "Temporary failure in name resolution",
    "Failed to connect",
    "Seccomp",
    "AppArmor",
];

/// mountinfo encodes special characters in mount points as octal escapes
/// (\040 space, \011 tab, \012 newline, \\ backslash).
pub fn decode_mountpoint(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let mut oct = String::new();
        for _ in 0..3 {
            match chars.peek() {
                Some(d) if d.is_ascii_digit() && *d <= '7' => {
                    oct.push(*d);
                    chars.next();
                }
                _ => break,
            }
        }
        if oct.is_empty() {
            out.push('\\');
        } else {
            let value = u8::from_str_radix(&oct, 8).unwrap();
            out.push(char::from(value));
        }
    }
    out
}

/// The per-mount-point bwrap flags (the ro-bind list + the tmpfs masks),
/// in the order the tested bash fence emits them.
///
/// File mount points (a single file bind-mounted on its own, e.g.
/// /run/.containerenv in podman) cannot take a directory bind or a tmpfs
/// mask — they get `--remount-ro` instead: the mount stays (contents
/// visible, which is what the ro category promises) but read-only.
pub fn mount_binds(mountinfo: &str) -> Vec<String> {
    let mut binds: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for line in mountinfo.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let mp_raw = match fields.get(4) {
            Some(mp) if !mp.is_empty() => *mp,
            _ => continue,
        };
        let mp = decode_mountpoint(mp_raw);
        // fs type = the field after the "-" separator.
        let fstype = fields
            .iter()
            .position(|f| *f == "-")
            .and_then(|i| fields.get(i + 1))
            .copied()
            .unwrap_or("");
        if seen.iter().any(|s| *s == mp) {
            continue;
        }
        seen.push(mp.clone());

        if mp == "/"
            || mp == "/dev"
            || mp == "/dev/pts"
            || mp == "/dev/shm"
            || mp == "/tmp"
            || mp == "/run"
        {
            continue;
        }
        // Not a directory (a file or device bind-mounted on its own, e.g.
        // /dev/null or /run/.containerenv in podman): a directory bind or
        // tmpfs mask cannot cover it — remount it read-only instead.
        let is_dir = fs::symlink_metadata(&mp)
            .map(|m| m.is_dir())
            .unwrap_or(true);
        if !is_dir {
            binds.push("--remount-ro".into());
            binds.push(mp);
            continue;
        }
        if mp.starts_with("/dev/") || mp.starts_with("/tmp/") || mp.starts_with("/run/") {
            // Fresh tmpfs mask. The /dev/* masks are redundant once --dev
            // replaces /dev (verified); kept for parity with the bash fence.
            binds.push("--tmpfs".into());
            binds.push(mp);
            continue;
        }
        if fstype.starts_with("fuse.") {
            // Network-backed FUSE (rclone, sshfs): reads would fetch from
            // the cloud, rw mounts would write through — both bypass the pen.
            binds.push("--tmpfs".into());
            binds.push(mp);
            continue;
        }
        binds.push("--ro-bind".into());
        binds.push(mp.clone());
        binds.push(mp);
    }
    binds
}

/// Build the full bwrap argv for `command` (project directory `project`).
pub fn bwrap_argv(
    project: &Path,
    command: &str,
    positional: &[String],
) -> Result<Vec<String>, String> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| format!("agent-shell: cannot read /proc/self/mountinfo: {e}"))?;

    let mut argv: Vec<String> = vec![
        "bwrap".into(),
        "--unshare-user".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--unshare-cgroup".into(),
        "--unshare-net".into(),
        "--ro-bind".into(),
        "/".into(),
        "/".into(),
    ];
    argv.extend(mount_binds(&mountinfo));

    // bwrap >= 0.13 takes `--dev DEST`; older bwrap takes the bare flag.
    let help = Command::new("bwrap").arg("--help").output();
    let help = match help {
        Ok(h) if h.status.success() => String::from_utf8_lossy(&h.stdout).into_owned(),
        _ => String::new(),
    };
    if help.contains("--dev DEST") {
        argv.push("--dev".into());
        argv.push("/dev".into());
    } else {
        argv.push("--dev".into());
    }

    argv.push("--tmpfs".into());
    argv.push("/tmp".into());
    argv.push("--tmpfs".into());
    argv.push("/run".into());
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            argv.push("--tmpfs".into());
            argv.push(home);
        }
    }
    argv.push("--tmpfs".into());
    argv.push("/root".into());
    // Lands last: the project rw at its real path.
    let project = project.to_string_lossy().into_owned();
    argv.push("--bind".into());
    argv.push(project.clone());
    argv.push(project);
    argv.push("--die-with-parent".into());
    argv.push("--new-session".into());
    argv.push("--".into());
    argv.push("bash".into());
    argv.push("-c".into());
    argv.push(command.to_owned());
    argv.extend(positional.iter().cloned());
    Ok(argv)
}

/// Run the command in the pen. Returns the command's exit code (plus the
/// fence trailer on a fence-caused failure).
pub fn run(project: &Path, command: &str, positional: &[String]) -> ExitCode {
    let argv = match bwrap_argv(project, command, positional) {
        Ok(argv) => argv,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };

    if let Ok(log) = std::env::var("AGENT_SANDBOX_DEBUG_LOG") {
        if !log.is_empty() {
            let _ = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)
                .and_then(|mut f| {
                    writeln!(
                        f,
                        "agent-shell project={} command={}",
                        project.to_string_lossy(),
                        command
                    )?;
                    writeln!(
                        f,
                        "{}",
                        argv.iter()
                            .map(|s| shquote(s))
                            .collect::<Vec<_>>()
                            .join(" ")
                    )
                });
        }
    }

    // stderr to a temp file (unbounded, like the bash fence); stdout is
    // inherited so the harness streams it live.
    let err_path: PathBuf = std::env::temp_dir().join(format!(
        "agent-shell-err-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let file = match fs::File::create(&err_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("agent-shell: cannot create stderr file: {e}");
            return ExitCode::from(2);
        }
    };
    let mut child = match Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::from(file))
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("agent-shell: cannot start bwrap: {e}");
            let _ = fs::remove_file(&err_path);
            return ExitCode::from(2);
        }
    };
    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("agent-shell: wait failed: {e}");
            let _ = fs::remove_file(&err_path);
            return ExitCode::from(2);
        }
    };
    let stderr = fs::read_to_string(&err_path).unwrap_or_default();
    let _ = fs::remove_file(&err_path);
    eprint!("{stderr}");

    // bwrap-level failure (the pen could not start — bwrap's own error
    // lines, not the command's): a harness error, never a fence trailer.
    if stderr.lines().any(|l| l.starts_with("bwrap: ")) {
        eprintln!(
            "[pen] bwrap failure — the pen could not start (harness error, not a command failure)"
        );
        return rc_to_exit(&status);
    }

    let rc = rc_of(&status);
    if FENCE_PATTERNS.iter().any(|p| stderr.contains(p)) || rc == 126 {
        if rc == 0 {
            eprintln!(
                "[pen] exit 0; an earlier command in the chain hit a permission error; later commands may not have run."
            );
        } else {
            eprintln!(
                "[pen] exit {rc}; read-only host (project rw) — writes outside the project require user or sudo"
            );
        }
    }
    ExitCode::from(rc as u8)
}

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;

fn rc_of(status: &std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        return 128 + status.signal().unwrap_or(9);
    }
    #[cfg(not(unix))]
    {
        return 1;
    }
}

fn rc_to_exit(status: &std::process::ExitStatus) -> ExitCode {
    ExitCode::from(rc_of(status) as u8)
}

/// Quote an argv element for the debug log (printf %q style).
fn shquote(s: &str) -> String {
    if !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '_' | '-' | '=' | ',' | ':')
        })
    {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_octal_escapes() {
        assert_eq!(
            decode_mountpoint("/home/agent\\040projects"),
            "/home/agent projects"
        );
        assert_eq!(decode_mountpoint("/a\\011b"), "/a\tb");
        assert_eq!(decode_mountpoint("/a\\012b"), "/a\nb");
        assert_eq!(decode_mountpoint("/a\\134b"), "/a\\b");
        assert_eq!(decode_mountpoint("/plain/path"), "/plain/path");
    }

    const MOUNTINFO: &str = "\
123 1 8:1 / / rw - ext4 /dev/sda1 rw
124 123 8:1 /@home /home ro - btrfs /dev/sda2 rw,subvolid=257
125 124 8:1 /@home /home ro - btrfs /dev/sda2 rw,subvolid=257
126 123 0:20 / /dev rw - devtmpfs devtmpfs rw
127 126 0:21 / /dev/mqueue rw - mqueue mqueue rw
128 123 0:22 / /tmp rw - tmpfs tmpfs rw
129 128 0:23 / /tmp/sub rw - tmpfs tmpfs rw
130 123 0:24 / /run rw - tmpfs tmpfs rw
131 130 0:25 / /run/user/1000 rw - tmpfs tmpfs rw
132 131 0:26 / /run/user/1000/doc rw - fuse.portal portal rw
133 123 0:27 / /mnt/rclone rw - fuse.rclone rclone rw
134 123 8:1 / /data/disk\\040one rw - xfs /dev/sdb rw
135 123 0:1 / /proc rw - proc proc rw
136 123 0:1 / /sys rw - sysfs sysfs rw
";

    #[test]
    fn mount_rules() {
        let binds = mount_binds(MOUNTINFO);
        let list: Vec<&str> = binds.iter().map(String::as_str).collect();
        // dedupe: /home appears twice in mountinfo, bound once
        assert_eq!(
            list.windows(2)
                .filter(|w| w == &["--ro-bind", "/home"])
                .count(),
            1
        );
        // root and /dev are not ro-bound (handled by --ro-bind / and --dev)
        assert!(!list.contains(&"/dev"));
        // /dev/*, /tmp/*, /run/* are masked
        assert!(list.windows(2).any(|w| w == ["--tmpfs", "/dev/mqueue"]));
        assert!(list.windows(2).any(|w| w == ["--tmpfs", "/tmp/sub"]));
        assert!(list.windows(2).any(|w| w == ["--tmpfs", "/run/user/1000"]));
        // fuse mounts are masked (including the portal under /run)
        assert!(list.windows(2).any(|w| w == ["--tmpfs", "/mnt/rclone"]));
        // escaped mount points are decoded and ro-bound
        assert!(
            list.windows(2)
                .any(|w| w == ["--ro-bind", "/data/disk one"])
        );
        // everything else is ro-bound
        assert!(list.windows(2).any(|w| w == ["--ro-bind", "/proc"]));
        assert!(list.windows(2).any(|w| w == ["--ro-bind", "/sys"]));
    }
}
