# 仮想マイクで Naberius の監視と保存を確認する

Linux 版 ASTAROT 0.10.0-beta.1（`626b2cdd`）では、マイクを選べても音量チェックで `DEVICE_NO_MIC` が出ます。録音開始時に `Target::Device` を渡すと、Linux のマイク分岐が `AsrCaptureWindowsOnly` を返すためです。仮想マイクを選ぶだけでも同じ分岐を通ります。

そこで、発声を強弱のあるテスト信号に、受信側を `pw-record` に置き換えます。Naberius は実際の PipeWire の接続を監視します。[配布版と実機の確認](inspector-0.1.0.md)とは結果を分けてください。実機の音質、ASTAROT のメーター、USB の再認識、KDE の表示、初めて使う人の操作は判定できません。

## 実行方法

Linux で Rust、Python 3.11 以降、PipeWire のコマンド群、WirePlumber（policy プロファイル対応）、dbus-run-session、Xvfb、xdpyinfo、jq、unzip を用意します。リポジトリのルートで実行してください。出力先には短いパスを使います。既存のディレクトリを指定すると停止します。

```bash
cargo build --locked
out=$(mktemp -d)
for mode in normal unplug default mute reconnect soak; do
  bash tests/mock-mic.sh "$mode" "$out/$mode" || break
done
```

各回で専用のホームを用意し、Xvfb、D-Bus、PipeWire を起動します。WirePlumber は実機を列挙しません。テスト信号を仮想入力につなぎ、受信した音声のピーク値だけを `levels` に残します。発声や USB 操作は不要です。

|引数|確認すること|
|---|---|
|normal|受信先を serial で1件に絞り、開始35秒後に印を送る。|
|unplug|仮想入力を削除して同名で作り直す。元の受信先に信号が戻る。|
|default|既定入力を予備に切り替え、変更を確認して元に戻す。|
|mute|ミュート設定と仮想入力のモニターを切り替え、無音と復帰を確認する。|
|reconnect|受信リンクを外し、専用の WirePlumber だけを再起動する。信号源をつなぎ直し、受信リンクが自動で戻ったことを確認する。|
|soak|2時間監視し、開始60秒後と終了60秒前に印を送る。|

## 結果の読み方

各回の最後に `PASS` と引数が出れば合格です。監視開始まで10秒以内、印ごとの保存まで15秒以内、保存範囲は前30秒と後10秒、欠落は0件です。監視を止めた後に既定入力、音量、ミュート、配線と受信先を照合し、ソケットが残っていないことを確認します。

1件目の ZIP は3ファイルをプレビューと照合し、印が0 ms に1件あることと仮想機器名などの露出を調べます。実名や字幕を含むデータの目視確認と XRUN の判定はできません。失敗時は各回の `journal.jsonl` と `diagnose.log` を手元で確認し、新しい出力先でやり直してください。生の記録や ZIP は共有しないでください。
