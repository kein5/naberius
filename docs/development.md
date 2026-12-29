# Naberius の開発手順

初版の範囲は[設計書 §7](design.md#7-検証順と非目標)、採用済みの方針は[§8](design.md#8-初版の決定事項)に従う。各段階で分かったことは、レビューする人が判断を追えるように PR 本文に残す。

開発と CI で使うツールの版は [mise.toml](../mise.toml) にまとめている。[mise](https://mise.jdx.dev/) を導入し、リポジトリのルートで設定を確認してから `mise trust`、`mise install` を実行する。シェルで mise を有効にしていない場合は、`mise exec -- cargo test --locked` のように実行する。

### リポジトリの検査

Linux で次を実行すると CI と同じ検査ができる。履歴の検査には完全なクローン、OSV の照会にはネットワーク接続が必要。

```sh
mise exec -- hk validate
mise exec -- hk run pre-commit --all
mise exec -- gitleaks git --redact --log-opts=HEAD .
mise exec -- osv-scanner scan source -L Cargo.lock
```

コミット時にも検査するには、既存のフックを確認し、クローンごとに一度 `mise exec -- hk install` を実行する。コミット時は mise を有効にするか `mise exec -- git commit` を使う。hk の Gitleaks は `--all` でもステージ済みの差分だけを読む。actionlint はワークフローの `run:` を ShellCheck でも検査する。これらの lint は作業ツリーを読むので、部分的にステージした場合は差分を確認する。

hk の更新時は hk.pkl のスキーマも同じ版に合わせる。拡張子のないシェルスクリプトを追加したら hk.pkl の対象に含める。

## 1. 要件を確認する

`interrogate` で「誰が、どの条件で、何を観測できればよいか」を掘り下げる。`in-your-own-words` で期待する結果と対象外のことを自分の言葉で言い直し、依頼とのずれを解消する。例えば Inspector で追えるのは手元の入力切替や切断の時系列で、相手側の無音時間は分からない。

## 2. 設計を決める

`architect` で変更案を作り、`arena` で候補を同じ受け入れ条件に照らして比較する。前提が曖昧なら `sharpen` で絞り、前提が成り立たなければ `reframe` で問いを立て直す。例えば固定量子の増分を検証できない場合は、§8 に従い Inspector を先行する。方針自体の変更が必要なら、理由と影響を PR の判断事項として明示する。

## 3. 変更前に影響範囲を確認する

`blast-radius` で変更箇所から利用側までたどり、影響を受ける出力と回帰テストを挙げる。例えば印の保存窓を変える場合は、記録の境界、重なる印、観測漏れに加え、プレビューと共有 ZIP でどう見えるかも確認する。挙動は `how`、過去の判断理由は `why` で調べる。

## 4. 小さい PR に分けて実装する

独立した変更は `main` から分岐する。未マージの変更に依存する場合は、先行 PR のブランチから分岐し、そのブランチを比較先にして今回の差分だけをレビューできるようにする。先行 PR がマージされたら比較先と差分を再確認する。

### コミット形式と検査

コミット件名は Conventional Commits の `type(scope): 説明` に合わせる。type は `feat`、`fix`、`docs`、`test`、`refactor`、`perf`、`build`、`ci`、`chore`、`style`、`revert` のいずれか。scope は省略できる。破壊的変更にはコロンの直前に `!` を付ける。コロンの後に半角スペースを置き、既存の慣習に合わせて英語で説明を書く。説明は空欄や空白だけにしない。

例は `fix: preserve the mark`、`feat(inspector)!: change the event schema`。PR の `commit-conventions` ジョブは Cocogitto で比較先にない全コミットを検査し、マージコミットを除外する。許可する11種類は固定した版の既定値と一致する。

ローカルではリポジトリのルートで次を実行する。積み重ねた PR では `origin/main` を直前の比較先に置き換える。

```sh
git fetch origin
mise exec -- cog check --ignore-merge-commits origin/main..HEAD
```

コミット時にも検査する場合は、Git から `cog` を実行できるよう mise を有効にする。既存の `commit-msg` フックがないことを確認して `cog install-hook commit-msg` を実行する。[cog.toml](../cog.toml) に定義したフックがローカルに入り、`cog verify` が規約外のメッセージを拒否する。導入は任意で、クローン時には有効にならない。

### PR 本文

PR 本文には依存先、変更の目的、採用した案と理由、見送った案、影響範囲、検証結果、残る判断事項を書く。提出前に `unslop` で PR 本文の冗長な表現を削る。

## 5. 受け入れ条件を検証し、保守する

`create-verification-skill` の考え方に沿って、実装前に各条件を「準備・操作・観測する結果・合否の基準」に分ける。実装後は該当するテストと Linux での `cargo test` を実行し、実機が必要な項目は §7 の順序に沿って、確認した範囲と未確認の範囲を区別して記録する。

例えば「印を付けずに終了したら保存窓はゼロ件」を確認するには、記録を開始してイベントを入れ、印を付けずに停止する。`cargo test no_mark_no_output_and_independent_partial_windows` で対象テストが実行され、停止時に窓が返らないことを含む検査が通ることを確認する。共有 ZIP の内容は別途、実際の出力で検査する。

仕様や CLI、出力形式が変わるときは `maintain-verification-skill` で対応する手順・期待値・テストを照合し、同じ PR で更新する。

### 既定入力とアプリの接続を切り分ける手順の比較

[設計書 §7](design.md#7-検証順と非目標) の手順比較として、Linux の PipeWire 1.6.12 で同じ切り替えを2回観測した。どちらも既定入力は `mic` のまま、`app` の接続元だけが `mic` から `second` に変わった。

再現には [PipeWire 結合テスト](../tests/pipewire.sh) 冒頭の隔離環境を使う。`check_default linked` の直後に、同じ環境変数を引き継いで `pw-link -lm` と `pw-metadata -m 0 default.audio.source` を並行して起動する。両方に初期状態が出たらテストの最初の監視を開始し、リンク解除、印の送信、別の入力への接続の順に進める。保存後に両ツールを停止する。

対象とポートが既知の状態から、調査に使うコマンドの起動回数を数えた。環境準備、切り替え操作、停止操作、出力を読む作業は含めていない。

| 目的 | 起動回数 | 確認方法 |
| --- | ---: | --- |
| PipeWire のツールで接続と既定入力を確認する | 2回 | `pw-link` でアプリ側の切断と再接続を読み、`pw-metadata` で既定入力に更新がないことを確認する |
| Inspector で印の前後を確認する | 3回 | `diagnose`、`mark`、`report --preview` を使う。タイムラインの `default` 行の参照先と `link` 行の接続元を照合する |
| Inspector で確認後に共有 ZIP も作る | 計4回 | さらに `report --redact --out` で書き出す |

例えば2回目の ZIP では、既定入力は `A1` の初期行だけだった。`A1` から `A4` へのリンクは印の 102.487122 ms 前に解除され、`A8` から同じ `A4` へのリンクは印の 4.561726 ms 後に追加された。別名と時刻は実行ごとに変わる。これは通知の観測時刻で、無音の長さは分からない。

手元で切り替えを確認するだけなら、今回の PipeWire の2コマンドで足りた。その出力にはポート名が含まれ、印を基準にした時刻はない。既存ツール側で時刻の記録や匿名化、共有用ファイルの作成にかかる手間は未測定である。

## スキルの出典

poteto-modeを含むpstackのスキルを使う作業を始めるたびに、[エージェント用のツール](agent-tools.md)に記載した固定版を取得する。
