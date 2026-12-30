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
fn doctor_help_explains_target_selection() {
    for flag in ["-h", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(["doctor", flag])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
        let help = String::from_utf8(output.stdout).unwrap();
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for guidance in [
            "Run without --target to list visible nodes.",
            "use an exact application name, node name or serial such as serial:49.",
            "If no nodes or multiple nodes match, doctor exits with status 4.",
            "With --json, check target_selection.nodes for matches and target_selection.hint for advice.",
        ] {
            assert!(help.contains(guidance), "{flag}: {help}");
        }
    }
}

#[test]
fn invalid_targets_explain_all_selector_forms() {
    for args in [
        &["doctor", "--target="][..],
        &["diagnose", "--target", "serial:abc", "--out", "dest"],
        &["bench", "preflight", "scenario", "--target", "  "],
        &["doctor", "--target", "　"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let diagnostic = String::from_utf8(output.stderr).unwrap();
        for hint in ["application name", "node name", "serial:49"] {
            assert!(diagnostic.contains(hint), "{diagnostic}");
        }
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(payload["error"], "Invalid arguments");
    }
}

#[test]
fn diagnose_help_explains_zero_after() {
    for flag in ["-h", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(["diagnose", flag])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
        let help = String::from_utf8(output.stdout)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for hint in [
            "--after",
            "0s to 60s",
            "With 0s, the saved window ends at the mark and monitoring continues",
        ] {
            assert!(help.contains(hint), "{flag}: {help}");
        }
    }
}

#[test]
fn invalid_capture_windows_explain_whole_seconds_and_the_allowed_range() {
    for (flag, value, range) in [
        ("--before", "30", "1s to 120s"),
        ("--before", "0s", "1s to 120s"),
        ("--after", "1.5s", "0s to 60s"),
        ("--after", "61s", "0s to 60s"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args([
                "diagnose", "--target", "app", "--out", "cuts", flag, value, "--json",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let message = String::from_utf8(output.stderr).unwrap();
        for hint in [flag, range, "whole seconds", "10s"] {
            assert!(message.contains(hint), "{message}");
        }
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(payload["error"], "Invalid arguments");
    }
}

#[test]
fn report_help_explains_zip_destination() {
    for flag in ["-h", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(["report", flag])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
        let help = String::from_utf8(output.stdout)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for hint in [
            "new ZIP path in an existing directory",
            "(e.g. diagnostic.zip)",
            "Existing files are never overwritten",
        ] {
            assert!(help.contains(hint), "{flag}: {help}");
        }
    }
}

#[test]
fn report_out_only_requests_redact_without_suggesting_preview() {
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .args(["report", "dir", "--out", "report.zip"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let diagnostic = String::from_utf8(output.stderr).unwrap();
    assert!(diagnostic.contains("--redact"), "{diagnostic}");
    assert!(!diagnostic.contains("--preview"), "{diagnostic}");
}

#[test]
fn report_help_shows_preview_and_export_examples() {
    for flag in ["-h", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(["report", flag])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
        let help = String::from_utf8(output.stdout).unwrap();
        for example in [
            "naberius report ./cuts/1 --preview",
            "naberius report ./cuts/1 --redact --out diagnostic.zip",
        ] {
            assert!(
                help.lines().any(|line| line.trim() == example),
                "{flag}: {example}\n{help}"
            );
        }
    }
}

#[test]
fn invalid_arguments() {
    for args in [
        "mark --event invalid",
        "doctor --target serial:",
        "bench preflight scenario --target serial:18446744073709551616",
        "bench run scenario --target serial:-1 --version v --model m --settings-id s --out dest",
        "report dir",
        "report dir --preview --out a.zip",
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
fn diagnose_help_explains_saving_marks() {
    for flag in ["-h", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(["diagnose", flag])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
        let help = String::from_utf8(output.stdout).unwrap();
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for guidance in [
            "Wait for 'Ready, session'",
            "mark command in another terminal",
            "Wait for 'Saved mark' for each dropout before pressing Ctrl+C",
            "Stopping without a mark discards the history",
        ] {
            assert!(help.contains(guidance), "{flag}: {guidance}\n{help}");
        }
    }
}

#[test]
fn bench_help_identifies_unavailable_commands() {
    for command in ["preflight", "calibrate", "run", "compare"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(["bench", command, "--help"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{command}");
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("currently unavailable"),
            "{command}"
        );
    }
}

#[test]
fn help_lists_only_inspector_commands() {
    for flag in ["-h", "--help", "help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .arg(flag)
            .output()
            .unwrap();
        assert!(output.status.success());
        let help = String::from_utf8(output.stdout).unwrap();
        for name in ["doctor", "diagnose", "mark", "report"] {
            assert!(help.split_whitespace().any(|word| word == name), "{help}");
        }
        assert!(!help.to_lowercase().contains("bench"), "{help}");
    }
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .args(["bench", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for name in ["preflight", "calibrate", "run", "compare"] {
        assert!(!help.split_whitespace().any(|word| word == name), "{help}");
    }
}

#[test]
fn bench_is_gated() {
    for args in [
        "preflight scenario --target app",
        "calibrate --out unused",
        "run scenario --target app --version v --model m --settings-id s --out unused",
        "compare a b",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .arg("bench")
            .args(args.split_whitespace())
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(4), "{args}");
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["schema_version"], 1);
        assert_eq!(
            result["error"],
            "This operation is not available in this build"
        );
    }
}

#[test]
fn report_help_identifies_capture_files() {
    for flag in ["-h", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(["report", flag])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
        let help = String::from_utf8(output.stdout)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for text in [
            "single saved mark",
            "e.g. ./cuts/1",
            "manifest.json",
            "events.jsonl",
        ] {
            assert!(help.contains(text), "{flag} missing {text}: {help}");
        }
    }
}

#[test]
fn report_guides_users_to_a_complete_capture_directory() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("report.zip");
    let check_input = |input: &str, hint: &str| {
        for args in [vec!["--preview"], vec!["--redact", "--out", "report.zip"]] {
            let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
                .current_dir(dir.path())
                .args(["report", input, "--json"])
                .args(args)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let error = payload["error"].as_str().unwrap();
            assert!(error.contains(hint), "{error}");
            assert!(error.contains("single saved mark"));
            assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
            assert!(!error.contains(dir.path().to_str().unwrap()));
            assert!(!error.contains("PRIVATE"));
            assert!(!zip.exists());
        }
    };
    check_input("PRIVATE-missing/1", "Capture directory not found");
    #[cfg(target_os = "linux")]
    check_input(&"PRIVATE".repeat(100), "shorter path");
    check_input(".", "Missing manifest.json");
    let manifest = dir.path().join("manifest.json");
    std::fs::create_dir(&manifest).unwrap();
    check_input(".", "manifest.json must be a regular file");
    std::fs::remove_dir(&manifest).unwrap();
    std::fs::write(
        dir.path().join("manifest.json"),
        serde_json::json!({
            "schema_version":1, "mark_id":1, "requested_ns":[-1000000000,0],
            "actual_ns":[-1,0], "stats_available":false, "gaps":0, "stop":"complete"
        })
        .to_string(),
    )
    .unwrap();
    check_input(
        ".",
        "Missing events.jsonl. Use the directory for a single saved mark (e.g. ./cuts/1). If you copied the capture, copy both manifest.json and events.jsonl from the same mark.",
    );
    check_input("manifest.json", "directory path");
    let events = dir.path().join("events.jsonl");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("events.jsonl", &events).unwrap();
        check_input(".", "Could not open events.jsonl");
        std::fs::remove_file(&events).unwrap();
    }
    #[cfg(target_os = "linux")]
    if !rustix::process::geteuid().is_root() {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&events, "").unwrap();
        for (path, hint) in [
            (&manifest, "Permission denied opening manifest.json"),
            (&events, "Permission denied opening events.jsonl"),
        ] {
            let original = path.metadata().unwrap().permissions();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
            check_input(dir.path().to_str().unwrap(), hint);
            std::fs::set_permissions(path, original).unwrap();
        }
        std::fs::remove_file(&events).unwrap();
    }
    std::fs::create_dir(&events).unwrap();
    check_input(".", "events.jsonl must be a regular file");
    #[cfg(target_os = "linux")]
    {
        std::fs::remove_dir(&events).unwrap();
        use rustix::fs::{CWD, Mode, mkfifoat};
        mkfifoat(CWD, &events, Mode::RUSR | Mode::WUSR).unwrap();
        check_input(".", "events.jsonl must be a regular file");
        std::fs::remove_file(&events).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(&events).unwrap();
        check_input(".", "events.jsonl must be a regular file");
    }
}

#[test]
fn mark_help_explains_session_selection() {
    for flag in ["-h", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(["mark", flag])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
        let help = String::from_utf8(output.stdout).unwrap();
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for guidance in [
            "With one running session, omitting --session sends a mark even with --json.",
            "With several sessions, omitting --session sends no mark.",
            "With --json, the error lists the IDs in available_session_ids.",
            "--session the ID printed after 'Ready, session' by naberius diagnose",
        ] {
            assert!(help.contains(guidance), "{flag}: {help}");
        }
    }
}

#[test]
fn malformed_session_ids_fail_before_session_discovery() {
    let root = tempfile::tempdir().unwrap();
    for id in ["", "0", "01", "+1", "abc", "4294967296"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .env("XDG_RUNTIME_DIR", root.path())
            .args(["mark", "--event", "dropout", "--session", id, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{id:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        for hint in [
            "--session",
            "session ID printed by diagnose",
            "1 to 4294967295",
            "without a sign or leading zeros",
        ] {
            assert!(stderr.contains(hint), "{id:?}: {stderr}");
        }
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(payload["error"], "Invalid arguments");
        assert!(!root.path().join("naberius").exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn missing_monitor_explains_how_to_find_the_session() {
    let runtime = tempfile::tempdir().unwrap();
    for (args, hint) in [
        (vec![], "Ready, session"),
        (vec!["--session", "42"], "--session 42"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .env("XDG_RUNTIME_DIR", runtime.path())
            .args(["mark", "--event", "dropout", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(4));
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let error = payload["error"].as_str().unwrap();
        assert!(
            error.contains("diagnose") && error.contains(hint),
            "{error}"
        );
        assert!(error.contains("No mark was sent"), "{error}");
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
        assert!(!runtime.path().join("naberius").exists());
    }
}

#[test]
fn report_explains_unsupported_capture_versions_before_reading_events() {
    let dir = tempfile::tempdir().unwrap();
    for version in [0, 2, 256] {
        let mut manifest = serde_json::json!({
            "schema_version": version, "mark_id": 1, "requested_ns": [-1000000000, 0],
            "actual_ns": [-1, 0], "stats_available": false, "gaps": 0, "stop": "complete"
        });
        if version == 2 {
            manifest = serde_json::json!({"schema_version": 2, "new_field": "PRIVATE"});
        }
        std::fs::write(dir.path().join("manifest.json"), manifest.to_string()).unwrap();
        for args in [vec!["--preview"], vec!["--redact", "--out", "report.zip"]] {
            let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
                .current_dir(dir.path())
                .args(["report", ".", "--json"])
                .args(args)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let error = payload["error"].as_str().unwrap();
            assert!(
                error.contains("manifest.json") && error.contains("schema_version 1"),
                "{error}"
            );
            assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
            assert!(!error.contains("PRIVATE"));
            assert!(!dir.path().join("report.zip").exists());
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn mark_distinguishes_invalid_runtime_paths_from_idle_sessions() {
    let root = tempfile::tempdir().unwrap();
    let runtime = root.path().join("PRIVATE-runtime");
    let mark = || {
        Command::new(env!("CARGO_BIN_EXE_naberius"))
            .env("XDG_RUNTIME_DIR", &runtime)
            .args(["mark", "--event", "dropout"])
            .output()
            .unwrap()
    };
    let missing = mark();
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8(missing.stderr)
            .unwrap()
            .contains("XDG_RUNTIME_DIR")
    );
    std::fs::create_dir(&runtime).unwrap();
    use std::os::unix::fs::{PermissionsExt, symlink};
    let session = runtime.join("naberius");
    let check = |hint: &str| {
        let output = mark();
        assert_eq!(output.status.code(), Some(1));
        let message = String::from_utf8(output.stderr).unwrap();
        for part in [
            "unsafe session directory",
            "$XDG_RUNTIME_DIR/naberius",
            hint,
        ] {
            assert!(message.contains(part), "{message}");
        }
        assert!(!message.contains("PRIVATE"));
    };
    symlink(root.path(), &session).unwrap();
    check("symbolic link");
    std::fs::remove_file(&session).unwrap();
    std::fs::create_dir(&session).unwrap();
    std::fs::set_permissions(&session, std::fs::Permissions::from_mode(0o755)).unwrap();
    check("0700");
    assert_eq!(
        session.metadata().unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[cfg(target_os = "linux")]
#[test]
fn stdout_write_failures_return_exit_code_one() {
    for args in [
        "bench calibrate --out unused --json",
        "--help",
        "--version",
        "report --help",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(args.split_whitespace())
            .stdout(
                std::fs::OpenOptions::new()
                    .write(true)
                    .open("/dev/full")
                    .unwrap(),
            )
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args}");
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("Could not write to stdout")
        );
    }
}

fn saved_capture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("manifest.json"),
        r#"{"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],"actual_ns":[0,0],"stats_available":false,"gaps":0,"stop":"complete"}"#,
    ).unwrap();
    std::fs::write(
        dir.path().join("events.jsonl"),
        r#"{"seq":1,"t_ns":0,"kind":"mark","source":"control","epoch":1,"object_id":1,"generation":1,"op":"dropout"}"#,
    ).unwrap();
    dir
}

#[test]
fn report_explains_when_the_zip_parent_is_missing_or_a_file() {
    let dir = saved_capture();
    let parent = dir.path().join("PRIVATE-parent");
    let export = || {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .current_dir(dir.path())
            .args([
                "report",
                ".",
                "--redact",
                "--out",
                "PRIVATE-parent/report.zip",
                "--json",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let error = payload["error"].as_str().unwrap().to_owned();
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
        assert!(
            error.contains("--out") && !error.contains("PRIVATE"),
            "{error}"
        );
        error
    };
    let missing = export();
    assert!(
        missing.contains("existing directory") && !missing.contains("uses a file"),
        "{missing}"
    );
    assert!(!parent.exists());
    std::fs::write(&parent, "sentinel").unwrap();
    let file = export();
    assert!(file.contains("uses a file as a parent directory"), "{file}");
    assert_eq!(std::fs::read_to_string(&parent).unwrap(), "sentinel");
}

#[test]
fn report_explains_when_the_zip_destination_is_a_directory() {
    let dir = saved_capture();
    let destination = dir.path().join("PRIVATE-output");
    std::fs::create_dir(&destination).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .current_dir(dir.path())
        .args([
            "report",
            ".",
            "--redact",
            "--out",
            "PRIVATE-output",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = payload["error"].as_str().unwrap();
    assert!(
        error.contains("directory") && error.contains("--out diagnostic.zip"),
        "{error}"
    );
    assert!(!error.contains("PRIVATE"));
    assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
    assert!(std::fs::read_dir(destination).unwrap().next().is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn zip_write_failure_explains_the_error_and_leaves_no_partial_file() {
    let dir = saved_capture();
    let destination = dir.path().join("PRIVATE-output");
    std::fs::create_dir(&destination).unwrap();
    // Limit only the child. Ignore SIGXFSZ so the write returns an error.
    let export = |name: &str| {
        Command::new("/bin/sh")
            .current_dir(dir.path())
            .args(["-c", r#"trap '' XFSZ && ulimit -f 0 && exec "$@""#, "sh"])
            .arg(env!("CARGO_BIN_EXE_naberius"))
            .args(["report", ".", "--redact", "--out", name, "--json"])
            .output()
            .unwrap()
    };
    // An invalid destination must fail before the staging write hits the size limit.
    let long_name = format!("PRIVATE-output/{}", "PRIVATE".repeat(40));
    for (name, hint) in [
        (long_name.as_str(), "shorter"),
        ("events.jsonl/PRIVATE.zip", "parent directory"),
        ("PRIVATE-output/missing/", "ZIP file name"),
        ("PRIVATE-output/missing/.", "ZIP file name"),
        ("PRIVATE-output/missing/..", "ZIP file name"),
    ] {
        let invalid = export(name);
        assert_eq!(invalid.status.code(), Some(1));
        let payload: serde_json::Value = serde_json::from_slice(&invalid.stdout).unwrap();
        let error = payload["error"].as_str().unwrap();
        assert!(error.contains(hint) && error.contains("--out"), "{error}");
        assert!(!error.contains("PRIVATE"));
        assert_eq!(String::from_utf8(invalid.stderr).unwrap().trim(), error);
    }
    let output = export("PRIVATE-output/report.zip");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = payload["error"].as_str().unwrap();
    assert!(
        error.contains("write the ZIP") && error.contains("--out"),
        "{error}"
    );
    assert!(!error.contains("PRIVATE"));
    // ZipWriter can emit its own finalization diagnostic on drop.
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.trim_end().ends_with(error), "{stderr}");
    assert!(!stderr.contains("PRIVATE"));
    assert!(std::fs::read_dir(destination).unwrap().next().is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn failed_stdout_still_confirms_a_saved_zip_but_not_a_preview() {
    let dir = saved_capture();
    for json in [false, true] {
        let name = format!("PRIVATE-{json}.zip");
        for export in [false, true] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_naberius"));
            cmd.current_dir(dir.path()).args(["report", "."]);
            if json {
                cmd.arg("--json");
            }
            if export {
                cmd.args(["--redact", "--out", &name]);
            } else {
                cmd.arg("--preview");
            }
            let output = cmd
                .stdout(
                    std::fs::File::options()
                        .write(true)
                        .open("/dev/full")
                        .unwrap(),
                )
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(error.contains("Could not write to stdout"));
            assert!(!error.contains("PRIVATE"));
            assert_eq!(error.contains("Saved redacted ZIP"), export, "{error}");
            let path = dir.path().join(&name);
            if export {
                let file = std::fs::File::open(path).unwrap();
                assert_eq!(zip::ZipArchive::new(file).unwrap().len(), 3);
            } else {
                assert!(!path.exists());
            }
        }
    }
}

#[test]
fn report_summaries_match_the_preview_and_exported_files() {
    let dir = saved_capture();
    let preview = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .current_dir(dir.path())
            .args(["report", ".", "--preview"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let json: serde_json::Value = serde_json::from_str(&preview(&["--json"])).unwrap();
    let text = preview(&[]);
    let (summary, _) = text.split_once("--- ").unwrap();
    assert!(summary.contains("Redacted preview"));
    let excluded = json["result"]["excluded"].as_array().unwrap();
    for category in ["command-line arguments", "tokens", "raw logs"] {
        assert!(excluded.iter().any(|item| item == category), "{category}");
    }
    for item in excluded {
        assert!(summary.contains(item.as_str().unwrap()));
    }
    let files = json["result"]["files"].as_object().unwrap();
    for (name, content) in files {
        let body = content.as_str().unwrap();
        assert!(summary.contains(&format!("{name} ({} bytes)", body.len())));
        assert!(text.contains(&format!("--- {name} ---\n{body}")));
    }

    let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
        .current_dir(dir.path())
        .args([
            "report",
            ".",
            "--redact",
            "--out",
            "PRIVATE-report.zip",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let export: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(export["schema_version"], 1);
    assert!(!export.to_string().contains("PRIVATE"));
    let entries = export["result"]["entries"].as_array().unwrap();
    let file = std::fs::File::open(dir.path().join("PRIVATE-report.zip")).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    assert_eq!(archive.len(), 3);
    assert_eq!(entries.len(), archive.len());
    assert_eq!(files.len(), archive.len());
    for (name, content) in files {
        let mut entry = archive.by_name(name).unwrap();
        let expected = serde_json::json!({"name":name,"bytes":entry.size()});
        assert!(entries.contains(&expected), "{entries:?}");
        let body = std::io::read_to_string(&mut entry).unwrap();
        assert_eq!(body, content.as_str().unwrap(), "{name}");
    }
}

#[test]
fn concurrent_exports_to_one_new_zip_publish_exactly_one_report() {
    use std::process::Stdio;

    let actuals = [[-1_000_000_000, 0], [0, 0]];
    let captures = actuals.map(|actual| {
        let dir = saved_capture();
        let path = dir.path().join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        manifest["actual_ns"] = serde_json::json!(actual);
        std::fs::write(&path, manifest.to_string()).unwrap();
        dir
    });
    let out = tempfile::tempdir().unwrap();
    let zip = out.path().join("PRIVATE.zip");
    let children = captures.each_ref().map(|capture| {
        Command::new(env!("CARGO_BIN_EXE_naberius"))
            .arg("report")
            .arg(capture.path())
            .args(["--json", "--redact", "--out"])
            .arg(&zip)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    let outputs = children.map(|child| child.wait_with_output().unwrap());
    let codes = outputs.each_ref().map(|output| output.status.code());
    assert!(
        matches!(codes, [Some(0), Some(1)] | [Some(1), Some(0)]),
        "{outputs:?}"
    );
    let winner = codes.iter().position(|&code| code == Some(0)).unwrap();
    let loser = &outputs[1 - winner];
    let payload: serde_json::Value = serde_json::from_slice(&loser.stdout).unwrap();
    let error = payload["error"].as_str().unwrap();
    assert!(
        error.contains("already exists") && error.contains("--out"),
        "{error}"
    );
    assert!(!payload.to_string().contains("PRIVATE"));
    assert_eq!(String::from_utf8_lossy(&loser.stderr).trim(), error);

    let names: Vec<_> = std::fs::read_dir(out.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["PRIVATE.zip"]);
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&zip).unwrap()).unwrap();
    assert_eq!(archive.len(), 3);
    let manifest: serde_json::Value =
        serde_json::from_reader(archive.by_name("manifest.json").unwrap()).unwrap();
    assert_eq!(manifest["actual_ns"], serde_json::json!(actuals[winner]));
}

#[test]
fn bench_run_requires_nonblank_identifiers_before_checking_availability() {
    let run = |values: [&str; 3]| {
        Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args([
                "bench", "run", "scenario", "--target", "app", "--out", "unused", "--json",
            ])
            .args([
                "--version",
                values[0],
                "--model",
                values[1],
                "--settings-id",
                values[2],
            ])
            .output()
            .unwrap()
    };
    let valid = ["1.0 beta", "音声 model", "default"];
    assert_eq!(run(valid).status.code(), Some(4));
    for (index, flag) in ["--version", "--model", "--settings-id"].iter().enumerate() {
        for blank in ["", "  ", "　"] {
            let mut values = valid;
            values[index] = blank;
            let output = run(values);
            assert_eq!(output.status.code(), Some(2), "{flag} {blank:?}");
            assert!(String::from_utf8_lossy(&output.stderr).contains(flag));
            let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(json["error"], "Invalid arguments");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn malformed_mark_replies_leave_acceptance_unconfirmed() {
    use std::io::{Read, Write};
    use std::os::unix::{fs::DirBuilderExt, net::UnixListener};
    use std::time::Duration;

    let runtime = tempfile::tempdir().unwrap();
    let dir = runtime.path().join("naberius");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    const TRUNCATED: &str = r#"{"error":"PRIVATE-truncated"#;
    for reply in [
        "",
        r#"[1,[-1000000000,0]]"#,
        r#"["PRIVATE-rejection"]"#,
        // Keep duplicate keys on the wire. A JSON map would collapse them before parsing.
        r#"{"mark_id":1,"mark_id":2,"requested_ns":[-1000000000,0]}"#,
        r#"{"mark_id":1,"requested_ns":[-1000000000,0],"requested_ns":[-2000000000,0]}"#,
        r#"{"error":"PRIVATE-first","error":"PRIVATE-second"}"#,
        r#"{"mark_id":1,"requested_ns":[-1000000000,0],"error":"PRIVATE-conflict"}"#,
        r#"{"mark_id":1,"requested_ns":[-1000000000,0]}PRIVATE-trailing"#,
        TRUNCATED,
    ] {
        let path = dir.join("42.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = String::new();
            stream.read_to_string(&mut request).unwrap();
            assert_eq!(request, "1 dropout\n");
            stream.write_all(reply.as_bytes()).unwrap();
        });
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .env("XDG_RUNTIME_DIR", runtime.path())
            .args(["mark", "--event", "dropout", "--session", "42", "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let payload: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let error = payload["error"].as_str().unwrap();
        let expected = match reply {
            "" => "closed the connection without a mark reply",
            TRUNCATED => "Incomplete mark reply",
            _ => "Invalid mark reply",
        };
        assert!(error.contains(expected), "{error}");
        assert!(error.contains("Saved mark") && error.contains("may have been accepted"));
        assert!(error.contains("before retrying"));
        assert!(error.contains("separate mark with a new timestamp"));
        assert!(payload.get("result").is_none());
        assert!(!payload.to_string().contains("PRIVATE"));
        assert_eq!(String::from_utf8(output.stderr).unwrap().trim(), error);
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn diagnose_help_explains_output_directory() {
    for flag in ["-h", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_naberius"))
            .args(["diagnose", flag])
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}: {output:?}");
        assert!(output.stderr.is_empty(), "{flag}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let help = stdout.split_whitespace().collect::<Vec<_>>().join(" ");
        for phrase in [
            "--out",
            "new directory",
            "existing writable parent",
            "one subdirectory per saved mark",
        ] {
            assert!(help.contains(phrase), "{flag} lacks {phrase:?}: {help}");
        }
    }
}
