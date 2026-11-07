//! hitl-gate — the human-in-the-loop approval gate.
//!
//! One crate, three binaries:
//!   hitl-gate          the user systemd service; owns org.agentsandbox.elevation
//!                      on the session bus; holds pending requests + bounded
//!                      history; cancels a request when its caller's bus
//!                      connection disappears. Never runs agent commands.
//!   elevated           the human's CLI: list / resolve / history. The
//!                      phone-safe surface, and the pi extension's interface.
//!   elevated-askpass   the sudo askpass: presents the password prompt to
//!                      the human (kdialog), prints the password to stdout.
//!
//! The elevation client (request → wait → execute) lives in agent-shell —
//! the shell's user/sudo tiers are in-process callers of this gate.
