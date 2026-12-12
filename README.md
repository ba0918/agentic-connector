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
