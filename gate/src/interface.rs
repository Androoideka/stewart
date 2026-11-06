//! The D-Bus interface: `org.pi.bolt.elevation`, path `/elevation` (session bus).
//!
//!   Request(command: s, sudo: b, reason: s) -> id: s
//!   List()      -> a(request)   pending + recent history
//!   Resolve(id: s, decision: s, reason: s)
//!   signal Resolved(id: s, decision: s, reason: s)
//!
//! Decision strings: "approve" | "deny".
//! Status strings:   "pending" | "approved" | "denied" | "cancelled".
//!
//! (zbus interface definitions go here as we implement.)
