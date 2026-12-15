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
