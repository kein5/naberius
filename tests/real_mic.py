"""Operator kit for docs/checks/inspector-0.1.0.md. Linux, Python 3.11+."""

import argparse
import fcntl
import csv
import hashlib
import io
import json
import os
from pathlib import Path
import re
import signal
import subprocess as sp
import tempfile
import time
import traceback
import zipfile
from datetime import datetime

HEAD = "157b4c579c3f1744e455d1b8f8e6387a56e3cd34"
ARCHIVE = "628144dfd8d69aa9e1ae289e43e9ed22a636ff3de8d50475e05e777c09d17e98"
BINARY = "c91c00e56abdcb4c650a3dde95ca4ae36fa115ace877e690b881fbe60a82fdc1"
APP_VERSION = "0.12.0"
APP_TAG = "v0.12.0"
APP_COMMIT = "06a7fc0dc45f07056988d40b9b49392bb11fcc4d"
APP_URL = f"https://github.com/kein5/astarot/releases/tag/{APP_TAG}"
APP = "785d8f92cb62d23d372dd0025e703468c56d01c21147b9dab026bf83d96c10f0"
STEPS = ["対象と入力", "監視開始", "印と終了", "保存範囲", "匿名化ZIP", "設定と配線"]
ROUNDS = ["normal", "soak", "unplug", "default", "mute", "reconnect", "first"]
OS_HELP = "OSで実マイクを確認できません。マイクの接続を確認してください。"
PW_HELP = "PipeWireに対応する入力がありません。KDEの録音プロファイルを確認してください。"
APP_HELP = "実入力は見えますがASTAROTが受信していません。概要をASTAROTの担当者に渡してください。"
clock = time.monotonic


class Stop(Exception):
    """Only fixed messages and measured numbers may reach the shareable page."""


class Pending(Stop):
    pass


def require(condition, message):
    if not condition:
        raise Stop(message)


def now():
    return datetime.now().astimezone().isoformat(timespec="milliseconds")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


class Run:
    def __init__(self, directory, binary, mode):
        self.root, self.bin, self.mode = directory, binary, mode
        self.started = now()
        self.rows = {}
        self.stage = "事前確認"
        self.warning = ""
        self.serial = None
        self.count = 0
        self.verified = False
        self.device = "未特定"
        self.record("保留", "開始")

    def log(self, *data):
        with (self.root / "journal.jsonl").open("a") as stream:
            print(json.dumps([now(), *data], ensure_ascii=False), file=stream)

    def record(self, state, detail):
        self.log(self.stage, state, detail)
        previous = self.rows.get(self.stage)
        if previous and previous[1].endswith("。監視中") and state != "合格" and not detail.endswith("。監視中"):
            detail = previous[1] + "に停止。" + detail
        self.rows[self.stage] = (state, detail, now())
        normal = self.mode == "normal"
        labels = ["事前確認", *STEPS] if normal else list(self.rows)
        passed = sum(self.rows.get(s, [None])[0] == "合格" for s in STEPS)
        title = f"通常確認 {passed}/6件合格" if normal else f"別ラウンド {self.mode}（通常確認の採点外）"
        lines = [self.warning, f"# ASTAROT 実マイク確認　{title}", self.started,
                 f"機器　{self.device}", f"Naberius 0.1.0　{HEAD}",
                 f"配布物 SHA-256　{ARCHIVE}", f"実行ファイル SHA-256　{BINARY}",
                 f"[ASTAROT {APP_TAG}]({APP_URL})（{APP_COMMIT[:8]}） SHA-256　{APP}",
                 "配布物と両実行ファイルの照合済み" if self.verified else "上記は予定値。照合未完了",
                 "", "項目|判定|実測と理由|日時", "---|---|---|---"]
        for label in labels:
            lines.append("|".join((label, *self.rows.get(label, ("保留", "前段までで停止または実行中", "―")))))
        lines += ["", "別対象の監視確認は採点外。XRUNは判定できません。公開には別途判断が必要です。"]
        tmp = self.root / "page.tmp"
        tmp.write_text(("\n\n".join(lines[:9]) + "\n" + "\n".join(lines[9:]) + "\n").lstrip())
        tmp.replace(self.root / "summary.md")
        print(self.stage, state, detail, flush=True)

    def begin(self, label):
        self.stage = label
        self.record("保留", "実行中。中断時は新しい記録でやり直してください。")

    def ask(self, prompt, choices):
        answer = input(prompt + " > ").strip()
        self.log(prompt, answer)
        if answer not in choices:
            raise Pending("未選択か入力違いです。表示された選択肢で最初からやり直してください。")
        return answer

    def cmd(self, *args, timeout=15):
        self.count += 1
        path = self.root / f"{self.count:03}"
        self.log(path.name, *map(str, args))
        with path.open("wb") as out, path.with_suffix(".err").open("wb") as err:
            result = sp.run(args, stdout=out, stderr=err, timeout=timeout, cwd=self.root)
        self.log(path.name, result.returncode)
        if result.returncode:
            # Only the known command name, not a path or command output.
            raise Stop(f"{'naberius' if args[0] == self.bin else args[0]}が終了値{result.returncode}で停止。記録{path.name}.errを確認してください。")
        return path.read_text()

    def snapshot(self):
        self.cmd("pw-link", "-l")
        self.cmd("wpctl", "inspect", "@DEFAULT_AUDIO_SOURCE@")
        volume = self.cmd("wpctl", "get-volume", "@DEFAULT_AUDIO_SOURCE@")
        return Graph(json.loads(self.cmd("pw-dump")), volume)

    def cards(self):
        pcm = Path("/proc/asound/pcm")
        raw = pcm.read_text() if pcm.exists() else ""
        (self.root / "pcm").write_text(raw)
        cards = sorted({str(int(m)) for m in re.findall(r"^(\d+)-.*capture [1-9]", raw, re.M)})
        return cards

    def identify(self):
        cards = self.cards()
        if not cards:
            raise Pending(OS_HELP)
        print(self.cmd("arecord", "-l"))
        card = self.ask("普段のマイクのカード番号。見当たらなければ n", [*cards, "n"])
        if card == "n":
            raise Pending(OS_HELP)
        self.device = "録音端子（ALSA）"
        graph = Graph(json.loads(self.cmd("pw-dump")), "")
        sources = graph.mics(card)
        if not sources:
            raise Pending(PW_HELP)
        if not graph.default:
            raise Pending("PipeWireに既定入力がありません。KDEの録音設定を確認してください。")
        for key in sources:
            print(key, graph.nodes[key]["node.name"])
        self.mic = int(self.ask("使う実入力の番号", list(map(str, sources))))
        self.name = graph.nodes[self.mic]["node.name"]
        self.device = "USBマイク" if "usb" in self.name.lower() else "実マイク（ALSA）"
        if "[MUTED]" in self.cmd("wpctl", "get-volume", str(self.mic)):
            raise Pending("PipeWireで入力がミュート中です。KDEでミュートの状態を確認してください。")
        if self.mode == "normal":
            self.ask("KDEの既定入力とミュートを確認したら y", ["y"])
        if graph.default != self.name:
            if self.ask("既定と違います。ASTAROTでこの入力を指定済みなら y、違えば n", ["y", "n"]) == "n":
                raise Pending("既定と指定が異なります。ASTAROTの入力指定を確認してください。")
        answer = self.ask(f"配布版{APP_VERSION}で音量確認を開始。受信中は y、DEVICE_NO_MIC は e、その他は n", ["y", "e", "n"])
        if answer == "n":
            raise Pending("音量確認が未完了です。配布版の画面を確認してください。")
        self.before = self.snapshot()
        self.doctor = json.loads(self.cmd(self.bin, "doctor", "--json"))["result"]
        self.before.same_mic(self.mic, self.name)
        self.mic_volume = self.cmd("wpctl", "get-volume", str(self.mic))
        if "[MUTED]" in self.mic_volume or self.before.default != graph.default:
            raise Pending("入力設定が変わりました。KDEの録音設定を確認してください。")
        if answer == "e":
            incoming = sum(link["from"] == self.before.nodes[self.mic]["object.serial"]
                           for link in self.doctor["links"])
            raise Pending(f"画面でDEVICE_NO_MICを確認。選択した入力からのリンクは{incoming}本。" + APP_HELP)
        self.record("合格", "実入力1件を選択。音量確認中。" +
                    ("既定と一致" if graph.default == self.name else "既定と異なる入力を指定"))
        self.begin(STEPS[0])
        self.serial = self.before.target(self.mic)
        self.target = f"serial:{self.serial}"
        result = json.loads(self.cmd(self.bin, "doctor", "--target", self.target, "--json"))["result"]
        src = self.before.nodes[self.mic]["object.serial"]
        for report in (self.doctor, result):
            incoming = [link["from"] for link in report["links"] if link["to"] == self.serial]
            require(incoming and set(incoming) == {src}, "doctorと配線が一致しません。受信先を確認してください。")
        require([n["serial"] for n in result["nodes"]] == [self.serial], "対象が1件に絞れません。入力を確認してください。")
        self.record("合格", f"対象1件、入力{len(incoming)}本、接続元一致")

    def capture(self, number):
        folder = self.root / "cuts" / str(number)
        manifest = json.loads((folder / "manifest.json").read_text())
        require({p.name for p in folder.iterdir()} == {"manifest.json", "events.jsonl"}
                and (folder / "events.jsonl").is_file(), "保存ファイルが不正です。cutsを確認してください。")
        bounds = [-30_000_000_000, 10_000_000_000]
        require(manifest["actual_ns"] == manifest["requested_ns"] == bounds
                and manifest["stop"] == "complete" and manifest["gaps"] == 0
                and manifest["stats_available"] is False, "範囲、完了状態、欠落か統計が基準外です。manifest.jsonを確認してください。")
        return folder

    def checked_preview(self, folder):
        preview = self.cmd(self.bin, "report", folder, "--preview")
        self.cmd(self.bin, "report", folder, "--redact", "--out", "check.zip")
        self.cmd("unzip", "-t", "check.zip")
        names = ["manifest.json", "report.md", "timeline.csv"]
        require(sorted(self.cmd("unzip", "-Z1", "check.zip").splitlines()) == names,
                "ZIPの構成が違います。共有を中止してください。")
        with zipfile.ZipFile(self.root / "check.zip") as archive:
            files = {name: archive.read(name).decode() for name in names}
        expected = "".join(f"--- {name} ---\n{body}\n" for name, body in files.items())
        require(preview.endswith(expected), "プレビューとZIPが違います。共有を中止してください。")
        rows = csv.DictReader(io.StringIO(files["timeline.csv"]))
        require([float(r["t_ms"]) for r in rows if r["kind"] == "mark"] == [0],
                "印の数か時刻が違います。timeline.csvを確認してください。")
        return preview

    def report(self, folder):
        self.begin(STEPS[4])
        print(self.checked_preview(folder))
        require(self.ask("実名、機器名、ホームパス、字幕の露出が0件なら y、あれば n", ["y", "n"]) == "y",
                "露出あり。共有を中止してください。")
        self.record("合格", "ZIP検査エラー0件、3件一致、印1件が0 ms、目視で露出0件")

    def experiment(self):
        """One deliberate change per round. Never restart a desktop service."""
        if self.mode in ("normal", "soak"):
            return
        self.begin("操作")
        if self.mode in ("unplug", "reconnect"):
            action = "マイクを抜き、同じ端子に戻す" if self.mode == "unplug" else "WirePlumberでの再接続を待つ"
            self.warning = "復元未確認。既定入力、ミュート、配線を確認してください。"
            self.record("保留", "再接続待ち")
            answer = self.ask(action + "。再接続後に y、変化が見えなければ n", ["y", "n"])
            changed = self.snapshot()
            if answer == "y" and changed.route(self.serial) == self.before.route(self.serial):
                self.record("合格", "目視で再接続を確認。操作前後の配線は同じ")
            elif changed.route(self.serial) == self.before.route(self.serial):
                self.record("保留", "操作後の配線は同じ。途中の変化は不明")
            else:
                self.record("保留", "配線が変化。復元を確認してください。")
            return

        current = self.snapshot()
        current.same_mic(self.mic, self.name)
        if self.mode == "mute":
            require("[MUTED]" not in self.cmd("wpctl", "get-volume", str(self.mic)),
                    "既にミュート中です。設定を確認してください。")
            apply = ["wpctl", "set-mute", str(self.mic), "1"]
            undo = [*apply[:-1], "0"]
        else:
            choices = {str(i): n["node.name"] for i, n in current.nodes.items()
                       if n.get("media.class") == "Audio/Source" and n["node.name"] != current.default}
            if not choices or not current.default:
                raise Pending("変更先か元の既定がありません。既定変更を見送ってください。")
            print(choices)
            other = choices[self.ask("一時的に使う別の入力番号", choices)]

            def default(name):
                return ["pw-metadata", "0", "default.audio.source", json.dumps({"name": name}), "Spa:String:JSON"]

            apply, undo = default(other), default(current.default)
        label = "マイクを一時的にミュート" if self.mode == "mute" else "既定入力を一時的に変更"
        self.ask(f"通話が終わり、{label}してよければ yes", ["yes"])
        check = self.snapshot()
        check.same_mic(self.mic, self.name)
        if self.mode == "default":
            check.same_mic(next(int(k) for k in choices if choices[k] == other), other)
        if check.default != current.default or self.cmd("wpctl", "get-volume", str(self.mic)) != self.mic_volume:
            raise Pending("入力設定が変わりました。KDEの録音設定を確認してください。")
        self.warning = "復元未確認。録音設定を確認してください。"
        self.log("restore", undo)
        self.record("保留", "変更中")
        try:
            self.cmd(*apply)
            during = self.snapshot()
            observed = ("[MUTED]" in self.cmd("wpctl", "get-volume", str(self.mic))
                        if self.mode == "mute" else during.default == other)
        finally:
            if self.mode == "mute":
                latest = Graph(json.loads(self.cmd("pw-dump")), "")
                latest.same_mic(self.mic, self.name)
                if latest.nodes[self.mic]["object.serial"] != current.nodes[self.mic]["object.serial"]:
                    raise Pending("入力が入れ替わりました。元のマイクのミュートを確認してください。")
            self.cmd(*undo)
            restored = self.snapshot()
            if self.mode == "mute":
                require("[MUTED]" not in self.cmd("wpctl", "get-volume", str(self.mic)),
                        "ミュートを戻せません。録音設定を確認してください。")
            require(restored.default == current.default, "既定を戻せません。録音設定を確認してください。")
            self.warning = ""
        self.record("合格" if observed else "保留", "変化を確認して復元" if observed else "変化は不明。設定は復元")

    def monitor(self, duration=None, lead=60, warmup=35):
        self.begin(STEPS[1])
        self.log("diagnose", self.target, duration, lead, warmup)
        log = self.root / "diagnose.log"
        output = self.root / "diagnose.json"
        start = clock()
        with log.open("w") as err, output.open("w") as out:
            proc = sp.Popen([self.bin, "diagnose", "--target", self.target, "--out", "cuts", "--json"],
                            cwd=self.root, stdout=out, stderr=err, start_new_session=True)

        def alive():
            if proc.poll() is not None:
                raise Stop(f"監視が終了値{proc.returncode}で停止しました。対象を再確認し、新しい記録で始めてください。")

        def until(deadline, line=None):
            while True:
                alive()
                if line and line in log.read_text().splitlines() and clock() <= deadline:
                    return
                remaining = deadline - clock()
                if remaining <= 0:
                    require(not line, "制限時間内に通知がありません。再送せずdiagnose.logを確認してください。")
                    return
                time.sleep(min(0.01 if line else 1, remaining))

        try:
            sid = str(proc.pid)
            until(start + 10, "Ready, session " + sid)
            ready = clock()
            self.socket = Path(os.environ["XDG_RUNTIME_DIR"]) / "naberius" / (sid + ".sock")
            self.record("合格", f"Readyまで{ready-start:.4f}秒")
            if duration:
                print("監視が終わるまで端末を開いたままにしてください。操作は不要です。", flush=True)
            if not duration:
                until(ready + warmup)
                self.experiment()
                self.stage = STEPS[2]
                alive()
            self.begin(STEPS[2])
            times = []
            for number, offset in enumerate([lead, duration - lead] if duration else [warmup], 1):
                until(ready + offset)
                sent = clock()
                reply = self.cmd(self.bin, "mark", "--event", "dropout", "--session", sid)
                require(reply.startswith(f"Accepted mark {number}."), "印の受理が不明です。再送せず記録を確認してください。")
                until(sent + 15, f"Saved mark {number}")
                times.append(f"{sent-ready:.2f}秒に印{number}、保存まで{clock()-sent:.3f}秒")
                self.record("保留", "、".join(times) + "。監視中")
            if duration:
                until(ready + duration)
            alive()
            elapsed = clock() - ready
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
            try:
                proc.wait(timeout=10)
            except sp.TimeoutExpired:
                proc.kill()
                proc.wait()
                raise Stop("監視が終了しません。ソケットを確認してください。")
            self.log("diagnose", proc.returncode, "socket", self.socket.exists() if hasattr(self, "socket") else None)
        ids = list(range(1, len(times) + 1))
        lines = log.read_text().splitlines()
        require(proc.returncode == 130 and json.loads(output.read_text())["saved_mark_ids"] == ids
                and [s for s in lines if s.startswith("Saved mark ")] == [f"Saved mark {i}" for i in ids]
                and sum(s.startswith("Ready, session ") for s in lines) == 1,
                "終了値か保存番号が違います。監視記録を確認してください。")
        self.record("合格", "、".join(times) + f"。監視{elapsed:.2f}秒、停止0回、終了130")
        self.begin(STEPS[3])
        folders = [self.capture(i) for i in ids]
        self.record("合格", f"{len(ids)}件とも要求と実測は前30秒、後10秒。complete、欠落0件、統計なし")
        return folders[0]

    def run(self, archive, app):
        for file, expected in [(archive, ARCHIVE), (self.bin, BINARY), (app, APP)]:
            actual = digest(file)
            self.log(str(file), actual)
            require(actual == expected, "ハッシュが違います。準備時の配布物を指定してください。")
        manifest_path = app.parent / "build-manifest.json"
        require(manifest_path.is_file(), "ASTAROTのbuild-manifest.jsonがありません。展開した配布フォルダーを指定してください。")
        try:
            manifest = json.loads(manifest_path.read_text())
        except json.JSONDecodeError as error:
            raise Stop("ASTAROTのbuild-manifest.jsonを読めません。配布物を展開し直してください。") from error
        self.log(str(manifest_path), manifest.get("version"), manifest.get("commit"), manifest.get("dirty"))
        require(
            manifest.get("version") == APP_VERSION
            and manifest.get("commit") == APP_COMMIT
            and manifest.get("dirty") is False,
            f"ASTAROTの版かコミットが違います。公式 {APP_VERSION} の Linux 版 tar.gz の展開物を指定してください。",
        )
        self.verified = True
        require(self.cmd(self.bin, "--version").strip() == "naberius 0.1.0", "版が違います。配布物を確認してください。")
        for command in ["plasmashell", "pipewire", "wireplumber"]:
            self.cmd(command, "--version")
        if self.mode == "first":
            self.record("合格", "配布物を照合")
            self.begin("初見での操作")
            complete = self.ask("初めて使う人がREADMEだけで印1件の保存からプレビューまで進めたら y、未完了なら n", ["y", "n"])
            advice = self.ask("口頭の助言が0回なら y、あれば n", ["y", "n"])
            target = self.ask("誤った対象への印が0件なら y、あれば n", ["y", "n"])
            detail = ("完了" if complete == "y" else "未完了")
            detail += "、助言" + ("0回" if advice == "y" else "あり")
            detail += "、誤対象" + ("0件" if target == "y" else "あり")
            require(complete == advice == target == "y", detail + "。操作を振り返ってください。")
            self.record("合格", detail)
            return
        self.identify()
        folder = self.monitor(7200 if self.mode == "soak" else None)
        if self.mode == "normal":
            self.report(folder)
        self.begin(STEPS[5])
        after = self.snapshot()
        require(not self.socket.exists(), "ソケットが残っています。監視記録を確認してください。")
        if (after.route(self.serial) != self.before.route(self.serial)
                or after.nodes.get(self.mic, {}).get("node.name") != self.name
                or self.cmd("wpctl", "get-volume", str(self.mic)) != self.mic_volume):
            self.warning = "復元未確認。既定入力、ミュート、配線を確認してください。"
            if self.mode == "normal":
                external = self.ask("外部要因による変化なら y、意図しない変更なら n、不明なら u", ["y", "n", "u"])
                require(external != "n", "意図しない設定か配線の変更があります。録音設定を確認してください。")
            raise Pending("設定か配線に差があります。外部変更の有無を確認してください。")
        if self.mode == "normal":
            self.warning = "復元未確認。KDEの録音設定を確認してください。"
            require(self.ask("KDEでも開始前と既定入力、ミュートが同じなら y、意図しない差があれば n",
                             ["y", "n"]) == "y", "意図しない差があります。KDEの録音設定を確認してください。")
        self.warning = ""
        self.record("合格", "既定、音量、ミュート、対象配線の差0件、残存ソケット0件")
        if "操作" in self.rows and self.rows["操作"][0] == "保留":
            self.stage = "操作"
            raise Pending("変化を確認できません。操作前後の記録を確認してください。")


class Graph:
    def __init__(self, objects, volume):
        self.nodes, self.clients, self.links = {}, {}, set()
        self.default, self.volume = None, volume
        for item in objects:
            kind = item["type"].split(":")[-1]
            info = item.get("info") or {}
            if kind == "Node":
                self.nodes[item["id"]] = info["props"]
            elif kind == "Client":
                self.clients[item["id"]] = info["props"]
            elif kind == "Link":
                self.links.add((info["output-node-id"], info["input-node-id"]))
            elif kind == "Metadata" and item["props"].get("metadata.name") == "default":
                for entry in item.get("metadata", []):
                    if entry["key"] == "default.audio.source":
                        self.default = entry["value"]["name"]

    def mics(self, card):
        return [i for i, n in self.nodes.items() if n.get("media.class") == "Audio/Source"
                and str(n.get("api.alsa.pcm.card", n.get("api.alsa.card", n.get("alsa.card")))) == card
                and str(n.get("node.virtual")).lower() != "true"]

    def same_mic(self, mic, name):
        if self.nodes.get(mic, {}).get("node.name") != name:
            raise Pending("入力が変わりました。マイクを選び直してください。")

    def target(self, mic):
        matches = []
        for i, node in self.nodes.items():
            if (mic, i) not in self.links or node.get("media.class") != "Stream/Input/Audio":
                continue
            client = self.clients.get(node.get("client.id"), {})
            pid = str(client.get("pipewire.sec.pid", client.get("application.process.id")))
            if pid.isdecimal() and digest(Path("/proc") / pid / "exe") == APP:
                matches.append(node["object.serial"])
        if len(matches) != 1:
            raise Pending("配布版の受信先を特定できません。音量確認中の入力経路を確認してください。")
        return matches[0]

    def route(self, serial):
        pairs = sorted((self.nodes[a]["object.serial"], serial) for a, b in self.links
                       if self.nodes[b]["object.serial"] == serial)
        return self.default, self.volume, pairs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=ROUNDS, nargs="?", default="normal")
    for name in ("archive", "binary", "app", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    directory = Path(tempfile.mkdtemp(prefix=args.mode + "-", dir=args.out.resolve()))
    print(directory / "summary.md", flush=True)
    run = Run(directory, args.binary.resolve(), args.mode)
    lock = (args.out / ".lock").open("a")
    try:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise Pending("別の確認が進行中です。先に開いた端末に戻ってください。")
        run.run(args.archive, args.app)
    except (KeyboardInterrupt, EOFError):
        run.record("保留", "中止。設定を確認し、新しい記録で始めてください。")
        return 130
    except Stop as error:
        run.record("保留" if isinstance(error, Pending) else "不合格", str(error))
        return 1
    except sp.TimeoutExpired:
        run.record("不合格", f"記録{run.count:03}で時間切れです。再送せず出力を確認してください。")
        return 1
    except Exception:
        (directory / "error.log").write_text(traceback.format_exc())
        run.record("保留", "実行環境か入力を確認できません。非公開のerror.logを確認してください。")
        return 1
    finally:
        if run.warning:
            print(run.warning)
        lock.close()
    return 0


if __name__ == "__main__":
    def interrupt(*_):
        raise KeyboardInterrupt

    for sig in (signal.SIGHUP, signal.SIGTERM):
        signal.signal(sig, interrupt)
    raise SystemExit(main())
