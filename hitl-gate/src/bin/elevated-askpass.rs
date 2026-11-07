//! elevated-askpass — the sudo askpass.
//!
//! sudo spawns it with argv[1] = the prompt. Presents the prompt to the
//! human (kdialog, falling back to zenity; display self-discovered —
//! sudo's env_reset strips DISPLAY) and prints the password to stdout.
//! Headless or no dialog tool: clear error, non-zero exit, so sudo fails
//! cleanly and the agent sees the denial.
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let prompt = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "Password:".to_string());

    // Display self-discovery: sudo's env_reset strips DISPLAY/WAYLAND_DISPLAY.
    let wayland = std::env::var("WAYLAND_DISPLAY").is_ok();
    let x11 = std::env::var("DISPLAY").is_ok();
    if !wayland && !x11 {
        eprintln!(
            "elevated-askpass: no display found (WAYLAND_DISPLAY and DISPLAY unset) — \
             cannot prompt for a password; headless systems cannot use the sudo tier"
        );
        return ExitCode::FAILURE;
    }

    for (tool, args) in [
        (
            "kdialog",
            vec![
                "--password",
                "--title",
                "Agent shell — sudo",
                "--label",
                prompt.as_str(),
            ],
        ),
        (
            "zenity",
            vec![
                "--password",
                "--title=Agent shell — sudo",
                "--text",
                prompt.as_str(),
            ],
        ),
    ] {
        let Ok(out) = Command::new(tool).args(&args).output() else {
            continue; // tool not installed
        };
        match out.status.code() {
            Some(0) => {
                // kdialog/zenity print the password + newline to stdout.
                print!("{}", String::from_utf8_lossy(&out.stdout));
                return ExitCode::SUCCESS;
            }
            // kdialog: 10 = cancel; zenity: 1 = cancel
            Some(10) | Some(1) => {
                eprintln!("elevated-askpass: prompt cancelled");
                return ExitCode::FAILURE;
            }
            _ => {
                eprintln!(
                    "elevated-askpass: {tool} failed (exit {:?})",
                    out.status.code()
                );
                return ExitCode::FAILURE;
            }
        }
    }

    eprintln!(
        "elevated-askpass: no dialog tool available (kdialog, zenity) — \
         cannot prompt for a password"
    );
    ExitCode::FAILURE
}
