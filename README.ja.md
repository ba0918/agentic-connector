# agentic-connector

[English](README.md) · [MIT ライセンス](LICENSE)

普段使っているエージェントから MCP 経由で、同じ PC 上の複数の ACP 対応エージェントに作業を並列で依頼できる。以前の相談を指定して、元の会話の続きを依頼することもできる。

**本文の保存に関する変更**：従来は復旧用の情報だけを保存していたが、導入後は閲覧者がいなくても、すべての委譲で依頼と回答の本文を自動保存する。停止設定はなく、過去の履歴は取り込まない。**同じOSユーザーで同じ保存先を使う別のMCP接続からも、全プロジェクトの発言と提出済みの結論を読める。**

## メインに接続する

x86-64 の Linux または WSL では [mise](https://mise.jdx.dev/) でリリース版をインストールできる。

```bash
mise use -g github:ba0918/agentic-connector@0.5.0
mise x -- agentic-connector --version
```

この例ではバージョンを固定している。最新版を追う場合は `@latest` を指定する。mise の既定設定では公開から24時間未満の版は自動選択されない。

シェルで mise を有効にしていない場合、以下の `agentic-connector` コマンドの先頭に `mise x --` を付ける。

ソースからビルドする場合は [rustup](https://rustup.rs/) を用意し、このリポジトリのルートで次を実行する。ビルドには Rust 1.100.1 以上が必要で、標準のツールチェーンは [rust-toolchain.toml](rust-toolchain.toml) で固定している。コネクタの実行に Python は不要。

```bash
cargo install --locked --path . --root "$HOME/.local"
export PATH="$HOME/.local/bin:$PATH"
```

メインにする製品のコマンドを実行する。`setup` は実行ファイルの絶対パスと `serve` を登録する。

```bash
agentic-connector setup claude user    # Claude Code
agentic-connector setup opencode user  # OpenCode
agentic-connector setup gemini user    # Antigravity CLI（agy）
agentic-connector setup dsh user       # DeepSeek Harness
agentic-connector setup codex user     # Codex
```

メインを再起動し、「agentic-connector の `agents` で委譲先を一覧にして」と頼む。一覧が空なら、利用する ACP 対応 CLI を用意し、メインに `register` で委譲先と起動設定を登録してもらう。詳しくは[接続と登録](docs/spec/registration.md)を参照。

プロジェクトだけに接続する場合は `agentic-connector setup claude project --project "$PWD"` を使う。OpenCode と Codex は `claude` を `opencode`、`codex` に置き換える。Codex の設定は `$CODEX_HOME/config.toml`（既定は `~/.codex/config.toml`）、プロジェクトの場合は `.codex/config.toml` に書き込む。プロジェクトの設定は、Codex でそのプロジェクトを信頼済みのときだけ読み込まれる。`setup` は信頼の有無を調べない。Antigravity CLI と DeepSeek Harness はユーザー全体のみ対応する。DSH は全プロファイルで `$DSH_HOME/cordis.patch.yml`（既定は `~/.dsh/cordis.patch.yml`）を読み込む。

CLI で一括登録するには、MCP `register` の引数を JSON 配列にして `agentic-connector register --file seats.json` に渡す。`--file -` なら標準入力から読める。プロジェクト登録は `--project DIR`、既存の登録を置き換える場合は `--update` を指定する。結果は1件1行の JSON。競合や失敗があれば終了コードは非0で、成功分は残る。

Codex に委譲するには、ACP アダプタの `codex-acp`（`@agentclientprotocol/codex-acp`）を `PATH` に用意してから [examples/codex/seats.json](examples/codex/seats.json) を登録する。`PATH` にある `codex` を使わせる場合は、`env` の引数に `CODEX_PATH=/path/to/codex`（絶対パス） を足す。この例の `permission: deny` では、Codex が書き込みを試みた依頼は、回答を返さずに `cancelled` で終わることがある（`codex-acp` 2.16.1 で確認）。

## 開いている別のメインに相談する

[メイン間通信](docs/spec/messaging.md)では、同じPC・同じOSユーザーで開いている会話同士で提案を送受信できる。`messaging` コマンドを含むビルドを使う。`setup` だけでは参加しない。使う製品ごとに連携を有効にし、通常どおり再起動する。Claude Code では `PATH` に `node`、Codex では `node` と `codex` が必要になる。

```bash
agentic-connector messaging enable claude    # Claude Code 対話 CLI
agentic-connector messaging enable codex     # Codex 対話 CLI
agentic-connector messaging enable opencode  # OpenCode V2 TUI
agentic-connector messaging enable dsh       # DeepSeek Harness Web
agentic-connector messaging enable agy       # Antigravity 対話 CLI
agentic-connector messaging status
```

agy（1.5.30 で確認）は `PATH` に `node` を用意し、参加する会話で一度だけメインに `node "${XDG_CONFIG_HOME:-$HOME/.config}/agentic-connector/messaging/agy/index.js" join` の実行を頼む。会話を切り替えると元の会話は退出する。切り替えの検出には端末の `title` コマンドを使い、既存の設定があれば競合として扱う。`statusLine` とは併用できる。`agentapi send-message` の実行中は本文がプロセスの引数に含まれる。

Codex（0.180.0 で確認）はターミナルで開いた対話セッションだけが参加する。`codex exec`、委譲先の Codex、VS Code 拡張は参加しない。

- 有効化した後、Codex の `/hooks` で追加された hooks を一度信頼するまで参加しない。同じ hook を消して書き直しても信頼は残る。
- 新しいセッションは、最初の発言をするまで宛先に出ない。画面を閉じた後は、約60秒間宛先に残ることがある。
- 受信した内容は `codex queue` で投入する。投入した入力は取り消せない。実行中は本文がプロセスの引数に含まれる。
- Codex に対応していない版から更新した場合、以前の版の中継は、他の製品の会話が1つでも接続している間は動き続ける。その間 Codex は参加できず、メッセージの操作は `relay_outdated` を返す。それらの会話を開き直す前に全て閉じると、以前の中継が終了し、Codex は自動で参加する。
- コネクタの状態ディレクトリ（`~/.local/state/agentic-connector`）に書き込めないサンドボックスで Codex を動かす場合は、他の製品の会話がメッセージの中継を既に起動している間だけ参加する。
- `codex` をラッパー経由で起動している場合は、`codex queue` にラッパーが余分な引数を付けないようにする。

`status` は製品別の設定状態と参加数を表示する。後述のスキル導入コマンドで [agentic-message](.agents/skills/agentic-message/SKILL.md) を導入し、「設計の会話にこの提案を送って」と頼む。メインは `peers` で開いている会話を探し、同名の候補があれば本人に選択を求める。返信は元の会話に届く。相手からの連絡は本人の編集許可にはならない。

一時切断からの復帰後や質問・回答が合計8件に達したときは、どちらかのメインに続行を指示する。製品の全参加を終了して連携を外すには `agentic-connector messaging disable opencode` を使う。製品名は `claude`、`codex`、`dsh`、`agy` に置き換えられる。

**閲覧記録の共有範囲**：容量制限のある閲覧記録に、両方の作業場所から参照できるスレッドを1件保存する。同じOSユーザーと保存先を使う別のMCP接続からも読める。どちらかで削除すると両方から消える。

## 更新と再開

バージョンを固定した場合は、新しいバージョンを指定して `mise use -g` を再実行する。`@latest` の場合は `mise upgrade github:ba0918/agentic-connector` を実行する。ソースから導入した場合は新版のソースで再インストールする。

MCP の起動用に固定パスを登録するには `agentic-connector setup claude user --command "$HOME/.local/share/mise/shims/agentic-connector" --update` を使う。実行可能なファイルの絶対パスを指定する。リンク先の版が変わっても登録したパスは変わらない。shim が起動先を選ぶため、各メインの実行環境で使う版を確認する。

`--command` を使わない場合は、mise でのコネクタのバージョン変更、Python 版からの移行、実行ファイルの移動後に、接続元ごとに同じ `setup` に `--update` を付けて実行する。

```bash
agentic-connector setup claude user --update
agentic-connector setup opencode project --project "$PWD" --update
```

既存の設定が異なると、更新指定なしでは `conflict`、更新すると `updated`、同じ設定を再登録すると `unchanged` が表示される。`setup` は `conflict` のとき終了コード1を返す。各メインを再起動する。委譲先の登録と相談記録はそのまま使える。

元の作業場所を `cwd` に指定して `consultations` で ID を探す。`history` で委譲先の履歴を読み、`delegate` に同じ ID と次の指示を渡す。`unknown` の場合は作業場所を確認してから続行を判断する。`agentic-connector delete ID` は復旧記録だけを削除する。[相談の復旧](docs/spec/recovery.md)も参照。

## 委譲と議論を別の端末で読む

別の端末で `agentic-connector watch` を実行し、上下キーと Enter で開く。`agentic-connector watch 閲覧ID` でも直接開ける。追従中は更新された発言が末尾に移動する。上にスクロールすると追従を停止し、`f` で再開、Esc で一覧、`q` で終了する。`agentic-connector list` は本文を含まない一覧、`agentic-connector show 閲覧ID` は開始順の発言を出力する。

議論では初回の `delegate` に `discussion: "new"` を指定し、次の回から `discussion` に共通の閲覧ID（`activity_id`）を渡す。相談を再開する `id` は参加者ごとに使う。メインは閲覧IDを `id` に指定して `conclude {cwd, id, text}` で結論を提出する。記録できなかった場合は `activity: "unavailable"` が返る。記録のために依頼を再送しない。

MCP では `activities {}` で作業場所、`activities {cwd}` で閲覧IDを探し、`activity {cwd, id}` で発言を読む。ディレクトリの削除後も記録時の絶対パスを指定する。`next_cursor` が null になるまで同じ条件で `cursor` に渡し、同じ `index` の本文を連結する。生成途中や中断した回答の断片は端末だけで読める。閲覧に `history` は使わない。

所有ユーザー専用の保存先は `$XDG_DATA_HOME/agentic-connector/activity/`（既定は `~/.local/share/agentic-connector/activity/`）。容量管理の索引とロックは、OSアカウントのホームにある `.local/state/agentic-connector/activity-quota/` に分けて置く。このディレクトリには、別のパスからアクセスしたときも復旧記録の書き込みを防ぐため、0バイトの識別ファイルを置く。

保存先が一時的に見えなくなっても予約済みの容量は維持する。`agentic-connector storage` でその場所の件数とユーザー全体の使用量（索引込みで本体256 MiB、一時領域64 MiBまで）を確認できる。実行中を除き、最終更新から30日経過した記録を削除する。容量不足時は期限前でも古い順に削除する。

`agentic-connector prune --id 閲覧ID` または `agentic-connector prune --cwd /記録時の絶対パス` で対象件数を確認し、`--apply` を付けて実行中を除く対象を削除する。復旧記録と委譲先の履歴は残る。

## 依頼の上限

`delegate` の `cwd` には絶対パスを指定する。シンボリックリンクの解決後も UTF-8 で表せるディレクトリを使う。一括依頼は16件まで。`subject` と解決後の `cwd` の UTF-8 バイト数の合計に依頼件数を掛けた値は 4 MiB まで。どちらかを超えると、全員の起動前に `invalid_arguments` を返す。依頼を分割するか、件名を短くする。

担当1件または `history` 1回につき、メッセージ本文は UTF-8 で合計 4 MiB、テキストの分割数は16,384個まで。16件の一括依頼では本文の合計が最大 64 MiB になる。どちらかの上限を超えると、途中までの本文は返さず `reason: message_limit` を返す。履歴の取得は `load_failed` になる。実行中の担当には中断を要求し、停止を確認できれば `cancelled`、確認できなければ `unknown` を返す。他の担当はそのまま続行する。

MCP と ACP の入力は1行 16 MiB まで。上限を超えた場合、MCP ではその行を読み飛ばし、ACP では該当する担当だけが失敗する。MCP のリクエストを連続で送るときは、並行して応答も読み取る。1接続につき処理中のリクエストは128件、送信待ちの応答は128件まで。応答の合計は送信中の分を含めて 16 MiB までで、それより大きい応答は単独で送信できる。上限に収まらないときは接続を閉じ、実行中の全担当に中断を要求する。

## レビュー前に利用枠を確認する

メインに `register` で起動設定ごとに任意の `quota` を指定してもらう。例えば `profiles.review.quota` を `codex` にすると、`review` の担当がローカルの Codex と利用枠を共有していることを示す。

| `quota` | 照会に使う CLI |
| --- | --- |
| `codex` | Codex (`codex app-server`) |
| `agy` | Antigravity CLI (`agy usage` の Gemini 枠) |
| `go` | OpenCode Go (`opencode api get`) |
| `claude` | Claude Code（`claude --print --no-session-persistence --output-format json /usage`） |

Claude Code は全モデル共通の週間枠を確認し、5時間枠が表示されるプランでは両方を使う。Ultra のように週間枠だけの場合も照会できる。Fable などのモデル専用枠は共通枠の判定に含めない。`/usage` の英語表示を解析できない場合は `unknown` になる。

同じアカウント・利用枠と確認できる場合だけ指定し、アカウントを変更したら登録も更新する。未指定の担当は `unassigned` にまとまり、残量は不明になる。

メインはレビュー依頼の前に MCP の `quota` を呼び、各取得元の `profiles` と期間別の残量（`remaining_percent`）、リセット日時（`resets_at`、取得できた場合は UTC）を確認する。手元では `agentic-connector quota` で共通登録、`agentic-connector quota --project DIR` でプロジェクトの有効な登録を確認できる。

いずれかの期間が制限中または残量ゼロなら `exhausted`、それ以外で最小残量が10%以下なら `low`、10%超なら `available`。メインが参加者を決め、欠席にした場合は「週間枠が残り0%」などの理由を伝える。`unknown` だけでは欠席にしない。残量ゼロでもコネクタは直接の依頼を拒否しない。

## 別のプロジェクトで委譲・議論スキルを使う

[委譲スキル](.agents/skills/agentic-connector/SKILL.md)には、メインが独立したレビューや並列調査を外部エージェントに任せるか判断するための指針がある。スキルの導入と MCP の接続設定は別々に行う。

スキルの導入には APM または `npx skills` を使う。

[議論スキル](.agents/skills/agentic-discussion/SKILL.md)は、モデル同士の議論を明示的に依頼したときに使う。例えば「通知の重複をどう防ぐか、2社のモデルで議論して。修正案と、まだ意見が割れている点を教えて」と頼む。既定では2モデルが独立に提案し、互いの案を読んで見直す（合計4回の依頼）。メインが根拠を確認し、どの反論で何が変わったかをまとめる。

### APM

導入先の `apm.yml` に `targets` を設定済みなら、その設定を使う。ユーザー共通で使う場合は `-g` を付ける。特定のプロジェクトだけで使う場合は、導入先のルートで `-g` を外して実行する。

```bash
apm install -g ba0918/agentic-connector
```

初回に配置先を指定する場合、Claude Code 用は `--target claude`、共通の `.agents/skills/` 用は `--target agent-skills` を追加する。両方に配置する場合は `--target claude,agent-skills` を使う。

### npx skills

導入先のプロジェクトで実行する。

```bash
npx skills add ba0918/agentic-connector --skill agentic-connector agentic-discussion agentic-message
```

### スキルを読み込む条件

利用者が委譲先を指定しないときもスキルを参照させるには、導入先の `AGENTS.md` に次の一文を追加する。

```markdown
独立したレビュー、セカンドオピニオン、並列調査の進め方を決める前に、メインは `agentic-connector` スキルを読む。
```

このリポジトリでは [AGENTS.md](AGENTS.md) から同梱のスキルを参照している。動作の詳細は[仕様一覧](docs/README.md)を参照。

## 開発時のチェック

Python の結合テストにはユーザー名前空間が使える `bwrap`（Bubblewrap）が必要。`HOME` と OS アカウントの閲覧記録の索引を隔離し、隔離できなければテストを中止する。

Rust、Python 3.11 以降、[mise](https://mise.jdx.dev/) を用意し、リポジトリのルートで実行する。

```bash
mise trust
mise install --locked hk actionlint zizmor node
mise x -- hk check --all
mise x -- hk install --mise
```

最後のコマンドはクローンごとに一度実行する。既存のフックと競合する場合は上書きせず、そのフックから `mise x -- hk run pre-commit` を呼ぶ。

コミット時はステージしたファイルに応じて [hk.pkl](hk.pkl) の検査を選ぶ。未ステージの変更は一時退避し、自動修正や追加のステージングは行わない。Rust の検査はクレート全体が対象。CI は同じ検査を全ファイルに実行し、続けて Rust と Python のテストを実行する。
