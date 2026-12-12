# agentic-connector の仕様一覧

[用語](../CONTEXT.md)と、責務ごとに分けた `spec/` の仕様を参照する。

- [接続と登録](spec/registration.md)：メインへの導入、委譲先の選択と設定変更。
- [委譲と実行](spec/delegation.md)：並列実行、許可要求、終了と中断。
- [相談の復旧](spec/recovery.md)：記録の範囲、再開と設定変更、保存期限。

`changes/` は実装中の変更合意書を置く場所。実装の検証が完了したら該当する合意書を削除する。
