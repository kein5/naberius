#![cfg(target_os = "linux")]

mod fixtures;

use rustix::process::{Pid, Signal, kill_process};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Command, Stdio},
    time::Duration,
};

fn cli() -> Command {
    let mut command = fixtures::monitor_cli();
    command
        .env(
            "PATH",
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/monitor-exit"),
        )
        .env_remove("TEST_SNAPSHOT");
    command
}

fn idle_subscription() -> (tempfile::TempDir, Child, UnixStream) {
    let root = tempfile::tempdir().unwrap();
    // Keep the input open and silent. EOF on our end proves the child exited
    // without having to send another notification to a broken stdout pipe.
    let (peer, input) = UnixStream::pair().unwrap();
    let monitor = cli()
        .current_dir(root.path())
        .env("XDG_RUNTIME_DIR", root.path())
        .args(["diagnose", "--target", "app", "--out", "cuts", "--json"])
        .stdin(OwnedFd::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The fixture signals readiness over the duplex socket on fd 3.
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut line = String::new();
    BufReader::new(&peer).read_line(&mut line).unwrap();
    assert_eq!(line, "subscribed\n");
    (root, monitor, peer)
}

#[test]
fn killing_diagnose_stops_an_idle_subscription() {
    let (_root, mut monitor, mut peer) = idle_subscription();
    monitor.kill().unwrap();
    monitor.wait().unwrap();
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
}

#[test]
fn interrupt_before_initial_snapshot_cancels_startup() {
    let (root, mut monitor, mut peer) = idle_subscription();
    kill_process(Pid::from_child(&monitor), Signal::INT).unwrap();
    let closed = peer.read(&mut [0]);
    let status = monitor.wait().unwrap();
    assert_eq!(status.code(), Some(130));
    assert_eq!(closed.unwrap(), 0);
    let payload: serde_json::Value =
        serde_json::from_reader(monitor.stdout.take().unwrap()).unwrap();
    assert!(payload["error"].is_string(), "{payload}");
    assert!(payload.get("saved_mark_ids").is_none(), "{payload}");
    assert!(!root.path().join("cuts").exists());
    assert!(!root.path().join("naberius").exists());
}

#[test]
fn failed_accept_stops_monitoring_and_reports_pending_save_failures() {
    use rustix::process::{Resource, Rlimit, prlimit};
    let (root, mut monitor, mut peer) = idle_subscription();
    writeln!(
        peer,
        "{}",
        serde_json::json!([{
            "id": 8, "type": "PipeWire:Interface:Node",
            "info": {"props": {"application.name": "app", "object.serial": 41}}
        }])
    )
    .unwrap();
    let mut stderr = BufReader::new(monitor.stderr.take().unwrap());
    let mut message = String::new();
    stderr.read_line(&mut message).unwrap();
    assert!(message.starts_with("Ready,"), "{message}");
    let mark = cli()
        .env("XDG_RUNTIME_DIR", root.path())
        .args(["mark", "--event", "dropout"])
        .output()
        .unwrap();
    assert!(mark.status.success(), "{mark:?}");

    // Deny new descriptors only in the child. Both accept and saving will fail.
    prlimit(
        Some(Pid::from_child(&monitor)),
        Resource::Nofile,
        Rlimit {
            current: Some(3),
            maximum: Some(3),
        },
    )
    .unwrap();
    let closed = peer.read(&mut [0]);
    if closed.is_err() {
        let _ = monitor.kill();
    }
    let status = monitor.wait().unwrap();
    assert_eq!(closed.unwrap(), 0);
    assert_eq!(status.code(), Some(1));
    let payload: serde_json::Value =
        serde_json::from_reader(monitor.stdout.take().unwrap()).unwrap();
    assert_eq!(
        payload["saved_mark_ids"],
        serde_json::json!([]),
        "{payload}"
    );
    let error = payload["error"].as_str().unwrap();
    assert!(error.contains("Could not save mark 1"), "{payload}");
    stderr.read_to_string(&mut message).unwrap();
    assert!(message.contains("Could not accept"), "{message}");
    assert!(message.contains("Could not save mark 1"), "{message}");
    assert!(message.contains("events.jsonl"), "{message}");
    assert!(
        !message.contains(root.path().to_str().unwrap()),
        "{message}"
    );
    assert!(!root.path().join("cuts/1").exists());
}

#[test]
fn closing_before_the_reply_preserves_only_complete_mark_requests() {
    let (root, mut monitor, mut peer) = idle_subscription();
    let dir = root.path();
    let snapshot = serde_json::json!([{
        "id": 8, "type": "PipeWire:Interface:Node",
        "info": {"props": {"application.name": "app", "object.serial": 41}}
    }]);
    writeln!(peer, "{snapshot}").unwrap();
    let mut ready = String::new();
    BufReader::new(monitor.stderr.as_mut().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert!(ready.starts_with("Ready,"), "{ready}");

    // Closing the socket ends the request and leaves no reader for the reply.
    let socket = dir.join(format!("naberius/{}.sock", monitor.id()));
    for request in ["1 dropout", "1 dropout\n"] {
        let mut client = UnixStream::connect(&socket).unwrap();
        client.write_all(request.as_bytes()).unwrap();
    }
    let next = cli()
        .env("XDG_RUNTIME_DIR", dir)
        .args(["mark", "--event", "dropout", "--json"])
        .output()
        .unwrap();
    kill_process(Pid::from_child(&monitor), Signal::INT).unwrap();
    assert_eq!(monitor.wait().unwrap().code(), Some(130));
    let payload: serde_json::Value =
        serde_json::from_reader(monitor.stdout.take().unwrap()).unwrap();
    assert_eq!(
        payload["saved_mark_ids"],
        serde_json::json!([1, 2]),
        "{payload}"
    );
    assert!(next.status.success(), "{next:?}");
    let reply: serde_json::Value = serde_json::from_slice(&next.stdout).unwrap();
    assert_eq!(reply["result"]["mark_id"], 2);
    for id in [1, 2] {
        let path = dir.join(format!("cuts/{id}/manifest.json"));
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(manifest["mark_id"], id);
        let events = std::fs::read_to_string(dir.join(format!("cuts/{id}/events.jsonl"))).unwrap();
        let marks: Vec<_> = events
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|row| row["kind"] == "mark")
            .map(|row| row["object_id"].as_u64().unwrap())
            .collect();
        assert_eq!(marks, [1, 2]);
    }
}

#[test]
fn target_errors_explain_how_to_select_one_node() {
    let root = tempfile::tempdir().unwrap();
    let nodes = [41, 42].map(|id| {
        serde_json::json!({
            "id":id, "type":"PipeWire:Interface:Node",
            "info":{"props":{"application.name":"app","object.serial":id}}
        })
    });
    let snapshot = serde_json::json!(nodes).to_string();
    for command in ["doctor", "diagnose --out cuts"] {
        for (data, target, count, hint) in [
            (
                r#"[{"id":0,"type":"PipeWire:Interface:Core"}]"#,
                "app",
                0,
                "No nodes are visible",
            ),
            (
                snapshot.as_str(),
                "missing",
                0,
                "No matching node. Run naberius doctor",
            ),
            (snapshot.as_str(), "app", 2, "--target serial:41"),
        ] {
            let output = cli()
                .current_dir(root.path())
                .env("TEST_SNAPSHOT", data)
                .env("XDG_RUNTIME_DIR", root.path())
                .args(command.split_whitespace())
                .args(["--target", target, "--json"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(4));
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(payload.get("saved_mark_ids").is_none());
            let error: serde_json::Value =
                serde_json::from_str(payload["error"].as_str().unwrap()).unwrap();
            assert_eq!(payload["target_selection"], error);
            assert_eq!(error["nodes"].as_array().unwrap().len(), count);
            assert!(error["hint"].as_str().unwrap().contains(hint));
            assert!(String::from_utf8(output.stderr).unwrap().contains(hint));
            assert!(!root.path().join("cuts").exists());
        }
    }
}
