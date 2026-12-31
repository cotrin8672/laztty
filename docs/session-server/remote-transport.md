# SSH 自動再接続と Session Server への QUIC 直接接続

origin/dev の dda86e9d を基に実装。通信プロトコルは v4。両端で同じビルドを使う。[実測](#実施済みの通信実験)はストリーム分離の効果だけを調べたもの。

```text
ローカル       GUI ── Named Pipe ──────────────────→ Logon Server
SSH            GUI ── ssh.exe ── bridge ── Pipe ──→ SshShare Server
QUIC 接続準備  GUI ── ssh.exe ── bridge ── Pipe ──→ SshShare Server
QUIC 通信      GUI ═══════ 直接 QUIC ═════════════→ 同じ SshShare Server
```

**SSH で相手と権限を確認し、選んだ経路で一度だけ attach する。** QUIC 接続が成立したら準備用の SSH を閉じる。Session Server が持つセッション、PTY、mux、Ghostty はどの経路でも同じ。接続が切れたら初回と同じ関数を、接続先のセッション ID を指定して呼ぶ。

## 使い方

```sh
# 接続先で共有セッションを作る。IP は接続先の Tailscale IP の例
laztty session new work --ssh-share --quic-listen 100.64.0.10:50000

# 手元で実行。従来の指定で SSH 自動再接続が有効
laztty session attach work --via-ssh desktop-home
laztty session attach work --via-ssh desktop-home --transport auto
laztty session attach work --via-ssh desktop-home --transport quic
```

- 省略時は ssh。UDP を試さない。auto は待受なし、または QUIC の接続確立前に UDP 到達期限を過ぎたときだけ SSH を選ぶ。quic は直接接続必須。稼働中の経路変更はせず、通信断後に再選択する。
- 共有サーバーの所有者が --quic-listen を付けたセッションだけを直接接続の対象にする。複数セッションで同じ待受を共有する。既存の SSH 専用セッションはそのまま。通常起動、ローカル attach、list、close、制御 CLI、ペイン内の ssh には適用しない。
- 指定した IP とポートをそのまま接続先として通知できる環境を想定する。Tailnet の通信許可と OS の UDP 受信規則は利用者の設定に従う。ワイルドカードやポート 0 は拒否。ポート転送やファイアウォール変更は行わない。ProxyJump などで直接届かない場合は SSH を使える。

## 1. SSH だけで再接続を完成させる

### 入口と接続の同一性

[session_cli.rs](../../crates/laztty/src/session_cli.rs) の SessionCommand::Attach にだけ --transport を追加し、--via-ssh を必須条件にする。共用の RemoteTargetArgs に追加すると list や close にも出てしまう。open_session_window のうち Target::Ssh の GUI だけを次の関数へ分ける。ローカル経路と host::run_connecting の引数型は維持する。

```text
Remote::connect(self, filter, preferred_pane?, take_size, cancel) → SessionClient
  SSH 接続と Hello                  with_connection と共通の session_bridge::connect
  経路選択                         ssh では何もしない。QUIC は §2
  AttachRemote                     name と期待 ID を照合し、実際の ID を返す
  WatchShellEvents                 現在の設定から作った filter
  TakeSize                         明示された初回のみ
  prepare_window                   既存の StartWindow
```

- [session_wire.rs](../../crates/laztty/src/session_wire.rs) に AttachRemote { name, expected_id, preferred_pane, window, attempt } を追加する。成功は既存の Reply::AttachedSession { name, id, ssh_share }。既存の Attach、AttachedSession 要求とローカル用 [attached_session()](../../crates/laztty/src/session_client/local.rs) は維持する。互換性判定は同一ビルド検査を残し、[wire 版](../../crates/session-wire/src/lib.rs)を両端一緒に進める。
- [session_server.rs](../../crates/laztty/src/session_server.rs) の serve と QUIC 受信処理は attach_remote を共有する。既存の Request::Control の取得・ID 照合を共通関数にし、同じ Arc のまま attach する。ID はサーバー起動単位の instance と key.id の組。初回だけ expected_id を省略できる。再接続で同名の別セッションに触れない。新規作成、コマンド実行、ワークスペース復元は呼ばない。
- [session_client.rs](../../crates/laztty/src/session_client.rs) の SessionClient に任意の再接続条件を載せ、[AttachedWindow::create](../../crates/laztty/src/session_window.rs) が start の前に取り出す。保持するのは SSH 接続先、名前、確定 ID、経路指定、ウィンドウ識別子。SessionClient::exchange は現在 Reply::Ok でのみ session_name を保存するため、AttachedSession の応答からも名前を設定する。入力、初回の起動要求、TakeSize は保存しない。再接続の結果が最初の画面より先に切れても確定 ID は失わない。

### 古い SSH が相手側で生きている場合

同じセッションに複数 GUI が接続できる。セッション名やユーザー名で一括切断しない。

1. GUI はウィンドウごとにランダムな識別子を一つ作り、接続試行ごとに番号を増やす。[View](../../crates/laztty/src/session_server/view.rs) にリモートだけ (window, attempt) を持たせる。認証には使わない。
2. [Session::attach / detach](../../crates/laztty/src/session_server/session.rs) の live ロック内で既存の views から同じ window を探す。同じか古い試行を拒否。新しい試行では新しい attachment ID を払い出し、旧 view の押下、購読、ページ、保留要求を既存の detach 処理で解放する。ロックを再取得しないよう後始末を共通関数に切り出す。旧 View に保持した中止ハンドルを取り出し、ロックを解放してから Pipe::cancel または Connection::close を呼ぶ。サーバーに切断履歴を保存しない。
3. 再接続時は最後に描画した [Scene.active](../../crates/laztty/src/session_window/scene.rs) を preferred_pane として渡す。旧 view が消えていても、そのペイン ID から現在のタブを引き直して新しい view の location に使う。並び替わり得るタブ番号は送らない。対象が消えていれば通常の選択に戻して変更を表示する。旧 view がまだサイズ所有者なら共通の解放処理へ引き継ぎ先の新 ID を渡す。別 GUI への一時的な所有権移転と apply_geometry を挟まない。通常の detach なら従来どおり次の所有者を選ぶ。dnd.detach は従来どおりロック外で行う。
4. 失効後の入力は既存の [Live::apply](../../crates/laztty/src/session_server/session/command.rs)、apply_scroll、[Surfaces::request](../../crates/laztty/src/session_server/surface.rs) が登録済み ID を検査する。重複する検査は増やさず、旧 ID の操作が失敗することをテストする。古い Attachment::drop は古い ID にしか作用しない。応答喪失後に別試行が成功しても古い結果は GUI が破棄する。切断前にサーバーが受理した操作は取り消せないため再送しない。

### ウィンドウの寿命と失敗処理

[session_window.rs](../../crates/laztty/src/session_window.rs) にリモート時だけ再試行状態を持たせる。タイマーと結果の処理は session_window/reconnect.rs にまとめる。固定の待機列を試行回数で引き、末尾で止める。起床は既存の GUI の期限に集約できるため、backon や別の再試行タスクは追加しない。

| 状態 | 実行箇所と操作 |
| --- | --- |
| 接続中の通信断 | 終了の確定は View の受信側に集約。書込失敗や他レーンの EOF は送信を止め、View が最後の応答を読み切るまで短い期限を設ける。Ended は正常終了、それ以外の EOF・期限切れは通信断。確定後だけ Disconnect::close で一度だけ中止し、後発のエラーで上書きしない |
| 待機 | GUI は最後の Scene を描画専用に保持して「再接続中」を表示。dispatch で入力と送信を伴うタイマー・スクリプトを止め、再描画、最新寸法の記録、閉じる操作は許可。サイドバー操作も同じ入口で止める。[Surfaces](../../crates/laztty/src/session_window/surfaces.rs) は Closed を送る close_surface を通さず、generation を維持し pages、failed、targets を解放。IME、遅延キー、ドラッグ、ホイール補間、選択、履歴モード、クリップボード要求、古いシェル通知を破棄 |
| 再試行 | GUI の既存の次回起床期限に合わせて即時、1、2、4、8、以後最大 15 秒。接続処理はワーカー 1 件だけ。結果はチャネルと Wake で戻す。閉じたら待機も接続も中止。古い試行の結果は drop |
| 同期中 | create から client.start と通知登録を切り出して再利用。古い WindowConnection を丸ごと交換し、通知フラグも新しくする。フォーカスと希望寸法を再通知。last_resize と displayed_layout を消し、最初の PollCells は after=None。新接続の最初の Snapshot が来た時点で旧ペインの画像を renderer から解放して self.scene.take()。update_from_server の通常の初回処理で revision 判定、Scene::decode、フォーカス中の Input::Focus(true) を通す。WindowConnection::focus はウィンドウ状態の通知だけで端末のフォーカスは戻らない。同期中もフォーカスの変化を記録し、最初の画面を受け取った後の変化は端末にも通知する。ソフトウェア描画の再試行期限は入力停止中も処理し、描画後に入力を再開 |
| 終了 | 明示終了と Reply::Ended は通常終了。別 ID、セッション消滅、認証・ビルド・プロトコル不一致は理由を表示して再試行を止める。入力結果が不明な場合は画面を確認できるようにする |

[session_bridge.rs](../../crates/laztty/src/session_bridge.rs) の固定コマンド、BatchMode、厳格なホスト鍵確認、起動期限、stderr 回収、Process::cancel を使う。with_connection の開始時からキャンセルできるようにし、起動中に閉じても ssh.exe を回収する。ServerAliveInterval=15 と ServerAliveCountMax=2 は通信断の検出に使われ、再試行間隔とは別。StartWindow 後に初回全画面が届かない場合も期限で中止する。

初回起動の失敗は従来どおり通知する。一度接続したウィンドウでは EOF、リセット、起動期限超過、DNS や踏み台の一時障害を再試行する。SSH の終了コード 255 は原因を特定できない。明確な認証拒否、ホスト鍵不一致、型付きのサーバー拒否、プロトコル違反は停止。原因不明の SSH 起動失敗は診断を表示して連続 3 回まで再試行し、その後はF5 による手動再試行に切り替える。全画面を復元した時点で回数を戻す。

購読条件は毎回 [apply_session_config](../../crates/laztty/src/session_window/config.rs) と同じく現在の options.shell_handlers.filter() から作り、desktop_notifications を有効にする。切断中の設定変更と WM_SETTINGCHANGE は再読込待ちの印と最新のテーマだけ残し、期限を起床候補から外す。同期後に一度だけ通常の再読込を通す。共有配色は reload_settings の最古の現存 view、シェル既定値は最古のホスト view という既存規則を保つ。

## 2. QUIC は共有サーバーで直接受ける

### 待受と認証

1. [session_cli.rs](../../crates/laztty/src/session_cli.rs) の New に --quic-listen を追加し --ssh-share と組にする。指定した場合だけ Request::CreateShared を送る。未指定なら既存の Request::Create を維持する。Server::serve がパイプから確定した Scope::SshShare かつ host_desktop=true の所有者だけが設定できる。BridgeHello、Guest、Logon、ネットワークからの設定は拒否する。
2. [Server::run](../../crates/laztty/src/session_server.rs) では現在の session_pipe::listen を残す。初回の待受指定で UDP を bind し、同一サーバーでは同じアドレスを再利用する。別アドレスと bind 失敗は PTY 起動前に返す。待受は Weak<Server> を持つ。予約と終了の競合は下記の既存レジストリで扱う。
3. GUI は既存の SSH 接続で Hello 後、Attach より前に PrepareQuic { name, expected_id } を送る。既存の __session-bridge はそのまま転送する。既に bridge を知る Server::serve が request_as の手前で PrepareQuic を処理する。BridgeHello、未 attach、対象セッションの共有許可、期待 ID を確認する。host_desktop=false だけではローカル Guest も含む。SSH 接続 1 本につき準備要求は 1 回に限定する。応答は接続先 IP:port、サーバー証明書、確定 session ID、一回限りの接続用トークン。ここでは view を作らない。
4. GUI は SSH で受け取った証明書だけを信頼し、待受 IP を検証する。接続用トークンは getrandom::fill で 32 バイト生成し、対象セッション ID に限定する。未使用分は件数を制限し、10 秒または準備接続の終了で破棄する。ログ、引数、設定ファイルに出さない。
5. TLS 確立後、先頭の QuicHello { version, build, token } を検査し、トークンを一度だけ消費する。SessionClient::handshake は先頭の要求だけを経路別にし、Reply::Hello の版とビルド検査を共有する。QUIC は host_desktop=false。汎用の request_as を通さず、対象 ID に固定した AttachRemote を一度だけ受け、任意の WatchShellEvents、初回の Command::TakeSize、StartWindow の順に限定する。既存の各処理を呼び、serve_window へ合流する。管理要求、別セッションへの Attach、任意の Command は開始前に拒否する。
6. QuicHello 成功後に準備用 SSH を閉じ、QUIC 上で §1 の AttachRemote へ進む。以後 SSH プロセス、bridge、Named Pipe は通信に参加しない。QUIC が生きている間は SSH を監視しない。接続が失われたら新しい SSH からやり直す。古いトークンを使い回さない。

**待受の寿命**

Server::reserve で Starting と Running に共通の key.id を quic::Registry の enabled に登録する。作成失敗も通常終了も remove で処理し、sessions ロック下で予約と稼働の両方を確認する。対象がゼロなら Endpoint::set_server_config(None) で新規受付のみ停止する。サーバー終了までは同じ UDP ソケットを保持し、次の予約で受付を再開する。ポートは残るが再 bind の競合と接続数の別管理がなくなる。ハンドシェイクや終了待ちはロック外で行う。

**auto の分岐は attach 前だけ。** 待受無効または UDP の接続期限切れなら QUIC 試行を中止し、開いている SSH で AttachRemote を送る。Server::serve に発行したトークンのハンドルを 1 件だけ持ち、同じ SSH の次の要求を処理する前と drop 時に取り消す。QUIC 側の消費と同じ排他処理で先着を決め、消費済みなら SSH attach は拒否して試行をやり直す。予約枠の上限とこの競合には RetryQuic を返し、新しい SSH で再試行する。準備時に ID が確定した場合は SSH でも同じ ID を要求する。証明書不一致、トークン拒否、権限違反、版違いは停止。準備中に SSH 自体が切れたら両方を中止し、QUIC 確立後は QUIC 自体が切れたときだけ新しい試行に戻る。どの時点でも同時に二経路へ操作を送らない。

### 採用する API と変更先

[crates/laztty/Cargo.toml](../../crates/laztty/Cargo.toml) と Cargo.lock に追加した Windows 依存は次のとおり。

| 使用箇所 | 依存と機能 |
| --- | --- |
| client と server | quinn 0.11.12 は default-features を無効にし runtime-tokio と rustls-ring を有効化。TLS の型は quinn::rustls を使用。tokio-util 0.7.20 は io-util と rt（起動期限タスクに AbortOnDropHandle を使用） |
| server のみ | rcgen 0.14.12 を optional にし server から有効化。秘密鍵の生成はサーバー内で完結 |
| 既存依存 | Tokio 1.55.1、getrandom、laztty-win-ipc、laztty-wire を流用。SSH は既存の ssh.exe に任せ、認証設定を読み直す別の SSH 実装を持たない |

**接続と受付。** サーバーの待受と認可は session_server/quic.rs、両端の設定と GUI の接続は session_quic.rs に置く。以下の時間、件数、容量は検証開始値。実測で調整する。

| 場所 | 呼ぶ API と扱い |
| --- | --- |
| 共有サーバーの初回予約 | `rcgen::generate_simple_self_signed` に待受 IP 文字列を渡し IP SAN を作る。`ServerConfig::with_single_cert` と `Endpoint::server` で bind。再開時は保存した設定を `set_server_config(Some(config))` に渡す |
| 受付待ち | [ServerConfig](https://docs.rs/quinn/0.11.12/quinn/struct.ServerConfig.html) の `max_incoming(32)`、`incoming_buffer_size(65536)`、`incoming_buffer_size_total(1048576)` を適用。対象は accept 前の Incoming。バッファ上限は先頭パケットを除く |
| 受付後 | `Endpoint::accept` が返す Incoming ごとに Tokio の `Semaphore::try_acquire_owned` で未認証枠を確保（例 8 件）。空きがなければ `Incoming::refuse`。空きがあれば別タスクで `Incoming::accept` の Connecting を await。TLS と QuicHello を合わせて `tokio::time::timeout` で 5 秒に制限し、成功・失敗とも permit を解放。未認証の相手ごとに OS スレッドを作らない |
| GUI の接続 | 空の `rustls::RootCertStore` に SSH で得た証明書だけを add し、[ClientConfig::with_root_certificates](https://docs.rs/quinn/0.11.12/quinn/struct.ClientConfig.html#method.with_root_certificates) に渡す。`Endpoint::client` は同じ IP ファミリーのポート 0 に bind。`connect_with(config, addr, &addr.ip().to_string())` の Connecting を 3 秒以内に await。0-RTT は使わない |
| auto の期限 | 上の 3 秒を超えたら接続試行を破棄し、まだ生きている SSH を利用する。即時の設定エラー、TLS 拒否、QuicHello 送信後の無応答を UDP 不通と混同しない。準備全体は既存の SSH 起動期限内に収める |

GUI の [SessionClient::direct](../../crates/laztty/src/session_client/remote.rs) は現在の wire::write で QuicHello を送る。サーバーでの QuicHello の読み取りには `RecvStream::read_exact` を使い、既存 [codec](../../crates/session-wire/src/codec.rs) の 4 バイト長と JSON を共有する。未認証時は長さを割り当て前に 4 KiB に制限し、QuicHello だけに復号する。冒頭の長さは u32::from_le_bytes、本体は既存 JSON と同じ serde_json::from_slice で読む。認証後に同じストリームを既存の同期処理に渡す。同期 I/O を timeout 付きタスクで包むだけでは読み取り待ちが残るため、初期設定の期限切れは接続を閉じて解除する。

**ストリーム数と通信の生存確認。** 両端の `transport_config` に [TransportConfig](https://docs.rs/quinn/0.11.12/quinn/struct.TransportConfig.html) を設定する。`max_concurrent_bidi_streams` と `max_concurrent_uni_streams` は相手が開始できる同時本数を指定する。サーバーでは順に 1 と 0、GUI では 0 と 3 とする。認証後も追加の双方向接続を処理しない。両端で `datagram_receive_buffer_size(None)` とし、全レーンを信頼性のあるストリームで運ぶ。

- 両端の `max_idle_timeout` は 30 秒。現在は最大 250 ms の long poll が継続するため `keep_alive_interval` は既定の None。専用 heartbeat は追加しない。将来 poll を休止するときだけ片端で idle timeout より短い間隔を検討する。接続が生きていても初回画面が届かない場合は §1 の期限で検出する。
- 再送、輻輳制御、順序復元、MTU 探索は Quinn に任せる。PoC の欠損注入用の MTU 探索無効化は製品に移さない。`stream_receive_window`、`receive_window`、`send_window` は既定値から始め、素材が他レーンを圧迫した場合だけ計測して調整する。これらはアプリ側の復号サイズ上限を代替しない。

### 既存の送受信処理を共有する

[Connection](https://docs.rs/quinn/0.11.12/quinn/struct.Connection.html) の `open_bi` 後は GUI が必ず先に QuicHello を書く。書くまでサーバーの `accept_bi` は完了しない。StartWindow 成功後、サーバーは `open_uni` ごとに種別をすぐ書き、GUI が `accept_uni` で受ける。素材が最初に発生するまで種別の通知を遅らせない。`SendStream::set_priority` でサーバーの各ストリームに最初に書く前に View と Control を 1、Asset と Image を 0 にする。高い値が先に送られるが、帯域の予約はない。

| QUIC ストリーム | 既存の内容 | 変更 |
| --- | --- | --- |
| 双方向 1 本 | Hello、Attach、StartWindow までの要求と応答。以後、上りは Request、下りは View | 分割、リサイズ、キー、貼り付け、PollCells を送信順に維持。下りは WindowReply のまま |
| 下り Control | PagePush::Closed | 素材を待たずに閉じる。閉じたページ宛ての応答は破棄 |
| 下り Asset | PagePush::Asset | WebView 素材の専用送信。ページ世代と要求 ID を照合 |
| 下り Image | Kitty 画像本体 | 次節の変更と同時に使用。位置情報は View に残す |

- [session_server/window.rs](../../crates/laztty/src/session_server/window.rs) の serve_window に渡す Pipe 依存を「要求の Read、各レーンの Write、中止処理」に限る。receive_window は Read を取る。Named Pipe は従来の共有 writer、QUIC は別々の writer。既存の poll 用スレッドと [delivery.rs](../../crates/laztty/src/session_server/window/delivery.rs) の送信スレッドが各自の出力先へ直接 write_window する。共通の出力ロックを QUIC に持ち込まない。
- [laztty_win_ipc::shared_runtime()](../../crates/win-ipc/src/runtime.rs) の Handle を使う。Quinn の SendStream と RecvStream はそれぞれ Tokio の AsyncWrite と AsyncRead に対応する。同期ワーカーの入口で [SyncIoBridge::new_with_handle](https://docs.rs/tokio-util/0.7.20/tokio_util/io/struct.SyncIoBridge.html#method.new_with_handle) を各ストリームに一度だけ適用し、そのまま既存の Write と Read に渡す。block_on は接続・ストリーム開設と終了待ちに限る。GUI と Tokio ワーカー上では同期入出力を呼ばない。
- [session-wire/src/window.rs](../../crates/session-wire/src/window.rs) の WindowReader::read から「1 メッセージ完成まで読む」部分を切り出す。現在は push の後も View まで待つため、そのまま Asset 専用に使えない。既存の長さ、連番、継続、サイズ制限を共有する。番号や到着順を仮定しない。重複・未知の種類・ヘッダーとの不一致は拒否。View は単方向ストリームの到着を待たずに読める。
- [SessionClient::start](../../crates/laztty/src/session_client.rs) は既存の送受信ワーカーを残し、QUIC 時だけ追加の下りを独立して読む。WindowWorker::read から View 適用を切り出し、push は既存の receive_webview へ送る。画面の復元後だけ poll を進める。受信済み Closed に遅れた素材は [surfaces/protocol.rs](../../crates/laztty/src/session_window/surfaces/protocol.rs) で除外する。
- [Backlog](../../crates/laztty/src/session_server/window/delivery/backlog.rs) のバイト上限と素材送信許可、GUI の過負荷時 503 を再利用。中継用のパケットキューや独自クレジット通知は不要。

### 終了と再接続の境界

- **通常終了と拒否。** 開始時の拒否では `SyncIoBridge::into_inner` で SendStream を回収し、[finish と stopped](https://docs.rs/quinn/0.11.12/quinn/struct.SendStream.html#method.stopped) を使う。stopped の Ok(None) は相手の QUIC 層が受信を確認した段階。直後に強制終了するとアプリが読む前に捨てられ得る。通常の Ended では View の writer を drop して FIN を送る。GUI は Ended または拒否を読み取ってから閉じ、サーバーは補助ストリームを保持したまま `Connection::closed` で相手の切断を待つ。最終送信から合計 2 秒を猶予とし、超過時のみ強制終了する。独自の終了 ACK は追加しない。
- **中止。** 既存の ConnectionLifetime と Disconnect::close に QUIC 時の `Connection::close` を登録し、同期ワーカーの待ちを解除する。接続前は SSH とその試行専用の Endpoint を閉じ、進行中の Connecting を中止する。中止後に登録された処理も直ちに止める。接続ごとに共有サーバーの Endpoint を閉じない。`Endpoint::wait_idle` はプロセス終了時の送信待ちに限る。キャンセル用の状態を別の CancellationToken と二重管理しない。
- **エラー。** 同期側の I/O エラーは `Connection::close_reason` と照合する。[ConnectionError](https://docs.rs/quinn/0.11.12/quinn/enum.ConnectionError.html) の TimedOut と Reset は稼働後の再接続対象。未認証枠が一時的に埋まった際の ConnectionClosed(CONNECTION_REFUSED) も再試行する。LocallyClosed は中止元の判断を維持する。VersionMismatch、TLS・プロトコル違反は停止。ApplicationClosed は理由コードと最後の View を優先する。単一レーンだけの EOF で理由が未確定なら §1 の終了猶予を適用する。

### Kitty 画像は不足分だけ要求する

SSH とローカルは従来どおり画面に画像本体を含め、PollCells.after で受信を確認する。QUIC で別送する画像は View に参照と配置だけを入れる。初回の画像表示には約 1 往復増えるが、サーバーに GUI のキャッシュ状態を複製せずに済む。

1. [frame/images.rs](../../crates/session-wire/src/frame/images.rs) の FrameImages::encode で既に作る WireImageKey と画素の Arc を使う。サーバーの poll ワーカーは直近に送った Snapshot に含まれる画像だけを保持する。別送分には confirmed_images と in_flight_images を使わない。
2. [Images::snapshot](../../crates/laztty/src/session_client/remote.rs) が WindowReceiver::resolve の前に別送分の参照と配置を分離する。未着分も寸法から計算したバイト数と配置数を上限に含める。セルの復元に成功した画面と一緒に配置を確定する。受信待ちと GUI が取得した画面の配置を分け、後着の画素は現在表示する revision と一致する配置にだけ反映する。
3. WindowWorker::begin_poll で不足があれば次の PollCells を PollImages に置き換える。サーバーは新しい View を採取する前に、前の Snapshot にあるキーだけを Image 送信側へ渡す。新しい画面がなくても要求を処理する。送信完了を poll が待つことはない。画像の受信確認やキャッシュ追い出し通知は追加しない。
4. [WebView 素材要求](../../crates/laztty/src/session_window/surfaces/protocol.rs) と同じく件数を制限し、バイト予算内で要求する。GUI は一度に 1 バッチだけ要求し、全件の受信後に次の poll で最新世代を選ぶ。切断で全枠を破棄する。後着した画素は検証後に WireImagePixelCache へ格納し、配置が残るペインだけ再描画する。画面 revision は変えない。
5. [アニメーション](../../crates/terminal-core/src/ghostty/images.rs) では内容の generation がコマごとに進む。転送中のコマを常に最新世代との不一致で捨てると永久に空白になり得る。連続再生中は要求したコマとその配置を対で完成させ、次の完成まで維持する。欠落した中間コマは飛ばす。削除、別画像への置換、画面切替、配置変更では古い描画を除去する。画像 ID 単独では再利用を判別できないため、連続再生と判定できる場合に限る。[現行の Image](../../crates/terminal-display/src/lib.rs) に再生単位の識別子はない。そこで next_image_delay_ns があるペインは既存の画素同梱経路を維持する。

## 3. 変更順と完了条件

| 順 | 検査する経路 | 合格条件 |
| --- | --- | --- |
| 1 | SSH 自動再接続 | 隔離した Windows セッションで Neovim に未保存の文字を入れ、対象の ssh.exe だけを停止。HWND、リモート PID、未保存内容が同じ。切断中の出力が履歴に残る。同一ペインで Focus とシェル通知が戻り、切断中の設定変更を一度反映。Enter、貼り付け、分割、フォーム回答を二重実行しない |
| 2 | 同一性と競合 | 2 GUI の片方だけ再接続。旧 view の有無とタブ並べ替えの両方で元のペイン ID に戻る。旧入力と detach が遅れても他 GUI に一瞬もサイズが移らない。旧ページの失敗後も同じ ID の新ページが開く。初回画面直前の再切断、同名再作成、Ended、起動中のキャンセルも検査 |
| 3 | QUIC 直接接続 | 2 GUI が同じ UDP ポートに接続。準備用 ssh.exe と bridge の終了後にも描画と入力が続く。Logon は待ち受けない。作成中の並行終了と失敗、同一ポート再利用を検査。期限切れ・再利用・別セッション向けトークン、偽の証明書、管理要求を拒否し、理由が届く。UDP 遮断時は auto だけ SSH に戻る。準備中の SSH 切断と遅延した QUIC 応答で二重 attach がない |
| 4 | 独立した配送 | 素材送信を止めてもキー入力と View が進む。閉じた WebView が復活しない。画像転送がコマ間隔より遅くても表示が進み、削除や ID 再利用で旧画像が復活しない。静止画・再接続後の配置と画素を SSH と照合。過大長は拒否し、途中切断は待ち続けずに復旧する |
| 5 | 実機比較 | 同一 release と入力で SSH と直接 QUIC を比較。Connection::rtt() と stats().path の lost_packets を記録し、描画遅延と区別する。WebView と Kitty 画像の負荷を分け、キー入力から描画までの p50/p95、素材完了時間、CPU、ピークメモリ、検出から復帰までを記録。LAN、Tailnet direct、relay を区別 |

実装時は client 単体、server-bin 単体、既定の両機能を個別にビルドする。受付上限を超えたときに既存 GUI が止まらないこと、QuicHello を送らない相手の枠が期限で戻ること、読み取り中に閉じてもワーカーが残らないことを確認する。

## 再現手順

Windows で下記をリポジトリ直下から実行する。各 GUI 検査の出力先には未使用のディレクトリを指定する。

```powershell
cargo test --locked -p laztty -p laztty-wire --lib
cargo build --locked -p laztty --bin laztty
uv run --script tools/check_orzma_apc_windows.py target/debug/laztty.exe target/measurements/ssh --reconnect
uv run --script tools/check_orzma_apc_windows.py target/debug/laztty.exe target/measurements/auto --transport auto --reconnect
uv run --script tools/check_orzma_apc_windows.py target/debug/laztty.exe target/measurements/quic --transport quic
```

テスト用 ssh.exe が実際の __session-bridge を起動する。再接続の検査ではページを表示した状態でその ssh.exe だけを終了する。auto の検査は待受なし。quic の検査は 127.0.0.1 に bind し、準備用 ssh.exe が終了してから操作する。別 PC や Tailscale の経路はこの検査に含まない。

[RemoteAttach.tla](../../tools/remote-transport/RemoteAttach.tla) は 1 ウィンドウ、2 回の試行に限り、チケット消費と SSH への切り替え、遅延 attach、旧接続の解放、描画順序を検査する。tools/remote-transport で `stla tlc -workers 1 RemoteAttach.tla` を実行する。モデルは Rust の実行結果や通信の復旧時間を保証しない。

### Windows での検証結果

- 分離したデスクトップ上で、SSH 強制切断、auto の待受なしからの SSH 再接続、QUIC 直接接続を確認。各経路でホストとゲストに同じ 48×32 px の Kitty 画像が表示され、Orzma のページを移動、クリック、削除できた。再接続後の画像位置も一致した。
- 別途、テスト用 ssh.exe を停止する前後に同じ GUI から Neovim のキー操作を送った。HWND、GUI と Neovim の PID は変わらず、未保存バッファが `unsaved!` から `unsaved!!` に変化した。
- [Quinn のループバックテスト](../../crates/laztty/src/session_server/quic/tests.rs) で証明書違い、チケット取消・再利用、管理要求、古い試行を拒否し、通常終了は Ended を受け取ることを確認した。
- sTLA+ v1.38.0 の TLC は 58 状態を探索し、違反なし。チケット消費を省く、試行番号を逆転可能にする、旧接続の終了時に新接続も消す、旧画面の入力を許す、という 4 通りの変更を一つずつモデルに加えると、それぞれ反例が出た。
- 上の完了条件のうち、実 OpenSSH・別 PC・Tailnet での通信、UDP 遮断時の経路選択、製品版の負荷比較は未検証。

## 実施済みの通信実験

**同期 I/O と接続 API の確認。** 下の欠損実験とは別に、一時プロジェクトで Windows の release ビルドを実行した。既存の shared_runtime、tokio-util 0.7.20 と laztty-wire を組み合わせ、通常のスレッドから 180,000 バイトの View 本文を送受信して照合し、Connection::close による read 待ちの解除を確認した。

同じ環境で 127.0.0.1 の IP SAN、connect_with、双方向 1 本と下り 3 本、優先度設定、View の復元、finish と stopped を 2 周確認した。各周で接続成立後に新規受付を停止し、次の周で同じ Endpoint を再利用した。下り 3 本で確認したのは種別の送受信まで。SSH のトークン交換、受付過負荷、実際のウィンドウ復旧は未検証。これらの一時実験は下の PoC コマンドには含まれない。

**ストリーム分離の効果。** [独立した Rust PoC](../../tools/quic-probe/src/main.rs) は製品の Cargo.toml と Cargo.lock を変更しない。Windows x64、release、Quinn 0.11.12、Tokio 1.55.1、rustls 0.23.49、rcgen 0.14.12。ループバック上で一時証明書を信頼した QUIC 接続を使用する。SSH、直接接続の認証、実際の画面描画は含まない。

```powershell
cargo fmt --manifest-path tools/quic-probe/Cargo.toml --check
cargo clippy --release --manifest-path tools/quic-probe/Cargo.toml --locked -- -D warnings
cargo run --release --manifest-path tools/quic-probe/Cargo.toml --locked
```

laztty_wire::write_window で本文 4096 バイトの Asset と短い View を符号化し、両方の受信後に WindowReader で内容を照合。本文は代替文字列。UDP 中継で両方向に各 10 ms の遅延を設定し、Asset 送信後に最初の 900 バイト超の下りデータグラムを観測してから View を送る。欠損ありではその 1 個を毎回捨てる。欠損条件ごとに別接続を作り、同一接続内で単一と分離の順序を交替。round 0 を除く各 20 回。View の書き込み開始から全バイト読み取りまで、昇順の 10 番目と 19 番目。単位は ms。

| 条件 | 単一 p50 / p95 | 分離 p50 / p95 |
| --- | ---: | ---: |
| 欠損なし | 15.54 / 15.73 | 15.54 / 16.17 |
| 毎回 1 個欠損 | 77.50 / 78.10 | 46.63 / 46.80 |
| 再測定・欠損なし | 15.55 / 15.75 | 15.56 / 15.97 |
| 再測定・毎回 1 個欠損 | 77.47 / 78.18 | 46.59 / 47.32 |

両実行とも欠損時の分離で 20/20 回 View が Asset より先に読めた。欠損なしの中央値に明確な改善はない。試行間には輻輳制御の状態が残る。Windows のタイマー精度、人工的に繰り返す欠損、ループバックの影響を含み、SSH 比の高速化や実回線での短縮時間は推定できない。

参考資料は [RFC 9000 のストリーム順序](https://www.rfc-editor.org/rfc/rfc9000.html#section-2.2) と [Quinn 0.11.12 の送信優先度](https://docs.rs/quinn/0.11.12/quinn/struct.SendStream.html#method.set_priority)。
