use std::process::Command;
#[test]
fn invalid_arguments() {
    for args in [
        "diagnose --target test --out dest --before 0s",
        "diagnose --target test --out dest --after 61s",
        "mark --event invalid",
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
        .args(["bench", "calibrate", "--out", "unused", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["schema_version"],
        1
    );
}
