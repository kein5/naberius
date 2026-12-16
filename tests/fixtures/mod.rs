use std::process::Command;

pub fn monitor_cli() -> Command {
    // Move the fixture channel to fd 3 before exec so the mock pw-dump
    // can receive updates independently of the CLI's standard input.
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        r#"exec "$@" 3<&0 </dev/null"#,
        "sh",
        env!("CARGO_BIN_EXE_naberius"),
    ]);
    command
}
