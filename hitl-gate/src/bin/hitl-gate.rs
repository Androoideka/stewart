//! hitl-gate — the human-in-the-loop gate daemon.
//!
//! Owns org.agentsandbox.elevation on the session bus; serves the
//! elevation-protocol interface at /elevation; expires undecided requests
//! after the TTL; relays desktop-notification actions to resolutions.
//! Never runs agent commands.
use std::sync::Arc;

use elevation_protocol::{BUS_NAME, OBJECT_PATH};
use hitl_gate::{Gate, GateState, action_monitor, ttl_sweeper};
use tokio::sync::Mutex;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let state = Arc::new(Mutex::new(GateState::new()));
    let connection = zbus::Connection::session()
        .await
        .map_err(|e| anyhow::anyhow!("cannot connect to the session bus: {e}"))?;
    connection
        .request_name(BUS_NAME)
        .await
        .map_err(|e| anyhow::anyhow!("cannot own {BUS_NAME}: {e}"))?;

    // a standalone emitter (the macro bakes the interface name into the
    // generated signal methods), then register the interface
    let emitter = zbus::object_server::SignalEmitter::new(&connection, OBJECT_PATH)?.to_owned();
    let gate = Gate::new(state.clone(), connection.clone(), emitter.clone());
    connection.object_server().at(OBJECT_PATH, gate).await?;

    tokio::spawn(action_monitor(
        connection.clone(),
        state.clone(),
        emitter.clone(),
    ));
    tokio::spawn(ttl_sweeper(state.clone(), emitter));

    eprintln!("hitl-gate: serving {BUS_NAME} at {OBJECT_PATH}");
    std::future::pending::<()>().await;
    Ok(())
}
