#![cfg(target_os = "linux")]

use std::{fs, process::Command};

#[test]
fn missing_pw_dump_identifies_the_required_tool() {
    let root = tempfile::tempdir().unwrap();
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
            error.contains("pw-dump") && error.contains("PATH"),
            "{error}"
        );
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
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
    let file = invalid.path().join("PRIVATE-file");
    fs::write(&file, "keep").unwrap();
    for runtime in [
        "".as_ref(),
        ".".as_ref(),
        "relative".as_ref(),
        missing.as_path(),
        file.as_path(),
    ] {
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
            assert!(!error.contains("PRIVATE"));
            assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
        }
    }
    assert!(!missing.exists());
    assert_eq!(fs::read_to_string(file).unwrap(), "keep");
}

#[test]
fn diagnose_explains_an_incomplete_initial_snapshot() {
    for script in [
        "exit 1",
        "echo '[]'",
        r#"echo '[{},null,{"id":8},{"type":"SECRET"}]'"#,
        "echo '[{\"id\":8,\"info\":null}]'",
        "echo 'SECRET'",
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
    for data in [r#""SECRET""#, "[", ""] {
        let root = mock_dump(&format!("echo '{data}'"));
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
            error.contains("pw-dump") && error.contains("snapshot"),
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
    for (out, hint) in [
        ("cuts", "new directory"),
        ("cuts/saved", "new directory"),
        ("missing/cuts", "existing parent directory"),
        ("cuts/saved/nested", "existing parent directory"),
    ] {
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
