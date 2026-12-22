//! The `native` / `sudo` / `sandbox` shims: inside the pen, they send one
//! argv snapshot to the parent over the supervisor socket and proxy
//! stdin/stdout/stderr. They never execute the command themselves.
//! Tier is argv[0]'s basename; bash has already split the argv.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ExitCode;
use std::thread;

use crate::protocol::{
    self, FrameKind, Request, Tier, STREAM_STDERR, STREAM_STDIN, STREAM_STDOUT,
};

pub fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let Some(argv0) = args.first() else {
        return fail(2, "elevate: missing argv[0]");
    };
    let tier = match Tier::from_name(Path::new(argv0).file_name().and_then(|s| s.to_str()).unwrap_or("")) {
        Some(t) => t,
        None => return fail(2, &format!("elevate: unknown shim name {argv0}")),
    };
    let request = match parse(tier, &args[1..]) {
        Ok(r) => r,
        Err((code, msg)) => return fail(code, &msg),
    };
    let sock_path = match std::env::var("STEWART_SUPERVISOR_SOCK") {
        Ok(p) if !p.is_empty() => p,
        _ => return fail(4, "elevate: STEWART_SUPERVISOR_SOCK is not set (supervisor unavailable)"),
    };
    let cwd = match std::env::current_dir() {
        Ok(d) => d.to_string_lossy().into_owned(),
        Err(e) => return fail(4, &format!("elevate: cannot determine cwd: {e}")),
    };
    let mut request = request;
    request.cwd = cwd;

    let mut stream = match UnixStream::connect(&sock_path) {
        Ok(s) => s,
        Err(e) => return fail(4, &format!("elevate: cannot connect to supervisor: {e}")),
    };
    let mut writer = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => return fail(4, &format!("elevate: cannot clone socket: {e}")),
    };
    let payload = match serde_json::to_vec(&request) {
        Ok(p) => p,
        Err(e) => return fail(4, &format!("elevate: cannot encode request: {e}")),
    };
    if protocol::write_frame_sync(&mut writer, FrameKind::Request, &payload).is_err() {
        return fail(4, "elevate: supervisor connection closed before request");
    }

    // Forward stdin -> supervisor on a thread; main thread reads frames.
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if protocol::write_frame_sync(&mut writer, FrameKind::Data, &protocol::data_payload(STREAM_STDIN, &buf[..n])).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = protocol::write_frame_sync(&mut writer, FrameKind::Eof, &protocol::eof_payload(STREAM_STDIN));
    });

    loop {
        match protocol::read_frame_sync(&mut stream) {
            Ok((FrameKind::Data, payload)) => {
                let Some((&stream_id, bytes)) = payload.split_first() else { continue };
                match stream_id {
                    STREAM_STDOUT => {
                        let mut out = io::stdout().lock();
                        let _ = out.write_all(bytes);
                        let _ = out.flush();
                    }
                    STREAM_STDERR => {
                        let mut err = io::stderr().lock();
                        let _ = err.write_all(bytes);
                        let _ = err.flush();
                    }
                    _ => {}
                }
            }
            Ok((FrameKind::Exit, payload)) => {
                let code = if payload.len() == 4 {
                    i32::from_be_bytes(payload.try_into().unwrap())
                } else {
                    1
                };
                return code_to_exit(code);
            }
            Ok((FrameKind::Error, payload)) => {
                if let Some((&code, msg)) = payload.split_first() {
                    if !msg.is_empty() {
                        eprintln!("{}", String::from_utf8_lossy(msg));
                    }
                    return ExitCode::from(code);
                }
                return ExitCode::from(4);
            }
            Ok((FrameKind::Eof, _)) | Ok((FrameKind::Request, _)) => {}
            Err(_) => return fail(4, "elevate: supervisor connection closed before exit"),
        }
    }
}

fn fail(code: u8, msg: &str) -> ExitCode {
    eprintln!("{msg}");
    ExitCode::from(code)
}

fn code_to_exit(code: i32) -> ExitCode {
    if (0..=255).contains(&code) {
        ExitCode::from(code as u8)
    } else {
        ExitCode::from(1)
    }
}

/// Parse shim argv (after argv[0]). native/sudo accept `--reason <text>` and
/// `--`; sandbox takes argv as-is (no gate, no options).
fn parse(tier: Tier, args: &[String]) -> Result<Request, (u8, String)> {
    let mut reason = String::new();
    let mut argv: Vec<String> = Vec::new();
    match tier {
        Tier::Sandbox => {
            argv = args.to_vec();
        }
        Tier::Native | Tier::Sudo => {
            let mut i = 0;
            while i < args.len() {
                let a = &args[i];
                if a == "--" {
                    argv.extend_from_slice(&args[i + 1..]);
                    break;
                }
                if a == "--reason" {
                    let Some(v) = args.get(i + 1) else {
                        return Err((2, format!("{}: --reason requires a value", tier.label())));
                    };
                    reason = v.clone();
                    i += 2;
                    continue;
                }
                if a.starts_with('-') && a.len() > 1 {
                    return Err((
                        2,
                        format!(
                            "{}: takes no options other than --reason (the tier is the privilege)",
                            tier.label()
                        ),
                    ));
                }
                argv.extend_from_slice(&args[i..]);
                break;
            }
        }
    }
    if argv.is_empty() {
        return Err((2, format!("{}: requires a command", tier.label())));
    }
    if argv.iter().any(|a| a.contains('\0')) {
        return Err((2, format!("{}: argv contains NUL", tier.label())));
    }
    Ok(Request {
        tier,
        argv,
        cwd: String::new(),
        reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn native_basics() {
        let r = parse(Tier::Native, &v(&["make"])).unwrap();
        assert_eq!(r.argv, v(&["make"]));
        assert_eq!(r.reason, "");
    }

    #[test]
    fn reason_and_dash_dash() {
        let r = parse(Tier::Sudo, &v(&["--reason", "restart it", "--", "-e", "bash"])).unwrap();
        assert_eq!(r.argv, v(&["-e", "bash"]));
        assert_eq!(r.reason, "restart it");
    }

    #[test]
    fn unknown_options_rejected() {
        for args in [
            v(&["-u", "root", "whoami"]),
            v(&["--weird", "ls"]),
            v(&["--reason=fix", "ls"]),
            v(&["--reason"]),
        ] {
            assert!(parse(Tier::Sudo, &args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn sandbox_takes_argv_as_is() {
        let r = parse(Tier::Sandbox, &v(&["--reason", "x", "ls"])).unwrap();
        assert_eq!(r.argv, v(&["--reason", "x", "ls"]));
        assert!(parse(Tier::Sandbox, &v(&[])).is_err());
    }

    #[test]
    fn empty_rejected() {
        assert!(parse(Tier::Native, &v(&[])).is_err());
        assert!(parse(Tier::Native, &v(&["--reason", "x"])).is_err());
    }
}
