//! elevated-askpass — the sudo askpass (scaffold).
//!
//! sudo spawns it with argv[1] = the prompt. Presents the prompt to the
//! human (kdialog --password on the desktop; display self-discovered —
//! sudo's env_reset strips DISPLAY) and prints the password to stdout.
//! Headless: clear error, non-zero exit, so sudo fails cleanly.
fn main() {
    eprintln!("elevated-askpass: scaffold — see PLAN.md phase 2");
}
