# agentic-connector の仕様一覧

[用語](../CONTEXT.md)と、責務ごとに分けた `spec/` の仕様を参照する。

- [接続と登録](spec/registration.md)：メインへの導入、委譲先の選択と設定変更。
- [メイン間通信](spec/messaging.md)：開いているセッションの選択、提案と返信、停止。
- [マシン間通信](spec/network.md)：Hubへの参加、公開範囲、マシン間の配送と切断。
- [委譲と実行](spec/delegation.md)：並列実行、許可要求、終了と中断。
- [相談の復旧](spec/recovery.md)：記録の範囲、再開と設定変更、保存期限。
- [閲覧記録](spec/activity.md)：委譲・議論・メイン間通信の本文、端末と MCP での閲覧、容量制限と削除。

`changes/` は実装中の変更合意書を置く場所。実装の検証が完了したら該当する合意書を削除する。

## リリース

バージョンの正本は [Cargo.toml](../Cargo.toml) の `package.version` とする。CLI、MCP、利用枠照会のクライアント情報はビルド時にこの値を使う。`Cargo.lock`、`apm.yml`、[変更履歴](../CHANGELOG.md) の最新リリースとの一致は `hk` で検査する。

利用者に影響する変更は `Unreleased` に英語で記載し、破壊的変更は `BREAKING` と明記する。リリース時はバージョン見出しと比較リンクを更新し、CI を通過したコミットに `v<バージョン>` タグを付ける。公開済みのタグは移動しない。
