<h1 align="center">
  <a name="naberiusナベリウス"></a>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/logo-horizontal-dark.png">
    <img src="docs/brand/logo-horizontal-light.png" width="600" alt="Naberius（ナベリウス）">
  </picture>
</h1>

<p align="center">
  <strong>Trace audio dropouts on Linux with PipeWire.</strong>
</p>

<p align="center">
  <a href="#try-inspector-on-linux"><strong>Try Inspector</strong></a> &nbsp;·&nbsp;
  <a href="#read-the-timeline">Read the timeline</a> &nbsp;·&nbsp;
  <a href="#install-on-linux">Install</a> &nbsp;·&nbsp;
  <a href="#design-documents">Design documents</a> &nbsp;·&nbsp;
  <a href="LICENSE">MIT License</a>
</p>

<p align="center">
  <img alt="Platform: Linux" src="https://img.shields.io/badge/platform-Linux-176E67">
  <img alt="Audio: PipeWire" src="https://img.shields.io/badge/audio-PipeWire-176E67">
  <img alt="Language: Rust" src="https://img.shields.io/badge/language-Rust-176E67">
  <img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-176E67">
</p>

When your voice cuts out, Naberius shows what changed in your app's audio connections and your PC's load around that time. Inspector watches PipeWire on Linux without recording audio or changing your connections.

- Inspector cannot read driver statistics such as XRUN counts directly.
- Bench is unavailable in 0.1.0. Valid Bench requests exit with status `4`.
- On Windows, only `report` works. Copy a saved mark from Linux to review it there.

## Install on Linux

Install the PipeWire command-line tools, including `pw-dump`. Run Naberius in the same desktop session as your app.

### Build from source

With Git and Rust 1.100.1 installed, run these commands. If you use mise, the repository pins the Rust version in `mise.toml`.

```sh
git clone https://github.com/kein5/naberius.git
cd naberius
cargo build --release --locked
install -Dm755 target/release/naberius "$HOME/.local/bin/naberius"
```

### Install the release binary after publication

Once 0.1.0 is published, download the archive below, `THIRD-PARTY-LICENSES.txt`, and `SHA256SUMS` from [GitHub Releases](https://github.com/kein5/naberius/releases). The archive targets x86-64 Linux with glibc.

In a new directory containing the three downloads, run the following commands. Stop if either checksum fails.

```sh
sha256sum --check SHA256SUMS &&
tar -xzf naberius-v0.1.0-x86_64-unknown-linux-gnu.tar.gz &&
install -Dm755 naberius "$HOME/.local/bin/naberius"
```

## Try Inspector on Linux

In both terminals, add the install directory to your path. Run `doctor` to list the nodes PipeWire can see.

```sh
export PATH="$HOME/.local/bin:$PATH"
naberius doctor
```

If `pw-dump -N` takes longer than five seconds, `doctor` stops it and exits with status `4`. Check that PipeWire is running in the same user session and try again.

Check the `state` of each node and link before starting a capture. `doctor` uses the same labels as the timeline (`active`, `idle`, `suspended`, and `error`). A missing or unrecognized state appears as `null`.

Compare `default_input_serial` with each incoming link’s `from` value in `doctor --target` output. An app can use a different input from the default. The default serial is `null` if the default is unknown or its node name or serial cannot be matched uniquely. A link’s `from` or `to` is `null` if its node is missing or shares a serial with another node, even outside the filter.

If `--target` matches no nodes or several nodes, `doctor` and `diagnose` exit with status `4`. With `--json`, read `target_selection.nodes` for the matches and `target_selection.hint` for the next step.

After a forced exit, check `remnants.refused_session_ids` in the `doctor` output. It lists session sockets that refused a connection during the check. An empty list means none refused. If `remnants` is `null`, read `remnants_error` to see why `doctor` could not complete the check. The check sends no marks and removes no sockets.

Before choosing a target, run `pw-link -l` and compare the app’s incoming connections with `naberius doctor --target serial:49 --json` (replace `49` with the app’s serial). If you see only a virtual microphone or mixer, check that your app is actually using the input. Wait until you can identify the receiving node and its source.

**1. Start monitoring.** Find your app in the output from `doctor`. Replace `49` with its current node serial and choose a fresh output directory. If `doctor --target` warns that another node shares the serial, use the same application or node name with `diagnose --target`.

```sh
naberius diagnose --target serial:49 --out ./cuts
```

To save up to 15 seconds of history ending at each mark, add `--before 15s --after 0s` to the command above. Monitoring continues after each save. Even with `--after 0s`, wait for `Saved mark` before pressing <kbd>Ctrl</kbd>+<kbd>C</kbd>.

**2. Mark a dropout.** Leave the first terminal running. When you notice a cut, run this in a second terminal from the same directory.

```sh
naberius mark --event dropout
```

If several sessions are running, append `--session ID` using the number printed by `diagnose` in the first terminal.

If you omit `--session`, `naberius mark --event dropout --json` sends a mark when exactly one session is running. With multiple sessions, it lists their IDs in `available_session_ids` and exits with status `4` without sending a mark.

If the audio cuts out again, run the same mark command for each dropout. Even when recording windows overlap, each accepted mark gets its own directory (`./cuts/1`, `./cuts/2`, and so on). Wait for `Saved mark` for each one before stopping the monitor.

To run `report` on another computer, copy `manifest.json` and `events.jsonl` together from the same saved mark directory. Keep both files private. Use the redacted ZIP below when sharing a report.

If `mark` says the mark may have been accepted, check the first terminal for `Saved mark` before retrying. The monitor can save a mark even if the reply never reaches you. Retrying can mark the same dropout twice, each time with a different timestamp.

If `mark` says the monitor could not save an earlier mark, the new mark was rejected (exit status `4`). Check the `diagnose` terminal for the save error and the IDs it did save. Start a new session with a fresh output directory.

With four windows still open, `mark` rejects the next request and exits with status `4`. In JSON output, the `error` field contains `four windows already open`. The request isn't queued. Wait for the next `Saved mark` before marking another dropout. Each new mark uses its own timestamp.

**3. Review the report.** For a single dropout, wait for `Saved mark 1` in the first terminal, then press <kbd>Ctrl</kbd>+<kbd>C</kbd> there. Preview the redacted report before deciding what to share.

```sh
naberius report ./cuts/1 --preview
```

If `report` stops with `JSON parse error`, check the JSON syntax at the indicated line and column. For `Invalid data`, check the field names, types and values. Inspect the original files locally because they can contain private information.

To share it with a developer, export the same redacted files to a new ZIP archive and send it yourself.

```sh
naberius report ./cuts/1 --redact --out diagnostic.zip
```

Choose a new file name with `--out`. Create the destination directory first. `report` leaves existing files untouched.

<details>
<summary><strong>CLI help, tests and a simulated microphone switch</strong></summary>

```sh
cargo run -- --help
cargo test
```

From the repository root, after `cargo build`, you can also test a switch between two virtual inputs on a separate PipeWire server. The script needs Bash, `pipewire`, `pw-cli`, `pw-link`, `pw-dump`, `pw-metadata`, `awk` and `unzip`.

```sh
bash tests/pipewire.sh
```

</details>

## Read the timeline

Inspector saves a window around each mark. If you stop without marking a dropout, it discards the history.
After monitoring starts, `diagnose --json` lists successfully saved marks in `saved_mark_ids` on exit, even after Ctrl+C or a save error. An empty array means nothing was saved. Startup errors omit the field.

If `report` flags an out-of-order event in `events.jsonl`, compare the indicated line with the previous one. The timestamp (`t_ns`) must never decrease. When timestamps match, the sequence number (`seq`) must increase.

If a window contains several marks, `report.md` gives the line number of the mark that sets zero time in `timeline.csv`. The header is line 1. Use the line number even when several marks have the same timestamp.

In `manifest.json`, `requested_ns` and `actual_ns` give the requested and recorded start and end times in nanoseconds relative to the mark. The recorded window can be shorter, but it must include zero and stay within the requested window.

| Up to 30 seconds before | At the mark | Up to 10 seconds after |
| :--- | :---: | :--- |
| Check for a microphone switch or a spike in PC load. | `0 ms` | Look for a lost connection or a recovery. |

These are the default settings. If the default input changed just before a connection dropped, try pinning the input in your app and repeating the call. The timeline can't tell you how long the other person heard silence.

If the saved window starts late or ends early, `report.md` shows the difference from the requested start or end time in milliseconds. For example, if you requested 30 seconds before the mark and saved 28, the window starts 2000 ms later than requested. Gaps within the saved window are reported separately.

When a node or link shows an error, `report.md` gives the line number of the first observed error in `timeline.csv`. An error in a snapshot may have started earlier. When the capture tracks that node or link continuously, the report also gives the line number of its next `active` state or its removal, whichever comes first. An `active` state alone cannot confirm that audio resumed.

If Inspector loses track of the node or link before it records either event, the report points to the first row where tracking breaks. For example, a gap can hide a change in state.

If the window contains no load samples, CPU and memory usage are unknown. If the capture does not identify every sample as PC-wide, the report skips the PC-wide summary.

When this happens, `report.md` points to the first sample in `timeline.csv` that the capture does not identify as PC-wide. You can still check the individual readings there.

When all load samples cover the whole PC, `report.md` shows the highest available CPU and memory readings and the first time each was recorded relative to the mark. Each reported reading includes its line number in `timeline.csv`, so you can distinguish samples with the same timestamp. The report tells you if the peak CPU reading spans the mark. If the peak does not span the mark, the report also gives the average and time range of the first CPU reading that spans it, if any. For each of these readings, the report notes if the measurement began before the saved window. A high reading alone cannot explain a dropout.

When one link removal precedes one addition in the same recording epoch without gaps, the report labels missing endpoints as `unknown`. For example, `A2 to unknown` means the source is A2 and the destination is unknown. A shared source alone cannot establish that the same path reconnected.

In a window without gaps, `report.md` gives the `timeline.csv` line number for a single link addition or removal. If there is one of each, it lists both lines. When the timestamps match, the row order alone cannot tell you which event happened first.

If the window has no gaps and contains multiple link additions or multiple removals, the report points to the addition or removal closest to the mark. For a tie, it uses the first row in timeline order. Use the line number to find the exact event even if the same link alias appears several times.

When the report highlights one addition or removal, it shows the known endpoint aliases and names any missing endpoint. A blank `from` means the source is unknown. A blank `to` means the destination is unknown.

To find the default input update nearest the mark, use the line number in `report.md`. If two updates are equally close, the report points to the first in timeline order. When the update and mark share a timestamp, the report tells you which row comes first in the CSV.

When there are multiple updates, the report counts how many appear before and after the reference mark in `timeline.csv`. It uses row order for matching timestamps and excludes snapshots. These counts describe updates to the default input reference, even if the app kept using the same device.

For a `default` addition, look in `to` for the new input. For a removal, look in `from` for the previous input. If that field is blank on the update nearest the mark, `report.md` says the recording could not identify the node.

In `timeline.csv`, a `default` change shows the previous input in `from` and the new input in `to` when Inspector can identify them. If both columns show the same alias, the update still points to the same node. If several nodes share a name, Inspector leaves that input blank. If the nearest default input update has a blank `from` or `to` on a `change` row, `report.md` identifies the unresolved side and shows any known alias. Check the `link` rows to see whether the app’s connection changed too.

Inspector uses `pw-dump -m -N` to follow the visible path upstream from your target. A node can leave that path and still exist in PipeWire. Driver statistics and ownership of any remaining objects are unknown.

### Check for missing observations

If `gaps` in `manifest.json` differs from the number of `gap` rows in `events.jsonl`, `report` stops and shows both counts. Check that both files are complete and come from the same saved mark.

In `manifest.json`, `gaps` counts the `gap` rows in `timeline.csv`. On each of those rows, read the two columns separately.

- `op` gives the reason. `overflow` means the recorder or the notification queue ran out of room. `lost` means Inspector lost the target or the PipeWire subscription.
- `lost` gives the number of missing events when known. A blank means the count is unknown. For example, if two gap rows show `3` and a blank, `report.md` says at least three events were lost.

`report.md` gives the line number of the gap nearest the mark in `timeline.csv`. The header is line 1. If the gap and the reference mark share a timestamp, the report tells you which row comes first in the file. This order cannot tell you when observations went missing.

When there are several gaps, `report.md` counts the gap rows before and after the reference mark in `timeline.csv`. Rows with the same timestamp are counted in file order. The report also shows the lost event count for the gap row nearest the mark. If two rows are equally close, it uses the first in timeline order. An unknown count on that row stays unknown even if other rows have counts.

An `overflow` row can have a blank `lost` count even if monitoring continued. If Inspector started dropping events before the requested window, it can't tell how many fell inside that window.

If `report.md` suggests a shorter window, adjust the affected side on your next `naberius diagnose` run. For example, with the defaults, try `--before 15s` for overflow before the mark or `--after 5s` for overflow after it. Shorter windows reduce the number of events stored per mark. They won't prevent the notification queue from filling up.

The time on a gap row cannot tell you how long observations were missing or whether audio cut out. If you need to measure the time between link changes, repeat the capture and check that `gaps` is zero.

If Inspector loses the PipeWire subscription or the target, or if the notification queue overflows, monitoring stops. Start a new session to resume.

## Design documents

| Document | What you'll find |
| :--- | :--- |
| [Development proposal](docs/naberius-proposal.md) | Use cases and plans for evaluating the prototype |
| [First release design](docs/design.md) | Procedures, measurements, stored data and open questions |
| [Draft specification](docs/naberius-spec-draft.md) | The broader design, including ideas for future audio routing |
