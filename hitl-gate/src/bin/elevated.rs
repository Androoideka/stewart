//! elevated — the human's CLI for the gate.
//!
//!   elevated list [--json]
//!   elevated resolve <id> approve|deny [--reason <text>]
//!
//! Works from the TUI pane, a terminal, or a phone. The pi extension and
//! the future phone app use the same D-Bus interface.
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use elevation_protocol::{Client, Decision};

#[derive(Parser)]
#[command(name = "elevated", about = "Approve or deny agent elevation requests")]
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
    /// Approve or deny a pending request
    Resolve {
        /// Request id (from `elevated list`)
        id: String,
        /// approve or deny
        decision: String,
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
                Cmd::Resolve {
                    id,
                    decision,
                    reason,
                } => {
                    let decision = Decision::parse(decision)
                        .ok_or_else(|| anyhow::anyhow!("decision must be approve or deny"))?;
                    let reason = reason.clone().unwrap_or_default();
                    client.resolve(id, decision, &reason).await?;
                    println!("{id} {}", decision.as_str());
                }
            }
            Ok::<_, anyhow::Error>(())
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("elevated: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn print_table(entries: &[elevation_protocol::RequestEntry]) {
    if entries.is_empty() {
        println!("no requests");
        return;
    }
    println!(
        "{:<8} {:<10} {:<8} {:<5} {}",
        "ID", "STATUS", "AGE", "SUDO", "COMMAND"
    );
    for e in entries {
        let age = format_age(e.age_secs);
        println!(
            "{:<8} {:<10} {:<8} {:<5} {}",
            e.id,
            e.status,
            age,
            if e.sudo { "yes" } else { "-" },
            truncate(&e.command, 80)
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
