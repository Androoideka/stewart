//! The human-in-the-loop approval gate: daemon (session-bus service),
//! `hitl` CLI.
//!
//! A request lives exactly as long as its caller: the gate records the
//! caller's unique bus name at Request and watches the broker's
//! NameOwnerChanged signal; when the caller disconnects (agent killed,
//! harness timeout), the request is dropped as `cancelled`. The gate never
//! times requests out.

use std::{sync::Arc, time::{Duration, Instant}};

use elevation_protocol::{Decision, RequestEntry, ResolutionEntry, Status};
use futures_util::StreamExt;
use std::collections::HashMap;
use tokio::sync::Mutex;

use zbus::Connection;
use zbus::object_server::SignalEmitter;

const HISTORY_LIMIT: usize = 100;

#[derive(Clone, Debug)]
pub struct Pending {
    pub id: String,
    pub summary: String,
    pub detail: String,
    pub created: Instant,
    /// The caller's unique bus name (":1.42"); the request is dropped when
    /// that connection dies.
    pub caller: String,
}

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub id: String,
    pub summary: String,
    pub detail: String,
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
}

impl GateState {
    pub fn new() -> Self {
        Self::default()
    }

    fn pending_entry(&self, p: &Pending) -> RequestEntry {
        RequestEntry {
            id: p.id.clone(),
            summary: p.summary.clone(),
            detail: p.detail.clone(),
            age_secs: p.created.elapsed().as_secs(),
            status: Status::Pending.as_str().to_string(),
        }
    }

    fn history_entry(&self, h: &HistoryEntry) -> RequestEntry {
        RequestEntry {
            id: h.id.clone(),
            summary: h.summary.clone(),
            detail: h.detail.clone(),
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

    /// The request's resolution state: pending, resolved (history
    /// lookup), or None for an unknown id.
    pub fn resolution(&self, id: &str) -> Option<ResolutionEntry> {
        if self.pending.contains_key(id) {
            return Some(ResolutionEntry {
                id: id.to_string(),
                resolved: false,
                decision: String::new(),
                reason: String::new(),
            });
        }
        self.history.iter().find(|h| h.id == id).map(|h| ResolutionEntry {
            id: h.id.clone(),
            resolved: true,
            decision: h.decision.as_str().to_string(),
            reason: h.resolve_reason.clone(),
        })
    }

    /// Remove a pending request into history. No signal emission — the
    /// caller does that.
    pub fn take(&mut self, id: &str, decision: Decision, reason: &str) -> Option<Pending> {
        let p = self.pending.remove(id)?;
        self.history.insert(
            0,
            HistoryEntry {
                id: p.id.clone(),
                summary: p.summary.clone(),
                detail: p.detail.clone(),
                decision,
                resolve_reason: reason.to_string(),
                resolved: Instant::now(),
            },
        );
        self.history.truncate(HISTORY_LIMIT);
        Some(p)
    }

    /// Drop every pending request from a disconnected caller; returns the
    /// Resolved-signal triples the caller must emit.
    pub fn drop_caller(&mut self, caller: &str) -> Vec<(String, String, String)> {
        let ids: Vec<String> = self
            .pending
            .values()
            .filter(|p| p.caller == caller)
            .map(|p| p.id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| {
                self.take(&id, Decision::Cancelled, "caller disconnected")
                    .map(|_| {
                        (
                            id,
                            Decision::Cancelled.as_str().to_string(),
                            "caller disconnected".to_string(),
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

/// Random request id: "r" + 12 hex chars from /dev/urandom. Random rather
/// than a counter so ids never reuse across gate restarts — a stale id from
/// before a restart must not resolve a new request.
fn new_id() -> Result<String, zbus::fdo::Error> {
    let mut buf = [0u8; 6];
    let mut file = std::fs::File::open("/dev/urandom")
        .map_err(|e| zbus::fdo::Error::Failed(format!("cannot open /dev/urandom: {e}")))?;
    std::io::Read::read_exact(&mut file, &mut buf)
        .map_err(|e| zbus::fdo::Error::Failed(format!("cannot read /dev/urandom: {e}")))?;
    let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("r{hex}"))
}

/// The gate's D-Bus interface (method names map to the protocol's
/// CamelCase names).
pub struct Gate {
    state: Arc<Mutex<GateState>>,
    connection: Connection,
    emitter: SignalEmitter<'static>,
    /// The runtime the desktop notification is scheduled on. Captured at
    /// construction (both the daemon and the tests build the gate inside a
    /// tokio runtime); None = cannot schedule.
    handle: Option<tokio::runtime::Handle>,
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
            handle: tokio::runtime::Handle::try_current().ok(),
        }
    }

    async fn emit_requested(&self, id: &str, summary: &str, detail: &str) {
        let _ = self
            .emitter
            .emit(
                "org.hitl.elevation",
                "Requested",
                &(
                    id.to_string(),
                    summary.to_string(),
                    detail.to_string(),
                ),
            )
            .await;
    }

    async fn emit_resolved(&self, id: &str, decision: Decision, reason: &str) {
        let _ = self
            .emitter
            .emit(
                "org.hitl.elevation",
                "Resolved",
                &(
                    id.to_string(),
                    decision.as_str().to_string(),
                    reason.to_string(),
                ),
            )
            .await;
    }

    /// Best-effort desktop notification; headless (no daemon) is not an
    /// error. Scheduled on the gate's tokio runtime: method handlers run on
    /// zbus's own executor thread, which has no tokio reactor, so a
    /// `tokio::time::timeout` called directly from the handler panics.
    async fn notify(&self, id: &str, summary: &str, detail: &str) {
        let Some(handle) = &self.handle else {
            eprintln!("hitl-gate: no tokio runtime; skipping desktop notification");
            return;
        };
        let mut title = summary.to_string();
        if title.len() > 80 {
            title.truncate(title.floor_char_boundary(80));
            title.push('\u{2026}');
        }
        let text = if detail.is_empty() { summary } else { detail };
        let body = format!("{text}\n\nhitl approve {id}");
        let actions = vec![
            (
                zbus::zvariant::Value::from("approve"),
                "Approve".to_string(),
            ),
            (
                zbus::zvariant::Value::from("deny"),
                "Deny".to_string(),
            ),
        ];
        let hints: HashMap<String, zbus::zvariant::Value<'static>> = HashMap::new();
        let connection = self.connection.clone();
        // Capped at 5s: a stuck notification daemon must not hold up Request.
        // The timer lives inside the spawned task, where a reactor exists.
        let outcome = handle
            .spawn(async move {
                let Ok(proxy) = NotificationsProxy::builder(&connection).build().await else {
                    return Err("no notification daemon".to_string());
                };
                match tokio::time::timeout(
                    Duration::from_secs(5),
                    proxy.notify(&title, &body, "", actions, hints, 0),
                )
                .await
                {
                    Ok(Ok(notification_id)) => Ok(notification_id),
                    Ok(Err(e)) => Err(format!("notification failed: {e}")),
                    Err(_) => Err("notification timed out".to_string()),
                }
            })
            .await;
        match outcome {
            Ok(Ok(notification_id)) => {
                self.state
                    .lock()
                    .await
                    .map_notification(notification_id, id.to_string());
            }
            Ok(Err(msg)) => {
                eprintln!("hitl-gate: desktop notification unavailable: {msg}");
            }
            Err(_) => {
                eprintln!("hitl-gate: desktop notification task failed");
            }
        }
    }
}

#[zbus::interface(name = "org.hitl.elevation")]
impl Gate {
    async fn request(
        &self,
        summary: String,
        detail: String,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> Result<String, zbus::fdo::Error> {
        // the caller's unique bus name; present on every real bus call
        let caller = header.sender().map(|s| s.to_string()).unwrap_or_default();
        let id = {
            let mut s = self.state.lock().await;
            let id = new_id()?;
            s.pending.insert(
                id.clone(),
                Pending {
                    id: id.clone(),
                    summary: summary.clone(),
                    detail: detail.clone(),
                    created: Instant::now(),
                    caller,
                },
            );
            id
        };
        // the event before the presentation: subscribers see the request
        // in the same round-trip as the caller gets the id
        self.emit_requested(&id, &summary, &detail).await;
        self.notify(&id, &summary, &detail).await;
        Ok(id)
    }

    async fn list(&self) -> Result<Vec<RequestEntry>, zbus::fdo::Error> {
        Ok(self.state.lock().await.list_entries())
    }

    async fn status(&self, id: String) -> Result<ResolutionEntry, zbus::fdo::Error> {
        self.state
            .lock()
            .await
            .resolution(&id)
            .ok_or_else(|| zbus::fdo::Error::Failed(format!("unknown request id: {id}")))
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
                "cancelled is produced by the gate (caller disconnect); use approve|deny".into(),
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

    /// The first parameter is the emitter the macro injects; it is not on
    /// the wire.
    #[zbus(signal)]
    async fn requested(
        _emitter: &SignalEmitter<'_>,
        id: String,
        summary: String,
        detail: String,
    ) -> zbus::Result<()>;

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

    #[zbus(signal)]
    fn action_activated(&self, notification_id: u32, action_key: &str);
}

/// Approve/Deny clicks on the desktop notification resolve the request.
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
        // button clicks carry no human note; a note only exists when the
        // human typed one via the CLI
        let reason = String::new();
        {
            let mut s = state.lock().await;
            if s.take(&request_id, decision, &reason).is_none() {
                continue;
            }
        }
        let _ = emitter
            .emit(
                "org.hitl.elevation",
                "Resolved",
                &(request_id, decision.as_str().to_string(), reason),
            )
            .await;
    }
}

/// Caller-death watch: the broker announces every connection disconnect as
/// NameOwnerChanged (new owner empty); drop that caller's pending requests.
pub async fn caller_monitor(
    connection: Connection,
    state: Arc<Mutex<GateState>>,
    emitter: SignalEmitter<'static>,
) {
    let rule = match zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .and_then(|b| b.interface("org.freedesktop.DBus"))
        .and_then(|b| b.member("NameOwnerChanged"))
        .map(|b| b.build())
    {
        Ok(rule) => rule,
        Err(e) => {
            eprintln!("hitl-gate: cannot watch caller connections: {e}");
            return;
        }
    };
    let Ok(mut stream) = zbus::MessageStream::for_match_rule(rule, &connection, None).await else {
        eprintln!("hitl-gate: cannot watch caller connections");
        return;
    };
    while let Some(Ok(msg)) = stream.next().await {
        let Some(sig) = zbus::fdo::NameOwnerChanged::from_message(msg) else {
            continue;
        };
        let Ok(args) = sig.args() else {
            continue;
        };
        // released (new owner empty or absent), not acquired/moved
        let released = args.new_owner().as_deref().is_none_or(|n| n.is_empty());
        if !released {
            continue;
        }
        let caller = args.name().to_string();
        let dropped = state.lock().await.drop_caller(&caller);
        for (id, dec, r) in dropped {
            let _ = emitter
                .emit("org.hitl.elevation", "Resolved", &(id, dec, r))
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with_pending(id: &str, caller: &str) -> GateState {
        let mut s = GateState::new();
        s.pending.insert(
            id.to_string(),
            Pending {
                id: id.to_string(),
                summary: "ls".into(),
                detail: "ls".into(),
                created: Instant::now(),
                caller: caller.to_string(),
            },
        );
        s
    }

    #[test]
    fn drop_caller_removes_only_that_caller() {
        let mut s = state_with_pending("r0001", ":1.5");
        s.pending.insert(
            "r0002".into(),
            Pending {
                id: "r0002".into(),
                summary: "ls".into(),
                detail: "ls".into(),
                created: Instant::now(),
                caller: ":1.9".into(),
            },
        );
        let dropped = s.drop_caller(":1.5");
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].0, "r0001");
        assert_eq!(dropped[0].1, "cancelled");
        assert!(s.pending.contains_key("r0002"));
        assert_eq!(s.history.len(), 1);
        assert_eq!(s.history[0].decision, Decision::Cancelled);
        assert_eq!(s.history[0].resolve_reason, "caller disconnected");
    }

    #[test]
    fn drop_caller_no_match_is_noop() {
        let mut s = state_with_pending("r0001", ":1.5");
        assert!(s.drop_caller(":1.9").is_empty());
        assert!(s.pending.contains_key("r0001"));
        assert!(s.history.is_empty());
    }

    #[test]
    fn take_records_history_and_bounded() {
        let mut s = GateState::new();
        for i in 0..(HISTORY_LIMIT + 10) {
            let id = format!("t{:04}", i + 1);
            s.pending.insert(
                id.clone(),
                Pending {
                    id: id.clone(),
                    summary: "ls".into(),
                    detail: "ls".into(),
                    created: Instant::now(),
                    caller: ":1.1".into(),
                },
            );
            s.take(&id, Decision::Approve, "ok");
        }
        assert!(s.pending.is_empty());
        assert_eq!(s.history.len(), HISTORY_LIMIT);
        // newest first
        assert_eq!(s.history[0].id, format!("t{:04}", HISTORY_LIMIT + 10));
    }

    #[test]
    fn list_pending_first_then_history() {
        let mut s = state_with_pending("r0001", ":1.5");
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
