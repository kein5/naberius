#![cfg(target_os = "linux")]

mod fixtures;

use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

enum Stop {
    SaveConflict,
    TargetLossWithConflict,
    ClosedStderr,
    ReplaceTarget,
    InvalidUpdate,
    TruncatedUpdate,
    Burst,
    Interrupt,
}

fn marked_window(stop: Stop, after: &str) -> (i32, Value, Vec<Value>) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    // Use a fixed relay so parallel child processes cannot inherit a
    // writable handle to a freshly created executable (ETXTBSY).
    let tools = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/monitor");
    let cli = || {
        let mut cmd = fixtures::monitor_cli();
        cmd.current_dir(dir)
            .env("XDG_RUNTIME_DIR", dir)
            .env("PATH", &tools);
        cmd
    };
    let mut command = cli();
    if !matches!(stop, Stop::Interrupt) {
        command.arg("--json").stdout(Stdio::piped());
    }
    let mut monitor = command
        .args([
            "diagnose",
            "--target",
            "PRIVATE-Mic",
            "--out",
            "cuts",
            "--after",
            after,
        ])
        .process_group(0)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = monitor.stdin.take().unwrap();
    let batch = |serial: u64| {
        json!([{
            "id": 8, "type": "PipeWire:Interface:Node",
            "info": {"props": {
                "node.name": "PRIVATE-Mic",
                "application.name": "PRIVATE-Jane Doe",
                "application.process.binary": "/home/PRIVATE-user/app",
                "media.name": "PRIVATE-caption",
                "token": "PRIVATE-token",
                "object.serial": serial
            }}
        }])
    };
    // Batches without registry entries can precede the initial dump.
    writeln!(input, "[]").unwrap();
    writeln!(input, "{}", json!([{"id":51,"info":null}])).unwrap();
    writeln!(input, "{}", json!([{}, {"id":8}, {"type":"ignored"}])).unwrap();
    writeln!(
        input,
        "{}",
        json!([{"id":8,"type":"ignored"},{"id":9,"type":"PipeWire:Interface:"}])
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        json!([{"id":8,"type":"PipeWire:Interface:Node","info":{"props":{}}}])
    )
    .unwrap();
    writeln!(input, "{}", batch(41)).unwrap();
    let mut ready = String::new();
    BufReader::new(monitor.stderr.as_mut().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert!(ready.starts_with("Ready,"), "{ready}");
    let assert_mode = |path: &str, expected| {
        let mode = dir
            .join(path)
            .symlink_metadata()
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, expected, "{path}");
    };
    assert_mode("naberius", 0o700);
    assert_mode(&format!("naberius/{}.sock", monitor.id()), 0o600);
    assert_mode("cuts", 0o700);
    let first = cli().args(["mark", "--event", "dropout"]).output().unwrap();
    assert!(first.status.success());
    let message = String::from_utf8(first.stdout).unwrap();
    assert!(message.contains("Accepted mark 1"), "{message}");
    assert!(
        message.contains(&format!("30s before and {after} after")),
        "{message}"
    );
    assert!(message.contains("Saved mark 1"), "{message}");
    match stop {
        Stop::ClosedStderr => {
            drop(monitor.stderr.take());
            let second = cli()
                .args(["mark", "--event", "dropout", "--json"])
                .output()
                .unwrap();
            assert!(second.status.success());
            let reply: Value = serde_json::from_slice(&second.stdout).unwrap();
            assert_eq!(reply["result"]["mark_id"], 2);
            assert_eq!(
                reply["result"]["requested_ns"],
                json!([-30_000_000_000i64, 60_000_000_000i64])
            );
            kill_process_group(Pid::from_child(&monitor), Signal::INT).unwrap();
        }
        Stop::SaveConflict | Stop::TargetLossWithConflict => {
            fs::write(dir.join("cuts/2"), "existing").unwrap();
            fs::create_dir(dir.join("cuts/4")).unwrap();
            for _ in 2..=4 {
                let output = cli().args(["mark", "--event", "dropout"]).output().unwrap();
                assert!(output.status.success());
            }
            if matches!(stop, Stop::TargetLossWithConflict) {
                input
                    .write_all(&serde_json::to_vec(&batch(42)).unwrap())
                    .unwrap();
            } else {
                kill_process_group(Pid::from_child(&monitor), Signal::INT).unwrap();
            }
        }
        Stop::InvalidUpdate => {
            // Leave the pipe open so EOF cannot trigger the shutdown.
            input.write_all(br#""PRIVATE-update""#).unwrap();
        }
        Stop::TruncatedUpdate => input.write_all(br#"["PRIVATE-update"#).unwrap(),
        Stop::Burst => {
            // Even if the consumer keeps up until EOF, the lost event count is unknown.
            if let Err(err) = input.write_all(&b"[{},{}]\n".repeat(4096)) {
                assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
            }
        }
        Stop::ReplaceTarget => {
            // No numeric registry ID should become the target after replacement.
            let mut replacement = batch(42);
            replacement.as_array_mut().unwrap().push(json!({
                "id": u64::MAX, "type": "PipeWire:Interface:Node",
                "info": {"props": {"object.serial": 43}}
            }));
            // The monitor can exit as soon as it reads the closing bracket.
            // Send the small batch in one pipe write with no trailing newline.
            input
                .write_all(&serde_json::to_vec(&replacement).unwrap())
                .unwrap();
        }
        Stop::Interrupt => kill_process_group(Pid::from_child(&monitor), Signal::INT).unwrap(),
    }
    let input = (!matches!(stop, Stop::Burst | Stop::TruncatedUpdate)).then_some(input);
    let deadline = Instant::now() + Duration::from_secs(5);
    while monitor.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            drop(input);
            monitor.wait().unwrap();
            panic!("monitor did not stop");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let code = monitor.wait().unwrap().code().unwrap();
    let mut queue_overflow = false;
    if matches!(
        stop,
        Stop::ReplaceTarget | Stop::Burst | Stop::InvalidUpdate | Stop::TruncatedUpdate
    ) {
        let payload: Value = serde_json::from_reader(monitor.stdout.take().unwrap()).unwrap();
        assert_eq!(payload["saved_mark_ids"], json!([1]));
        let error = payload["error"].as_str().unwrap();
        assert!(
            error.contains("saved marks [1]") && !error.contains("PRIVATE-"),
            "{error}"
        );
        if matches!(stop, Stop::ReplaceTarget) {
            assert!(
                error.contains("target") && error.contains("naberius doctor"),
                "{error}"
            );
        } else if matches!(stop, Stop::TruncatedUpdate) {
            assert!(
                error.contains("Incomplete update from pw-dump at line")
                    && error.contains("naberius doctor"),
                "{error}"
            );
        } else if matches!(stop, Stop::InvalidUpdate) {
            assert!(
                error.contains("Invalid update from pw-dump at line")
                    && error.contains("column")
                    && error.contains("naberius doctor"),
                "{error}"
            );
        } else {
            queue_overflow = error.contains("queue");
            assert!(queue_overflow || error.contains("pw-dump"), "{error}");
        }
    }
    if matches!(stop, Stop::ClosedStderr) {
        assert_eq!(code, 130);
        let payload: Value = serde_json::from_reader(monitor.stdout.take().unwrap()).unwrap();
        assert_eq!(payload["saved_mark_ids"], json!([1, 2]));
        assert_eq!(payload["error"], "interrupted; saved marks [1, 2]");
        assert!(dir.join("cuts/2/events.jsonl").is_file());
    }
    if matches!(stop, Stop::SaveConflict | Stop::TargetLossWithConflict) {
        let payload: Value = serde_json::from_reader(monitor.stdout.take().unwrap()).unwrap();
        assert_eq!(payload["saved_mark_ids"], json!([1, 3]));
        let progress = std::io::read_to_string(monitor.stderr.take().unwrap()).unwrap();
        let mut notices: Vec<_> = progress
            .lines()
            .filter_map(|line| line.strip_prefix("Saved mark "))
            .collect();
        notices.sort_unstable();
        assert_eq!(notices, ["1", "3"]);
        let error = payload["error"].as_str().unwrap();
        assert!(
            error.contains("save mark 2")
                && error.contains("save mark 4")
                && error.contains("new --out directory")
                && error.contains("saved marks [1, 3]"),
            "{error}"
        );
        assert_eq!(fs::read_to_string(dir.join("cuts/2")).unwrap(), "existing");
        assert_eq!(fs::read_dir(dir.join("cuts/4")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(dir.join("cuts")).unwrap().count(), 4);
        let third: Value =
            serde_json::from_slice(&fs::read(dir.join("cuts/3/manifest.json")).unwrap()).unwrap();
        assert_eq!(third["mark_id"], 3);
        if matches!(stop, Stop::TargetLossWithConflict) {
            assert!(
                error.contains("target disappeared") && error.contains("naberius doctor"),
                "{error}"
            );
            assert_eq!(third["stop"], "disconnected");
        } else {
            assert!(error.contains("interrupted"), "{error}");
            assert_eq!(third["stop"], "interrupted");
        }
        assert_eq!(error.matches("saved marks").count(), 1);
        assert!(progress.contains(error), "{progress}");
    }
    let mut files: Vec<_> = fs::read_dir(dir.join("cuts/1"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    files.sort();
    assert_eq!(files, ["events.jsonl", "manifest.json"]);
    assert_mode("cuts/1", 0o700);
    assert_mode("cuts/1/events.jsonl", 0o600);
    assert_mode("cuts/1/manifest.json", 0o600);
    let manifest: Value =
        serde_json::from_slice(&fs::read(dir.join("cuts/1/manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["stats_available"], false);
    assert_eq!(manifest["statistics_reason"], "unsupported");
    let rows = fs::read_to_string(dir.join("cuts/1/events.jsonl")).unwrap();
    assert!(!manifest.to_string().contains("PRIVATE-"));
    assert!(!rows.contains("PRIVATE-"));
    let expected_gap = (manifest["stop"] == "disconnected").then_some(if queue_overflow {
        "overflow"
    } else {
        "lost"
    });
    if matches!(stop, Stop::Interrupt | Stop::ReplaceTarget | Stop::Burst) {
        let output = cli()
            .args(["report", "cuts/1", "--redact", "--out", "report.zip"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let summary = String::from_utf8(output.stdout).unwrap();
        assert!(summary.starts_with("Saved redacted ZIP"), "{summary}");
        assert!(!summary.contains("PRIVATE-"));
        let preview = cli()
            .args(["report", "cuts/1", "--preview", "--json"])
            .output()
            .unwrap();
        assert!(preview.status.success(), "{preview:?}");
        assert!(!String::from_utf8_lossy(&preview.stdout).contains("PRIVATE-"));
        assert!(!String::from_utf8_lossy(&preview.stderr).contains("PRIVATE-"));
        let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
        check_shared_archive(
            &dir.join("report.zip"),
            &summary,
            expected_gap,
            &preview["result"]["files"],
        );
    }
    let events: Vec<Value> = rows
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    if matches!(stop, Stop::Burst) {
        let gap = events.iter().find(|r| r["kind"] == "gap").unwrap();
        assert_eq!(gap["op"], if queue_overflow { "overflow" } else { "lost" });
    }
    (code, manifest, events)
}

fn check_shared_archive(
    path: &std::path::Path,
    summary: &str,
    expected_gap: Option<&str>,
    preview: &Value,
) {
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    assert_eq!(archive.len(), 3);
    assert_eq!(preview.as_object().unwrap().len(), archive.len());
    for name in ["manifest.json", "timeline.csv", "report.md"] {
        let mut body = String::new();
        archive
            .by_name(name)
            .unwrap()
            .read_to_string(&mut body)
            .unwrap();
        assert_eq!(preview[name], body, "{name}");
        assert!(!body.contains("PRIVATE-"), "{name}");
        let entry = format!("{name} ({} bytes)", body.len());
        assert!(summary.lines().any(|line| line == entry), "{summary}");
        if name == "timeline.csv" {
            assert!(body.lines().any(|line| line.ends_with(",target")));
            let gaps: Vec<_> = body
                .lines()
                .filter_map(|line| {
                    let mut fields = line.split(',');
                    if fields.nth(1) != Some("gap") {
                        return None;
                    }
                    let op = fields.nth(3).expect("gap operation");
                    assert_eq!(
                        fields.next(),
                        Some(""),
                        "unknown loss count must stay blank"
                    );
                    Some(op)
                })
                .collect();
            assert_eq!(gaps, expected_gap.as_slice());
        } else if name == "manifest.json" {
            let shared: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(shared["stop"] == "disconnected", expected_gap.is_some());
            assert_eq!(shared["gaps"], usize::from(expected_gap.is_some()));
        } else {
            assert_eq!(
                body.contains("Monitoring was lost."),
                expected_gap.is_some()
            );
            assert_eq!(
                body.contains("Run `naberius doctor` to check the target's current serial"),
                expected_gap.is_some()
            );
            assert_eq!(
                body.contains("The total number of lost events is unknown."),
                expected_gap.is_some()
            );
        }
    }
}

#[test]
fn terminal_interrupt_preserves_the_partial_window_without_a_gap() {
    let (code, manifest, events) = marked_window(Stop::Interrupt, "10s");
    assert_eq!(code, 130);
    assert_eq!(manifest["stop"], "interrupted");
    assert_eq!(manifest["gaps"], 0);
    assert!(events.iter().any(|r| r["kind"] == "mark"));
    assert!(!events.iter().any(|r| r["kind"] == "gap"));
}

#[test]
fn replaced_target_ends_marked_window_with_a_gap() {
    let (code, manifest, events) = marked_window(Stop::ReplaceTarget, "10s");
    assert_eq!(code, 1);
    assert_eq!(manifest["stop"], "disconnected");
    assert_eq!(manifest["gaps"], 1);
    assert!(
        events
            .iter()
            .any(|r| r["kind"] == "gap" && r["op"] == "lost")
    );
    assert!(
        !events
            .iter()
            .any(|r| r["kind"] == "node" && r["op"] == "add")
    );
}

#[test]
fn stopping_after_the_window_does_not_change_its_completion_reason() {
    for (stop, expected_code) in [(Stop::Interrupt, 130), (Stop::ReplaceTarget, 1)] {
        let (code, manifest, events) = marked_window(stop, "0s");
        assert_eq!(code, expected_code);
        assert_eq!(manifest["stop"], "complete");
        assert_eq!(manifest["gaps"], 0);
        assert!(events.iter().any(|r| r["kind"] == "mark"));
        assert!(!events.iter().any(|r| r["kind"] == "gap"));
    }
}

#[test]
fn invalid_update_preserves_the_mark_and_records_subscription_loss() {
    for stop in [Stop::InvalidUpdate, Stop::TruncatedUpdate] {
        let (code, manifest, events) = marked_window(stop, "10s");
        assert_eq!(code, 1);
        assert_eq!(manifest["stop"], "disconnected");
        assert_eq!(manifest["gaps"], 1);
        assert!(events.iter().any(|r| r["kind"] == "mark"));
        let gap = events.iter().find(|r| r["kind"] == "gap").unwrap();
        assert_eq!(gap["op"], "lost");
        assert_eq!(gap.get("lost"), Some(&Value::Null));
    }
}

#[test]
fn subscription_loss_does_not_count_batches_as_events() {
    let (code, manifest, events) = marked_window(Stop::Burst, "10s");
    assert_eq!(code, 1);
    assert_eq!(manifest["stop"], "disconnected");
    assert_eq!(manifest["gaps"], 1);
    let gap = events.iter().find(|r| r["kind"] == "gap").unwrap();
    assert_eq!(gap.get("lost"), Some(&Value::Null));
}

#[test]
fn save_conflicts_preserve_the_target_loss_diagnostic() {
    let (code, manifest, _) = marked_window(Stop::TargetLossWithConflict, "60s");
    assert_eq!(code, 1);
    assert_eq!(manifest["stop"], "disconnected");
}

#[test]
fn multiple_save_conflicts_report_each_failure_and_only_confirm_saved_marks() {
    let (code, manifest, _) = marked_window(Stop::SaveConflict, "60s");
    assert_eq!(code, 1);
    assert_eq!(manifest["mark_id"], 1);
}

#[test]
fn closed_stderr_does_not_interrupt_saving_overlapping_marks() {
    marked_window(Stop::ClosedStderr, "60s");
}
