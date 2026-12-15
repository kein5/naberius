#![cfg(target_os = "linux")]

use rustix::process::{Pid, Signal, kill_process};
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    os::{
        fd::OwnedFd,
        unix::{fs::PermissionsExt, net::UnixStream},
    },
    process::{Child, Command, Stdio},
    time::Duration,
};

fn idle_subscription() -> (tempfile::TempDir, Child, UnixStream) {
    let root = tempfile::tempdir().unwrap();
    let dump = root.path().join("pw-dump");
    fs::write(&dump, "#!/bin/sh\necho subscribed >&2\nexec /bin/cat\n").unwrap();
    fs::set_permissions(&dump, fs::Permissions::from_mode(0o700)).unwrap();

    // Keep the input open and silent. EOF on our end proves the child exited
    // without having to send another notification to a broken stdout pipe.
    let (peer, input) = UnixStream::pair().unwrap();
    let mut monitor = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .current_dir(root.path())
        .env("PATH", root.path())
        .env("XDG_RUNTIME_DIR", root.path())
        .args(["diagnose", "--target", "app", "--out", "cuts"])
        .stdin(OwnedFd::from(input))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(monitor.stderr.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "subscribed\n");
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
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
    assert!(!root.path().join("cuts").exists());
    assert!(!root.path().join("naberius").exists());
}

#[test]
fn target_errors_explain_how_to_select_one_node() {
    let root = tempfile::tempdir().unwrap();
    let dump = root.path().join("pw-dump");
    let nodes = [41, 42].map(|id| {
        serde_json::json!({
            "id":id, "type":"PipeWire:Interface:Node",
            "info":{"props":{"application.name":"app","object.serial":id}}
        })
    });
    fs::write(
        &dump,
        format!("#!/bin/sh\necho '{}'\n", serde_json::json!(nodes)),
    )
    .unwrap();
    fs::set_permissions(&dump, fs::Permissions::from_mode(0o700)).unwrap();
    for command in ["doctor", "diagnose --out cuts"] {
        for (target, count, hint) in [
            ("missing", 0, "naberius doctor"),
            ("app", 2, "--target serial:41"),
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
                .current_dir(root.path())
                .env("PATH", root.path())
                .env("XDG_RUNTIME_DIR", root.path())
                .args(command.split_whitespace())
                .args(["--target", target, "--json"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(4));
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let error: serde_json::Value =
                serde_json::from_str(payload["error"].as_str().unwrap()).unwrap();
            assert_eq!(error["nodes"].as_array().unwrap().len(), count);
            assert!(error["hint"].as_str().unwrap().contains(hint));
            assert!(String::from_utf8(output.stderr).unwrap().contains(hint));
            assert!(!root.path().join("cuts").exists());
        }
    }
}
