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
async fn wait_resolved_survives_fast_resolution() {
    let Some(bus) = spawn_private_bus() else {
        eprintln!("skipping: dbus-daemon unavailable");
        return;
    };
    let address = format!("unix:path={}/bus.sock", bus.dir.display());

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

    unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address) };
    let client = Client::connect().await.expect("client: connect");

    let id = client
        .request("rm -rf build", "rm -rf build")
        .await
        .expect("client: request");

    // Resolve BEFORE wait_resolved subscribes: an automated approver in the
    // window between request() returning and the subscription arming.
    // Pre-fix, the Resolved signal was emitted into a void and
    // wait_resolved hung forever.
    client
        .resolve(&id, Decision::Approve, "fast")
        .await
        .expect("client: resolve");

    let res = tokio::time::timeout(Duration::from_secs(5), client.wait_resolved(&id))
        .await
        .expect("wait_resolved hung (the resolution-before-subscription race)")
        .expect("wait_resolved");
    assert_eq!(res.decision, Decision::Approve);
    assert_eq!(res.reason, "fast");
}
