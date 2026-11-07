//! hitl-gate — the human-in-the-loop approval gate.
//!
//! One crate, three binaries:
//!   hitl-gate          the user systemd service; owns org.agentsandbox.elevation
//!                      on the session bus; holds pending requests + bounded
//!                      history; expires undecided requests after a TTL.
//!                      Never runs agent commands.
//!   elevated           the human's CLI: list / resolve. The phone-safe
//!                      surface, and the pi extension's interface.
//!   elevated-askpass   the sudo askpass: presents the password prompt to
//!                      the human (kdialog/zenity), prints the password to
//!                      stdout.
//!
//! The elevation client (request → wait → execute) lives in agent-shell —
//! the shell's user/sudo tiers are in-process callers of this gate.
//!
//! ## Why TTL instead of caller-death cancellation
//!
//! zbus 5's service interface does not expose the caller's unique bus name
//! to method implementations, so the gate cannot watch a specific caller
//! for NameOwnerChanged. Pending requests instead expire after
//! [`PENDING_TTL`] (swept on every method call and on a 30 s timer). The
//! Resolved signal (decision `cancelled`) unblocks any in-process waiter.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use elevation_protocol::{Decision, RequestEntry, Status};
use futures_util::StreamExt;
use std::collections::HashMap;
use tokio::sync::Mutex;

use zbus::Connection;
use zbus::object_server::SignalEmitter;

/// Pending requests older than this expire as `cancelled`.
pub const PENDING_TTL: Duration = Duration::from_secs(10 * 60);
/// History kept after resolution.
const HISTORY_LIMIT: usize = 100;

#[derive(Clone, Debug)]
pub struct Pending {
    pub id: String,
    pub command: String,
    pub sudo: bool,
    pub reason: String,
    pub created: Instant,
}

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub id: String,
    pub command: String,
    pub sudo: bool,
    pub request_reason: String,
    pub decision: Decision,
    pub resolve_reason: String,
    pub resolved: Instant,
}

#[derive(Default)]
pub struct GateState {
    pending: HashMap<String, Pending>,
    history: Vec<HistoryEntry>,
    /// notification id → request id (desktop notification actions).
    notif_map: HashMap<u32, String>,
    next_id: u64,
}

impl GateState {
    pub fn new() -> Self {
        Self::default()
    }

    fn pending_entry(&self, p: &Pending) -> RequestEntry {
        RequestEntry {
            id: p.id.clone(),
            command: p.command.clone(),
            sudo: p.sudo,
            age_secs: p.created.elapsed().as_secs(),
            status: Status::Pending.as_str().to_string(),
        }
    }

    fn history_entry(&self, h: &HistoryEntry) -> RequestEntry {
        RequestEntry {
            id: h.id.clone(),
            command: h.command.clone(),
            sudo: h.sudo,
            age_secs: h.resolved.elapsed().as_secs(),
            status: match h.decision {
                Decision::Approve => Status::Approved,
                Decision::Deny => Status::Denied,
                Decision::Cancelled => Status::Cancelled,
            }
            .as_str()
            .to_string(),
        }
    }

    /// Pending first (newest), then history (newest).
    pub fn list_entries(&self) -> Vec<RequestEntry> {
        let mut out: Vec<RequestEntry> = self
            .pending
            .values()
            .map(|p| self.pending_entry(p))
            .collect();
        out.extend(self.history.iter().map(|h| self.history_entry(h)));
        out
    }

    /// Remove a pending request and record it as resolved. Returns the
    /// removed request. No signal emission — the caller does that.
    pub fn take(&mut self, id: &str, decision: Decision, reason: &str) -> Option<Pending> {
        let p = self.pending.remove(id)?;
        self.history.insert(
            0,
            HistoryEntry {
                id: p.id.clone(),
                command: p.command.clone(),
                sudo: p.sudo,
                request_reason: p.reason.clone(),
                decision,
                resolve_reason: reason.to_string(),
                resolved: Instant::now(),
            },
        );
        self.history.truncate(HISTORY_LIMIT);
        Some(p)
    }

    /// Expire all pending requests past the TTL. Returns (id, decision,
    /// reason) triples for the signal emissions the caller must make.
    pub fn sweep_expired(&mut self) -> Vec<(String, String, String)> {
        let now = Instant::now();
        let expired: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, p)| now.duration_since(p.created) >= PENDING_TTL)
            .map(|(id, _)| id.clone())
            .collect();
        expired
            .into_iter()
            .filter_map(|id| {
                self.take(
                    &id,
                    Decision::Cancelled,
                    "expired without a decision (10 min TTL)",
                )
                .map(|_| {
                    (
                        id,
                        Decision::Cancelled.as_str().to_string(),
                        "expired without a decision (10 min TTL)".to_string(),
                    )
                })
            })
            .collect()
    }

    pub fn map_notification(&mut self, notification_id: u32, request_id: String) {
        self.notif_map.insert(notification_id, request_id);
    }

    pub fn take_notification(&mut self, notification_id: u32) -> Option<String> {
        self.notif_map.remove(&notification_id)
    }
}

/// The gate's D-Bus interface. Method names map to the protocol crate's
/// CamelCase names (request → Request, …).
pub struct Gate {
    state: Arc<Mutex<GateState>>,
    connection: Connection,
    emitter: SignalEmitter<'static>,
}

impl Gate {
    pub fn new(
        state: Arc<Mutex<GateState>>,
        connection: Connection,
        emitter: SignalEmitter<'static>,
    ) -> Self {
        Self {
            state,
            connection,
            emitter,
        }
    }

    async fn emit_resolved(&self, id: &str, decision: Decision, reason: &str) {
        let _ = self
            .emitter
            .emit(
                "org.agentsandbox.elevation",
                "Resolved",
                &(
                    id.to_string(),
                    decision.as_str().to_string(),
                    reason.to_string(),
                ),
            )
            .await;
    }

    /// Best-effort desktop notification with Approve/Deny actions. A
    /// missing notification daemon (headless) is not an error.
    async fn notify(&self, id: &str, command: &str, sudo: bool) {
        let Ok(proxy) = NotificationsProxy::builder(&self.connection).build().await else {
            return;
        };
        let mut cmd = command.to_string();
        if cmd.len() > 200 {
            cmd.truncate(200);
            cmd.push('…');
        }
        let tier = if sudo { "sudo" } else { "user" };
        let body = format!("{cmd}\n\n{tier} tier — resolve: elevated resolve {id} approve");
        let actions = vec![
            (
                zbus::zvariant::Value::from("approve"),
                "Approve".to_string(),
            ),
            (zbus::zvariant::Value::from("deny"), "Deny".to_string()),
        ];
        let hints: HashMap<String, zbus::zvariant::Value<'static>> = HashMap::new();
        match proxy
            .notify(
                "Agent shell — elevation request",
                &body,
                "",
                actions,
                hints,
                0,
            )
            .await
        {
            Ok(notification_id) => {
                self.state
                    .lock()
                    .await
                    .map_notification(notification_id, id.to_string());
            }
            Err(e) => {
                eprintln!("hitl-gate: desktop notification unavailable: {e}");
            }
        }
    }
}

#[zbus::interface(name = "org.agentsandbox.elevation")]
impl Gate {
    async fn request(
        &self,
        command: String,
        sudo: bool,
        reason: String,
    ) -> Result<String, zbus::fdo::Error> {
        // keep the queue fresh before adding
        let expired = self.state.lock().await.sweep_expired();
        for (id, _dec, r) in expired {
            self.emit_resolved(&id, Decision::Cancelled, &r).await;
        }

        let id = {
            let mut s = self.state.lock().await;
            s.next_id += 1;
            let id = format!("r{:04}", s.next_id);
            s.pending.insert(
                id.clone(),
                Pending {
                    id: id.clone(),
                    command: command.clone(),
                    sudo,
                    reason: reason.clone(),
                    created: Instant::now(),
                },
            );
            id
        };
        self.notify(&id, &command, sudo).await;
        Ok(id)
    }

    async fn list(&self) -> Result<Vec<RequestEntry>, zbus::fdo::Error> {
        let expired = self.state.lock().await.sweep_expired();
        for (id, _dec, r) in expired {
            self.emit_resolved(&id, Decision::Cancelled, &r).await;
        }
        Ok(self.state.lock().await.list_entries())
    }

    async fn resolve(
        &self,
        id: String,
        decision: String,
        reason: String,
    ) -> Result<(), zbus::fdo::Error> {
        let decision = Decision::parse(&decision)
            .ok_or_else(|| zbus::fdo::Error::Failed(format!("unknown decision: {decision}")))?;
        if decision == Decision::Cancelled {
            return Err(zbus::fdo::Error::Failed(
                "cancelled is reserved for the gate's TTL".into(),
            ));
        }
        {
            let mut s = self.state.lock().await;
            if s.take(&id, decision, &reason).is_none() {
                return Err(zbus::fdo::Error::Failed(format!("no pending request {id}")));
            }
        }
        self.emit_resolved(&id, decision, &reason).await;
        Ok(())
    }

    /// Emitted on resolve (approve, deny, or TTL cancel). The first
    /// parameter is the emitter the macro injects; it is not on the wire.
    #[zbus(signal)]
    async fn resolved(
        _emitter: &SignalEmitter<'_>,
        id: String,
        decision: String,
        reason: String,
    ) -> zbus::Result<()>;
}

/// The freedesktop Notifications interface (org.freedesktop.Notifications).
#[zbus::proxy(
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications",
    interface = "org.freedesktop.Notifications"
)]
trait Notifications {
    fn notify(
        &self,
        summary: &str,
        body: &str,
        icon: &str,
        actions: Vec<(zbus::zvariant::Value<'static>, String)>,
        hints: HashMap<String, zbus::zvariant::Value<'static>>,
        timeout: i32,
    ) -> zbus::Result<u32>;

    /// Emitted when the user activates a notification action.
    #[zbus(signal)]
    fn action_activated(&self, notification_id: u32, action_key: &str);
}

/// Desktop-notification action monitor: Approve/Deny clicks resolve the
/// request. Runs as a task next to the daemon.
pub async fn action_monitor(
    connection: Connection,
    state: Arc<Mutex<GateState>>,
    emitter: SignalEmitter<'static>,
) {
    let Ok(proxy) = NotificationsProxy::builder(&connection).build().await else {
        return;
    };
    let Ok(mut stream) = proxy.receive_action_activated().await else {
        return;
    };
    while let Some(msg) = stream.next().await {
        let Some(sig) = ActionActivated::from_message(msg) else {
            continue;
        };
        let Ok(args) = sig.args() else {
            continue;
        };
        let Some(request_id) = state.lock().await.take_notification(args.notification_id) else {
            continue;
        };
        let decision = if args.action_key == "approve" {
            Decision::Approve
        } else {
            Decision::Deny
        };
        let reason = format!("{} via desktop notification", decision.as_str());
        {
            let mut s = state.lock().await;
            if s.take(&request_id, decision, &reason).is_none() {
                continue;
            }
        }
        let _ = emitter
            .emit(
                "org.agentsandbox.elevation",
                "Resolved",
                &(request_id, decision.as_str().to_string(), reason),
            )
            .await;
    }
}

/// TTL sweeper: expires undecided requests even when no method is called.
pub async fn ttl_sweeper(state: Arc<Mutex<GateState>>, emitter: SignalEmitter<'static>) {
    let mut interval = tokio::time::interval(Duration::from_secs(30));
    loop {
        interval.tick().await;
        let expired = state.lock().await.sweep_expired();
        for (id, dec, r) in expired {
            let _ = emitter
                .emit("org.agentsandbox.elevation", "Resolved", &(id, dec, r))
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with_pending(id: &str, age: Duration) -> GateState {
        let mut s = GateState::new();
        s.next_id = 1;
        s.pending.insert(
            id.to_string(),
            Pending {
                id: id.to_string(),
                command: "ls".into(),
                sudo: false,
                reason: String::new(),
                created: Instant::now() - age,
            },
        );
        s
    }

    #[test]
    fn sweep_keeps_fresh_expires_old() {
        let mut s = state_with_pending("r0001", Duration::from_secs(30));
        s.next_id = 2;
        s.pending.insert(
            "r0002".into(),
            Pending {
                id: "r0002".into(),
                command: "ls".into(),
                sudo: false,
                reason: String::new(),
                created: Instant::now() - Duration::from_secs(11 * 60),
            },
        );
        let expired = s.sweep_expired();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, "r0002");
        assert_eq!(expired[0].1, "cancelled");
        assert!(s.pending.contains_key("r0001"));
        assert_eq!(s.history.len(), 1);
        assert_eq!(s.history[0].decision, Decision::Cancelled);
    }

    #[test]
    fn take_records_history_and_bounded() {
        let mut s = GateState::new();
        for i in 0..(HISTORY_LIMIT + 10) {
            s.next_id += 1;
            let id = format!("r{:04}", s.next_id);
            s.pending.insert(
                id.clone(),
                Pending {
                    id: id.clone(),
                    command: "ls".into(),
                    sudo: false,
                    reason: String::new(),
                    created: Instant::now(),
                },
            );
            s.take(&id, Decision::Approve, "ok");
        }
        assert!(s.pending.is_empty());
        assert_eq!(s.history.len(), HISTORY_LIMIT);
        // newest first
        assert_eq!(s.history[0].id, format!("r{:04}", HISTORY_LIMIT + 10));
    }

    #[test]
    fn list_pending_first_then_history() {
        let mut s = state_with_pending("r0001", Duration::from_secs(5));
        s.take("r0001", Decision::Deny, "no");
        let entries = s.list_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].status, "denied");
    }

    #[test]
    fn notification_map_roundtrip() {
        let mut s = GateState::new();
        s.map_notification(42, "r0001".into());
        assert_eq!(s.take_notification(42), Some("r0001".into()));
        assert_eq!(s.take_notification(42), None);
    }
}
