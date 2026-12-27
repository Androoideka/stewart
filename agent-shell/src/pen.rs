//! The pen: the default tier. A bwrap fence — host ro, project rw at its
//! real path, no network, $HOME read-only.
//! Debug: STEWART_DEBUG_LOG=<file> appends the exact bwrap argv.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use crate::supervisor::Supervisor;

/// stderr patterns that indicate a pen-caused failure (matched regardless
/// of exit code).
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

/// Decode mountinfo's octal escapes (\040 space, \011 tab, \012 newline,
/// \\ backslash).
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

/// bwrap refuses to mount on a symlink destination ("Can't mount on
/// symlink destination"), so a tmpfs mask goes on the resolved target
/// instead, where the symlink still resolves to the fresh tmpfs.
/// Falls back to the path as given when it is not a symlink or
/// cannot be resolved.
fn resolved_mount_dest(path: &str) -> String {
    let is_symlink = fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    if is_symlink {
        if let Ok(resolved) = fs::canonicalize(path) {
            return resolved.to_string_lossy().into_owned();
        }
    }
    path.to_string()
}

/// Mask network-backed FUSE mounts (rclone, sshfs). `--ro-bind / /`
/// makes them read-only, but the host daemon still serves reads, so
/// they bypass the pen's no-network rule — a fresh tmpfs hides them.
/// Everything else from mountinfo needs no per-mount flag: the
/// recursive `--ro-bind / /` already brings every submount in
/// read-only, and `--dev`, `--tmpfs /tmp` and `--tmpfs /run` replace
/// those whole trees, so FUSE mounts under /dev, /tmp or /run are
/// covered too.
pub fn fuse_masks(mountinfo: &str) -> Vec<String> {
    let mut masks: Vec<String> = Vec::new();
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
        if !fstype.starts_with("fuse.")
            || mp == "/"
            || mp.starts_with("/dev/")
            || mp.starts_with("/tmp/")
            || mp.starts_with("/run/")
            || seen.contains(&mp)
        {
            continue;
        }
        // A file mount point cannot take a tmpfs mask; --ro-bind / /
        // already covers it read-only.
        let is_dir = fs::symlink_metadata(&mp)
            .map(|m| m.is_dir())
            .unwrap_or(true);
        if !is_dir {
            continue;
        }
        seen.push(mp.clone());
        masks.push("--tmpfs".into());
        masks.push(resolved_mount_dest(&mp));
    }
    masks
}

/// Build the full bwrap argv for `command` (project directory `project`).
/// The bwrap flags that expose the shims and the supervisor socket inside
/// the pen: bind the installed elevate binary at three names — the shim
/// picks its tier from argv[0]'s basename — and the socket at a fixed
/// path. bwrap creates the missing file destinations itself.
pub fn shim_binds(shim_binary: &Path, socket: &Path) -> Vec<String> {
    let mut v = vec![
        "--dir".to_string(),
        "/tmp/stewart-shims".to_string(),
    ];
    for name in ["native", "sudo", "sandbox"] {
        v.push("--ro-bind".into());
        v.push(shim_binary.to_string_lossy().into_owned());
        v.push(format!("/tmp/stewart-shims/{name}"));
    }
    v.push("--ro-bind".into());
    v.push(socket.to_string_lossy().into_owned());
    v.push("/run/stewart.sock".to_string());
    v
}

pub fn bwrap_argv(
    project: &Path,
    command: &str,
    positional: &[String],
    supervisor: &Supervisor,
    config: &crate::config::ResolvedConfig,
) -> Result<Vec<String>, String> {
    let mountinfo = if config.fuse_masks {
        fs::read_to_string("/proc/self/mountinfo")
            .map_err(|e| format!("agent-shell: cannot read /proc/self/mountinfo: {e}"))?
    } else {
        String::new()
    };
    // bwrap >= 0.13 takes `--dev DEST`; older bwrap takes the bare flag.
    let dev_takes_dest = if config.dev {
        match Command::new("bwrap").arg("--help").output() {
            Ok(h) if h.status.success() => String::from_utf8_lossy(&h.stdout).contains("--dev DEST"),
            _ => false,
        }
    } else {
        false
    };
    Ok(render_argv(
        project,
        command,
        positional,
        config,
        supervisor.shim_binary(),
        supervisor.socket_host_path(),
        &mountinfo,
        dev_takes_dest,
    ))
}

/// Render the bwrap argv from a resolved config. Pure apart from the
/// caller-supplied mountinfo and --dev form: policy comes from the
/// config; shim/socket binds, the project bind, and the session flags
/// are runtime injection and are never part of the merge.
pub fn render_argv(
    project: &Path,
    command: &str,
    positional: &[String],
    config: &crate::config::ResolvedConfig,
    shim_binary: &Path,
    socket: &Path,
    mountinfo: &str,
    dev_takes_dest: bool,
) -> Vec<String> {
    let mut argv: Vec<String> = vec!["bwrap".into()];
    if config.unshare.user {
        argv.push("--unshare-user".into());
    }
    if config.unshare.pid {
        argv.push("--unshare-pid".into());
    }
    if config.unshare.ipc {
        argv.push("--unshare-ipc".into());
    }
    if config.unshare.uts {
        argv.push("--unshare-uts".into());
    }
    if config.unshare.cgroup {
        argv.push("--unshare-cgroup".into());
    }
    if config.unshare.net {
        argv.push("--unshare-net".into());
    }
    if let Some(hostname) = &config.hostname {
        argv.push("--hostname".into());
        argv.push(hostname.clone());
    }
    if config.root_bind {
        argv.push("--ro-bind".into());
        argv.push("/".into());
        argv.push("/".into());
    }
    if config.fuse_masks {
        argv.extend(fuse_masks(mountinfo));
    }
    if config.dev {
        argv.push("--dev".into());
        if dev_takes_dest {
            argv.push("/dev".into());
        }
    }
    for dest in &config.tmpfs {
        argv.push("--tmpfs".into());
        argv.push(resolved_mount_dest(dest));
    }
    for bind in &config.binds {
        argv.push(bind.mode.flag().into());
        argv.push(bind.source.clone());
        argv.push(bind.dest.clone());
    }
    for (key, value) in &config.env_set {
        argv.push("--setenv".into());
        argv.push(key.clone());
        argv.push(value.clone());
    }
    for key in &config.env_unset {
        argv.push("--unsetenv".into());
        argv.push(key.clone());
    }
    argv.extend(shim_binds(shim_binary, socket));
    // No /root mask: host permissions are the visibility boundary
    // (0700 by default). Masking it turned a permission check into a
    // pen-wide failure on symlink layouts such as /root -> var/roothome.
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
    argv
}

/// Run the command in the pen. Returns the command's exit code (plus the
/// pen trailer on a pen-caused failure).
pub fn run(project: &Path, command: &str, positional: &[String], supervisor: &Supervisor, config: &crate::config::ResolvedConfig) -> ExitCode {
    let argv = match bwrap_argv(project, command, positional, &supervisor, config) {
        Ok(argv) => argv,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };

    if let Ok(log) = std::env::var("STEWART_DEBUG_LOG")
        && !log.is_empty()
    {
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

    // stderr is teed: live to our stderr (the harness streams it, so it
    // survives an abort) and to a temp file (unbounded) for fence matching;
    // stdout is inherited.
    let err_path: PathBuf = std::env::temp_dir().join(format!(
        "agent-shell-err-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let mut file = match fs::File::create(&err_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("agent-shell: cannot create stderr file: {e}");
            return ExitCode::from(2);
        }
    };
    let mut child = match Command::new(&argv[0])
        .args(&argv[1..])
        .env("STEWART_SUPERVISOR_SOCK", "/run/stewart.sock")
        .env("PATH", format!("/tmp/stewart-shims:{}", std::env::var("PATH").unwrap_or_default()))
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("agent-shell: cannot start bwrap: {e}");
            let _ = fs::remove_file(&err_path);
            return ExitCode::from(2);
        }
    };
    let mut reader = match child.stderr.take() {
        Some(r) => r,
        None => {
            let _ = child.wait();
            eprintln!("agent-shell: no stderr pipe");
            let _ = fs::remove_file(&err_path);
            return ExitCode::from(2);
        }
    };
    let teer = std::thread::spawn(move || {
        let mut out = std::io::stderr();
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let _ = out.write_all(&buf[..n]);
                    let _ = file.write_all(&buf[..n]);
                }
                Err(_) => break,
            }
        }
    });
    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("agent-shell: wait failed: {e}");
            let _ = fs::remove_file(&err_path);
            return ExitCode::from(2);
        }
    };
    teer.join().ok();
    let stderr = fs::read_to_string(&err_path).unwrap_or_default();
    let _ = fs::remove_file(&err_path);

    // bwrap-level failure (bwrap's own error lines): a harness error,
    // never a pen trailer.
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
                "[pen] exit {rc}; read-only host (project rw) — writes outside the project require native or sudo"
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
        128 + status.signal().unwrap_or(9)
    }
    #[cfg(not(unix))]
    {
        1
    }
}

fn rc_to_exit(status: &std::process::ExitStatus) -> ExitCode {
    ExitCode::from(rc_of(status) as u8)
}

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
    fn shim_binds_mount_binary_at_three_names_and_socket() {
        let binds = shim_binds(Path::new("/usr/bin/elevate"), Path::new("/tmp/x/supervisor.sock"));
        let list: Vec<&str> = binds.iter().map(String::as_str).collect();
        assert!(list.windows(2).any(|w| w == ["--dir", "/tmp/stewart-shims"]));
        for name in ["native", "sudo", "sandbox"] {
            let target = format!("/tmp/stewart-shims/{name}");
            assert!(
                list.windows(3).any(|w| w == ["--ro-bind", "/usr/bin/elevate", target.as_str()]),
                "missing bind for {name}"
            );
        }
        assert!(
            list.windows(3)
                .any(|w| w == ["--ro-bind", "/tmp/x/supervisor.sock", "/run/stewart.sock"])
        );
    }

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
    fn fuse_masks_only_network_fuse_outside_wiped_trees() {
        // Only /mnt/rclone (fuse.rclone) needs a mask: the portal under
        // /run is wiped by --tmpfs /run, and every other mount is
        // already read-only via the recursive --ro-bind / /.
        assert_eq!(
            fuse_masks(MOUNTINFO),
            vec!["--tmpfs".to_string(), "/mnt/rclone".to_string()]
        );
    }

    fn default_config() -> crate::config::ResolvedConfig {
        use crate::config::{ResolvedConfig, Unshare};
        use std::collections::BTreeMap;
        ResolvedConfig {
            unshare: Unshare { user: true, pid: true, ipc: true, uts: true, cgroup: true, net: true },
            root_bind: true,
            dev: true,
            fuse_masks: true,
            hostname: None,
            tmpfs: vec!["/tmp".to_string(), "/run".to_string()],
            binds: Vec::new(),
            env_set: BTreeMap::new(),
            env_unset: Vec::new(),
        }
    }

    #[test]
    fn render_defaults_match_hardcoded_pen() {
        let argv = render_argv(
            Path::new("/proj"),
            "true",
            &[],
            &default_config(),
            Path::new("/usr/bin/elevate"),
            Path::new("/tmp/x/supervisor.sock"),
            MOUNTINFO,
            true,
        );
        let list: Vec<&str> = argv.iter().map(String::as_str).collect();
        assert_eq!(&list[..8], ["bwrap", "--unshare-user", "--unshare-pid", "--unshare-ipc", "--unshare-uts", "--unshare-cgroup", "--unshare-net", "--ro-bind"]);
        assert!(list.windows(3).any(|w| w == ["--ro-bind", "/", "/"]));
        assert!(list.windows(2).any(|w| w == ["--tmpfs", "/mnt/rclone"]));
        assert!(list.windows(2).any(|w| w == ["--dev", "/dev"]));
        assert!(list.windows(2).any(|w| w == ["--tmpfs", "/tmp"]));
        assert!(list.windows(2).any(|w| w == ["--tmpfs", "/run"]));
        // Project bind lands after the shim binds, before session flags.
        let project_idx = list.windows(3).position(|w| w == ["--bind", "/proj", "/proj"]).unwrap();
        let shim_idx = list.iter().position(|s| *s == "/tmp/stewart-shims/native").unwrap();
        assert!(project_idx > shim_idx);
        assert_eq!(&list[list.len() - 6..], ["--die-with-parent", "--new-session", "--", "bash", "-c", "true"]);
    }

    #[test]
    fn render_honours_net_off_fuse_off_and_binds() {
        use crate::config::{Bind, BindMode};
        let mut config = default_config();
        config.unshare.net = false;
        config.fuse_masks = false;
        config.hostname = Some("box".to_string());
        config.binds = vec![
            Bind { source: "/home/u/.cache".into(), dest: "/home/u/.cache".into(), mode: BindMode::Rw },
            Bind { source: "/data".into(), dest: "/data".into(), mode: BindMode::RoTry },
        ];
        let argv = render_argv(
            Path::new("/proj"),
            "true",
            &[],
            &config,
            Path::new("/usr/bin/elevate"),
            Path::new("/tmp/x/supervisor.sock"),
            MOUNTINFO,
            true,
        );
        let list: Vec<&str> = argv.iter().map(String::as_str).collect();
        assert!(!list.contains(&"--unshare-net"));
        assert!(!list.windows(2).any(|w| w == ["--tmpfs", "/mnt/rclone"]));
        assert!(list.windows(2).any(|w| w == ["--hostname", "box"]));
        assert!(list.windows(3).any(|w| w == ["--bind", "/home/u/.cache", "/home/u/.cache"]));
        assert!(list.windows(3).any(|w| w == ["--ro-bind-try", "/data", "/data"]));
    }

    #[test]
    fn resolved_mount_dest_follows_symlink() {
        use std::os::unix::fs::symlink;
        let base = std::env::temp_dir().join(format!("stewart-pen-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("real")).unwrap();
        symlink(base.join("real"), base.join("link")).unwrap();
        assert_eq!(
            resolved_mount_dest(base.join("link").to_str().unwrap()),
            base.join("real").to_string_lossy()
        );
        assert_eq!(
            resolved_mount_dest(base.join("real").to_str().unwrap()),
            base.join("real").to_string_lossy()
        );
        let _ = fs::remove_dir_all(&base);
    }

}
