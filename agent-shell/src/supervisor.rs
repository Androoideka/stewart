//! The supervisor: agent-shell's second hat while the pen runs. It listens
//! on a unix socket bind-mounted into the pen, takes one argv snapshot per
//! connection, and either files a gate request (native/sudo) or execs into
//! the project container (sandbox) — then proxies stdin/stdout/stderr and
//! returns the exit code. The gate never executes anything; the shim
//! never does either. Display and exec use the same snapshot.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use elevation_protocol::{Client, Decision};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::process::Child;

use crate::locate;
use crate::protocol::async_io::{read_frame, write_frame};
use crate::sandbox;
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
        let shim_binary = locate::sibling("elevate")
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

async fn accept_loop(
    listener: tokio::net::UnixListener,
    socket_path: &Path,
    config: Config,
    shutdown: Arc<AtomicBool>,
) {
    let mut handles = Vec::new();
    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        match tokio::time::timeout(Duration::from_millis(100), listener.accept()).await {
            Ok(Ok((stream, _))) => {
                handles.push(tokio::spawn(handle_connection(stream, config.clone())));
            }
            Ok(Err(_)) => break,
            Err(_) => {}
        }
    }
    // Shutdown: abort in-flight handlers so a stopped supervisor leaves no
    // orphaned children or pending gate waits. Child kill_on_drop kills
    // spawned commands when their proxy future is dropped; dropping the
    // gate Client closes its D-Bus connection, cancelling pending requests.
    for h in &handles {
        h.abort();
    }
    for h in handles {
        let _ = h.await;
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
    // it, so the displayed path is the executed path. For sudo, resolve
    // pkexec before filing the gate request so a missing polkit does not
    // burn a human approval.
    let pkexec_path: Option<PathBuf> = if request.tier == Tier::Sudo {
        match resolve_executable("pkexec") {
            Some(p) => Some(p),
            None => {
                let _ = send_error(
                    &mut writer,
                    4,
                    "sudo: pkexec not found — the sudo shim needs polkit",
                )
                .await;
                return;
            }
        }
    } else {
        None
    };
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
    let summary = elevated_summary(&request, &exec_argv, &config.project);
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
                Err(_) => {
                // Shim gone: cancel the gate wait and close the D-Bus
                // connection so the gate drops the pending request.
                drop(wait_fut);
                drop(client);
                return;
            }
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
                // The session's polkit agent prompts for the admin
                // password; Stewart never handles the credential. Only
                // the session-bus vars are needed for pkexec to reach
                // polkitd — pkexec sanitizes the target command's env.
                let mut c = tokio::process::Command::new(pkexec_path.as_deref().unwrap());
                c.env_clear();
                for k in ["PATH", "LANG", "LC_ALL", "TERM", "DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR"] {
                    if let Ok(v) = std::env::var(k) {
                        c.env(k, v);
                    }
                }
                // pkexec has no `--` separator: the first
                // non-option argument is the program.
                c.arg("--keep-cwd")
                    .arg("--user")
                    .arg("root")
                    .arg(&exec_argv[0])
                    .args(&exec_argv[1..])
                    .current_dir(&request.cwd);
                c
            } else {
                let mut c = tokio::process::Command::new(&exec_argv[0]);
                c.args(&exec_argv[1..])
                    .current_dir(&request.cwd)
                    .env_clear();
                for k in ["PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TERM", "DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "SSH_AUTH_SOCK"] {
                    if let Ok(v) = std::env::var(k) {
                        c.env(k, v);
                    }
                }
                c
            };
            cmd.process_group(0)
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            match cmd.spawn() {
                Ok(child) => {
                    let guard = ProcessGroupGuard(child.id());
                    proxy_streams(reader, writer, child, buffered, guard).await;
                }
                Err(e) => {
                    let _ = send_error(&mut writer, 4, &format!("agent-shell: failed to start the command: {e}")).await;
                }
            }
        }
    }
}

fn elevated_summary(request: &Request, exec_argv: &[String], project: &Path) -> String {
    let argv_json = serde_json::to_string(exec_argv).unwrap_or_default();
    let mut s = format!("{}: {}", request.tier.label(), argv_json);
    // Surface a non-default cwd: the notification shows only the summary,
    // so the human should see when the agent cd'd elsewhere.
    if Path::new(&request.cwd) != project {
        s.push_str(&format!(" (cwd: {})", request.cwd));
    }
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

async fn handle_sandbox<R: AsyncRead + Unpin + Send, W: AsyncWrite + Unpin + Send + 'static>(
    reader: &mut R,
    mut writer: W,
    config: &Config,
    request: Request,
) {
    let ensured = tokio::task::spawn_blocking({
        let project = config.project.clone();
        move || sandbox::ensure_container(&project)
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
    // Preserve the shim's cwd when it is inside the project (e.g.
    // `cd sub && sandbox ...`); fall back to the project root otherwise.
    let workdir = if Path::new(&request.cwd).starts_with(&config.project) {
        request.cwd.clone()
    } else {
        config.project.to_string_lossy().into_owned()
    };
    let mut cmd = tokio::process::Command::new("podman");
    cmd.arg("exec")
        .arg("--user")
        .arg(uid.to_string())
        .arg("-w")
        .arg(&workdir)
        .arg(&name)
        .args(&request.argv)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match cmd.spawn() {
        Ok(child) => {
            let code = proxy_streams(reader, writer, child, std::collections::VecDeque::new(), ProcessGroupGuard(None)).await;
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
/// Kills the child's whole process group when dropped while armed, so
/// cancelling a proxy (socket close, runtime teardown) takes descendants
/// with it, not just the direct child. Disarm on normal completion: an
/// approved command may intentionally launch background descendants.
struct ProcessGroupGuard(Option<u32>);

impl ProcessGroupGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL); }
        }
    }
}

async fn proxy_streams<R: AsyncRead + Unpin + Send, W: AsyncWrite + Unpin + Send + 'static>(
    reader: &mut R,
    writer: W,
    mut child: Child,
    initial: std::collections::VecDeque<(FrameKind, Vec<u8>)>,
    mut guard: ProcessGroupGuard,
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
                        // Shim went away: kill the whole process group
                        // (descendants may hold the stdio pipes open),
                        // drain, report nothing.
                        drop(wait_fut);
                        drop(guard);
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
                // Normal completion: the shim's lifetime follows the
                // directly executed command, not descendants that
                // inherited the pipes. Disarm (descendants survive),
                // stop forwarding, then report exit — no output
                // frames after Exit, at the cost of possible tail
                // output still buffered in the pipes.
                guard.disarm();
                stdout_task.abort();
                stderr_task.abort();
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                let mut w = writer_arc.lock().await;
                let _ = write_frame(&mut *w, FrameKind::Exit, &protocol::exit_payload(code)).await;
                return code;
            }
        }
    }
}
