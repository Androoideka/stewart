//! agent-elevation-gate — human-in-the-loop host elevation.
//!
//! One crate, four binaries:
//!   elevation-gate    the user systemd service; owns org.pi.bolt.elevation
//!                     on the session bus; holds pending requests + bounded history;
//!                     cancels a request when its waiter's bus name disappears.
//!   elevation-waiter  one per elevated-bash call; registers a request, emits
//!                     the desktop notification, blocks on `Resolved` (no
//!                     timeout), then runs the command (as the user, or via
//!                     sudo -A with elevated-askpass).
//!   elevated-askpass  the sudo askpass; presents the password prompt to the
//!                     human, prints the password to stdout.
//!   elevated          the human's CLI: list / resolve / history.

pub mod interface;

/// D-Bus bus name owned by the gate (session bus).
pub const BUS_NAME: &str = "org.pi.bolt.elevation";
/// Object path for the interface.
pub const OBJECT_PATH: &str = "/elevation";
