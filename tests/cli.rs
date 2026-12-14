use std::process::Command;
#[test]
fn json_usage_errors_keep_diagnostics_on_stderr() {
    for args in [
        "--json mark --event invalid",
        "bench compare a b --vary model --json",
        "diagnose --json --target test",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(args.split_whitespace())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args}");
        assert!(!output.stderr.is_empty());
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(payload["schema_version"], 1);
        assert_eq!(payload["error"], "Invalid arguments");
    }
    for args in ["mark --event invalid", "report -- --json"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(args.split_whitespace())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn invalid_arguments() {
    for args in [
        "diagnose --target test --out dest --before 0s",
        "diagnose --target test --out dest --after 61s",
        "mark --event invalid",
        "doctor --target serial:",
        "diagnose --target serial:abc --out dest",
        "bench preflight scenario --target serial:18446744073709551616",
        "bench run scenario --target serial:-1 --version v --model m --settings-id s --out dest",
        "doctor --target=",
        "report dir --preview --redact --out a.zip",
        "report dir --redact",
        "bench compare a b --vary model",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(args.split_whitespace())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args}");
    }
}
#[test]
fn bench_is_gated() {
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .args(["bench", "compare", "base", "current", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["schema_version"],
        1
    );
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires a PipeWire installation and pw-link"]
fn isolated_increment_probe() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("calibration");
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .args(["bench", "calibrate", "--json", "--out"])
        .arg(&dir)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let result = &payload["result"];
    assert_eq!(result["pairs"], 20, "{payload}");
    assert_eq!(result["quality"], "unknown");
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("calibration.json")).unwrap()).unwrap();
    assert_eq!(result, &saved);
}
