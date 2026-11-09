//! The sudo askpass: presents the prompt (argv[1]) to the human via
//! kdialog/zenity and prints the password to stdout. Headless: clear
//! error, non-zero exit, so sudo fails cleanly.
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    // sudo passes the prompt as argv[1] on most versions, piped on stdin on
    // others; check both.
    let prompt = match std::env::args().nth(1) {
        Some(p) if !p.is_empty() => p,
        _ => {
            use std::io::BufRead;
            let mut line = String::new();
            let _ = std::io::stdin().lock().read_line(&mut line);
            let line = line.trim();
            if line.is_empty() {
                "Password:".to_string()
            } else {
                line.to_string()
            }
        }
    };

    // Display self-discovery: sudo's env_reset strips DISPLAY/WAYLAND_DISPLAY.
    let wayland = std::env::var("WAYLAND_DISPLAY").is_ok();
    let x11 = std::env::var("DISPLAY").is_ok();
    if !wayland && !x11 {
        eprintln!(
            "sudo-askpass: no display found (WAYLAND_DISPLAY and DISPLAY unset) — cannot prompt for a password; headless systems cannot use the root tier"
        );
        return ExitCode::FAILURE;
    }

    // Dialog tools, in preference order. `cancel_code` is the exit code
    // that unambiguously means "the human closed the dialog" (kdialog: 10;
    // zenity has none — it returns 1 for both cancel and error). Any other
    // non-zero exit is a tool failure: try the next tool rather than
    // failing the prompt, so a broken first tool cannot block the tier.
    let tools: [(&str, Vec<&str>, Option<i32>); 2] = [
        (
            "kdialog",
            vec!["--password", "--title", "sudo", "--label", prompt.as_str()],
            Some(10),
        ),
        (
            "zenity",
            vec!["--password", "--title=sudo", "--text", prompt.as_str()],
            None,
        ),
    ];

    let mut last_failure: String = "no dialog tool available (kdialog, zenity)".into();
    for (tool, args, cancel_code) in tools {
        let Ok(out) = Command::new(tool).args(&args).output() else {
            continue; // tool not installed
        };
        match out.status.code() {
            Some(0) => {
                // kdialog/zenity print the password + newline to stdout.
                print!("{}", String::from_utf8_lossy(&out.stdout));
                return ExitCode::SUCCESS;
            }
            Some(c) if Some(c) == cancel_code => {
                eprintln!("sudo-askpass: prompt cancelled");
                return ExitCode::FAILURE;
            }
            other => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                last_failure = format!(
                    "{tool} failed (exit {other:?}){}",
                    if stderr.trim().is_empty() {
                        String::new()
                    } else {
                        format!(": {stderr}")
                    }
                );
            }
        }
    }

    eprintln!("sudo-askpass: {last_failure} — cannot prompt for a password");
    ExitCode::FAILURE
}
