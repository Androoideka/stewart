//! The supervisor: agent-shell's second hat while the pen runs. It listens
//! on a unix socket bind-mounted into the pen, takes one argv snapshot per
//! connection, and either files a gate request (native/sudo) or execs into
//! the project container (sandbox) — then proxies stdin/stdout/stderr and
//! returns the exit code. The gate never executes anything; the shim
//! never does either. Display and exec use the same snapshot.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use elevation_protocol::{Client, Decision};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::process::Child;

use crate::protocol::async_io::{read_frame, write_frame};
use crate::protocol::{
    self, FrameKind, Request, Tier, STREAM_STDERR, STREAM_STDIN, STREAM_STDOUT,
};

/// Cap on stdin bytes buffered while a gate decision is pending. A human
/// can take arbitrarily long; without a cap a chatty pipe grows this
/// process's memory without bound. Exceeding it fails the request rather
/// than silently truncating the command's stdin after approval.
const MAX_BUFFERED_STDIN: usize = 8 * 1024 * 1024;

pub struct Supervisor {
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    dir: PathBuf,
    shim_binary: PathBuf,
    socket_host_path: PathBuf,
}

#[derive(Clone)]
struct Config {
    project: PathBuf,
    original: String,
}

impl Supervisor {
    pub fn start(project: &Path, original: &str) -> Result<Self, String> {
        let shim_binary = find_shim_binary()
            .ok_or_else(|| "agent-shell: elevate shim not found next to agent-shell (install it beside the binary)".to_string())?;
        if !shim_binary.is_file() {
            return Err(format!("agent-shell: elevate shim is not a file: {}", shim_binary.display()));
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("agent-shell-{}-{}", std::process::id(), nanos));
        fs::create_dir_all(&dir).map_err(|e| format!("agent-shell: cannot create supervisor dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        let socket_host_path = dir.join("supervisor.sock");
        // Bind synchronously before returning: bwrap ro-binds this path
        // into the pen, so the socket file must exist before the child
        // starts, and a bind failure should surface here, not in a thread.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("agent-shell: cannot build supervisor runtime: {e}"))?;
        let listener = rt
            .block_on(async { tokio::net::UnixListener::bind(&socket_host_path) })
            .map_err(|e| format!("agent-shell: cannot bind supervisor socket: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&socket_host_path, fs::Permissions::from_mode(0o600));
        }
        let shutdown = Arc::new(AtomicBool::new(false));
        let config = Config {
            project: project.to_path_buf(),
            original: original.to_owned(),
        };
        let thread_shutdown = shutdown.clone();
        let thread_socket_path = socket_host_path.clone();
        let thread = std::thread::spawn(move || {
            rt.block_on(accept_loop(listener, &thread_socket_path, config, thread_shutdown));
        });
        Ok(Self {
            shutdown,
            thread: Some(thread),
            dir,
            shim_binary,
            socket_host_path,
        })
    }

    pub fn shim_binary(&self) -> &Path {
        &self.shim_binary
    }

    pub fn socket_host_path(&self) -> &Path {
        &self.socket_host_path
    }

    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn find_shim_binary() -> Option<PathBuf> {
    let next_to = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("elevate")))
        .filter(|p| p.is_file());
    if let Some(p) = next_to {
        return Some(p);
    }
    std::env::var("PATH").ok()?.split(':').find_map(|d| {
        let p = Path::new(d).join("elevate");
        p.is_file().then_some(p)
    })
}

async fn accept_loop(
    listener: tokio::net::UnixListener,
    socket_path: &Path,
    config: Config,
    shutdown: Arc<AtomicBool>,
) {
    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        match tokio::time::timeout(Duration::from_millis(100), listener.accept()).await {
            Ok(Ok((stream, _))) => {
                tokio::spawn(handle_connection(stream, config.clone()));
            }
            Ok(Err(_)) => break,
            Err(_) => {}
        }
    }
    let _ = fs::remove_file(socket_path);
}

async fn handle_connection(stream: UnixStream, config: Config) {
    let (mut reader, mut writer) = stream.into_split();
    let (kind, payload) = match read_frame(&mut reader).await {
        Ok(v) => v,
        Err(_) => return,
    };
    if kind != FrameKind::Request {
        return;
    }
    let request: Request = match serde_json::from_slice(&payload) {
        Ok(r) => r,
        Err(_) => {
            let _ = send_error(&mut writer, 2, "supervisor: bad request").await;
            return;
        }
    };
    if let Err((code, msg)) = validate(&request) {
        let _ = send_error(&mut writer, code, &msg).await;
        return;
    }
    match request.tier {
        Tier::Native | Tier::Sudo => handle_elevated(&mut reader, writer, &config, request).await,
        Tier::Sandbox => handle_sandbox(&mut reader, writer, &config, request).await,
    }
}

fn validate(r: &Request) -> Result<(), (u8, String)> {
    if r.argv.is_empty() || r.argv.len() > 512 {
        return Err((2, "supervisor: argv is empty or too long".into()));
    }
    if r.argv.iter().map(|a| a.len()).sum::<usize>() + r.cwd.len() + r.reason.len() > protocol::MAX_REQUEST {
        return Err((2, "supervisor: request too large".into()));
    }
    if r.argv.iter().any(|a| a.contains('\0')) || r.cwd.contains('\0') || r.reason.contains('\0') {
        return Err((2, "supervisor: NUL in request".into()));
    }
    if !r.cwd.starts_with('/') {
        return Err((2, "supervisor: cwd is not absolute".into()));
    }
    // Not a security control — the gate is the boundary, and any process
    // in the pen can reach this socket directly. This exists so the common
    // agent mistake `native ... sudo ...` fails fast with a correct error
    // instead of burning a human approval on a doomed sudo-without-password.
    if let Some(name) = Path::new(&r.argv[0]).file_name().and_then(|s| s.to_str())
        && matches!(name, "native" | "sudo" | "sandbox")
    {
        return Err((
            2,
            format!("supervisor: nested {} via {} is not allowed — use the shim directly", name, r.tier.label()),
        ));
    }
    Ok(())
}

async fn send_error<W: AsyncWrite + Unpin>(writer: &mut W, code: u8, message: &str) -> std::io::Result<()> {
    write_frame(writer, FrameKind::Error, &protocol::error_payload(code, message)).await
}

async fn handle_elevated<R: AsyncRead + Unpin + Send, W: AsyncWrite + Unpin + Send + 'static>(
    reader: &mut R,
    mut writer: W,
    config: &Config,
    request: Request,
) {
    // Resolve native argv[0] against the parent's PATH before the gate sees
    // it, so the displayed path is the executed path. sudo resolves via
    // its own secure_path; display argv as given.
    let exec_argv: Vec<String> = if request.tier == Tier::Native {
        match resolve_executable(&request.argv[0]) {
            Some(p) => {
                let mut v = vec![p.to_string_lossy().into_owned()];
                v.extend_from_slice(&request.argv[1..]);
                v
            }
            None => {
                let _ = send_error(&mut writer, 127, &format!("native: command not found: {}", request.argv[0])).await;
                return;
            }
        }
    } else {
        request.argv.clone()
    };

    let client = match Client::connect().await {
        Ok(c) => c,
        Err(e) => {
            let _ = send_error(&mut writer, 4, &format!("agent-shell: {e:#} — the native/sudo shims need the gate (hitl-gate)")).await;
            return;
        }
    };
    let summary = elevated_summary(&request, &exec_argv);
    let detail = elevated_detail(&request, &exec_argv, &config.original);
    let id = match client.request(&summary, &detail).await {
        Ok(id) => id,
        Err(e) => {
            let _ = send_error(&mut writer, 4, &format!("agent-shell: {e:#}")).await;
            return;
        }
    };
    eprintln!("agent-shell: request {id} registered — waiting for a human decision (hitl list · hitl approve {id})");
    // Wait for the gate while buffering any stdin frames the shim sends
    // early. If the shim's socket dies first, drop the wait and never
    // spawn — a cancelled pen must not execute after approval.
    let mut buffered: std::collections::VecDeque<(FrameKind, Vec<u8>)> = std::collections::VecDeque::new();
    let mut buffered_bytes = 0usize;
    let mut wait_fut = Box::pin(client.wait_resolved(&id));
    let decision = loop {
        tokio::select! {
            res = &mut wait_fut => break match res {
                Ok(r) => r,
                Err(e) => {
                    let _ = send_error(&mut writer, 4, &format!("agent-shell: {e:#}")).await;
                    return;
                }
            },
            frame_res = read_frame(reader) => match frame_res {
                Ok(frame) => {
                    buffered_bytes += frame.1.len();
                    if buffered_bytes > MAX_BUFFERED_STDIN {
                        let _ = send_error(
                            &mut writer,
                            4,
                            "supervisor: too much stdin while awaiting the decision — the command will not run",
                        )
                        .await;
                        return;
                    }
                    buffered.push_back(frame);
                }
                Err(_) => return, // shim gone: no spawn, no error to send
            },
        }
    };
    match decision.decision {
        Decision::Deny => {
            let msg = if decision.reason.is_empty() {
                format!("agent-shell: request {id} denied — the command did not run")
            } else {
                format!("agent-shell: request {id} denied — the command did not run. Note: {}", decision.reason)
            };
            let _ = send_error(&mut writer, 3, &msg).await;
        }
        Decision::Cancelled => {
            let _ = send_error(&mut writer, 4, &format!("agent-shell: request {id} was cancelled — the command did not run")).await;
        }
        Decision::Approve => {
            if !decision.reason.is_empty() {
                eprintln!("agent-shell: approved — note: {}", decision.reason);
            }
            let mut cmd = if request.tier == Tier::Sudo {
                let mut c = tokio::process::Command::new("sudo");
                c.env_clear()
                    .env("SUDO_ASKPASS", find_askpass())
                    .arg("-A")
                    .arg("--")
                    .arg(&exec_argv[0])
                    .args(&exec_argv[1..])
                    .current_dir(&request.cwd);
                c
            } else {
                let mut c = tokio::process::Command::new(&exec_argv[0]);
                c.args(&exec_argv[1..])
                    .current_dir(&request.cwd)
                    .env_clear();
                for k in ["PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TERM", "DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR"] {
                    if let Ok(v) = std::env::var(k) {
                        c.env(k, v);
                    }
                }
                c
            };
            cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            match cmd.spawn() {
                Ok(child) => {
                    proxy_streams(reader, writer, child, buffered).await;
                }
                Err(e) => {
                    let _ = send_error(&mut writer, 4, &format!("agent-shell: failed to start the command: {e}")).await;
                }
            }
        }
    }
}

fn elevated_summary(request: &Request, exec_argv: &[String]) -> String {
    let argv_json = serde_json::to_string(exec_argv).unwrap_or_default();
    let mut s = format!("{}: {}", request.tier.label(), argv_json);
    if !request.reason.is_empty() {
        s.push_str(&format!(" — {}", request.reason));
    }
    truncate_chars(&s, 80)
}

fn elevated_detail(request: &Request, exec_argv: &[String], original: &str) -> String {
    format!(
        "tier: {}\nargv: {}\ncwd: {}\nreason: {}\noriginal: {}",
        request.tier.label(),
        serde_json::to_string(exec_argv).unwrap_or_default(),
        request.cwd,
        if request.reason.is_empty() { "(none)" } else { &request.reason },
        original
    )
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max - 1).collect();
        t.push('…');
        t
    }
}

fn resolve_executable(name: &str) -> Option<PathBuf> {
    #[cfg(unix)]
    fn executable(p: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    if name.contains('/') {
        let p = PathBuf::from(name);
        return executable(&p).then_some(p);
    }
    let path = std::env::var("PATH").ok()?;
    std::env::split_paths(&path).find_map(|d| {
        let p = d.join(name);
        executable(&p).then_some(p)
    })
}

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

async fn handle_sandbox<R: AsyncRead + Unpin + Send, W: AsyncWrite + Unpin + Send + 'static>(
    reader: &mut R,
    mut writer: W,
    config: &Config,
    request: Request,
) {
    let ensured = tokio::task::spawn_blocking({
        let project = config.project.clone();
        move || ensure_container(&project)
    })
    .await;
    let (name, uid) = match ensured {
        Ok(Ok(v)) => v,
        Ok(Err((code, msg))) => {
            let _ = send_error(&mut writer, code, &msg).await;
            return;
        }
        Err(_) => {
            let _ = send_error(&mut writer, 4, "sandbox: container check failed").await;
            return;
        }
    };
    let mut cmd = tokio::process::Command::new("podman");
    cmd.arg("exec")
        .arg("--user")
        .arg(uid.to_string())
        .arg("-w")
        .arg(&config.project)
        .arg(&name)
        .args(&request.argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match cmd.spawn() {
        Ok(child) => {
            let code = proxy_streams(reader, writer, child, std::collections::VecDeque::new()).await;
            if code == 125 {
                eprintln!("[sandbox] podman failure (rc 125) — container or podman problem, not a command failure");
            }
        }
        Err(e) => {
            let _ = send_error(&mut writer, 4, &format!("sandbox: failed to start podman: {e}")).await;
        }
    }
}

/// Proxy one child: stdin frames -> child stdin; child stdout/stderr ->
/// Data frames; on child exit, one Exit frame. Socket close kills the child.
async fn proxy_streams<R: AsyncRead + Unpin + Send, W: AsyncWrite + Unpin + Send + 'static>(
    reader: &mut R,
    writer: W,
    mut child: Child,
    initial: std::collections::VecDeque<(FrameKind, Vec<u8>)>,
) -> i32 {
    use tokio::io::AsyncReadExt;
    use std::os::unix::process::ExitStatusExt;

    let mut child_stdin = child.stdin.take();
    let mut child_stdout = child.stdout.take().expect("stdout piped");
    let mut child_stderr = child.stderr.take().expect("stderr piped");
    // Replay stdin frames buffered while the gate decided.
    for (kind, payload) in initial {
        match kind {
            FrameKind::Data => {
                if let Some((&STREAM_STDIN, bytes)) = payload.split_first()
                    && let Some(stdin) = child_stdin.as_mut()
                {
                    use tokio::io::AsyncWriteExt as _;
                    if stdin.write_all(bytes).await.is_err() { child_stdin = None; }
                }
            }
            FrameKind::Eof if payload == protocol::eof_payload(STREAM_STDIN) => { child_stdin = None; }
            _ => {}
        }
    }
    let writer_arc = Arc::new(tokio::sync::Mutex::new(writer));

    let stdout_writer = writer_arc.clone();
    let stdout_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 8192];
        loop {
            match child_stdout.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut w = stdout_writer.lock().await;
                    if write_frame(&mut *w, FrameKind::Data, &protocol::data_payload(STREAM_STDOUT, &buf[..n])).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    let stderr_writer = writer_arc.clone();
    let stderr_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 8192];
        loop {
            match child_stderr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut w = stderr_writer.lock().await;
                    if write_frame(&mut *w, FrameKind::Data, &protocol::data_payload(STREAM_STDERR, &buf[..n])).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut wait_fut = Box::pin(child.wait());

    loop {
        tokio::select! {
            res = read_frame(reader) => {
                match res {
                    Ok((FrameKind::Data, payload)) => {
                        if let Some((&STREAM_STDIN, bytes)) = payload.split_first()
                            && let Some(stdin) = child_stdin.as_mut()
                        {
                            use tokio::io::AsyncWriteExt as _;
                            if stdin.write_all(bytes).await.is_err() {
                                child_stdin = None;
                            }
                        }
                    }
                    Ok((FrameKind::Eof, payload)) => {
                        if payload == protocol::eof_payload(STREAM_STDIN) {
                            child_stdin = None;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => {
                        // Shim went away: kill the child, drain, report nothing.
                        drop(wait_fut);
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        let _ = stdout_task.await;
                        let _ = stderr_task.await;
                        return 1;
                    }
                }
            }
            res = &mut wait_fut => {
                let code = match res { Ok(status) => status.code().unwrap_or(128 + status.signal().unwrap_or(1)), Err(_) => 1 };
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                let mut w = writer_arc.lock().await;
                let _ = write_frame(&mut *w, FrameKind::Exit, &protocol::exit_payload(code)).await;
                return code;
            }
        }
    }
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

fn project_hash(project: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(project.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

fn ensure_container(project: &Path) -> Result<(String, u32), (u8, String)> {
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
