# agentic-connector

普段使っているエージェントから MCP 経由で、同じ PC 上の複数の ACP 対応エージェントに作業を並列で依頼できる。以前の相談を指定して、元の会話の続きを依頼することもできる。

## メインに接続する

Linux または WSL で Python 3.11 以上を使う。このリポジトリのルートで、メインにする製品のコマンドを実行する。

```bash
python3 connector.py setup claude user    # Claude Code
python3 connector.py setup opencode user  # OpenCode
python3 connector.py setup gemini user    # Antigravity CLI（agy）
```

メインを再起動し、「agentic-connector の `agents` で委譲先を一覧にして」と頼む。一覧が空なら、利用する ACP 対応 CLI を用意し、メインに `register` で委譲先と起動設定を登録してもらう。詳しくは[接続と登録](docs/spec/registration.md)を参照。

## レビュー前に利用枠を確認する

更新時は、旧版が新しい登録を読み込めないため、先にすべての接続を新版に切り替える。メインに `register` で起動設定ごとに任意の `quota` を指定してもらう。例えば `profiles.review.quota` を `codex` にすると、`review` の担当がローカルの Codex と利用枠を共有していることを示す。

| `quota` | 照会に使う CLI |
| --- | --- |
| `codex` | Codex (`codex app-server`) |
| `agy` | Antigravity CLI (`agy usage` の Gemini 枠) |
| `go` | OpenCode Go (`opencode api get`) |
| `claude` | Claude Code（`claude --print --no-session-persistence --output-format json /usage`） |

Claude Code は全モデル共通の週間枠を確認し、5時間枠が表示されるプランでは両方を使う。Ultra のように週間枠だけの場合も照会できる。Fable などのモデル専用枠は共通枠の判定に含めない。`/usage` の英語表示を解析できない場合は `unknown` になる。

同じアカウント・利用枠と確認できる場合だけ指定し、アカウントを変更したら登録も更新する。未指定の担当は `unassigned` にまとまり、残量は不明になる。

メインはレビュー依頼の前に MCP の `quota` を呼び、各取得元の `profiles` と期間別の残量（`remaining_percent`）、リセット日時（`resets_at`、取得できた場合は UTC）を確認する。手元では `python3 connector.py quota` で共通登録、`python3 connector.py quota --project DIR` でプロジェクトの有効な登録を確認できる。

いずれかの期間が制限中または残量ゼロなら `exhausted`、それ以外で最小残量が10%以下なら `low`、10%超なら `available`。メインが参加者を決め、欠席にした場合は「週間枠が残り0%」などの理由を伝える。`unknown` だけでは欠席にしない。残量ゼロでもコネクタは直接の依頼を拒否しない。

## 別のプロジェクトで委譲スキルを使う

[委譲スキル](.agents/skills/agentic-connector/SKILL.md)には、メインが独立したレビューや並列調査を外部エージェントに任せるか判断するための指針がある。スキルの導入と MCP の接続設定は別々に行う。

この非公開リポジトリを Git で読み取れる環境で、APM または `npx skills` を使って導入する。

### APM

導入先の `apm.yml` に `targets` を設定済みなら、その設定を使う。ユーザー共通で使う場合は `-g` を付ける。特定のプロジェクトだけで使う場合は、導入先のルートで `-g` を外して実行する。

```bash
apm install -g ba0918/agentic-connector
```

初回に配置先を指定する場合、Claude Code 用は `--target claude`、共通の `.agents/skills/` 用は `--target agent-skills` を追加する。両方に配置する場合は `--target claude,agent-skills` を使う。

### npx skills

導入先のプロジェクトで実行する。

```bash
npx skills add ba0918/agentic-connector --skill agentic-connector
```

### スキルを読み込む条件

利用者が委譲先を指定しないときもスキルを参照させるには、導入先の `AGENTS.md` に次の一文を追加する。

```markdown
独立したレビュー、セカンドオピニオン、並列調査の進め方を決める前に、メインは `agentic-connector` スキルを読む。
```

このリポジトリでは [AGENTS.md](AGENTS.md) から同梱のスキルを参照している。動作の詳細は[仕様一覧](docs/README.md)を参照。
