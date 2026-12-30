"""Run with python3 tests/test_real_mic.py. No desktop services required."""

import contextlib
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import real_mic as kit


FAKE = r'''#!/usr/bin/env python3
import json, os, pathlib, signal, sys, time
p = pathlib.Path
if sys.argv[1] == "diagnose":
    def stop(*_):
        print(json.dumps({"saved_mark_ids": list(range(1, len(list(p("cuts").iterdir())) + 1))}))
        sys.exit(130)
    signal.signal(signal.SIGINT, stop)
    p("cuts").mkdir()
    print("Ready, session", os.getpid(), file=sys.stderr)
    if p("fail").exists():
        sys.exit(4)
    while True:
        if p("mark").exists():
            n = len(list(p("cuts").iterdir())) + 1
            d = p("cuts") / str(n)
            d.mkdir()
            bounds = [-30000000000, 10000000000]
            (d / "events.jsonl").touch()
            (d / "manifest.json").write_text(json.dumps(dict(
                requested_ns=bounds, actual_ns=bounds, gaps=0, stats_available=False, stop="complete")))
            p("mark").unlink()
            print("Saved mark", n, file=sys.stderr)
        time.sleep(.005)
elif sys.argv[1] == "mark":
    n = len(list(p("cuts").iterdir())) + 1
    p("mark").touch()
    print(f"Accepted mark {n}.")
else:
    sys.exit(2)
'''


def objects():
    return [
        dict(type="Node", id=2, info=dict(props={"media.class": "Audio/Source",
             "api.alsa.card": 0, "node.name": "usb_PRIVATE", "object.serial": 42})),
        dict(type="Node", id=3, info=dict(props={"media.class": "Stream/Input/Audio",
             "client.id": 4, "object.serial": 43})),
        dict(type="Client", id=4, info=dict(props={"pipewire.sec.pid": 100})),
        dict(type="Link", info={"output-node-id": 2, "input-node-id": 3}),
        dict(type="Metadata", props={"metadata.name": "default"},
             metadata=[dict(key="default.audio.source", value=dict(name="usb_PRIVATE"))])
    ]


class Kit(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.enterContext(patch.dict(os.environ, XDG_RUNTIME_DIR=tmp.name))
        binary = self.root / "PRIVATE"
        binary.write_text(FAKE)
        binary.chmod(0o700)
        self.run_kit = kit.Run(self.root, binary, "normal")
        self.page = self.root / "summary.md"
        self.run_kit.target = "serial:43"

    def test_soak(self):
        run = self.run_kit
        run.mode = "soak"
        run.monitor(duration=1, lead=.3)
        self.assertIn("2件とも", self.page.read_text())
        self.assertIn("採点外", self.page.read_text())
        self.assertEqual(json.loads((self.root / "diagnose.json").read_text())["saved_mark_ids"], [1, 2])

    def test_early_exit(self):
        (self.root / "fail").touch()
        with self.assertRaises(kit.Stop):
            self.run_kit.monitor(duration=1, lead=.3)
        self.assertNotIn("印と終了|合格", self.page.read_text())
        self.assertTrue((self.root / "diagnose.log").exists())
        self.assertFalse((self.root / "mark").exists())

    def test_failed_command_and_missing_binary(self):
        run = self.run_kit
        before = self.page.read_bytes()
        with self.assertRaisesRegex(kit.Stop, "終了値2"):
            run.cmd(run.bin, "doctor", "--target", "serial:999")
        run.bin.unlink()
        with self.assertRaises(FileNotFoundError):
            run.cmd(run.bin)
        self.assertEqual(before, self.page.read_bytes())
        self.assertTrue((self.root / "001.err").exists())

    def test_bad_manifest(self):
        run = self.run_kit
        folder = run.monitor(warmup=.02)
        (folder / "manifest.json").write_text("{")
        with self.assertRaises(json.JSONDecodeError):
            run.capture(1)
        self.assertTrue((self.root / "diagnose.json").exists())

    def test_ambiguous_or_wrong_executable(self):
        graph = kit.Graph(objects(), "")
        with patch.object(kit, "digest", return_value="other"):
            with self.assertRaises(kit.Pending):
                graph.target(2)
        graph.nodes[5] = graph.nodes[3]
        graph.links.add((2, 5))
        with patch.object(kit, "digest", return_value=kit.APP):
            with self.assertRaises(kit.Pending):
                graph.target(2)

    @contextlib.contextmanager
    def setup_graph(self, graph, answers):
        run = self.run_kit
        doctor = dict(result=dict(nodes=[dict(serial=43)], links=[{"from": 42, "to": 43}]))
        responses = {"pw-dump": json.dumps(graph), run.bin: json.dumps(doctor)}
        with (patch("builtins.input", side_effect=answers),
              patch.object(kit, "digest", return_value=kit.APP),
              patch.object(run, "cards", return_value=["0"]),
              patch.object(run, "cmd", side_effect=lambda cmd, *args: responses.get(cmd, "Volume: 1.00"))):
            yield run

    def test_no_mic(self):
        for graph, answers, reason in [
                ([], ["n"], kit.OS_HELP),
                ([], ["0"], kit.PW_HELP),
                (objects(), ["0", "2", "y", "e"], kit.APP_HELP)]:
            with self.setup_graph(graph, answers) as run, self.assertRaisesRegex(kit.Pending, reason):
                run.identify()
        self.assertNotIn("usb_PRIVATE", self.page.read_text())

    def test_summary_and_preview(self):
        run = self.run_kit
        with self.setup_graph(objects(), ["0", "2", "y", "y"]):
            run.identify()
        folder = run.monitor(warmup=.02)
        files = {"manifest.json": "{}", "report.md": "test", "timeline.csv": "t_ms,kind\n0,mark\n"}
        with zipfile.ZipFile(self.root / "check.zip", "w") as archive:
            for name, body in files.items():
                archive.writestr(name, body)
        preview = "".join(f"--- {name} ---\n{body}\n" for name, body in files.items())
        with patch.object(run, "cmd", side_effect=[preview, "", "", "\n".join(files)]), patch("builtins.input", return_value="y"):
            run.report(folder)
        run.begin(kit.STEPS[5])
        run.record("不合格", "差あり")
        self.assertIn("5/6件合格", self.page.read_text())
        run.record("合格", "差なし")
        self.assertIn("6/6件合格", self.page.read_text())
        self.assertNotIn("PRIVATE", self.page.read_text())

    def test_restore_after_error(self):
        run = self.run_kit
        run.mode, run.mic, run.name, run.mic_volume = "mute", 2, "usb_PRIVATE", "1"
        graph = kit.Graph(objects(), "")
        changes = []

        def command(*args):
            if args[0] == "pw-dump":
                return json.dumps(objects())
            if args[1] == "set-mute":
                changes.append(args[-1])
            return "1"

        with patch.object(run, "snapshot", side_effect=[graph, graph, kit.Stop("error"), graph]), \
                patch.object(run, "cmd", side_effect=command), patch("builtins.input", return_value="yes"):
            with self.assertRaises(kit.Stop):
                run.experiment()
        self.assertEqual(changes, ["1", "0"])
        self.assertFalse(run.warning)

    def test_failed_restore_visible_first(self):
        run = self.run_kit
        run.mode, run.mic, run.name, run.mic_volume = "mute", 2, "usb_PRIVATE", "1"
        graph = kit.Graph(objects(), "")

        def command(*args):
            if args[0] == "pw-dump":
                return json.dumps(objects())
            if args[1] == "set-mute" and args[-1] == "0":
                raise kit.Stop("restore failed")
            return "1"

        with (patch.object(run, "snapshot", return_value=graph),
              patch.object(run, "cmd", side_effect=command), patch("builtins.input", return_value="yes")):
            with self.assertRaises(kit.Stop):
                run.experiment()
        self.assertTrue(self.page.read_text().startswith("復元未確認"))

    def test_default_round_trip(self):
        run = self.run_kit
        run.mode, run.mic, run.name, run.mic_volume = "default", 2, "usb_PRIVATE", "1"
        graph = kit.Graph(objects(), "")
        graph.nodes[6] = {"media.class": "Audio/Source", "node.name": "other_PRIVATE"}
        changed = kit.Graph(objects(), "")
        changed.default = "other_PRIVATE"
        changes = []

        def command(*args):
            if args[0] == "pw-metadata":
                changes.append(json.loads(args[3])["name"])
            return "1"

        with (patch.object(run, "snapshot", side_effect=[graph, graph, changed, graph]),
              patch.object(run, "cmd", side_effect=command), patch("builtins.input", side_effect=["6", "yes"])):
            run.experiment()
        self.assertEqual(changes, ["other_PRIVATE", "usb_PRIVATE"])
        self.assertFalse(run.warning)
        self.assertNotIn("PRIVATE", self.page.read_text())

    def test_mute_and_default_preflight(self):
        graph = objects()
        graph[-1]["metadata"][0]["value"]["name"] = "other"
        with self.setup_graph(graph, ["0", "2", "y", "n"]) as run, self.assertRaisesRegex(kit.Pending, "既定"):
            run.identify()
        with self.setup_graph(objects(), ["0", "2"]) as run, self.assertRaisesRegex(kit.Pending, "ミュート"):
            run.cmd.side_effect = ["cards", json.dumps(objects()), "Volume: 1.00 [MUTED]"]
            run.identify()

    def test_empty_choice(self):
        with self.setup_graph([], [""]) as run, self.assertRaises(kit.Pending):
            run.identify()
        self.assertFalse((self.root / "diagnose.log").exists())

    def test_release_target_metadata_and_manifest_checks(self):
        summary = self.page.read_text()
        self.assertIn("ASTAROT v0.12.0", summary)
        self.assertIn("06a7fc0d", summary)
        self.assertNotIn("0.10.0-beta.1", summary)

        app_dir = self.root / "ASTAROT"
        app_dir.mkdir()
        app = app_dir / "astarot"
        app.write_bytes(b"app")
        archive = self.root / "archive.tar.gz"
        archive.write_bytes(b"archive")
        manifest = app_dir / "build-manifest.json"
        digests = {archive: kit.ARCHIVE, self.run_kit.bin: kit.BINARY, app: kit.APP}

        with patch.object(kit, "digest", side_effect=lambda p: digests[p]):
            with self.assertRaisesRegex(kit.Stop, "build-manifest.jsonがありません"):
                self.run_kit.run(archive, app)

        manifest.write_text("{")
        with patch.object(kit, "digest", side_effect=lambda p: digests[p]):
            with self.assertRaisesRegex(kit.Stop, "読めません"):
                self.run_kit.run(archive, app)

        manifest.write_text(json.dumps({"version": "0.10.0-beta.1", "commit": kit.APP_COMMIT, "dirty": False}))
        with patch.object(kit, "digest", side_effect=lambda p: digests[p]):
            with self.assertRaisesRegex(kit.Stop, "版かコミット"):
                self.run_kit.run(archive, app)

        manifest.write_text(json.dumps({"version": kit.APP_VERSION, "commit": kit.APP_COMMIT, "dirty": False}))
        run = kit.Run(self.root, self.run_kit.bin, "first")
        digests[run.bin] = kit.BINARY
        with (patch.object(kit, "digest", side_effect=lambda p: digests[p]),
              patch.object(run, "cmd", side_effect=["naberius 0.1.0", "1", "2", "3"]),
              patch("builtins.input", side_effect=["y", "y", "y"])):
            run.run(archive, app)
        self.assertTrue(run.verified)
        self.assertIn("配布物と両実行ファイルの照合済み", self.page.read_text())


if __name__ == "__main__":
    unittest.main()
