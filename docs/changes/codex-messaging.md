# Codex のメイン間通信

ターミナルで開いている Codex の対話セッションが、`agentic-connector messaging enable codex` で[メイン間通信](../spec/messaging.md)に参加し、他のメインと提案・質問・回答を送受信できるようにする。

対象は [メイン間通信](../spec/messaging.md) のうち[参加と宛先](../spec/messaging.md#参加と宛先)と[配送と終了](../spec/messaging.md#配送と終了)、CLI、README、変更履歴。VS Code 拡張の Codex、`codex exec`、委譲先として起動された Codex の参加は含めない。投入した入力の取り消し、hooks の信頼の自動化、[会話の進め方](../spec/messaging.md#会話の進め方)と[一時切断](../spec/messaging.md#一時切断)の規則の変更も含めない。Codex への委譲と `setup codex`（[接続と登録](../spec/registration.md#メインへの導入)）は変えない。

確認に使った環境は Codex 0.180.0（常駐プロセスは 0.169.0）、Linux。常駐プロセスが画面ごとに別になる隔離環境と、1 つの常駐プロセスを全画面で共有する通常の環境の両方で確認した。

## 有効化と無効化

`agentic-connector messaging enable codex` は次を書き込み、何も表示せずに終了コード 0 を返す。

| ファイル | 内容 |
| --- | --- |
| `$CODEX_HOME/config.toml`（既定は `~/.codex/config.toml`） | `[mcp_servers.agentic-message]` |
| `$CODEX_HOME/hooks.json` | `SessionStart`、`SessionEnd`、`UserPromptSubmit` の hook。`SessionEnd` の `timeout` は 3 秒以下（Codex はそれを超える値を切り詰めて、起動のたびに警告を出す） |
| `${XDG_CONFIG_HOME:-~/.config}/agentic-connector/messaging/codex/` | 連携用のスクリプト |

同じ指定の再実行でファイルの内容を変えてはならない。`messaging disable codex` は追加した項目だけを外し、`messaging status` の JSON は `"codex":{"enabled":…,"participants":…}` を含む。`config.toml` のコメント、`[mcp_servers.agentic-connector]` を含む他の設定、`hooks.json` の他の hook を消したり並べ替えたりしてはならない。シンボリックリンク、解析できないファイル、内容の違う `[mcp_servers.agentic-message]`、連携用のスクリプトを指す別の形の hook があるときは、どのファイルも変更せず終了コード 1 を返す。hooks を `config.toml` の `[hooks]` に書いてはならない。

`tests/test_messaging_config.py` に、隔離した `HOME` と `CODEX_HOME` で、コメント・`setup codex user` の登録・他の hook を含むファイルへの有効化、再実行、`status`、無効化で元の内容に戻ること、競合時に変更しないこと、`SessionEnd` の hook の `timeout` が 3 秒以下であることを足す。

## 参加と退出

この文書では、Codex の会話を「セッション」、コネクタの[スレッド](../../CONTEXT.md)を「スレッド」と書く。`codex queue --thread` と `_meta.threadId` が指すのはセッション ID である。

hooks が Codex で信頼済みのとき、対話セッションは、そのセッションの `SessionStart` または `UserPromptSubmit` の hook を最初に受け取った時点で参加し、`peers` に hook の `cwd` とセッション ID（タイトル）で現れる。新しいセッションでは最初の発言の時点になる。セッションの途中で hooks を信頼した場合は次の発言の時点、過去のセッションを再開した場合は Codex が `SessionStart` を通知した時点になる。次の場合に参加させてはならない。

- 一度も hook を受け取っていないセッション。
- `codex exec` のセッションと、ACP アダプタや VS Code 拡張など別のプログラムが起動した Codex のセッション。どれも同じ `config.toml` と `hooks.json` を読み込み、hook の内容は対話セッションと同じ形なので、hook と連携用の MCP サーバーを起動した Codex のプロセスで見分ける。祖先をたどって最初に見つかる Codex のプロセスが、unix ソケットで待ち受ける常駐プロセス（`codex app-server --listen unix://…`）である場合だけ対話セッションとする。対話セッションの中から `codex exec` や委譲を起動した場合、最初に見つかるのは起動された `codex` なので、参加させない。
- hook を受け取った連携用の MCP サーバーと、同じ常駐プロセスに属さないセッション。隔離環境では別々の常駐プロセスが同じ PID を持つので、PID だけで同じと判定してはならない。

参加は次のいずれかで終わる。

- そのセッションの `SessionEnd` の hook を受け取った。
- 同じ常駐プロセスに属する連携用の MCP サーバーがすべて終了した。常駐プロセスが複数の画面を動かしている場合、ある画面の MCP サーバーが終了しただけで、別の画面のセッションの参加を終わらせてはならない。
- 参加中のセッションの hook の `cwd` が変わった。元の参加を終了し、新しい `cwd` で新しい参加IDを作る。

参加中のセッション ID の `SessionStart` を再び受け取った場合（圧縮の後、`SessionEnd` より前の開き直し）は、参加IDを変えず、新しい参加も作らない。あるセッションの参加を、別のセッション ID に引き継いではならない。

[一時切断](../spec/messaging.md#一時切断)からの復帰では、そのセッションの `SessionEnd` を受け取っておらず、同じ常駐プロセスに属する連携用の MCP サーバーが動き続けている場合に、同じ参加IDで宛先一覧に戻す。`SessionEnd` を受け取っていた場合は戻してはならない。

`tests/messaging_bridge.test.mjs` に、hook のイベントを順に与えて次を確認するテストを足す。常駐プロセスの識別とプロセスの祖先は、テストから与えられるようにする。

- hook を受け取る前は参加せず、`SessionStart` で参加し、`SessionStart` なしの `UserPromptSubmit` でも参加する。
- `SessionEnd` で退出する。同じセッション ID の 2 回目の `SessionStart` では参加IDが変わらない。`cwd` が変わると参加IDが変わる。
- 同じ常駐プロセスの MCP サーバーを 2 つ動かし、片方を終了しても他方のセッションの参加が続き、両方を終了すると退出する。
- 同じ PID で識別だけが違う常駐プロセスからの hook、最初に見つかる Codex のプロセスが常駐プロセスでない hook（`codex exec` に相当）を無視する。
- 切断の後、`SessionEnd` を受け取っていなければ同じ参加IDで戻り、受け取っていれば戻らない。

実機では、常駐プロセスを画面ごとに分けた場合と共有した場合の両方で 2 つの対話画面を開き、次を人が確認する。`messaging status` の参加数が発言と画面の終了に従って変わること。同じ画面で新しいセッションに切り替えた後に元のセッションが宛先から消えること。ターミナルと、対話セッションの中の両方から `codex exec` を実行しても参加数が増えないこと。Codex への委譲の実行中と、VS Code 拡張で会話している間に参加数が増えないこと。

## 送信元の確定

`peers`、`send_message`、`reply`、`thread_status`、`thread_control` の呼び出し元は、`tools/call` の `_meta.threadId` と一致する現在の参加とする。`threadId` がない呼び出し、参加していないセッションの `threadId` を持つ呼び出しは、どの操作でも `unknown_caller` で拒否し、引数や本文の自己申告で呼び出し元を決めてはならない。

`tests/messaging_bridge.test.mjs` で、`threadId` なし、未参加の `threadId`、参加中の `threadId` の 3 通りについて、`peers` と `send_message` の結果を確認する。

## 受信と配送の確定

Codex のセッション宛ての入力は、連携用の MCP サーバーが `codex queue --thread <セッション ID> --message <本文>` を実行して投入する。`--resume` を付けてはならない。配送状態は次のとおりにする。

| 起きたこと | 配送状態 |
| --- | --- |
| 受信側のセッションの `UserPromptSubmit` の hook の `prompt` が、投入した本文と一致した | `delivered` |
| `codex queue` を起動できなかった（`PATH` にない、本文が 1 つの引数の上限を超えた） | `undelivered` |
| `codex queue` が 0 以外の終了コードで終了した | `undelivered` |
| `codex queue` がシグナルで終了した、または 5 秒以内に終了しなかった | `unknown` |
| `codex queue` が 0 で終了した後、hook で確認できないまま参加が終わった、スレッドが終了した、または既存の上限の 300 秒が過ぎた | `unknown` |

`codex queue` の終了コード 0 だけで `delivered` としてはならない。`undelivered` と判定した後に一致する hook が届いても、`delivered` に変えてはならない。自動で再投入してはならない。

待機中のセッションには新しいターンとして、作業中のセッションには現在のターンの後に届く。作業中のターンを中断してはならない。作業中のターンが 300 秒を超えて続くと、スレッドは `unknown` で終了し、入力はその後で処理される。この動作は Claude Code と同じで、今回は変えない。

`tests/messaging_bridge.test.mjs` に、引数を記録する偽の `codex` を `PATH` に置いて、次を確認するテストを足す。投入の引数に `--resume` がないこと。一致する hook で `delivered` になること。偽の `codex` が終了コード 1 を返すと `undelivered` になること。`PATH` に `codex` がないと `undelivered` になること（引数の上限の超過も、同じ起動の失敗として扱う）。終了しない偽の `codex` で `unknown` になること。終了コード 0 の後、hook が来ないまま `SessionEnd` を受けると `unknown` になること。実機では、Claude Code のメインと Codex のメインの間で、待機中と作業中の両方について提案と返信が往復することを人が確認する。

## 文書

README.md と README.ja.md の「開いている別のメインに相談する」に `messaging enable codex` を足し、次を書く。`PATH` に `node` と `codex` が必要なこと。有効化の後に Codex の `/hooks` で一度信頼するまで参加しないこと（同じ hook を消して書き直しても、信頼は残る）。最初の発言をするまで宛先に出ないこと。画面を閉じてから約 60 秒は宛先に残ることがあること。投入した入力は取り消せず、`codex queue` の実行中は本文がプロセスの引数に含まれること。`codex` をラッパー経由で起動している場合は、`codex queue` にラッパーが余分な引数を付けないようにすること。CHANGELOG.md の `Unreleased` に追加を 1 件書く。特定の利用者の環境にしかないパスやツール名を書いてはならない。

## 任せたこと

- 決定: 一度も発言していないセッションは参加させず、宛先一覧に出さない。実機で、発言前のセッションへの `codex queue` は `no rollout found` で失敗したため。
- 決定: 送信元は `_meta.threadId` と現在の参加から確定する。実機で、対話セッションからの `tools/call` に `threadId` と `sessionId` が付くことを確認したため。
- 決定: 受信した入力は連携用の MCP サーバーが `codex queue` で投入する。実機で、対話画面の中（隔離環境の内側）からも実行でき、その場で処理されたため。
- 決定: hook と連携用の MCP サーバーの対応付けは、共通の親プロセス（Codex の常駐プロセス）で行う。実機で、隔離環境でも通常の環境でも両者が同じ常駐プロセスの子孫として動き、Codex は共通の識別子を環境変数で渡さなかったため。MCP サーバーの直接の親がラッパーの場合があるので、祖先をたどって照合する。
- 決定: 参加は `SessionEnd` の hook か、同じ常駐プロセスに属する連携用の MCP サーバーがすべて終了したときの、早いほうで終了する。常駐プロセスを共有する環境では、画面を閉じた約 60 秒後に `SessionEnd`（`reason: other`）が動いてその画面の MCP サーバーも終了し、常駐プロセスは残った。画面ごとに分かれる隔離環境では、画面と同時に常駐プロセスごと終了した。これより早く知る手段は見つからなかった。
- 決定: MCP サーバーは画面を開いた時点で起動するが、最初の MCP 呼び出しまで自分のセッション ID を知らない。そのため参加は MCP サーバー単位ではなく、常駐プロセス単位で受け付けたセッション ID で管理する。
- 決定: 対話セッションかどうかは、hook と MCP サーバーの祖先をたどって最初に見つかる Codex のプロセスが、unix ソケットで待ち受ける常駐プロセスかどうかで判定する。実機で、対話画面ではどちらも `codex app-server --listen unix://…` の子孫、`codex exec` と ACP アダプタ経由では起動した `codex` の直接の子孫だった。hook の内容には両者を区別する項目がなかった。
- 決定: `peers` のタイトルはセッション ID にする。hook も MCP 呼び出しもセッションの名前を渡さなかったため。
- 決定: 一時切断からの復帰での画面の継続は、`SessionEnd` を受け取っていないことと、同じ常駐プロセスの MCP サーバーの継続で確認する。Codex は画面が開いているかどうかを通知せず、画面を閉じても別のセッションに切り替えても、約 60 秒後に `SessionEnd` が動いたため。
- 決定: 参加中のセッション ID の `SessionStart` では参加IDを変えない。`SessionStart` は圧縮の後にも動くと Codex の文書にあり、開き直しと区別できないため（文書は要約で読んだだけで、実機では試していない）。
- 決定: hook の `cwd` が変わったら、元の参加を終了して新しい参加IDを作る。[参加と宛先](../spec/messaging.md#参加と宛先)が、作業場所を変えると以前の参加は終了すると定めているため。
- 決定: `codex queue` の制限時間は 5 秒にする。Antigravity CLI への投入が同じ 5 秒を使っているため。
- 決定: 本文は `codex queue` の引数で渡し、起動できない場合と 0 以外の終了コードは `undelivered`、シグナルでの終了と時間切れは `unknown` とする。実機で、発言前のセッションへの投入は終了コード 1 で明確に拒否されたため。`codex queue` に標準入力から本文を渡す方法がなく、Antigravity CLI への投入も引数で渡しているため。
- 決定: `messaging status` と `disable` の扱いは他の製品と同じにする。`src/messaging.rs` が全製品を同じ形で処理しているため。
- hook が MCP サーバーに通知する手段（ソケットの名前や置き場所）、`delivered` を待つ間の内部の持ち方は実装に任せる。どの方法でも、上の要求の結果は変わらないため。
