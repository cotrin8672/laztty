# 名前付きワークスペースの保存と復旧

[PR 8 の分割案](recovery.md#pr-8-の分割案)の 8b と 8c 共通の契約。復旧は「保存してある木を開く」と「各葉で起動してよいものを決める」の二段階で進める。

## 保存と再開の対象

[保存処理](../../crates/laztty/src/persistence.rs)は自動命名を含むローカルセッションで有効。SSH 共有は対象外。昇格時には OSC 7577 の受付とアプリの再実行を無効にする。既存の候補があっても自動で起動せず、通常シェルを選べる。分離版のローカル起動では、実行ファイルの登録も保存と同じアプリフォルダーを検証する。

- 初回の接続と世代の確定が済んでから、名前の SHA-256 に対応するファイルを公開する。保存先を名前の文字列から直接組み立てない。起動の途中で失敗した場合は、書き手の終了と予約の解放を待つ。
- 書き手はセッション単位で一つ。変更した順に木全体を渡し、書き手が確定した世代番号を進める。比率とフォーカスは先頭の変更から最大 250 ms まとめる。分割、タブ作成、明示終了、子の終了は直ちに書き手へ渡す。全セッションで共有する出力スレッドでは完了を待たず、削除確定時に書き手から通知を受ける。
- 通常保存の再試行は 250 ms 後から始め、共有違反など一時的な障害では最大 5 秒まで間隔を倍にする。終了済みのセッションは一覧から外し、削除の確定を最大 4 回再試行する。再試行中は後から来た配置保存やアプリの再開要求を拒否する。削除が確定するまで成功は返さない。失敗が続く場合は登録とロックを解放し、最後に確定した世代を保持する。保存が残る間は同名で上書きできない。
- 書き込み処理が中断したときはロックと待ち行列を維持して一度だけ処理を再開する。削除中なら削除を続ける。アプリの起動権の消費、終了時の封印、初回の名前公開は自動でやり直さない。
- 0.6 は `%LOCALAPPDATA%\laztty\workspaces\v1` のみを読み書きする。親フォルダーの所有者は本人・Administrators・SYSTEM に限り、それ以外の主体に書き込み権がある場合や再解析ポイントの場合は拒否する。ワークスペースや登録情報の private な子は引き続き本人所有に限る。親を検証できなければ保存・WebView 初期化だけでなく、分離版のローカルサーバー登録・起動も失敗する。エラーのパスと理由を確認し、laztty をすべて閉じてからそのフォルダーを別名で保管し、起動し直す。アプリが既存データの権限を修復したり、別の場所を使用したりすることはない。旧版の代替パス `%LOCALAPPDATA%\laztty-sessions` は検索・移行・削除しない。そこにだけ保存されているワークスペースは 0.6 の復元候補に出ない。
- セッションの変更中にパニックが発生した場合は、そのセッションの書き手への送信を止める。削除の印は付けず、確定済みの世代を復旧用に残す。
- [自動名の整理](../../crates/laztty/src/persistence/retention.rs)は通常権限のローカルサーバー起動後と以降 24 時間ごとに行う。自動で命名したときだけ作る `automatic.json` で対象を識別する。名前の形式からは判定しない。明示名、識別情報のない旧版、使用中、破損や所有者不明の記録には手を付けない。
- 復旧可能な自動名を配布世代をまたいで最終保存日時順に並べ、直近 10 件を残す。それ以外も、最後の保存とその世代の停止を初めて確認した日時の両方から 30 日間は保持する。復旧で保存世代が進むと猶予を数え直す。削除確定済みの自動名は、所有者の終了確認後に件数と期限を問わず整理する。名前と世代を再確認し、管理対象のファイルだけを削除する。最後に保存や稼働中のサーバーが必要としていない旧版の実行ファイルを回収する。
- 索引に載っていない孤立ファイルと、名前を再利用した後の削除済み領域は復旧候補にしない。これらをまとめて回収する処理は未実装。[停止時の試験](recovery.md#pr-8-の通し試験)は隔離したサーバーへの終了通知と強制終了で行った。Windows 自体の再起動と電源断時の永続性は未検証。
- 作成時の作業先と論理レイアウトに加え、設定に応じて [OSC 7577 の再開候補](osc7577.md) を保存する。再実行は候補の消費をディスクに確定してから行う。正常終了を確認できなければ、許可規則に一致していても確認を省略しない。

Windows で `cargo test --locked -p laztty --bin laztty recover`、`cargo test --locked -p laztty --bin laztty persistence` と `cargo test --locked -p laztty-win-ipc security::storage` を実行する。索引置換の前後で子プロセスを終了する試験、起動権の確定前後で強制終了する試験、共有違反を起こして復旧する試験を含む。[変異テストの実行手順](../quality.md)も参照。

## 論理構造と実行状態

[Server::create](../../crates/laztty/src/session_server.rs) は現在サーバーの instance と採番値から ID を作る。これを永続化すると、古い制御クライアントまで新しいセッションに一致する。次の識別子を分ける。

| 識別子 | 寿命・用途 |
| --- | --- |
| workspace_id | 作成時の乱数 128 bit。同じ名前で作り直したときは新規。PR 8 では名前付きセッション一つが一つの論理ワークスペース |
| TabId、PaneId | workspace 内で永続。削除済み ID を再利用しないよう次の採番値も保存 |
| saved_generation | workspace 内の確定済み保存ごとに単調増加。古い書き込みや UI 操作を判別 |
| run_epoch | セッションを作成・復旧するたび更新。現行の `Session::id` と `LAZTTY_SESSION_ID` は実行単位のまま。接続別 ID、layout_revision、入力、画像キャッシュは引き継がない |
| pane_epoch | 保存したペインの世代。候補の消費時に保存内容と照合する |
| record_id | 再開候補一件の永続 ID。変更のない再報告では維持。起動権を消費する単位 |

### 保存形式 v1

[分割木のスナップショット](../../crates/session/src/snapshot.rs)と[保存形式](../../crates/laztty/src/persistence/model.rs)の略記。IPC の `Snapshot` は別の型を使う。

```text
Workspace    { schema_version, workspace_id, name, owner_sid, build_id,
               saved_generation, last_run_epoch, shutdown_state, layout? }
MuxSnapshot  { next_tab_id, next_pane_id, last_location, tabs[], panes[] }
TabSnapshot  { id, active_pane, layout: LayoutNode<PaneId> }
PaneSnapshot { id, kind: Local | SshPlaceholder, start_dir, data: PaneData }
PaneData     { pane_epoch, observed_dir?, resume?, last_attempt? }
Resume       { record_id, confirm, argv[], cwd?, cwd_source, owner_kind: Root | Job,
               reported_at, exit_state, verification_summary }
Attempt      { record_id, run_epoch, outcome: Claimed | Failed | Skipped }
```

- `start_dir` はペイン生成時の作業ディレクトリ。`observed_dir` は端末から報告されたディレクトリ用の任意項目で、現在の復旧では使わない。[再開時の cwd 規則](osc7577.md#windows-での起動)を参照。
- `confirm` が真の候補は個別の確認が必要。この項目がない旧記録も真として読み込む。
- `verification_summary` は受理時の実イメージのパスと、ルート自身・確認できたシェル直下・その他の区分。復旧時の再判定に使う。過去の許可結果は保存しない。PID とハンドル、トークン、MAC、環境一式、起動時の任意コマンド、SSH 接続情報、フォーム、クリップボード、端末モードも保存しない。
- [Multiplexer](../../crates/session/src/mux.rs) は `snapshot(project)` で確定済みの木を返す。`restore(validated, make_slot)` は全タブを一度に再構築し、起動しない。`kukaku 0.1.55` の serde と `LayoutNode::validate()` を利用し、v1 の fixture を固定する。全タブをまたいだ ID 一意性、葉とペインの全単射、所属する active、存在する last、最大 ID より大きい採番値、加算時の桁あふれを確認。読み取りのバイト数・木の深さ・葉数に予算を設定し、境界をテストする。サイズや形式が予算外なら原本を保持する。
- 初期選択は [Live::remember](../../crates/laztty/src/session_server/session.rs) が保持する `last` と各タブの active。復旧後は今までどおり接続ごとの View が選択を持つ。グリッドとセル寸法は復旧した GUI から受け、木の比率から再計算する。

### 起動していない葉

[サーバー](../../crates/laztty/src/session_server.rs)の `Multiplexer<PaneSlot>` は、端末を持つ `Running` と持たない `Dormant` を区別する。復旧時は全ペインを `Dormant` で作り、[復旧処理](../../crates/laztty/src/session_server/session/recovery.rs)が次の待機状態を管理する。

| DormantState | できる操作 | 遷移 |
| --- | --- | --- |
| Waiting | タブ一覧、選択、閉じる、レイアウト計算 | いずれかの View に表示されると通常シェルの起動へ |
| ResumePending | 左クリックで詳細を確認し、再開または通常シェルを選択。キャンセルで保留 | [自動許可または選択](osc7577.md#再開の判断)に従い、候補の消費を確定してから起動 |
| Starting | 状態表示と閉じる。入力は蓄積しない | 完了時に同じセッションの対象ペインが Starting のままなら端末を登録。閉じた後の完了なら生成済みの子を回収 |
| Failed | 通常シェルの起動失敗を表示。左クリックで再試行 | Waiting に戻す。消費済みのアプリは再試行しない |
| SshPlaceholder | SSH の位置を表示。左クリックでローカルシェルを選択 | Waiting に戻す。SSH 接続は再実行しない |

通常の新規作成では最初の端末を起動する。復旧時はローカルペインに候補があれば ResumePending、なければ Waiting で始まる。`off` で復旧した場合は初回の保存で非表示タブを含め全候補が失効する。候補の消費後に[アプリの起動](../../crates/laztty/src/session_server/session/program/start.rs)に失敗すると、該当ペインだけ通常シェルの起動に切り替える。

- [端末専用 mux 操作](../../crates/session/src/mux/terminal.rs) は `TerminalSlot::terminal` を通して稼働中の端末だけをリサイズし、出力と終了を回収する。待機ペインも分割、移動、サイズ変更、閉じる操作の対象になる。待機ペインから分割した場合は新しい側だけに子プロセスを作る。新しいペインやタブの作業先を指定せず、待機ペインに保存したディレクトリが使えない場合は、復旧要求の作業ディレクトリを使う。明示したパスにはこの代替を適用しない。
- [サーバー](../../crates/laztty/src/session_server/session.rs) は選択とフォーカスを接続ごとに記録する。キーの長押しは、最初の押下を受け取った端末にだけ送る。再接続直後などで押下記録がなければ、選択中の端末が稼働中でも繰り返し入力を破棄する。待機ペインの通常入力は破棄し、スクロールへは移動なしと返す。ローカルの未起動ペインには実行中のプログラムがないため、一覧の program は空欄にする。待機ペインだけになってもセッションは継続する。
- [スナップショット](../../crates/session-wire/src/snapshot.rs) は稼働中の `panes` と、ID・矩形・待機状態を持つ `dormant` を区別する。待機ペインがなければ `dormant` は送らない。候補の引数は含めない。[GUI](../../crates/laztty/src/session_window/scene.rs) が待機表示を描き、履歴、端末モード、カーソル、画像キャッシュを持たせない。旧クライアントの扱いは[復旧の入口](#復旧の入口)に従う。

`cargo test --locked -p laztty --bin laztty session_server::tests::dormant` で、2 接続からの選択と削除、JSON・CBOR の往復、分割後の入力先、実プロセス終了後の再接続を確認できる。同梱 ConPTY と実ウィンドウでの確認は `uv run --script tools/check_dormant_window_windows.py`。通常の起動と同じビルド環境を使う。試験は一時的にフォーカスを移し、スクリーンショットと検査結果を `target/measurements/dormant-window` に出力する。

## 保存の手順

1. **所有権を取る。** ユーザー専用の `%LOCALAPPDATA%\laztty\workspaces\v1\` に workspace_id 別の領域を置く。人が付けた名前をパスにしない。[create_private_directory](../../crates/win-ipc/src/security.rs) を使い、既存領域も所有 SID・アクセス権を確認する。親ディレクトリ、ロック、一時ファイル、旧世代も対象。確認不能なら保存と再開を止めて理由を返す。
2. **同時復旧を防ぐ。** 名前と ID の対応を更新する短い排他と、workspace ごとにサーバーが保持する排他ハンドルを分ける。全 build 共通の領域で、所有者の build、PID、生成時刻、instance と endpoint を確認する。[既存のパイプ](../../crates/laztty/src/session_pipe.rs) は build・ログオンに依存する。パイプの不通だけで所有権を奪わない。別ログオンや旧ビルドが生存中なら所在を示し、死活不明なら保留する。PR 8 では別 build への自動移行を行わない。
3. **変更を直列化する。** Session のロック下では変更に連番を付け、不変の保存データを切り出す。ファイル操作、プロセス生成、応答待ちはロックを解放して行う。workspace ごとの書き手は一つ。古い世代の完了を採用しない。保存対象は GUI 操作、CLI 操作、切断中の出力・子終了のすべて。描画通知を保存トリガーにしない。
4. **確定する。** 同じ領域に新世代を作成し、書込、`sync_all`、再読込検証の順で処理する。現在と直前の検証済み世代を指す小さな索引だけを同一ボリューム内で原子的に置換。旧索引が参照中のデータは先に消さない。一時的な共有違反だけ期限付きで再試行し、成功後に古い世代を回収する。失敗なら未確定と明示する。電源断時の保証は実測範囲に限る。
5. **保存を待つ変更を分ける。** レイアウト比率・フォーカス・表示用 cwd の連続変化だけ 250 ms でまとめる。新規候補、更新、clear、reject、終了、明示 close、起動権の消費は直ちに書き手へ送る。重複報告はメモリ上の時刻だけ更新。明示 close は削除確定後に成功を返す。最後の葉と `session close` も削除済みの印を確定してから登録を外す。確定失敗では成功を返さず、再開を保留し再保存する。
6. **不確かな世代を扱う。** 索引のない孤立ファイル、破損、未対応 schema、旧世代は自動採用しない。[索引の検証](../../crates/laztty/src/persistence/disk.rs)に失敗した保存は復旧一覧から外す。旧世代から木だけを複製する救済画面は未実装。正常終了の印がない場合も、最後の確定後に未保存の削除があり得るため自動実行を止め、復旧時に確認する。

### 一度だけ起動する条件

`attempted_in_epoch == 今回の世代` だけでは次回起動時に真にならない。書き手は以下を一つの世代として確定する。

```text
claim(workspace_id, run_epoch, pane_id, pane_epoch, record_id, expected_revision)
    候補と版が一致し、未消費であることを確認
    resume を削除し、last_attempt = Claimed(record_id, run_epoch) を保存
    保存に成功した呼び出しだけに、一度使える起動データを返す
```

確定前に落ちれば未実行。確定後に落ちれば spawn 前でも消費済みで、次回は通常シェルを起動する。起動成功を必ず一回保証することはできない。失敗・辞退・明示破棄で元の候補を戻さない。新しい PTY が自身のトークンで正当な報告を送ったときだけ新しい候補にする。起動直後の再報告とクラッシュが続く場合も未正常終了時の確認を飛ばさない。

「通常シェルで開く」は、対象のペイン ID と候補 ID を確認し、候補の削除と `Skipped` を同じ世代に確定する。成功するまでペインは保留中のまま。保存が失敗したときの再試行はレイアウトだけを保存し、破棄操作は繰り返さない。別の View が変更したレイアウトに古い候補が含まれていても、消費済みの ID を再び候補にしない。

## 復旧の入口

- [session_cli.rs](../../crates/laztty/src/session_cli.rs) に `session recover --list` と `session recover NAME` を追加。前者の JSON は `name`、`saved_at_unix_ms`、`reason`、`generation` だけで、内部 ID は表示しない。同じ Windows ユーザーの読み取れる保存だけを対象にし、稼働中、破損、所有者の終了を確認できない記録は除外する。別ビルドの保存には `different build` と表示し、一覧と明示破棄だけを許す。配布版で検証済みの旧ランタイムが残っていれば、保存時のビルドに処理を引き継ぐ。既存の `session list` の JSON と `attach` の稼働中限定の意味を保つ。同名の保存があれば `new` で上書きせず、復旧または明示破棄のコマンドを案内する。`session recover NAME --discard` は対象 ID と世代を確認して破棄する。
- [session_wire.rs](../../crates/laztty/src/session_wire.rs) に `workspace-recovery-v1` の機能交渉、`ListRecoverable`、`Recover { target, launch }`、`Discard { target }`、待機状態を追加。`target` は名前・ワークスペース ID・保存世代で、操作時に再照合する。明示的な選択には `FocusPane` を使う。通常の Hello とブリッジを区別し、ローカル所有者限定。旧クライアントには既存の稼働セッションだけを見せ、待機葉の描画が必要な接続には更新案内を返す。JSON と CBOR の往復を検証する。
- 新たな所有者を記録する際は、復旧中の ID・世代・実行世代を `restoring` に残す。排他を再取得でき、初回保存がまだ確定していない場合だけ、同じサーバーから再試行できる。初回保存の確定で世代が進むと、この例外は無効になる。
- 復旧は通常の `Create` と同様に新サーバー起動可。復旧要求の `Launch` から現在のシェル、環境、cwd、スタイル、寸法、型付きの設定を受ける。保存した任意コマンドを `default_command` に流さない。`Server::reserve` の Starting と workspace 排他の両方を確保し、検証済みの木と初回 View を登録してから可視葉に起動要求を送る。競合した GUI は稼働セッションへの attach を案内する。
- `Live::remember` と初回 attach で全 View の可視タブの和を求め、Dormant の葉だけ遷移させる。タブを離れても既に動いた子は止めない。再開を有効にしたままなら未選択の候補は次回の復旧まで保持する。同じ ID を維持して Running へ移るときは、選択中でフォーカスのある View があれば新しい端末へフォーカスを通知する。旧 View、同名の別セッション、処理済みの回答は破棄。従来の `Wake` は起動完了時にも通知する。

## 終了とシャットダウン

| 起きたこと | 確定すること |
| --- | --- |
| GUI の切断・最後の View の終了 | 子も候補も残す。切断中も監視する |
| ペイン、タブ、セッションの明示 close | 葉と全候補を削除。待機、起動中、終了猶予中でも優先する |
| 有効な clear・reject | 対象所有者の候補を即時削除。ペインを閉じない |
| シェル配下の所有者が終了 | 2 秒の単調時計タイマーで終了保留。サーバーが通常稼働を続けたら候補を外し、祖先・兄弟を再評価。保留中に異常停止した場合は確認を必須にする |
| 第 1 プロセスが自然終了 | 通常は現行の葉の回収を維持。候補ありなら回収前に ExitPending へ移し、2 秒の猶予満了まで木に残す。シェル配下から直起動したアプリの終了は下記の交代処理へ |
| Windows の終了通知 | 確定前の終了保留を含め保存対象を固定し、サーバー都合で落とす子の exit では消さない。正常停止時に最後の保存を待つ |

[サーバーの非表示ウィンドウ](../../crates/laztty/src/session_server/shutdown.rs)は GUI がなくても通知を受ける。[WM_QUERYENDSESSION](https://learn.microsoft.com/en-us/windows/win32/shutdown/wm-queryendsession) で凍結し、[WM_ENDSESSION](https://learn.microsoft.com/en-us/windows/win32/shutdown/wm-endsession) が真なら期限内に保存、偽なら凍結を解除する。アプリ単体の更新に使う `ENDSESSION_CLOSEAPP` は対象外。強制終了では終了時刻が得られないため、再起動した時刻との差で候補を消さない。

**アプリ終了後のシェル。** [対話シェルに引き渡した Job](osc7577.md#アプリとシェルの統合) は同じシェルに戻る。Job を直接起動した場合は [Session::output_ready](../../crates/laztty/src/session_server/session.rs) の `reap_exited_if` より先に [return_to_shell](../../crates/laztty/src/session_server/session/program/start.rs) が同じ PaneId で通常シェルの起動を予約する。シェルの起動失敗は Failed。元から Root のアプリや通常シェルの終了、明示 close では交代しない。
