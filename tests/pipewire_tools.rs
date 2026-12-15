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

fn mock_app_snapshot() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let dump = root.path().join("pw-dump");
    fs::write(&dump, r#"#!/bin/sh
echo '[{"id":8,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"app","object.serial":41}}}]'
"#).unwrap();
    fs::set_permissions(&dump, fs::Permissions::from_mode(0o700)).unwrap();
    root
}

#[test]
fn session_paths_never_fall_back_to_the_working_directory() {
    let root = mock_app_snapshot();
    for runtime in ["", ".", "relative"] {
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
            assert!(
                payload["error"]
                    .as_str()
                    .unwrap()
                    .contains("XDG_RUNTIME_DIR")
            );
        }
    }
}

#[test]
fn diagnose_explains_an_incomplete_initial_snapshot() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let dump = root.path().join("pw-dump");
    for script in [
        "exit 1",
        "echo '[]'",
        r#"echo '[{},null,{"id":8},{"type":"SECRET"}]'"#,
        "echo '[{\"id\":8,\"info\":null}]'",
        "echo 'SECRET'",
    ] {
        fs::write(&dump, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&dump, fs::Permissions::from_mode(0o700)).unwrap();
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
fn doctor_reports_failed_dump_without_exposing_its_output() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let dump = root.path().join("pw-dump");
    fs::write(&dump, "#!/bin/sh\necho SECRET\necho PRIVATE >&2\nexit 17\n").unwrap();
    fs::set_permissions(&dump, fs::Permissions::from_mode(0o700)).unwrap();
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
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let dump = root.path().join("pw-dump");
    for data in [r#""SECRET""#, "[", ""] {
        fs::write(&dump, format!("#!/bin/sh\necho '{data}'\n")).unwrap();
        fs::set_permissions(&dump, fs::Permissions::from_mode(0o700)).unwrap();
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
