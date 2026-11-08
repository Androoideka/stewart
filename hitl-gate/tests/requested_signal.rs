//! The Requested/Resolved signal contract: the gate emits `Requested` on
//! registration (before the Request reply returns) and `Resolved` on
//! resolution.
//!
//! Serves the gate in-process on a private session bus with a minimal
//! config (no service directories: method calls to absent services fail
//! fast instead of waiting out service activation). Skipped when
//! dbus-daemon is unavailable.
use std::io::BufRead;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use elevation_protocol::{Client, Decision, Requested, Resolved, BUS_NAME, OBJECT_PATH};
use futures_util::StreamExt;
use hitl_gate::{Gate, GateState, action_monitor, caller_monitor};
use tokio::sync::Mutex;

/// A private bus we must not leak: killed on drop, success or failure.
struct BusGuard {
    child: Child,
    dir: std::path::PathBuf,
}
impl Drop for BusGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Minimal session-bus config: one unix socket, permissive policy, and no
/// `<dir>` entries, so the broker never attempts service activation.
const BUS_CONFIG: &str = r#"<!DOCTYPE busconfig PUBLIC
        "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
        "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
    <type>session</type>
    <listen>unix:path=__DIR__/bus.sock</listen>
    <auth>EXTERNAL</auth>
    <policy context="default">
        <allow user="*"/>
        <allow send_destination="*" eavesdrop="true"/>
        <allow eavesdrop="true"/>
        <allow own="*"/>
    </policy>
</busconfig>
"#;

fn spawn_private_bus() -> Option<BusGuard> {
    let dir = std::env::temp_dir().join(format!(
        "stewart-gate-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).ok()?;
    let config = dir.join("bus.conf");
    std::fs::write(&config, BUS_CONFIG.replace("__DIR__", dir.to_str().unwrap())).ok()?;

    let mut child = Command::new("dbus-daemon")
        .args(["--config-file", config.to_str().unwrap(), "--print-address", "--nofork"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut address = String::new();
    {
        let stdout = child.stdout.as_mut().expect("stdout is piped");
        let mut reader = std::io::BufReader::new(stdout);
        reader.read_line(&mut address).ok()?;
    }
    let address = address.trim().to_string();
    if address.is_empty() {
        return None;
    }
    // Belt and braces: the config pins the socket path; use it directly.
    let _ = address;
    Some(BusGuard {
        child,
        dir: dir.clone(),
    })
}

#[tokio::test]
async fn requested_then_resolved_signals() {
    let Some(bus) = spawn_private_bus() else {
        eprintln!("skipping: dbus-daemon unavailable");
        return;
    };
    let address = format!("unix:path={}/bus.sock", bus.dir.display());

    // The gate serves the private bus in-process (same wiring as the
    // hitl-gate binary).
    let connection = zbus::connection::Builder::address(address.as_str())
        .expect("gate: builder")
        .build()
        .await
        .expect("gate: connect to private bus");
    connection
        .request_name(BUS_NAME)
        .await
        .expect("gate: own the bus name");
    let state = Arc::new(Mutex::new(GateState::new()));
    let emitter = zbus::object_server::SignalEmitter::new(&connection, OBJECT_PATH)
        .expect("gate: emitter")
        .to_owned();
    let gate = Gate::new(state.clone(), connection.clone(), emitter.clone());
    connection
        .object_server()
        .at(OBJECT_PATH, gate)
        .await
        .expect("gate: register interface");
    tokio::spawn(action_monitor(connection.clone(), state.clone(), emitter.clone()));
    tokio::spawn(caller_monitor(connection, state, emitter));

    // The client goes through the protocol's own typed client. The env var
    // is process-global; this file has a single test (cargo runs each test
    // file in its own process).
    // unsafe in edition 2024; single-threaded at this point in the test
    unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address) };
    let client = Client::connect().await.expect("client: connect");

    // Subscribe before requesting: the gate emits Requested before the
    // Request reply returns, so an after-the-fact subscription could miss it.
    let mut requested = client
        .proxy()
        .await
        .expect("client: proxy")
        .receive_requested()
        .await
        .expect("client: subscribe to Requested");
    let id = client
        .request("rm -rf build", "rm -rf build")
        .await
        .expect("client: request");
    let msg = tokio::time::timeout(Duration::from_secs(5), requested.next())
        .await
        .expect("Requested signal timed out")
        .expect("Requested stream closed");
    let requested_sig = Requested::from_message(msg).expect("parse Requested");
    let args = requested_sig.args().expect("Requested args");
    assert_eq!(args.id, id);
    assert_eq!(args.summary, "rm -rf build");
    assert_eq!(args.detail, "rm -rf build");

    let mut resolved = client
        .proxy()
        .await
        .expect("client: proxy")
        .receive_resolved()
        .await
        .expect("client: subscribe to Resolved");
    client
        .resolve(&id, Decision::Approve, "ok")
        .await
        .expect("client: resolve");
    let msg = tokio::time::timeout(Duration::from_secs(5), resolved.next())
        .await
        .expect("Resolved signal timed out")
        .expect("Resolved stream closed");
    let resolved_sig = Resolved::from_message(msg).expect("parse Resolved");
    let args = resolved_sig.args().expect("Resolved args");
    assert_eq!(args.id, id);
    assert_eq!(args.decision, "approve");
    assert_eq!(args.reason, "ok");
}
