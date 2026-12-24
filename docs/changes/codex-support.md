# Codex への対応

Codex を委譲先として登録して依頼を送れるようにし、Codex をメインにするための `setup codex` を追加する。

対象は [接続と登録](../spec/registration.md) のうち[メインへの導入](../spec/registration.md#メインへの導入)と[モデルの確認](../spec/registration.md#モデルの確認)、CLI、README、登録例。[メイン間通信](../spec/messaging.md)への Codex の追加、ACP アダプタの同梱や自動インストール、起動設定への環境変数の項目の追加は含めない。[相談の復旧](../spec/recovery.md#再開の条件)の条件は変えない。

確認に使った環境は、ACP アダプタ `@agentclientprotocol/codex-acp` 2.16.1 と Codex 0.180.0。

## 複合 ID の照合

Codex のアダプタは `session/new` と `session/load` で、`models.currentModelId` に `gpt-6.2-astra[low]`、設定項目 `model` に `gpt-6.2-astra`、id が `reasoning_effort` で category が `thought_level` の設定項目に `low` を返す。この応答に対して、登録モデルが `gpt-6.2-astra[low]` でも `gpt-6.2-astra` でも一致と判定し、依頼を送る。登録モデルが `gpt-6.2-astra[high]` や `gpt-6.3-astra` のときに、切り替えずに一致と判定してはならない。前の相談を再開するとき（`session/load`）も同じ規則で照合する。

`src/acp/selection.rs` の単体テストでこの応答の形を与えて判定を確認し、`tests/peer.py` に同じ形で応答する相手を足して `delegate` の結果が `model_check: matched` になることを確認する。

## 複合 ID への切り替え

登録モデルが `gpt-6.2-astra[high]` で、新規セッションの選択中のモデルが `gpt-6.2-astra[low]` の場合、`session/set_model` に `gpt-6.2-astra[high]` を渡す要求を 1 回だけ送り、切り替え後の通知で一致を確認してから依頼を送る。アダプタは `session/set_config_option` の `model` に複合 ID を渡すと `Invalid params` で拒否するので、複合 ID をその経路で送ってはならない。登録モデルがモデル名だけの場合は、従来どおり `session/set_config_option` でモデルだけを切り替え、思考レベルには触れない。どちらの場合も、切り替えを要求するのは従来どおり委譲先が登録モデルの ID を候補に挙げているときだけで、再開時に登録モデルを変えられるかどうかは[再開の条件](../spec/recovery.md#再開の条件)のままとする。

切り替え後も一致を確認できなければ送信せず、[モデルの確認](../spec/registration.md#モデルの確認)のとおり不一致を返す。`tests/peer.py` の相手で、受け取った要求のメソッドと回数、切り替えを拒否した場合の結果を確認する。

## 既存の登録との互換

Neon 向けの既存の登録は、照合結果も[再開](../spec/recovery.md#再開の条件)の可否も変わらない。従来の `モデル名-思考レベル` の規則を先に適用し、それに当てはまらない応答にだけ `モデル名[思考レベル]` の規則を適用する。`gemini-4-neon` と `high` の組み合わせを `gemini-4-neon[high]` として扱ったり、`thought_level` という id の設定項目を使う相手の判定を変えたりしてはならない。既存の照合のテストと `tests/test_recovery.py`、`tests/test_migration.py` を変更せずに通す。

## setup codex

`agentic-connector setup codex user` は `$CODEX_HOME/config.toml`（既定は `~/.codex/config.toml`）に、`agentic-connector setup codex project --project DIR` は `DIR/.codex/config.toml` に次を追加し、標準出力に `added` を表示して終了コード 0 を返す。

```toml
[mcp_servers.agentic-connector]
command = "/home/you/.local/bin/agentic-connector"
args = ["serve"]
```

プロジェクトの場合の `args` は `["serve", "--project", "/path/to/project"]` になる。同じ内容の再実行は `unchanged`、異なる内容は `--update` なしで `conflict`（終了コード 1）、`--update` ありで `updated` とする。ファイルにあったコメント、他の `[mcp_servers.*]`、他の設定を消したり並べ替えたりしてはならない。シンボリックリンクや解析できない TOML は変更せず `conflict` とする。

`tests/test_config.py` に、隔離した `HOME` と `CODEX_HOME` で、コメントと他の設定を含むファイルへの追加、再実行、競合、更新、プロジェクト指定を足す。実機では隔離した `CODEX_HOME` で `codex mcp list` に `agentic-connector` が出ることを人が確認する。

## 登録例

`examples/codex/seats.json` に次の内容を置き、`agentic-connector register --file examples/codex/seats.json` でそのまま登録できるようにする。README.md と README.ja.md からは 1 行でリンクし、その行に、`codex-acp` を先に用意することと、PATH の `codex` を使わせるには `CODEX_PATH` を `env` の引数に足すことを書く。README の導入手順には `setup codex` を足し、プロジェクトの設定が Codex で信頼済みのときだけ読み込まれることを書く。

```json
[
  {
    "name": "codex",
    "scope": "user",
    "agent": "codex",
    "model": "gpt-6.3-astra[high]",
    "profiles": {
      "review": {
        "command": "env",
        "args": ["INITIAL_AGENT_MODE=read-only", "codex-acp"],
        "history": "codex",
        "permission": "deny",
        "quota": "codex",
        "idle": 600,
        "total": 3600
      }
    }
  }
]
```

特定の利用者の環境にしかないパスやラッパーを例に含めてはならない。隔離した設定で `register --file` がこのファイルを `added` で受け付けることをテストで確認する。実機での依頼は、手元の登録に足した人が確認する。

## 任せたこと

- 決定: 照合はエージェント名ではなく応答の形で判定する。category が `thought_level` の設定項目を思考レベルとして扱い、`モデル名[思考レベル]` の形を複合 ID として認める。`src/acp/selection.rs` は Neon の旧形式の 1 か所を除いてエージェント名で分岐していないため。
- 決定: 複合 ID で登録されているときの切り替えは `session/set_model` で行い、モデル名だけのときは従来の経路を使う。実機で `session/set_model` は複合 ID を 1 回で切り替え、`session/set_config_option` の `model` は複合 ID を拒否したため。
- 決定: モデル名だけで登録されているとき、選択中のモデル名が一致すれば思考レベルが何であっても一致と判定する。Neon でも複合 ID が報告されたときにモデル名だけの登録を一致と判定しているため。
- 決定: 既存の Neon 向け登録の照合結果と再開の可否は変えない。AGENTS.md が既存の登録と復旧記録との互換性を求めているため。
- 決定: `setup codex` は設定ファイルを直接編集し、`codex mcp add` は呼ばない。既存の `setup` はどの製品でも直接編集して競合の検出と `--update` を備えており、`codex mcp add` はユーザー全体にしか書けなかったため。
- 決定: `setup codex` は環境変数 `CODEX_HOME` があればその中の `config.toml` を編集する。Claude Code は `CLAUDE_CONFIG_DIR`、DSH は `DSH_HOME` に従っているため。
- 決定: `setup codex` の `--update`、`--command`、シンボリックリンクの扱いは既存の製品と同じにする。[メインへの導入](../spec/registration.md#メインへの導入)が製品に共通の規則として定めているため。
- 決定: 解析できない TOML は変更せず `conflict` とする。DSH の安全に編集できない YAML を同じく `conflict` としているため。
- 決定: 製品名は `codex` とする。既存の `quota` の取得元が同じ名前を使っているため。
- 決定: 登録例のファイル名は `examples/codex/seats.json` とする。README の一括登録の説明が `seats.json` という名前を使い、`examples/` は製品名のディレクトリで分けているため。
- TOML をコメントを保ったまま編集する方法（クレートの追加か、既存の位置情報を使った文字列の挿入か）は実装に任せる。どちらでも上の `setup codex` の結果は同じになるため。
