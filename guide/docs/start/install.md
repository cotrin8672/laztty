# インストール

## 動作環境

- Windows x64。
- 配布版にはペイン内の WebView 用に CEF が同梱されています。`cef/` ディレクトリも一緒に配置してください。

## Scoop でインストールする

Scoop でインストールできます。bucket の追加は初回だけです。

```powershell
scoop bucket add laztty https://github.com/cotrin8672/laztty-packages
scoop install laztty/laztty
```

更新は `scoop update` のあとに `scoop update laztty` を実行します。

0.7.0 以前に `https://github.com/cotrin8672/laztty` を bucket として追加した場合は、bucket を一度入れ直します。インストール済みの laztty と設定はそのまま残ります。

```powershell
scoop bucket rm laztty
scoop bucket add laztty https://github.com/cotrin8672/laztty-packages
```

## ZIP でインストールする

[最新リリース](https://github.com/cotrin8672/laztty/releases/latest)から `laztty-windows-x64.zip` を取得して展開します。ZIP 版は展開したフォルダーで `.\laztty.exe` を実行します（以降の `laztty` は読み替えます）。

## 起動を確認する

`laztty` を実行します。組み込み設定では `nu` を使い、見つからない場合はコマンドプロンプト（`%COMSPEC%`）で起動します。別のプログラムを開くには `laztty -- powershell.exe` のように `--` の後へ書きます。

成功の目安: ウィンドウが開き、シェルのプロンプトが表示されます。

## アンインストールする

`scoop uninstall laztty` を実行します。ZIP 版は展開したフォルダーを消します。設定 `%USERPROFILE%\.config\laztty` は残るので、不要なら手動で削除します。

次は[はじめの 5 分](quickstart.md)へ進んでください。
