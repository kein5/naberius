# Changelog

## 0.1.0

Inspector helps you check what changed on your Linux PC when audio cut out.

The download includes a binary for x86-64 Linux with glibc. Install the PipeWire command-line tools, including `pw-dump`, and run Inspector in the same desktop session as your app. Windows users can build from source to run `report` only.

- Use `doctor` to find your app and compare its incoming links with the default PipeWire input.
- Start `diagnose` and run `mark` when you hear a dropout. By default, each mark saves up to 30 seconds before it and 10 seconds after it. Naberius records events and system load without recording audio.
- Use `report --preview` to inspect a saved mark. Export a redacted ZIP with a timeline, a summary, and a manifest. You can also run `report` on Windows.

Inspector cannot read driver statistics such as XRUN counts or tell you how long a listener heard silence. Bench is unavailable. Its commands are hidden from help and return status `4` for valid requests.
