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
