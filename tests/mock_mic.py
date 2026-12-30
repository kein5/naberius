"""Run only inside the isolated graph created by mock-mic.sh."""

import json
import os
from pathlib import Path
import sys
import time

from real_mic import Run, require


class Mock(Run):
    def record(self, state, detail):
        # Never emit an ASTAROT verification page for a substitute receiver.
        self.log(self.stage, state, detail)
        print(self.stage, state, detail, flush=True)

    def graph(self):
        return json.loads(self.cmd(self.bin, "doctor", "--json"))["result"]

    def node(self, name):
        nodes = json.loads(self.cmd("pw-dump"))
        matches = [n for n in nodes if n["type"].endswith(":Node")
                   and n["info"]["props"].get("node.name") == name]
        require(len(matches) == 1, name)
        return str(matches[0]["id"])

    def snapshot(self):
        graph = self.graph()
        ids = {n["node"]: n["serial"] for n in graph["nodes"]}
        self.receiver = ids["receiver"]
        self.target = f"serial:{self.receiver}"
        report = json.loads(self.cmd(self.bin, "doctor", "--target", self.target, "--json"))["result"]
        require([n["serial"] for n in report["nodes"]] == [ids["receiver"]], "target")
        require(report["default_input"] == "mockmic", "default")
        expected = {"from": ids["mockmic"], "to": ids["receiver"], "state": "active"}
        require(report["links"] == [expected] and expected in graph["links"], "link")
        levels = self.root / "levels"
        start = levels.stat().st_size
        time.sleep(1.5)
        peaks = levels.read_bytes()[start:].splitlines()
        require(peaks and max(map(int, peaks)) > 0, "no new signal")
        return (sorted(self.cmd("pw-link", "-l").splitlines()),
                self.cmd("wpctl", "get-volume", "@DEFAULT_AUDIO_SOURCE@"), ids["receiver"])

    def experiment(self):
        if self.mode == "normal":
            return
        mic = self.node("mockmic")
        if self.mode == "default":
            self.cmd("wpctl", "set-default", self.node("backup"))
            time.sleep(1)
            require(self.graph()["default_input"] == "backup", "switch")
            self.cmd("wpctl", "set-default", mic)
        elif self.mode == "mute":
            self.cmd("wpctl", "set-mute", mic, "1")
            self.cmd("pw-cli", "set-param", mic, "Props", "{ monitorMute: true }")
            time.sleep(2)
            require("[MUTED]" in self.cmd("wpctl", "get-volume", mic), "mute")
            require((self.root / "levels").read_text().splitlines()[-1] == "0", "signal")
            self.cmd("wpctl", "set-mute", mic, "0")
            self.cmd("pw-cli", "set-param", mic, "Props", "{ monitorMute: false }")
        elif self.mode == "unplug":
            self.cmd("pw-cli", "destroy", mic)
            time.sleep(1)
            require(not any(n["node"] == "mockmic" for n in self.graph()["nodes"]), "remove")
            self.cmd("pw-cli", "create-node", "adapter",
                     "{ factory.name=support.null-audio-sink node.name=mockmic "
                     "media.class=Audio/Source/Virtual object.linger=true audio.position=[ MONO ] "
                     "adapter.auto-port-config={ mode=dsp monitor=true position=preserve } }")
            time.sleep(1)
            self.cmd("pw-link", "generator:output_MONO", "mockmic:input_MONO")
        elif self.mode == "reconnect":
            self.cmd("pw-link", "-d", "mockmic:capture_MONO", "receiver:input_MONO")
            time.sleep(1)
            require(not any(link["to"] == self.receiver for link in self.graph()["links"]), "unlink")
            (self.root / "restart").write_text("restart\n")
            time.sleep(2)
            if "generator:output_MONO" not in self.cmd("pw-link", "-l"):
                self.cmd("pw-link", "generator:output_MONO", "mockmic:input_MONO")
        time.sleep(2)


if __name__ == "__main__":
    root = Path(sys.argv[1])
    require(Path(os.environ["PIPEWIRE_RUNTIME_DIR"]) == root / "run" == Path(os.environ["XDG_RUNTIME_DIR"])
            and os.environ["PIPEWIRE_REMOTE"] == "pipewire-0", "runtime")
    run = Mock(root, Path("target/debug/naberius").resolve(), sys.argv[2])
    before = run.snapshot()
    folder = run.monitor(7200 if run.mode == "soak" else None)
    require(not run.socket.exists() and before == run.snapshot(), "restore")
    events = [json.loads(line) for line in (folder / "events.jsonl").read_text().splitlines()]
    if run.mode == "default":
        changes = [e for e in events if e["kind"] == "default" and e["op"] == "change"]
        require(len(changes) >= 2 and changes[0]["from"] == changes[-1]["to"], "default history")
    if run.mode in ("unplug", "reconnect"):
        ops = [e["op"] for e in events if e["kind"] == "link"]
        require("remove" in ops and "add" in ops[ops.index("remove")+1:], "link history")
    preview = run.checked_preview(folder)
    for marker in ("mockmic", "receiver", "generator", str(root)):
        require(marker not in preview, "redaction")
    print("PASS", run.mode)
