#![cfg(target_os = "linux")]

use std::{fs, process::Command};

#[test]
fn pw_dump_startup_errors_distinguish_missing_and_non_executable_tools() {
    let root = tempfile::tempdir().unwrap();
    let check = |hint: &str, expected_files: usize| {
        for command in ["doctor", "diagnose --target app --out cuts"] {
            let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
                .current_dir(root.path())
                .env("PATH", root.path())
                .env("XDG_RUNTIME_DIR", root.path())
                .args(command.split_whitespace())
                .arg("--json")
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let error = payload["error"].as_str().unwrap();
            assert!(
                error.contains("pw-dump") && error.contains("PATH") && error.contains(hint),
                "{error}"
            );
            assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), expected_files);
        }
    };
    check("Install", 0);
    let tool = root.path().join("pw-dump");
    fs::write(&tool, "PRIVATE").unwrap();
    check("execute permission", 1);
    assert_eq!(fs::read_to_string(tool).unwrap(), "PRIVATE");
}

// Keep the executable read-only while parallel tests write their own responses.
fn mock_dump(script: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let launcher = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pipewire-tools/pw-dump");
    std::os::unix::fs::symlink(launcher, root.path().join("pw-dump")).unwrap();
    fs::write(root.path().join("pw-dump.sh"), script).unwrap();
    root
}

#[test]
fn killing_doctor_stops_an_idle_dump() {
    use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
    use std::{
        io::{ErrorKind, Read},
        thread,
        time::{Duration, Instant},
    };

    // Keep a separate pipe open across exec. EOF proves pw-dump exited
    // without needing it to write to doctor's closed stdout.
    let root = mock_dump("exec 3>probe\nprintf x >&3\nexec /bin/sleep 5");
    let path = root.path().join("probe");
    mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
    let mut probe = fs::File::from(
        open(
            &path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap(),
    );
    let mut doctor = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .current_dir(root.path())
        .env("PATH", root.path())
        .arg("doctor")
        .spawn()
        .unwrap();
    let mut wait_for = |expected| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match probe.read(&mut [0]) {
                Ok(n) if n == expected => return,
                Ok(_) => (),
                Err(e) if e.kind() == ErrorKind::WouldBlock => (),
                Err(e) => panic!("{e}"),
            }
            assert!(
                Instant::now() < deadline,
                "expected {expected} bytes from pw-dump probe"
            );
            thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for(1);
    doctor.kill().unwrap();
    doctor.wait().unwrap();
    wait_for(0);
}

fn mock_app_snapshot() -> tempfile::TempDir {
    mock_dump(
        r#"echo '[{"id":8,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"app","object.serial":41}}}]'"#,
    )
}

#[test]
fn invalid_runtime_paths_are_reported_without_creating_session_files() {
    let root = mock_app_snapshot();
    let invalid = tempfile::tempdir().unwrap();
    let missing = invalid.path().join("PRIVATE-missing");
    let overlong = invalid.path().join("PRIVATE".repeat(600));
    let file = invalid.path().join("PRIVATE-file");
    fs::write(&file, "keep").unwrap();
    let cycle = invalid.path().join("PRIVATE-cycle");
    std::os::unix::fs::symlink(&cycle, &cycle).unwrap();
    let denied = invalid.path().join("PRIVATE-denied");
    fs::create_dir(&denied).unwrap();
    let original = denied.metadata().unwrap().permissions();
    let mut runtimes = vec![
        "".as_ref(),
        ".".as_ref(),
        "relative".as_ref(),
        missing.as_path(),
        overlong.as_path(),
        file.as_path(),
        cycle.as_path(),
    ];
    if !rustix::process::geteuid().is_root() {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();
        runtimes.push(denied.as_path());
    }
    for runtime in runtimes {
        for command in ["mark --event dropout", "diagnose --target app --out cuts"] {
            let work = tempfile::tempdir().unwrap();
            fs::create_dir(work.path().join("relative")).unwrap();
            let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
                .current_dir(work.path())
                .env("PATH", root.path())
                .env("XDG_RUNTIME_DIR", runtime)
                .args(command.split_whitespace())
                .arg("--json")
                .output()
                .unwrap();
            assert!(
                !work.path().join(runtime).join("naberius").exists(),
                "{command}, {runtime:?}"
            );
            assert!(!work.path().join("cuts").exists());
            assert_eq!(output.status.code(), Some(1));
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let error = payload["error"].as_str().unwrap();
            assert!(error.contains("XDG_RUNTIME_DIR"), "{command}: {error}");
            if runtime == cycle || runtime == denied {
                assert!(error.contains("$XDG_RUNTIME_DIR/naberius"), "{error}");
            }
            if runtime == overlong {
                assert!(error.contains("shorter"), "{command}: {error}");
            }
            assert!(!error.contains("PRIVATE"));
            assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
        }
    }
    assert_eq!(fs::read_link(&cycle).unwrap(), cycle);
    fs::set_permissions(&denied, original).unwrap();
    assert_eq!(fs::read_dir(&denied).unwrap().count(), 0);
    assert!(!missing.exists());
    assert_eq!(fs::read_to_string(file).unwrap(), "keep");
}

#[test]
fn diagnose_explains_an_incomplete_initial_snapshot() {
    for (script, expected) in [
        ("echo SECRET >&2; exit 1", "no registry entries"),
        ("echo '[]'", "no registry entries"),
        (
            r#"echo '[{},null,{"id":8},{"type":"SECRET"}]'"#,
            "no usable registry entries",
        ),
        (
            r#"echo '[{"id":8,"info":null}]'"#,
            "no usable registry entries",
        ),
        ("echo 'SECRET'", "line 1, column 1"),
        (
            "printf '[]\n[\"SECRET'",
            "Incomplete initial snapshot from pw-dump at line 2",
        ),
        (r#"echo '[]'; echo '"SECRET"'"#, "line 2, column 8"),
    ] {
        let root = mock_dump(script);
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .current_dir(root.path())
            .env("PATH", root.path())
            .env("XDG_RUNTIME_DIR", root.path())
            .args(["diagnose", "--target", "app", "--out", "cuts", "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(4));
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let error = payload["error"].as_str().unwrap();
        assert!(
            error.contains("initial snapshot") && error.contains("naberius doctor"),
            "{error}"
        );
        assert!(error.contains(expected), "{error}");
        if expected.contains("registry entries") {
            assert!(!error.contains("column"), "{error}");
        }
        assert!(!error.contains("SECRET"));
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
        assert!(!root.path().join("cuts").exists());
        assert!(!root.path().join("naberius").exists());
    }
}

#[test]
fn doctor_requires_registry_state_before_reporting_a_connection() {
    for data in [
        "[]",
        r#"[{},null,{"id":8},{"type":"SECRET"}]"#,
        r#"[{"id":8,"type":"SECRET","info":null}]"#,
        r#"[{"id":8,"type":"SECRET"}]"#,
        r#"[{"id":8,"type":"PipeWire:Interface:"}]"#,
        r#"[{"id":8,"type":"PipeWire:Interface:Node","info":null}]"#,
        r#"[{"id":8,"type":"PipeWire:Interface:Node"}]"#,
        r#"[{"id":9,"type":"PipeWire:Interface:Port","info":{"props":{}}}]"#,
        r#"[{"id":10,"type":"PipeWire:Interface:Link","info":{"props":{"object.serial":"SECRET"}}}]"#,
    ] {
        let root = mock_dump(&format!("echo '{data}'"));
        for args in [vec!["doctor"], vec!["doctor", "--target", "app"]] {
            let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
                .env("PATH", root.path())
                .args(args)
                .arg("--json")
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(4));
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let error = payload["error"].as_str().unwrap();
            assert!(
                error.contains("pw-dump -N") && error.contains("snapshot"),
                "{error}"
            );
            assert!(!error.contains("SECRET"));
            assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
        }
    }

    let root = mock_dump(r#"echo '[{"id":0,"type":"PipeWire:Interface:Core"}]'"#);
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .env("PATH", root.path())
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(payload["result"]["connected"], true);
    assert!(payload["result"]["nodes"].as_array().unwrap().is_empty());
    let hint = payload["result"]["hint"].as_str().unwrap();
    assert!(
        hint.contains("No nodes") && hint.contains("using audio"),
        "{hint}"
    );
}

#[test]
fn dump_processes_cannot_consume_the_callers_input() {
    let root = mock_dump(
        r#"if read -r line; then exit 1; fi
        echo '[{"id":0,"type":"PipeWire:Interface:Core"}]'"#,
    );
    let input = root.path().join("input");
    fs::write(&input, "PRIVATE\n").unwrap();
    // A valid snapshot with no matching target ends both commands before monitoring.
    for command in ["doctor --target app", "diagnose --target app --out cuts"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .current_dir(root.path())
            .env("PATH", root.path())
            .stdin(fs::File::open(&input).unwrap())
            .args(command.split_whitespace())
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(4));
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            payload["target_selection"]["connected"], true,
            "{command}: {payload}"
        );
    }
}

#[test]
fn doctor_discards_dump_stderr_at_the_source() {
    let root = mock_dump(
        r#"[ /proc/self/fd/2 -ef /dev/null ] || exit 1
        echo PRIVATE >&2
        echo '[{"id":0,"type":"PipeWire:Interface:Core"}]'"#,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .env("PATH", root.path())
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(payload["result"]["connected"], true);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn doctor_reports_reader_startup_failure_as_json() {
    let root = mock_dump("echo '[]'");
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .env("PATH", root.path())
        // Request a stack larger than the process address space in this child only.
        .env("RUST_MIN_STACK", (1u64 << 60).to_string())
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = payload["error"].as_str().unwrap();
    assert!(error.contains("pw-dump reader"), "{error}");
    assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
}

#[test]
fn doctor_reports_failed_dump_without_exposing_its_output() {
    let root = mock_dump("echo SECRET\necho PRIVATE >&2\nexit 17");
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .env("PATH", root.path())
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let payload: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let error = payload["error"].as_str().unwrap();
    assert!(
        error.contains("pw-dump -N") && error.contains("17"),
        "{error}"
    );
    assert!(!stdout.contains("SECRET") && !stdout.contains("PRIVATE"));
    assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
}

#[test]
fn doctor_identifies_invalid_snapshots_without_echoing_private_values() {
    for (data, hint) in [
        (r#""SECRET""#, "Invalid PipeWire snapshot"),
        (
            "[",
            "Incomplete PipeWire snapshot from pw-dump -N at line 1",
        ),
        (
            "[\n{\"SECRET",
            "Incomplete PipeWire snapshot from pw-dump -N at line 2",
        ),
        ("", "no snapshot"),
        (" \t\r\n", "no snapshot"),
    ] {
        let root = mock_dump(&format!("printf '%s' '{data}'"));
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .env("PATH", root.path())
            .args(["doctor", "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let error = payload["error"].as_str().unwrap();
        assert!(!error.contains("SECRET"), "{error}");
        assert!(
            error.contains("pw-dump -N") && error.contains(hint),
            "{error}"
        );
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
    }
}

#[test]
fn diagnose_preserves_existing_outputs_and_explains_how_to_retry() {
    let root = mock_app_snapshot();
    fs::create_dir(root.path().join("cuts")).unwrap();
    let saved = root.path().join("cuts/saved");
    fs::write(&saved, "original").unwrap();
    std::os::unix::fs::symlink("PRIVATE-loop", root.path().join("PRIVATE-loop")).unwrap();
    let long_name = "PRIVATE".repeat(40);
    let mut cases = vec![
        (long_name.as_str(), "shorter"),
        ("cuts", "new directory"),
        ("cuts/saved", "new directory"),
        ("missing/cuts", "existing parent directory"),
        ("PRIVATE-loop/cuts", "symbolic link"),
        ("cuts/saved/nested", "uses a file as a parent directory"),
        (
            "cuts/saved/PRIVATE/nested",
            "uses a file as a parent directory",
        ),
    ];
    // Root can create directories despite the missing write bits.
    if !rustix::process::geteuid().is_root() {
        use std::os::unix::fs::PermissionsExt;
        let parent = root.path().join("PRIVATE");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o555)).unwrap();
        cases.push(("PRIVATE/cuts", "writable parent directory"));
    }
    for (out, hint) in cases {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .current_dir(root.path())
            .env("PATH", root.path())
            .env("XDG_RUNTIME_DIR", root.path())
            .args(["diagnose", "--target", "app", "--out", out, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let error = payload["error"].as_str().unwrap();
        assert!(error.contains(hint) && error.contains("--out"), "{error}");
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
        assert!(!error.contains("PRIVATE"));
        assert!(!root.path().join("PRIVATE/cuts").exists());
        assert!(!root.path().join("missing").exists());
        assert_eq!(fs::read_to_string(&saved).unwrap(), "original");
        assert_eq!(fs::read_dir(root.path().join("cuts")).unwrap().count(), 1);
        assert_eq!(
            fs::read_dir(root.path().join("naberius")).unwrap().count(),
            0
        );
    }
}

#[test]
fn failed_stdout_writes_are_io_errors() {
    let root = mock_app_snapshot();
    for args in ["doctor", "doctor --json", "mark --event invalid --json"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .env("PATH", root.path())
            .args(args.split_whitespace())
            .stdout(
                fs::OpenOptions::new()
                    .write(true)
                    .open("/dev/full")
                    .unwrap(),
            )
            .output()
            .unwrap();
        let error = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{args}: {error}");
        if args.starts_with("mark ") {
            assert!(
                error.contains("--event") && error.contains("dropout"),
                "{error}"
            );
        }
        assert!(
            error.contains("stdout") && !error.contains("panicked"),
            "{error}"
        );
    }
}

#[test]
fn diagnose_explains_an_overlong_session_socket_path() {
    let root = mock_app_snapshot();
    let runtime = root.path().join("PRIVATE".repeat(16));
    fs::create_dir(&runtime).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .current_dir(root.path())
        .env("PATH", root.path())
        .env("XDG_RUNTIME_DIR", &runtime)
        .args(["diagnose", "--target", "app", "--out", "cuts", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = payload["error"].as_str().unwrap();
    assert!(
        error.contains("shorter") && error.contains("XDG_RUNTIME_DIR"),
        "{error}"
    );
    assert!(!error.contains("PRIVATE"));
    assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
    assert!(!root.path().join("cuts").exists());
    assert!(
        fs::read_dir(runtime.join("naberius"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn mark_and_doctor_explain_an_overlong_path_to_a_live_session() {
    use std::os::unix::{
        fs::{DirBuilderExt, symlink},
        net::UnixListener,
    };

    let root = mock_app_snapshot();
    let sessions = root.path().join("naberius");
    fs::DirBuilder::new().mode(0o700).create(&sessions).unwrap();
    let _listener = UnixListener::bind(sessions.join("1.sock")).unwrap();
    let runtime = root.path().join("PRIVATE".repeat(16));
    symlink(root.path(), &runtime).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .env("PATH", root.path())
        .env("XDG_RUNTIME_DIR", &runtime)
        .args(["doctor", "--target", "app", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let result = &payload["result"];
    assert_eq!(result["connected"], true);
    assert!(result["remnants"].is_null());
    let error = result["remnants_error"].as_str().unwrap();
    assert!(
        error.contains("shorter") && error.contains("XDG_RUNTIME_DIR"),
        "{error}"
    );
    assert!(!error.contains("PRIVATE"));

    for args in [vec![], vec!["--session", "1"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .env("XDG_RUNTIME_DIR", &runtime)
            .args(["mark", "--event", "dropout", "--json"])
            .args(args)
            .output()
            .unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let error = payload["error"].as_str().unwrap();
        assert_eq!(output.status.code(), Some(1), "{error}");
        assert!(
            error.contains("shorter") && error.contains("XDG_RUNTIME_DIR"),
            "{error}"
        );
        assert!(!error.contains("PRIVATE"));
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
    }
}

#[test]
fn diagnose_preserves_an_occupied_session_path() {
    use std::os::unix::fs::DirBuilderExt;

    let root = mock_dump(
        r#"echo keep > "naberius/$PPID.sock"
        echo '[{"id":8,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"app","object.serial":41}}}]'"#,
    );
    let sessions = root.path().join("naberius");
    fs::DirBuilder::new().mode(0o700).create(&sessions).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .current_dir(root.path())
        .env("PATH", root.path())
        .env("XDG_RUNTIME_DIR", root.path())
        .args(["diagnose", "--target", "app", "--out", "cuts", "--json"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let occupied = sessions.join(format!("{}.sock", child.id()));
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(fs::read_to_string(occupied).unwrap(), "keep\n");
    assert!(!root.path().join("cuts").exists());
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = payload["error"].as_str().unwrap();
    assert!(
        error.contains("session socket") && error.contains("diagnose again"),
        "{error}"
    );
    assert!(!error.contains(root.path().to_str().unwrap()));
    assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
}

#[test]
fn doctor_reports_only_refused_session_sockets_without_removing_them() {
    use std::io::Read;
    use std::os::unix::{
        fs::{DirBuilderExt, PermissionsExt, symlink},
        net::UnixListener,
    };

    let root = mock_app_snapshot();
    let sessions = root.path().join("naberius");
    let inspect = || {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .env("PATH", root.path())
            .env("XDG_RUNTIME_DIR", root.path())
            .args(["doctor", "--target", "app", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(payload.get("target_selection").is_none());
        payload["result"].clone()
    };
    assert_eq!(
        inspect()["remnants"]["refused_session_ids"],
        serde_json::json!([])
    );
    assert!(!sessions.exists());
    fs::DirBuilder::new().mode(0o700).create(&sessions).unwrap();
    let live = UnixListener::bind(sessions.join("1.sock")).unwrap();
    live.set_nonblocking(true).unwrap();
    for name in ["12.sock", "2.sock", "03.sock", "PRIVATE.sock"] {
        drop(UnixListener::bind(sessions.join(name)).unwrap());
    }
    symlink("2.sock", sessions.join("4.sock")).unwrap();
    fs::write(sessions.join("5.sock"), "keep").unwrap();
    for _ in 0..2 {
        assert_eq!(
            inspect()["remnants"],
            serde_json::json!({"refused_session_ids": [2, 12]})
        );
        let (mut probe, _) = live.accept().unwrap();
        assert_eq!(probe.read(&mut [0]).unwrap(), 0);
    }
    if !rustix::process::geteuid().is_root() {
        let socket = sessions.join("1.sock");
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o000)).unwrap();
        let denied = inspect();
        assert_eq!(denied["connected"], true);
        assert!(denied["remnants"].is_null());
        let error = denied["remnants_error"].as_str().unwrap();
        assert!(
            error.contains("session 1") && error.contains("permissions"),
            "{error}"
        );
        assert!(!error.contains(root.path().to_str().unwrap()));
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            inspect()["remnants"]["refused_session_ids"],
            serde_json::json!([2, 12])
        );
    }
    fs::set_permissions(&sessions, fs::Permissions::from_mode(0o755)).unwrap();
    let unavailable = inspect();
    assert!(unavailable["remnants"].is_null());
    let error = unavailable["remnants_error"].as_str().unwrap();
    assert!(error.contains("0700"), "{error}");
    assert!(!error.contains(root.path().to_str().unwrap()));
    fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(inspect().get("remnants_error").is_none());
}

#[test]
fn diagnose_times_out_and_reaps_a_stalled_initial_snapshot() {
    let root = mock_dump(
        r#"echo $$ >dump.pid
printf '[{"id":1,"type":"PRIVATE'
exec /bin/sleep 15"#,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .current_dir(root.path())
        .env("PATH", root.path())
        .env("XDG_RUNTIME_DIR", root.path())
        .args(["diagnose", "--target", "app", "--out", "cuts", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = payload["error"].as_str().unwrap();
    assert!(
        error.contains("Timed out") && error.contains("naberius doctor"),
        "{error}"
    );
    assert!(!payload.to_string().contains("PRIVATE"));
    assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
    let pid = fs::read_to_string(root.path().join("dump.pid")).unwrap();
    assert!(!std::path::Path::new("/proc").join(pid.trim()).exists());
    assert!(!root.path().join("cuts").exists());
    assert!(!root.path().join("naberius").exists());
}

#[test]
fn doctor_times_out_and_reaps_an_unresponsive_dump() {
    check_dump_timeout("exec /bin/sleep 7");
}

#[test]
fn doctor_times_out_when_the_dump_closes_stdout_but_keeps_running() {
    check_dump_timeout("exec /bin/sleep 7 >&-");
}

fn check_dump_timeout(stall: &str) {
    let root = mock_dump(&format!("echo $$ >dump.pid\necho PRIVATE\n{stall}"));
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .current_dir(root.path())
        .env("PATH", root.path())
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = payload["error"].as_str().unwrap();
    assert!(error.contains("Timed out") && error.contains("pw-dump -N"));
    assert!(!error.contains("PRIVATE"));
    assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
    let pid = fs::read_to_string(root.path().join("dump.pid")).unwrap();
    assert!(!std::path::Path::new("/proc").join(pid.trim()).exists());
}

#[test]
fn explicit_missing_session_never_contacts_the_only_running_monitor() {
    use std::os::unix::{fs::DirBuilderExt, net::UnixListener};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("naberius");
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let bind = |id| UnixListener::bind(dir.join(format!("{id}.sock"))).unwrap();
    let monitor = bind(2);
    monitor.set_nonblocking(true).unwrap();
    drop(bind(3));
    for (id, hint) in [
        ("4294967295", "--session 4294967295"),
        ("3", "Session 3 refused the connection"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .env("XDG_RUNTIME_DIR", root.path())
            .args(["mark", "--event", "dropout", "--session", id, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(4));
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let error = payload["error"].as_str().unwrap();
        assert!(
            error.contains("No mark was sent") && error.contains(hint),
            "{error}"
        );
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
        assert!(payload.get("result").is_none());
        assert!(payload.get("available_session_ids").is_none());
        assert_eq!(
            monitor.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn ambiguous_mark_lists_session_ids_without_sending_a_request() {
    use std::io::Read;
    use std::os::unix::{fs::DirBuilderExt, net::UnixListener};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("naberius");
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let bind = |id| UnixListener::bind(dir.join(format!("{id}.sock"))).unwrap();
    let monitors = [bind(10), bind(2), bind(7)];
    drop(bind(3));
    for monitor in &monitors {
        monitor.set_nonblocking(true).unwrap();
    }
    for json in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_naberius"));
        command
            .env("XDG_RUNTIME_DIR", root.path())
            .args(["mark", "--event", "dropout"]);
        if json {
            command.arg("--json");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(4));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            stderr.trim(),
            "No mark was sent. Select one running session with --session (available IDs: 2, 7, 10)"
        );
        if json {
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(
                payload["available_session_ids"],
                serde_json::json!([2, 7, 10])
            );
            assert_eq!(payload["error"], stderr.trim());
            assert!(payload.get("result").is_none());
        } else {
            assert!(output.stdout.is_empty());
        }
        for monitor in &monitors {
            let (mut stream, _) = monitor.accept().unwrap();
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        }
    }
}
