//! The shared D-Bus contract for the gate (bus name, path,
//! interface, client).

use serde::{Deserialize, Serialize};
use zbus::proxy;
use zbus::zvariant::Type;

pub const BUS_NAME: &str = "org.hitl.elevation";
pub const OBJECT_PATH: &str = "/elevation";
pub const INTERFACE: &str = "org.hitl.elevation";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Deny,
    /// Gate-made (caller disconnect); clients cannot resolve with this.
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

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct RequestEntry {
    pub id: String,
    pub summary: String,
    /// The full text of what was requested (the command).
    pub detail: String,
    /// Seconds since the request was registered (or resolved).
    pub age_secs: u64,
    pub status: String,
}

impl RequestEntry {
    pub fn status_enum(&self) -> Option<Status> {
        Status::parse(&self.status)
    }
}

#[derive(Clone, Debug)]
pub struct Resolution {
    pub id: String,
    pub decision: Decision,
    pub reason: String,
}

#[proxy(
    interface = "org.hitl.elevation",
    default_service = "org.hitl.elevation",
    default_path = "/elevation"
)]
pub trait Elevation {
    /// Register a request; returns the id. The request is dropped as
    /// `cancelled` when the caller disconnects.
    ///
    /// `summary` is the one-liner shown to the human; `detail` is the full
    /// text of what was requested. Presentation is the gate's policy.
    async fn request(&self, summary: &str, detail: &str) -> zbus::Result<String>;

    async fn list(&self) -> zbus::Result<Vec<RequestEntry>>;

    async fn resolve(&self, id: &str, decision: &str, reason: &str) -> zbus::Result<()>;

    /// Emitted when a request is registered: a dialog-ready entry
    /// (id, summary, detail). Every request receives exactly one
    /// `Requested` and exactly one `Resolved`.
    #[zbus(signal)]
    fn requested(&self, id: String, summary: String, detail: String);

    #[zbus(signal)]
    fn resolved(&self, id: String, decision: String, reason: String);
}

/// A typed client for the gate (short-lived proxies over one session-bus
/// connection).
#[derive(Clone)]
pub struct Client {
    connection: zbus::Connection,
}

impl Client {
    pub fn connection(&self) -> &zbus::Connection {
        &self.connection
    }

    pub async fn connect() -> anyhow::Result<Self> {
        let connection = zbus::Connection::session()
            .await
            .map_err(|e| anyhow::anyhow!("cannot connect to the session bus: {e}"))?;
        Ok(Self { connection })
    }

    /// The proxy (for raw signal streams, e.g. `receive_requested()`).
    pub async fn proxy(&self) -> anyhow::Result<ElevationProxy<'_>> {
        ElevationProxy::builder(&self.connection)
            .build()
            .await
            .map_err(|e| anyhow::anyhow!("hitl gate unavailable on the session bus: {e}"))
    }

    pub async fn request(&self, summary: &str, detail: &str) -> anyhow::Result<String> {
        Ok(self.proxy().await?.request(summary, detail).await?)
    }

    pub async fn list(&self) -> anyhow::Result<Vec<RequestEntry>> {
        Ok(self.proxy().await?.list().await?)
    }

    pub async fn resolve(&self, id: &str, decision: Decision, reason: &str) -> anyhow::Result<()> {
        self.proxy()
            .await?
            .resolve(id, decision.as_str(), reason)
            .await?;
        Ok(())
    }

    /// Block until the request is resolved (the caller's lifetime bounds the wait).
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
