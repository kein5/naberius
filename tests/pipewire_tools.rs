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
