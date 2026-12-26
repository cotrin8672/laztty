# SSH で使う

SSH で接続したペインを、laztty のウィンドウや名前付きセッションで開けます。

```powershell
laztty --ssh devbox
laztty session new dev --ssh devbox
```

`devbox` は `~/.ssh/config` の `Host` 名です。接続先、認証、踏み台は OpenSSH の設定に従います。タブにはホスト名が表示され、ペインを分割すると同じ接続先の新しいシェルが開きます。

## キーから開く

次の設定では、Ctrl+Shift+1 で `devbox` のタブを開きます。

```ts
import { action, keymap } from "laztty";

keymap.set("n", "<C-S-1>", action.newTab({ ssh: "devbox" }), { desc: "devbox" });
```

## 別の PC のセッションにつなぐ

セッションを動かす PC では `--ssh-share` を付けます。手元の PC からは、`--via-ssh` に接続先のホスト名を付けて操作します。`desktop-home` は OpenSSH で接続できるホスト名か、SSH 設定のエイリアスです。

```powershell
# セッションを動かす PC
laztty session new work --ssh-share
# 手元の PC
laztty session list --via-ssh desktop-home
laztty session attach work --via-ssh desktop-home --take-size
```

`list`・`attach`・`panes`・`split`・`new-tab`・`close` は、手元からは `--via-ssh`、接続先では `--ssh-share` で操作できます。この 2 つのオプションは同時には指定できません。手元の GUI を閉じても、接続先の端末は動き続けます。

接続先では `laztty session attach work --ssh-share` で画面を開き、`laztty session close work --ssh-share` で終了します。手元と接続先には同じビルドの laztty を使います。接続先では、セッションを作った版と同じ `laztty.exe` を PATH から起動できる必要があります。

| オプション | 何をするか |
| --- | --- |
| `--ssh` | 手元の laztty に、SSH で接続したペインを開く（`laztty --ssh HOST`・`laztty session new NAME --ssh HOST`） |
| `--via-ssh` | 接続先の PC で動く laztty のセッションを、手元から操作する |

オプションの一覧と出力は [README の「別の Windows PC から名前付きセッションに接続する」](https://github.com/cotrin8672/laztty/blob/dev/README.md#別の-windows-pc-から名前付きセッションに接続する) を参照してください。
