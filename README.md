# Naberius（ナベリウス）— Audio Path Diagnostics and Caption Latency Benchmarking

Someone tells you mid-call, "Your voice just cut out." Since the last app update, the captions sometimes lag.
Naberius is a Rust CLI that investigates both of these on your own PC, using the shipped apps you already use, exactly as they are.

**Early implementation.** Run `cargo test` or `cargo run -- --help` on Linux. The CLI accepts the planned commands. Unavailable operations exit with status 4. The workflows below describe the intended first release.

## Find out what changed when the audio cut out

Start an investigation with the Inspector, and mark the moment you notice a dropout. For the 30 seconds before and 10 seconds after the mark, you can review, in chronological order, microphone switches, disconnections and recoveries, and PC load.
For example, if the connection dropped right after the default input changed, you can pin the input and try the same steps again. What Naberius cannot tell you is how long the silence lasted for the other party.

Conversations are not recorded. If you end the session without marking anything, the history is discarded. When you want to ask a developer for help, you can review a report with device names and similar details redacted first, and then share it yourself.

## Compare how captions arrive before and after an update

With Bench, you select a test virtual microphone in the app and play the same audio source one sentence at a time. Naberius compares how long it takes for the first caption to reach a receiver inside the PC, and in how many of the trials a caption arrived at all.
When sentence completion can be detected, the time to completion is also reported separately. It does not measure the time until the captions appear on the game screen.

## Design documents

- The [development proposal](docs/naberius-proposal.md) introduces use cases and how the prototype will be evaluated.
- The [detailed design for the first version](docs/design.md) covers operating procedures, measurement methods, stored items, and open questions.
- The [draft specification](docs/naberius-spec-draft.md) keeps the broader concept, including the routing features envisioned for the future.

[MIT License](LICENSE)

## Try Inspector on Linux

Install the PipeWire command-line utilities and run `cargo build`. Use a fresh output directory.

```sh
target/debug/naberius doctor
target/debug/naberius diagnose --target serial:49 --out ./cuts
# In another terminal, while monitoring
target/debug/naberius mark --event dropout
# After "Saved mark 1", stop monitoring with Ctrl+C
target/debug/naberius report ./cuts/1 --preview
target/debug/naberius report ./cuts/1 --redact --out diagnostic.zip
```

Replace 49 with the current node serial from doctor. Monitoring uses `pw-dump -m`.
Events reflect changes in the visible upstream path. A node leaving that path may still exist.
Loss of the subscription, target or notification queue ends the session. Start a new session to resume.
Driver statistics and ownership of remnants are currently unknown.
Run `bash tests/pipewire.sh` after building to exercise a switch between virtual inputs on a separate PipeWire server. This test needs Bash, pw-cli, pw-link, awk and unzip.

## Check a Bench scenario

Run `target/debug/naberius bench preflight scenario.yaml --target serial:49` with the
[proposal's YAML](docs/naberius-proposal.md) and your own licensed fixtures.
Both manifest and WAV paths are relative to the scenario directory. The Linux
kernel must support openat2. Use lowercase SHA-256 hex. Limits are 64 KiB of YAML,
4 MiB of JSONL, 64 MiB per WAV, 512 MiB total WAV and 100,000 main trials.
Preflight checks file contents, target visibility and UDP binding. It does not
create a microphone or verify isolation, licensing rights or spoken boundaries.

## Probe the calibration path

Building requires PipeWire development headers, pkg-config and libclang.
Run `target/debug/naberius bench calibrate --out ./probe` with PipeWire and
pw-link installed. This starts a private daemon with a dummy driver, a direct
Audio/Source and a mock receiver. It sends synthetic markers at 48 kHz with a
256-frame quantum. The receiver adds a 20 ms wait on alternate markers.
The 20-pair incremental error in `calibration.json` includes scheduling jitter.
The graph tick corresponding to the consumed frame has yet to be verified.
Quality remains `unknown` and the command exits with status 4.
`bench run` and `bench compare` remain unavailable.
