# シェル統合

シェルが作業フォルダーとコマンドの区間を通知すると、laztty は次の操作に使えます。

- ペインを分割したとき、元のペインと同じ作業フォルダーで開く
- Ctrl+Alt+左クリックで、コマンドの出力をコピーする
- プロンプト単位で移動する（`action.scrollPrompts`）
- コマンドの終了を通知する（`commandFinished` イベント）

## 有効にする

Nushell では、`config.nu` に次の行を追加します。Windows では作業フォルダーの通知に `osc9_9` を、Unix 系の SSH 先では `osc7` を使います。

```nu
$env.config.shell_integration.osc133 = true
# Windows
$env.config.shell_integration.osc9_9 = true
# Unix 系のホスト
# $env.config.shell_integration.osc7 = true
```

PowerShell では、`$PROFILE` のプロンプトに作業フォルダーと終了コードの通知を追加できます。Bash・Zsh・Fish を SSH 先で使う場合は、接続先のシェル設定に追加します。[Nushell の設定項目](https://www.nushell.sh/book/config_reference.html#terminal-integration) · [PowerShell と Unix 系シェルの設定例](https://learn.microsoft.com/en-us/windows/terminal/tutorials/shell-integration#how-to-enable-shell-integration-marks)

終了通知は [`commandFinished` イベント](../reference/events.md#events)で受け取れます。

## 動作を確認する

ペインで `ls` を実行します。その出力を Ctrl+Alt+左クリックして、出力がクリップボードにコピーできれば成功です。

## デスクトップ通知 { #desktop-notifications }

ペインのプログラムが `OSC 9;本文` または `OSC 777;notify;見出し;本文` を送ると、Windows のデスクトップ通知になります。非アクティブなペインからでも通知し、同じセッションの GUI が複数あれば 1 つだけに届けます。GUI がない間の通知は保存しません。OS の通知設定が優先されます。`OSC 9;4` は従来どおりタスク進捗で、通知は出しません。

```sh
printf '\033]9;ビルドが終わりました\007'
```

通知は端末が表示します。TypeScript の `on(...)` には届きません。
