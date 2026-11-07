//! elevation-protocol — the shared D-Bus contract between the hitl gate
//! and its clients (agent-shell, elevated, elevated-askpass).
//!
//! Bus name `org.agentsandbox.elevation`, path `/elevation`, session bus.
//! The session bus is the per-user boundary: /run/user/UID is 0700, so no
//! policy file is needed.
//!
//! The client side (this crate) is a `#[zbus::proxy]` trait; the gate
//! daemon implements the same interface with a `#[zbus::interface]` impl
//! block. Method names, signatures, and the signal define the contract.

use serde::{Deserialize, Serialize};
use zbus::proxy;
use zbus::zvariant::Type;

/// D-Bus bus name owned by the gate (session bus).
pub const BUS_NAME: &str = "org.agentsandbox.elevation";
/// Object path for the interface.
pub const OBJECT_PATH: &str = "/elevation";
/// Interface name.
pub const INTERFACE: &str = "org.agentsandbox.elevation";

/// The decision a human makes on a pending request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Deny,
    /// Gate-made: the request expired (TTL) without a human decision.
    /// Clients cannot resolve with this — only the gate's sweeper can.
    Cancelled,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Approve => "approve",
            Decision::Deny => "deny",
            Decision::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "approve" => Some(Decision::Approve),
            "deny" => Some(Decision::Deny),
            "cancelled" => Some(Decision::Cancelled),
            _ => None,
        }
    }
}

/// The lifecycle state of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    Approved,
    Denied,
    Cancelled,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Approved => "approved",
            Status::Denied => "denied",
            Status::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Status::Pending),
            "approved" => Some(Status::Approved),
            "denied" => Some(Status::Denied),
            "cancelled" => Some(Status::Cancelled),
            _ => None,
        }
    }
}

/// One row of `List()`: a pending request or a recent history entry.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct RequestEntry {
    pub id: String,
    pub command: String,
    pub sudo: bool,
    /// Seconds since the request was registered.
    pub age_secs: u64,
    /// `Status::as_str()`.
    pub status: String,
}

impl RequestEntry {
    pub fn status_enum(&self) -> Option<Status> {
        Status::parse(&self.status)
    }
}

/// The outcome of a request, as delivered by the `Resolved` signal.
#[derive(Clone, Debug)]
pub struct Resolution {
    pub id: String,
    pub decision: Decision,
    /// The human's reason (may be empty).
    pub reason: String,
}

/// The gate's interface as seen by clients. The gate daemon implements the
/// same interface with a `#[zbus::interface]` impl block.
#[proxy(
    interface = "org.agentsandbox.elevation",
    default_service = "org.agentsandbox.elevation",
    default_path = "/elevation"
)]
pub trait Elevation {
    /// Register a request; returns a fresh id. The gate records the command,
    /// the sudo flag, and the reason. Every request is independent — no
    /// coalescing. Pending requests expire after the gate's TTL (10 min)
    /// as `cancelled`.
    async fn request(&self, command: &str, sudo: bool, reason: &str) -> zbus::Result<String>;

    /// Pending requests + recent history.
    async fn list(&self) -> zbus::Result<Vec<RequestEntry>>;

    /// The only way to decide. Errors if the request is not pending.
    async fn resolve(&self, id: &str, decision: &str, reason: &str) -> zbus::Result<()>;

    /// Emitted on resolve (approve, deny, or cancel).
    #[zbus(signal)]
    fn resolved(&self, id: String, decision: String, reason: String);
}

/// A typed client for the gate. Owns the session-bus connection; each
/// call builds a short-lived proxy (zbus proxies borrow their connection).
#[derive(Clone)]
pub struct Client {
    connection: zbus::Connection,
}

impl Client {
    /// The underlying session-bus connection (for watchers).
    pub fn connection(&self) -> &zbus::Connection {
        &self.connection
    }

    /// Connect to the session bus.
    pub async fn connect() -> anyhow::Result<Self> {
        let connection = zbus::Connection::session()
            .await
            .map_err(|e| anyhow::anyhow!("cannot connect to the session bus: {e}"))?;
        Ok(Self { connection })
    }

    async fn proxy(&self) -> anyhow::Result<ElevationProxy<'_>> {
        Ok(ElevationProxy::builder(&self.connection)
            .build()
            .await
            .map_err(|e| anyhow::anyhow!("elevation gate unavailable on the session bus: {e}"))?)
    }

    /// Register a request; returns the request id.
    pub async fn request(&self, command: &str, sudo: bool, reason: &str) -> anyhow::Result<String> {
        Ok(self.proxy().await?.request(command, sudo, reason).await?)
    }

    /// Pending requests + recent history.
    pub async fn list(&self) -> anyhow::Result<Vec<RequestEntry>> {
        Ok(self.proxy().await?.list().await?)
    }

    /// Approve or deny a pending request.
    pub async fn resolve(&self, id: &str, decision: Decision, reason: &str) -> anyhow::Result<()> {
        self.proxy()
            .await?
            .resolve(id, decision.as_str(), reason)
            .await?;
        Ok(())
    }

    /// Block until the given request is resolved. The gate's TTL (10 min)
    /// bounds the wait: an undecided request resolves as `cancelled`.
    pub async fn wait_resolved(&self, id: &str) -> anyhow::Result<Resolution> {
        use futures_util::StreamExt;
        let mut stream = self.proxy().await?.receive_resolved().await?;
        while let Some(msg) = stream.next().await {
            let Some(res) = Resolved::from_message(msg) else {
                continue;
            };
            let args = res.args()?;
            if args.id.as_str() != id {
                continue;
            }
            let decision = Decision::parse(args.decision.as_str())
                .ok_or_else(|| anyhow::anyhow!("unknown decision: {}", args.decision))?;
            return Ok(Resolution {
                id: args.id.to_owned(),
                decision,
                reason: args.reason.to_owned(),
            });
        }
        Err(anyhow::anyhow!(
            "gate connection closed before request {id} was resolved"
        ))
    }
}
