# Naberius — 音声ルーティング・リアルタイム性能評価基盤 仕様書草案

> 2026-12-13 改訂。旧称 AudioBridge を Naberius に統一し、ライセンスを MIT に決定。作業番号は S- 系に整理。広い構想を残した資料。常用ルーティング、録音、回帰判定なども含む。初版の範囲・操作・保存規則は[具体設計書](design.md)を優先する。

- 文書種別: RFC / 設計草案
- 版: 0.1
- 作成日: 2026-12-12
- 状態: Proposed（未実装・未検証）
- 対象: Linux / Windows（Linux 優先）、将来的に macOS
- 正式名: Naberius / Naberius Bench
- ライセンス: MIT（ドライバー・依存物は別途精査）

## 1. 概要

Naberius は、OS上の物理・仮想オーディオデバイス、アプリケーション、DSP、外部AI処理を接続するローカルファーストのオーディオルーティング基盤である。

本草案では、従来の Naberius 構想に **Naberius Bench** をオプションモジュールとして追加する。以前の SpeechBench / RTBench 構想を独立した音声ベンチマークアプリとして開発するのではなく、Naberius の仮想デバイス、信号生成、グラフ、キャプチャ、クロック管理を再利用する。

> コンセプト: オーディオパッチベイ + オシロスコープ + リアルタイム音声アプリケーションの性能試験基盤。

ASTAROTへの必須依存も想定しない。

## 2. 背景・課題

- VRChat、OBS、Discord、ゲーム、DAW、音声AIを同時利用すると、入出力デバイスやルーティングの設定が複雑化する。
- 音声認識、翻訳、合成、音声変換が別々のプロセスで動作すると、遅延や音切れの発生箇所が特定しづらい。
- モデル単体の速度や精度では、デスクトップアプリのバッファリング、VAD、IPC、OSの音声経路、OSC送信まで含むユーザー体験を評価できない。
- アプリごとに仮想マイクやテスト音声の注入、記録、比較スクリプトを実装するのは非効率である。
- GPUをゲームとAIで共有する環境では、単独実行の測定結果だけでは実運用の品質を判断できない。

ASTAROT が公開している字幕遅延比較（[Issue #558](https://github.com/kein5/astarot/issues/558)）は初期ユースケースとする。ただし、既存の測定コードや機材構成の再利用可否は実装前に確認する。

## 3. 目的・非目的

### 3.1 目的

1. 物理・仮想オーディオデバイスをグラフとして構成し、GUIとCLIから操作できる。
2. ASTAROT等の外部アプリケーションを、専用プラグインがなくても可能な範囲で接続・測定できる。
3. 同一の入力信号、測定境界、実行条件に基づく再現性のあるベンチマークを提供する。
4. レイテンシ、精度、音質、リソース消費、安定性を評価し、性能回帰を検出できる。
5. 通常のルーティング利用にベンチマーク依存物・測定負荷を持ち込まない。

### 3.2 非目的

- ASR、TTS、RVC、翻訳、OCRの推論エンジンそのものを新規開発すること。
- PipeWireやWindows Audio Engineを置き換えること。
- 全OS・全アプリで無条件に仮想デバイスやプロセス単位の音声を制御すること。
- モデルの研究ベンチマークやクラウド音声エージェント評価をすべて置き換えること。
- 初期版で独自のWindowsカーネルドライバー、ネットワーク音声伝送、VST3/CLAPホスト、OCR用画面生成、GPU負荷生成をすべて提供すること。
- ハードウェア条件の異なる結果を単一スコアで無条件に順位付けすること。

## 4. 対象ユーザー

| ユーザー | 主な利用目的 |
|---|---|
| VR・ゲーム利用者 | マイク・AI音声・ゲーム音声のルーティング、遅延確認 |
| 配信者 | OBS、Discord、TTSの独立ミックス、音量監視 |
| 音声AIアプリ開発者 | E2Eテスト、レイテンシ・精度測定、性能回帰検出 |
| OSS開発者 | 再現可能な障害報告、共通試験シナリオの共有 |
| 音声エンジン開発者 | 入出力境界の比較、バッファやサンプルレートの影響評価 |

## 5. 機能構成

| モジュール | 機能 | 優先度 |
|---|---|---|
| Audio Core | デバイス列挙、PCM転送、クロック、バッファ管理 | P0 |
| Graph | ノード・ポート・接続管理、ルーティング、ゲイン、ミュート | P0 |
| Virtual Devices | 仮想マイク・仮想出力、モニター | P0（Linux） |
| Signal Lab | WAV再生、無音・トーン・テスト信号、キャプチャ | P0 |
| Bench Runner | 試験実行、反復、タイムアウト、状態管理 | P0 |
| OSC Observer | OSC受信、字幕イベント収集 | P0 |
| Bench Metrics | 遅延統計、失敗率、CER/WER、基礎的なリソース測定 | P0/P1 |
| Report | JSON/CSV、比較、HTML、回帰判定 | P0/P1 |
| Studio GUI | グラフ編集、レベルメーター、試験操作 | P1 |
| DSP Plugins | EQ、ノイズゲート、外部DSP、AIアダプター | P1/P2 |
| Advanced Bench | 長時間試験、負荷競合、RVC音質、OCR、内部トレース | P2 |
| Remote Audio | LAN経由の音声ルーティング、遠隔測定 | P3 |

P0 は Linux MVP、P1 は初期拡張、P2/P3 は後続フェーズを示す。音声ルーター全体の完成を待たず、P0の機能だけでベンチマークを成立させる。

## 6. アーキテクチャ

```mermaid
flowchart TB
    UI[Studio GUI] --> API[Local Control API]
    CLI[CLI] --> API
    API --> CTRL[Graph / Device Controller]
    API --> BENCH[Optional Bench Runner]
    BENCH --> CTRL
    BENCH --> EVAL[Metrics / Report Worker]
    CTRL --> RT[Realtime Audio Graph]
    OS[PipeWire / WASAPI] <--> RT
    RT <--> IO[Virtual Endpoints / Physical Devices]
    IO <--> APP[ASTAROT / VRCT / OBS / Other Apps]
    BENCH --> OBS[OSC / Audio / Optional API Observers]
    APP --> OBS
    OBS --> EVAL
    RT -. Bounded queue .-> EVAL
    EVAL --> STORE[Run Artifacts]
```

### 6.1 データプレーンとコントロールプレーン

- リアルタイム音声スレッド: PCM転送、軽量DSP、フレームカウンタ、タイムスタンプ収集のみ。
- 制御スレッド: グラフの検証・変更、デバイス制御、セッション管理。
- 評価ワーカー: WAVの読み書き、波形比較、文字列評価、統計、レポート生成、リソース計測。
- 制御APIの停止や評価ワーカーの遅延によって通常音声処理が停止しない設計とする。
- リアルタイム経路でディスクI/O、ネットワーク待機、動的メモリ確保、ブロッキングロック、推論呼び出しを行わない。バッファとキューは事前確保し、溢れは計数する。
- グラフ変更は事前検証後に安全な境界で適用する。バックエンドで原子的な更新が不可能な場合は中間状態と復旧処理を明示する。

### 6.2 実装単位（Rust workspace案）

```text
naberius/
  crates/
    naberius-core/             # PCM、クロック、ポート、エラー型
    naberius-graph/            # グラフ検証、制御、セッション
    naberius-backend-pipewire/ # Linux
    naberius-backend-wasapi/   # Windows（後続）
    naberius-signal/           # テスト信号、PCMキャプチャ
    naberius-observers/        # OSC、音声、optional API
    naberius-bench/            # ランナー、シナリオ、比較
    naberius-metrics/          # 遅延、精度、統計
    naberius-report/           # JSON/CSV/HTML
    naberius-daemon/           # ユーザーセッション内サービス
    naberius-cli/              # naberius コマンド
    naberius-studio/           # GUI（後続）
  scenarios/             # ライセンス確認済み試験定義
  adapters/              # アプリ別の設定・入出力アダプター
  docs/
  tests/
```

ベンチマーク機能は Cargo feature や別バイナリパッケージで除外可能にする。GUIは安定性・配布・アクセシビリティを検証して選定し、特定GUIフレームワークを必須としない。

## 7. オーディオルーティング仕様

### 7.1 ノード

| 種類 | 説明 |
|---|---|
| PhysicalSource / PhysicalSink | 物理マイク・スピーカー |
| VirtualSource / VirtualSink | OSに公開する仮想入出力 |
| AppStream | アプリの音声ストリーム（OSの制約内） |
| Mixer / Splitter | ミックス・分岐 |
| Gain / Mute / Meter | 音量調整・監視 |
| Resampler | サンプルレート変換 |
| SignalSource | WAV・トーン・無音・校正信号 |
| CaptureTap | 音声の非侵襲的な観測点（バッファ経由） |
| ExternalProcessor | 外部AI/DSPへの接続（後続） |

各ポートは方向、チャンネル数、サンプルレート、PCMフォーマット、クロック領域、所有セッションを持つ。互換性のない接続は拒否するか、明示的な変換ノードを追加する。未定義の循環経路は拒否する。意図的なフィードバックは遅延・ゲイン制限を備えた専用機能として後日検討する。

### 7.2 音声形式とバッファ

- 内部処理の初期候補: f32 PCM、48 kHz、mono/stereo。実際のデバイス形式はネゴシエーションする。
- 16/24/32-bit PCM等の境界変換を明示する。ベンチマークで使ったリサンプラーと設定は記録する。
- 初期量子の候補: 128/256/512 frames。OSやデバイスが許容する値を用い、実際の値を結果に保存する。
- 48 kHz / 256 framesの1バッファ相当時間は約5.33 ms。これはE2E遅延の保証ではない。
- アンダーラン/オーバーラン時は欠損フレーム数を記録し、必要に応じて無音を補う。測定結果では欠損を隠さない。
- 異なるクロック領域ではドリフトを観測し、必要に応じて適応リサンプリングを行う。

### 7.3 OS別方針

| OS | 基盤 | 方針 |
|---|---|---|
| Linux | PipeWire / WirePlumber | ユーザーセッション内で仮想source/sink、グラフ接続、モニターを構築。PulseAudio互換アプリも対象に検証 |
| Windows | WASAPI shared mode / Core Audio | 音声キャプチャ・再生・ループバック。仮想マイクは利用者が導入した互換仮想デバイスをまず利用 |
| macOS | Core Audio | 後続。仮想デバイス・権限・署名の方式を別途検証 |

WindowsのWASAPIループバックは再生音の取得であり、仮想マイクを作るAPIではない。仮想デバイスを自前提供する場合はドライバー開発、署名、配布、アンインストール、更新互換性を別RFCとして扱う。Linuxでも利用者のセッションマネージャー設定によって接続制御に制約がある。

## 8. Naberius Bench の設計

### 8.1 測定モード

| モード | 入出力境界 | 用途 |
|---|---|---|
| Black-box | OS仮想音声・OSC等の外部観測 | アプリ改修なしでの比較。MVPの中心 |
| Gray-box | 外部APIや公開イベント | 字幕確定等の意味的境界を明確化 |
| White-box | 任意の計装イベント、OpenTelemetry等 | 内部ボトルネックの分析。後続 |

異なるモードで取得した遅延は同じ指標名に見えても測定境界が異なり得る。結果には mode、input_boundary、output_boundary を必須記録する。

### 8.2 ASTAROT字幕試験の基本フロー

```mermaid
sequenceDiagram
    participant R as Bench Runner
    participant A as Naberius
    participant T as Target App
    participant O as OSC Observer
    R->>A: テスト専用グラフ作成・校正
    R->>O: 専用ポートで受信開始
    R->>A: WAVを実時間で再生
    A->>T: 仮想マイクへPCM供給
    A-->>R: 入力境界のフレーム時刻
    T->>O: 字幕OSCメッセージ
    O-->>R: 受信時刻・テキスト
    R->>R: 対応付け・遅延・精度評価
    R->>A: 試験グラフ破棄・元の状態へ復旧
```

対象アプリ側で仮想マイクとOSC送信先を設定できることが前提。OSC受信ポートは試験専用とし、実際のVRChatへのチャット送信は行わない。アプリが送信先を固定して変更できない場合は安全な専用環境でのみ測定する。標準構成での対応は保証しない。

### 8.3 試験セッション

状態遷移: `created -> preflight -> preparing -> calibrating -> warmup -> running -> finalizing -> restoring -> completed`。

失敗・取消・割り込み時は `restoring` を試行後、`failed` / `cancelled` とする。復旧失敗は別フラグで記録し、次回起動時に所有IDで孤立したノードを検出する。

- 実行前に対象プロセス、出力先、必要デバイス、ファイルハッシュ、空き容量、機能対応を確認。
- ベンチマーク専用グラフを分離し、通常の既定デバイスと既存リンクを原則変更しない。
- 対象アプリが稼働している場合はウォームアップを行う。cold start は別シナリオとして扱う。
- 1サンプルずつ実時間再生し、前回応答が確定・タイムアウトした後に次を開始する。
- 入出力の対応が不確実な試行は ambiguous とし、数値の捏造や自動補完を行わない。
- タイムアウト、未応答、切断、XRUN、想定外出力を分類する。
- 例外時もメタデータと取得済み試行を保存する。

## 9. シナリオ定義

YAMLを宣言的な公開仕様の候補とする。任意シェル実行やURLからの自動コード実行はMVPに含めない。

```yaml
schema_version: 1
id: caption-latency-ja
mode: black_box
fixture:
  manifest: ./fixtures/ja-speech.jsonl
  playback: realtime
  sample_rate_hz: 48000
  channels: 1
  pre_silence_ms: 500
  post_silence_ms: 1500
input:
  type: virtual_microphone
  name: Naberius Bench Mic
output:
  type: osc
  bind: 127.0.0.1
  port: 19001
  address: /chatbox/input
  text_argument: 0
  completion: first_matching_message
run:
  warmup_samples: 3
  repetitions: 3
  timeout_ms: 15000
  seed: 42
  inter_trial_ms: 1000
metrics:
  - caption_delivery_latency_ms
  - cer
  - success_rate
  - cpu_usage
  - rss_bytes
report:
  retain_audio: false
  retain_transcripts: false
  formats: [json, csv]
```

`completion` は観測可能な条件を明記する。OSCの最初の字幕メッセージを最終認識結果とみなさない。翻訳字幕を計測する場合は出力言語・参照訳・確定条件を指定する。ログには参照テキストも含み得るため、保持設定とレポートの公開可否を分離する。

フィクスチャ・マニフェスト例（JSONLの1行）:

```json
{"id":"ja-0001","path":"audio/ja-0001.wav","sha256":"<64 hex chars>","speech_end_sample":92340,"reference":"こんにちは。今日はいい天気です。","license":"<SPDX or documented terms>"}
```

サンプル境界の基準は元WAVのサンプル位置とする。再サンプリング後の対応と変換誤差を記録する。無音末尾を発話終了と誤認しないため、発話終了位置はアノテーションを優先し、VAD推定は別モードにする。

## 10. 指標と測定境界

### 10.1 遅延

同一ホストの単調増加時計に統一した時刻を使用し、UTC時刻は実行記録のみに使用する。音声フレーム位置とOSオーディオクロックの対応関係を校正する。単にWAV再生APIを呼んだ時刻を実際の入力時刻として扱わない。

| 指標 | 定義 |
|---|---|
| Caption delivery latency | 最初の該当字幕OSC受信時刻 − 仮想マイク境界での発話終了時刻 |
| TTFS | 最終認識結果が観測できる時刻 − 発話終了時刻。確定イベントがない場合はN/A |
| Speech-to-speech onset | 応答音声開始フレーム時刻 − 入力発話終了時刻 |
| TTS first audio | 最初の有効音声出力時刻 − 観測可能な合成要求時刻 |
| RVC delay | 入力と変換音声の対応する特徴点間の時間差。信号変化が大きく対応不能ならN/A |
| Audio roundtrip | 校正用信号の入力から出力観測までの遅延 |
| RTF | 処理経過時間 / 音声長。オフライン処理等、意味のあるモードに限定 |
| Jitter | レイテンシ分布・変動（定義を併記） |

音声開始判定はエネルギー閾値やVAD等を設定可能とし、閾値・ヒステリシス・持続時間を保存する。RVCには相互相関だけでなく包絡・特徴量・手動確認も検討し、信頼度を報告する。

### 10.2 校正・不確かさ

- 試験前後に既知の信号を専用ループバック経路へ入力し、基準遅延と変動を求める。
- 基準経路は対象アプリの経路と同一ではないため、デフォルトでは結果から自動減算しない。生値・校正値・補正方法を分けて報告する。
- クロック分解能、グラフ量子、タイムスタンプ取得位置、バッファ状態、欠損、観測方式を記録する。
- 実入力時刻が特定できないバックエンドは近似測定とラベル付けし、精密モードと混在させない。
- 異なるマシン間の一方向遅延はクロック同期と誤差評価が確立するまで対象外とする。

### 10.3 精度・音質

- CER = (置換 + 削除 + 挿入) / 参照文字数。日本語を含む言語で利用。正規化・Unicode処理の版を記録する。
- WER = (置換 + 削除 + 挿入) / 参照単語数。トークナイザーを固定する。
- 参照長0は別扱いとし、無音時の誤検出を専用指標で測る。CER/WERは1を超え得る。
- 翻訳品質は参照訳による chrF、COMET等を後続で検討。モデルや指標の版、言語、参照訳を固定する。
- TTS/RVCはクリッピング、無音、ドロップ、音量、明瞭性、話者類似度等を用途に応じて追加する。客観指標を人間の主観評価と同一視しない。
- LLM-as-judgeは任意の追加評価とし、外部送信への同意・評価モデルの固定・再現性の注意が必要。MVPでは不要。

### 10.4 リソース・安定性

CPU、RSS、プロセスツリー、GPU使用率、VRAM、温度、フレームタイム、XRUN、応答失敗率を段階的に対応する。CPUはコア換算か全体比かを明示。RSSの単純和は共有ページの二重計上を含むため計測方式を記録する。GPUのプロセス別値が取得できない場合は全体値と区別する。非対応値は null / unavailable とし、0に置換しない。

### 10.5 統計・比較

- 成功サンプルのp50/p95/p99、平均、最大、試行数を出力し、全試行数・失敗数・タイムアウト数を併記する。
- 分位点の算出方式を固定する。少数標本のp99は参考値と明記する。
- アプリ間比較では同一フィクスチャ、サンプルレート、モデル・言語条件、ハードウェア、負荷条件を可能な範囲で統一し、統一不能な項目も記録する。
- 複数回の比較は順序のランダム化または交互実行を検討し、熱・キャッシュ・バックグラウンド負荷の偏りを抑える。
- 速度向上と失敗率上昇を別々に判定する。成功試行のみの速度で優劣を断定しない。

## 11. ベンチマークスイート

| Suite | 対象 | 初期対応 |
|---|---|---|
| loopback | ルーティングの遅延、ドロップ、音声形式 | MVP |
| caption | 音声→OSC字幕、CER、失敗率 | MVP |
| audio-output | テスト音声→出力音声、開始遅延、欠損 | 次段階 |
| translation | 翻訳字幕・音声の遅延と精度 | 次段階 |
| tts | 合成開始遅延、RTF、音声欠損 | 次段階 |
| rvc | ライブ音声変換の遅延・音質 | 次段階 |
| conversation | 発話応答、割り込み、エコー | 後続 |
| contention | GPU/CPU負荷下での性能低下 | 後続 |
| gaming-impact | ゲームのFPS・フレームタイムへの影響 | 後続 |
| soak | 連続稼働時のメモリ増加・切断 | 後続 |
| recovery | デバイス切断、プロセス終了からの復旧 | 後続 |
| ocr | 画面テストフィクスチャ→文字出力 | 後続、別I/Oアダプター |

負荷試験は外部ツールの実行・状態取得をアダプターで実装する。VRChatを自動操作したり、オンラインサービスにテストデータを無断送信したりすることは要件に含まない。

## 12. CLI仕様（案）

```bash
# デバイス、グラフ、診断
naberius devices list
naberius graph show
naberius graph apply ./routing.yaml
naberius doctor

# ルーティングの作成・確認
naberius virtual create mic --name "AI Mic"
naberius signal play ./sample.wav --to "AI Mic"
naberius capture --from "AI Output" --duration 10s --out capture.wav

# ベンチマーク
naberius bench preflight ./caption.yaml --target astarot
naberius bench calibrate --backend pipewire
naberius bench run ./caption.yaml --target astarot --out ./runs/astarot
naberius bench run ./caption.yaml --target vrct --out ./runs/vrct
naberius bench compare ./runs/astarot ./runs/vrct
naberius bench report ./runs/astarot --format html --out report.html
naberius bench regression --baseline ./runs/baseline --current ./runs/current --policy ./policy.yaml
naberius bench cancel <run-id>
```

名称は人間向け表示名と機械向け安定IDを区別する。名前の重複は自動解決せずID指定を求める。`--json`による機械可読出力を提供する。終了コード案: 0 成功、1 実行エラー、2 入力不正、3 性能回帰、4 前提不成立・測定不能、130 割り込み。回帰判定不能を成功として扱わない。

## 13. ローカルAPI・アダプター

- Linux: Unix domain socket（ユーザー専用権限）。Windows: ユーザー単位の名前付きパイプを候補とする。
- ローカルTCPは明示的なオプションとし、ループバック・認証・Origin対策を実装するまで公開しない。
- 制御APIの要求・応答はバージョン付きJSON等で定義する。PCMのリアルタイム転送は別経路とする。
- 制御命令例: `devices.list`, `graph.validate`, `graph.apply`, `bench.preflight`, `bench.start`, `bench.status`, `bench.cancel`, `bench.results`。
- イベント例: `device.changed`, `audio.xrun`, `bench.trial.finished`, `bench.run.finished`。
- アプリ別アダプターは起動・事前設定・観測境界・能力宣言を担当する。設定自動変更には個別同意と復元処理を要求する。
- 任意コードのプラグイン実行は信頼済み拡張に限定し、宣言的な試験定義と分離する。第三者アダプターはコアとは別プロセスを優先する。

## 14. 結果形式とレポート

```text
runs/<run-id>/
  manifest.json    # OS、ハードウェア、アプリ版、シナリオhash、境界
  calibration.json # 校正結果、測定方式、量子、クロック
  trials.jsonl     # 試行単位のイベント・測定結果
  summary.json     # 集計・失敗率・比較可能性
  metrics.csv      # 時系列のリソース測定（対応時）
  report.html      # 任意生成
  logs/            # 秘密情報・生テキストを既定で除外
  audio/           # 明示的な保持設定がある場合のみ
```

試行の例（値は説明用の架空データ）:

```json
{
  "schema_version": 1,
  "trial_id": "ja-0001-r1",
  "status": "ok",
  "input_boundary": "virtual_source_frame",
  "output_boundary": "osc_receive",
  "caption_delivery_latency_ms": 612.4,
  "cer": 0.0,
  "xrun_count": 0,
  "timing_quality": "calibrated",
  "transcript": null
}
```

HTMLレポートは分位点・ヒストグラム・試行別散布図・リソース時系列・失敗分類・測定条件を表示する。外部CDNを必須とせず、オフラインで閲覧可能にする。レポートに含める文字列は適切にエスケープする。

## 15. GUI構想（後続）

- Patchbay: ノード・ポート接続、デバイス変更、ミュート、ゲイン。
- Monitor: レベルメーター、波形、バッファ、XRUN、遅延状態。
- Signal Lab: テスト音源、レベル設定、再生・キャプチャ、校正。
- Bench: シナリオ選択、対象アプリ、条件設定、進捗、キャンセル。
- Results: 以前の実行との比較、p50/p95、精度、失敗率、グラフ、エクスポート。

通常利用時はBench画面を閉じていても余分な収録や測定を行わない。すべてのベンチマーク操作はCLIでも実行可能にする。キーボード操作、明示的な録音状態、音量警告を提供する。

## 16. ASTAROTとの連携

| 段階 | 連携内容 |
|---|---|
| A | ASTAROTの入力にNaberius仮想マイクを選び、OSCを専用受信先へ設定。ASTAROTのコード変更なしを目標とする |
| B | ASTAROTの設定・ログに対応する任意アダプターを追加。RVC/TTSの仮想出力も計測 |
| C | ASTAROTのCIで回帰試験を実行。対応する実機runnerで測定結果を蓄積 |
| D | ASTAROTからNaberiusのグラフ・ベンチマーク機能をオプション利用。内部テレメトリ連携を検討 |

ASTAROTは既存の仮想マイクや音声処理を保持し、Naberiusを導入していない利用者の動作を変えない。モデルの選択や設定はASTAROTの責務とし、ModelHub/XFERはフィクスチャやモデル取得に将来任意連携できるが必須にしない。

## 17. 既存技術との関係

| 技術・プロジェクト | 主な役割 | Naberiusの方針 |
|---|---|---|
| PipeWire / WirePlumber | Linuxのメディアグラフ・セッション管理 | 置換せず利用 |
| WASAPI | WindowsのオーディオI/O | OS標準基盤として利用 |
| Voicemeeter / EasyEffects | ルーティング、ミキシング、DSP等 | 音声AIの外部観測・試験統合で差別化を検証 |
| Pipecat STT Benchmark | ストリーミングASRの精度・遅延評価 | 指標と実時間再生方式を参考にする |
| UltraEval-Audio | モデル・音声タスク評価 | モデル研究評価は重複実装しない |
| voice-agent-bench | 音声対話のE2E評価 | 外部音声入出力評価を参考にする |
| Splitwave | 近い音声ルーター構想 | 既存実装の再利用・貢献可能性をPhase 0で確認 |

既存ツールの完全な機能比較ではない。特にルーティングとブラックボックス測定を統合する既存製品の有無、名称重複、ライセンス互換性は実装前の調査事項とする。

## 18. 技術スタック（候補）

| 領域 | 候補 |
|---|---|
| 言語 | Rust |
| Linux | pipewire crate / libpipewire / SPA |
| Windows | windows crate / WASAPI |
| PCM・WAV | hound 等、ライセンス確認済みライブラリ |
| リサンプリング | rubato 等（RT安全性と遅延の検証が条件） |
| RTキュー | SPSC bounded ring buffer |
| OSC | rosc 等 |
| CLI | clap |
| 制御・評価ワーカー | tokio（RTスレッドから分離） |
| 設定 | serde、メンテナンスされているYAMLパーサー |
| システム計測 | sysinfo、OS固有API、NVML等の任意バックエンド |
| テスト | cargo-nextest、proptest、仮想オーディオ統合テスト |
| GUI | CPUI / egui / Tauri等を比較して選定 |

各依存ライブラリの現在の保守状況・バージョン・API・ライセンスは未固定。特にWindowsドライバーとGUIは別途PoCを行う。

## 19. セキュリティ・プライバシー

- ローカル処理を既定とし、テレメトリ・外部送信・実音声の永続録音は初期設定で無効。
- 収録対象・開始・停止を明示し、通常通話・ゲーム内音声の無断収録を防ぐ。合成・公開・許諾済みフィクスチャを優先する。
- テスト信号の既定出力は仮想経路のみ。物理出力には明示許可とゲイン制限を要求する。
- OSCは認証のないUDPを想定し、専用ループバックポート・送信元検証・実行時刻・アドレス・引数検証で混入を抑える。これだけで同一ホスト上の悪意ある送信を完全には防げない。
- 試験ファイルのサイズ、長さ、メッセージ長、キュー数、タイムアウトを制限する。パス逸脱、シンボリックリンク、悪意ある音声ファイルを検証する。
- シナリオはデータとして解釈し、任意コマンド実行、無断ダウンロード、外部通信を許可しない。
- 制御APIは原則として同一OSユーザーに限定し、権限昇格やシステム全体の設定変更を避ける。
- 音声・参照テキスト・ユーザー名・ファイルパス・トークンを公開レポートに含めない既定設定を設ける。
- 外部AIサービスを対象とする試験は料金・通信先・送信データの明示を要求する。
- 試験停止時は自分が作成したデバイス・リンクのみ解放し、他アプリの音声経路を破壊しない。
- SECURITY.md、依存監査、SBOM、署名付きリリースを段階的に整備する。

## 20. MVP受け入れ基準

以下は設計目標であり、性能測定済みの値ではない。

| ID | 受け入れ条件 |
|---|---|
| AC-01 | PipeWire環境で仮想マイクと仮想出力を作成・列挙・削除できる |
| AC-02 | WAVを実時間で再生し、既知信号をキャプチャして欠損を検出できる |
| AC-03 | ASTAROTを手動設定し、仮想マイクからOSC字幕までの時刻と成功率を取得できる |
| AC-04 | 既知の遅延を付加した模擬対象で、事前に定義した許容誤差内に測定が収まる |
| AC-05 | 少なくとも100試行規模のシナリオを実行し、全試行の成功・失敗・測定不能を保存できる |
| AC-06 | CLIからJSON/CSVを生成し、条件の違う結果を識別できる |
| AC-07 | 強制終了後の再起動で孤立した自所有ノードを検出し、既存経路を破壊せず復旧できる |
| AC-08 | ベンチマーク非実行時は録音・評価ワーカーが起動しない |
| AC-09 | 模擬遅延・失敗率の変更で回帰判定の終了コードが期待通りになる |
| AC-10 | 機密性のある生音声・字幕が既定の公開用出力に含まれない |

初期校正の目標値として、安定した同一クロックの仮想ループバックに既知遅延を注入した条件で、絶対誤差p95が `max(5 ms, 2 × 実測グラフ量子時間)` 以下を暫定設定する。Phase 0で実現可能性と計測境界を検証してから正式なSLOを決定する。物理機器やAIアプリ全体に同じ精度を保証しない。

通常ルーティングの追加遅延・CPU負荷は、同じOSネイティブ経路を基準に、同一フォーマット・量子・測定条件で測定する。MVPの時点で未検証の絶対性能を宣伝しない。

## 21. テスト・CI方針

- Unit: PCM変換、グラフ循環、CER/WER、分位点、シナリオ検証、時刻変換。
- Property/fuzz: グラフ変更、異常OSC、破損WAV、パス、リソース上限。
- Integration: 仮想音声経路、既知遅延、模擬OSCサーバー、タイムアウト、切断、復旧。
- E2E: Linuxの専用runnerでASTAROT等を手動または専用アダプター経由で測定。
- Performance: 同一専用runner、同一条件、反復実行。共有CIのノイズが大きい場合は機能テストのみ必須化する。
- Regression: 遅延・精度・失敗率を別々に評価。例としてp95が基準比10%かつ30ms以上悪化した場合に警告/失敗（閾値は試験ごとに変更可）。
- 比較不能、標本不足、計測環境差は inconclusive として明示する。失敗試行を除外して緑判定しない。

## 22. ロードマップ

| フェーズ | 成果物 | 完了条件 |
|---|---|---|
| Phase 0 | PipeWire仮想I/O・クロック計測PoC、競合・名称・ライセンス確認 | 模擬遅延とOSC測定の誤差・制約を説明できる |
| v0.1 | Linux CLI、最小グラフ、WAV注入、OSC、caption/loopback suite、JSON/CSV | AC-01〜10を満たす |
| v0.2 | ミキサー、メーター、GUI、音声出力測定、HTML、ASTAROT CI統合 | 通常ルーティングとベンチを併用・分離できる |
| v0.3 | Windows WASAPIと既存仮想デバイス連携、TTS/RVC/翻訳suite | OS別の境界・互換性マトリクスを公開 |
| v0.4 | GPU競合、長時間、復旧、プラグイン、内部トレース | 再現可能な負荷試験と回帰試験 |
| v1.0 | 安定API、設定移行、署名、ドキュメント、複数アプリ対応 | 公開互換性基準とメンテナンス方針を確立 |

macOS、独自Windows仮想ドライバー、ネットワーク音声、OCR、VST3/CLAPは別RFC・別マイルストーンで判断する。実装期間はPoC結果に依存するため本書では確約しない。

## 23. 初期Issue候補

| ID | Issue | 依存 |
|---|---|---|
| S-01 | 競合調査、名称・ライセンス決定済みの確認 | なし |
| S-02 | Rust workspace、CI、コーディング規約 | S-01と並行可 |
| S-03 | PipeWireデバイス列挙と能力取得 | S-02 |
| S-04 | 仮想source/sinkと所有セッション管理 | S-03 |
| S-05 | PCM再生・キャプチャ・bounded ring buffer | S-04 |
| S-06 | 単調時計とフレーム位置の校正PoC | S-05 |
| S-07 | グラフ検証・変更・復旧 | S-04 |
| S-08 | OSC observerと模擬字幕アプリ | S-02 |
| S-09 | シナリオスキーマ・フィクスチャ検証 | S-02 |
| S-10 | Bench runner・状態遷移・cancel | S-05/06/07/08/09 |
| S-11 | CER/WER・分位点・失敗率・結果形式 | S-09 |
| S-12 | CLI・JSON/CSV・比較・回帰判定 | S-10/11 |
| S-13 | ASTAROT caption suite実機検証 | S-12 |
| S-14 | プライバシー・安全性・強制終了テスト | S-10/12 |
| S-15 | 公開レポートと利用ガイド | S-13/14 |

## 24. 未決定事項・リスク

- 既存ルーターを拡張するか、PipeWire上の薄い独立ツールから開始するか。既存コードの保守性・ライセンスを確認して決める。
- Windowsにおける仮想デバイスの配布責任、管理者権限、ドライバー署名。
- 仮想マイクでの入力時刻が対象アプリの実際の読み取り時刻と一致しない可能性。測定境界を明記して過大な精度主張を避ける。
- OSCに明示的な最終字幕フラグやtrial IDが存在しないアプリでは、最初の送信・最終結果を確実に区別できない。
- TTS/RVCの音声品質指標や出力の開始検出はタスクによって異なるため、共通単一スコアは後回し。
- 他アプリの負荷やOS更新が結果に影響する。専用実機runnerと実行メタデータが必要。
- ルーティング機能の肥大化。MVPを仮想音声I/Oと最小グラフに限定し、ベンチマーク価値を先に検証する。
- 名称の予備調査は実施済み。商標の精査と依存ライセンス監査は別途行う。

## 25. 参考資料

- ASTAROT: https://github.com/kein5/astarot
- ASTAROT 字幕比較の記録: https://github.com/kein5/astarot/issues/558 （既存READMEからの参照。Issueの詳細は本草案では未再調査）
- PipeWire Loopback: https://docs.pipewire.org/page_module_loopback.html
- PipeWire Streams（仮想source/sink、RT callback、timing）: https://docs.pipewire.org/page_streams.html
- Microsoft WASAPI Loopback Recording: https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording
- Pipecat STT Benchmark: https://github.com/pipecat-ai/stt-benchmark
- UltraEval-Audio: https://github.com/OpenBMB/UltraEval-Audio
- voice-agent-bench: https://github.com/todoforai/voice-agent-bench
- Splitwave: https://github.com/Horuse/Splitwave

PipeWire、WASAPI、Pipecatの資料を本草案の技術境界の確認に使用した。その他の競合リンクは前段の調査から引き継いだ参考候補であり、今回の網羅的な実装監査・動作検証は行っていない。

## 26. 提案の要点

Naberiusの中核は、音声を自由に接続し、信号を観測できる基盤である。ベンチマークはその基盤の有力な利用形態の一つであり、別個の仮想デバイスやキャプチャ実装を持たない。

まずは Linux 上で ASTAROT の字幕遅延を再現可能に測定する最小構成を作る。その後、通常のオーディオルーティング、他アプリ評価、Windows、音質評価、性能回帰テストを段階的に拡張する。
