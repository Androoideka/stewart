//! hitl-gate — the human-in-the-loop gate daemon (scaffold).
//!
//! Owns org.agentsandbox.elevation on the session bus; implements the
//! elevation-protocol interface:
//!   request()  — register a pending request (command, sudo, reason,
//!                caller's unique bus name); notify the desktop.
//!   list()     — pending + bounded history.
//!   resolve()  — approve/deny; emit Resolved.
//! Cancels a request when its caller's connection dies (NameOwnerChange on
//! the unique name). Never runs agent commands.
fn main() {
    eprintln!("hitl-gate: scaffold — see PLAN.md phase 2");
}
