//! The human's CLI for the gate:
//!
//!   hitl list [--json]
//!   hitl show <id>
//!   hitl approve <id> [--reason <text>]
//!   hitl deny <id> [--reason <text>]
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use elevation_protocol::{Client, Decision};

#[derive(Parser)]
#[command(name = "hitl", about = "List, approve, and deny requests at the hitl gate")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List pending requests and recent history
    List {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Show one request in full (summary + detail); pending or recent history
    Show {
        /// Request id (from `hitl list`)
        id: String,
    },
    /// Approve a pending request
    Approve {
        /// Request id (from `hitl list`)
        id: String,
        /// A note recorded with the decision
        #[arg(long)]
        reason: Option<String>,
    },
    /// Deny a pending request
    Deny {
        /// Request id (from `hitl list`)
        id: String,
        /// A note recorded with the decision
        #[arg(long)]
        reason: Option<String>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let client = Client::connect().await?;
            match &cli.cmd {
                Cmd::List { json } => {
                    let entries = client.list().await?;
                    if *json {
                        println!("{}", serde_json::to_string_pretty(&entries)?);
                    } else {
                        print_table(&entries);
                    }
                }
                Cmd::Show { id } => {
                    let entries = client.list().await?;
                    let e = entries
                        .iter()
                        .find(|e| e.id == *id)
                        .ok_or_else(|| anyhow::anyhow!("no request {id} (pending or recent history)"))?;
                    println!("id:      {}", e.id);
                    println!("status:  {}", e.status);
                    println!("age:     {}", format_age(e.age_secs));
                    println!("summary: {}", e.summary);
                    println!("detail:  {}", e.detail);
                    if e.status != "pending" {
                        // The reason lives on the Status endpoint, not in
                        // the List entries.
                        if let Some(res) = client.status(&e.id).await? {
                            if !res.reason.is_empty() {
                                println!("reason:  {}", res.reason);
                            }
                        }
                    }
                }
                Cmd::Approve { id, reason } => {
                    resolve(&client, id, Decision::Approve, reason).await?;
                }
                Cmd::Deny { id, reason } => {
                    resolve(&client, id, Decision::Deny, reason).await?;
                }
            }
            Ok::<_, anyhow::Error>(())
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hitl: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn resolve(
    client: &Client,
    id: &str,
    decision: Decision,
    reason: &Option<String>,
) -> anyhow::Result<()> {
    let reason = reason.clone().unwrap_or_default();
    client.resolve(id, decision, &reason).await?;
    println!("{id} {}", decision.as_str());
    Ok(())
}

fn print_table(entries: &[elevation_protocol::RequestEntry]) {
    if entries.is_empty() {
        println!("no requests");
        return;
    }
    println!("{:<8} {:<10} {:<8} SUMMARY", "ID", "STATUS", "AGE");
    for e in entries {
        let age = format_age(e.age_secs);
        println!(
            "{:<8} {:<10} {:<8} {}",
            e.id,
            e.status,
            age,
            truncate(&e.summary, 80)
        );
    }
}

fn format_age(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h", secs / 3600)
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max - 1).collect();
        t.push('…');
        t
    }
}
