//! e2e — request a resolution and block until the gate resolves it.
//!
//! Run inside a session bus with the gate running; resolve from another
//! process (elevated CLI) while this blocks.
use elevation_protocol::Client;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let client = Client::connect().await?;
    let id = client
        .request("sudo --reason \"e2e\" ls /root", true, "e2e test")
        .await?;
    println!("requested: {id}");
    let res = client.wait_resolved(&id).await?;
    println!("resolved: {} ({})", res.decision.as_str(), res.reason);
    Ok(())
}
