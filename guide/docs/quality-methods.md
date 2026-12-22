# テスト結果の読み方

[品質レポート](https://cotrin8672.github.io/laztty/quality/)は、**このコミットの CI** と **別の実行で得た証拠** を分けて表示します。公開ページの計測元は `main`、PR のプレビューはその CI のコミットです。たとえば Kani の実装が `dev` にあっても、公開ページに表示した版で Kani が走ったことにはなりません。

## 同じ WebView を、違う角度から確かめる

| 知りたいこと | 実装されている検査 | 結果の限界 |
| --- | --- | --- |
| 登録・配置・削除を繰り返しても矛盾しないか | [proptest の状態モデル](https://github.com/cotrin8672/laztty/blob/dev/crates/terminal-core/src/orzma_v2/tests/model.rs)は操作のたびに返答・配置・親子関係・使用バイト数を、端末本体とは別の実装で計算して照合する。 | 生成した操作列の検査で、すべての操作列を証明するものではない。 |
| Unicode マーカーから誤った矩形ができないか | [Kani の証明](https://github.com/cotrin8672/laztty/blob/dev/crates/terminal-core/src/orzma_v2/placeholder/kani_proofs_tests.rs)は ID の往復、座標表の逆引き、隣のセルからの継承、小さなグリッドの穴の有無を検査する。ウィンドウの座標計算にも別の証明がある。 | ハーネスの入力・前提・境界内の性質であり、画面に描いた結果の証明ではない。 |
| パーサーが入力の区切りを誤解しないか | 保存済みの APC を一括・分割で再生する。新規入力を探す fuzz 実行では、制御ヘッダー（`orzma_wire`）と圧縮本文（`orzma_deflate`）も対象になる。 | corpus の再生と探索は別。探索も時間・回数に上限があり、成功は不具合がない証明ではない。 |
| そもそもテストが間違いを見抜くか | [Orzma の変異検査](https://github.com/cotrin8672/laztty/blob/dev/docs/quality.md#テストが誤りを検出できるか)は対象の条件や演算を変えて同じテストを走らせる。 | 生存は要調査。コンパイルできない変異、タイムアウト、同等と認めた変異は、テストが捕捉した件数ではない。 |
| 配ったものを実際に操作できるか | Windows の Desktop E2E は配布 ZIP から起動し、WebView が表示されるか、クリックが届くかなどを実ウィンドウで確認する。 | 別のコミットの E2E や、Windows のビルド成功だけでは、この ZIP の動作確認にはならない。 |

並行処理には [Loom のモデル](https://github.com/cotrin8672/laztty/tree/dev/crates/laztty/tests)があります。通知と終了の順序を変え、再描画・再同期・ログオフ・保存の通知が失われないかを確かめます。モデルに含めていない OS やディスクの動作は対象外です。Miri と AddressSanitizer は、選んだ Rust のテストで**実行した経路**のメモリ操作を調べます。いずれも Windows の実画面テストの代わりにはなりません。

## 実行したかを確かめる

- **今回の CI 検査：** Kani や Miri などは変更箇所によって選ばれます。proptest は単体テストと一緒に走るため、ソース内の性質の数とワークスペーステストの実行結果を表示します。「スキップ」や「前回の値」は今回の成功ではありません。行カバレッジは通った行、認知的複雑度は制御フローの読みづらさの指標です。
- **別の実行で確認した結果：** Runtime quality の定期・手動の実行と、配布 ZIP を実際に検査した Desktop E2E の記録を分けています。定期・手動の fuzz 探索と、PR の保存済み入力の再生を混ぜて数えません。履歴がないときは元の Actions で確認してください。
- **実装と再現手順：** [検査コマンド・対象・判定条件](https://github.com/cotrin8672/laztty/blob/dev/docs/quality.md)、[テストの棚卸し](https://github.com/cotrin8672/laztty/blob/dev/docs/test-inventory.md)、[Orzma プロトコル](protocol/orzma-v2.md)。開発中の PR や別の SHA の結果を、公開版の検査実績に加算しません。
