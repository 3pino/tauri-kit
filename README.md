# tauri-kit

最終更新: v0.25.2

3pino のアプリ共通の、Tauri（Rust・Kotlin）のプラグイン。

| クレート | 役目 |
| --- | --- |
| [`tauri-kit`](crates/kit) | アプリの `lib.rs` の定型: 単一インスタンス・デスクトップの更新・デバイスの事実の注入・開発者ツール・ウィンドウの状態の復元・自前のタイトルバーのドラッグの不具合の回避（Windows） |
| [`tauri-plugin-apk-updater`](crates/apk-updater) | Android で、GitHub Releases の APK を取って、インストーラーを開く |
| [`tauri-plugin-haptics`](crates/haptics) | Android で、操作の合図の短い振動（ネイティブ）。アプリの設定・サイレント・集中モードで止める |
| [`tauri-plugin-shizuku`](crates/shizuku) | Android で、Shizuku を通して shell の権限でコマンドを動かす。アプリの Android の設定（電池の最適化・通知・ユーザー補助など）を確認し、足りないものを付ける |
| [`tauri-plugin-shared-settings`](crates/shared-settings) | Android で、アプリの設定ファイルと、共有ストレージの `.3pino-works/<アプリ>/settings.jsonc` を同じ内容に保つ |
| [`tauri-plugin-pinohub`](crates/pinohub) | Pinohub との連携: サーバーのアドレスと状態を尋ねる。Pinohub を開く。Android では、Pinohub が渡す通知を受ける |
| [`pinohub-link`](crates/pinohub-link) | CLI 向けに、サーバーのアドレスと Pinohub の状態を読む（Tauri に依存しない。`tauri-plugin-pinohub` の中身） |
| [`dev-ipc`](crates/dev-ipc) | 開発者 CLI のローカル IPC プロトコルと、Linux・Windows・macOS の通信（Tauri に依存しない） |
| [`theme-store`](crates/theme-store) | テーマのファイルと、使うテーマの選択の読み書き。`tauri-plugin-theme` と `3pino-works theme` が使う（Tauri に依存しない） |
| [`app-paths`](crates/app-paths) | 統一保存フォルダ `~/.3pino-works/<アプリ>/` のパス解決、権限付き作成、原子的書き込み、移行の補助、移した後の古い場所の削除、コメント保持 JSONC（Tauri に依存しない） |
| [`diag-log`](crates/diag-log) | 診断ログの保存・切り替え・秘密の除去・レポートの組み立て・panic の記録（Tauri に依存しない） |
| [`conditions`](crates/conditions) | 指定の一覧（対象外など）にデバイスの条件を書く構文の解析・判定・編集（Tauri に依存しない） |
| [`tauri-plugin-diag`](crates/tauri-plugin-diag) | 診断ログの記録・プレビュー・保存・共有・削除・サーバー送信の Tauri プラグイン（Rust・Android Kotlin） |
| [`tauri-plugin-dev`](crates/tauri-plugin-dev) | デスクトップで、開発者 CLI の要求（`screenshot`・`mobile`・`dom`・`eval`）を受ける Tauri プラグイン |
| [`tauri-plugin-update-restart`](crates/tauri-plugin-update-restart) | 更新のためにアプリを保存して終了（Android は中断）し、新しい版で元の状態に戻す。Pinohub が依頼する |
| [`tauri-plugin-theme`](crates/theme) | 全アプリ共通のテーマ（CSS ファイル）の一覧・選択・作成・開くと、変更の通知 |

crates.io には出さない。git の依存（タグ指定）で取り込む。JS 側の呼び出し（`@3pino/app-kit-web/updater`）と、版を揃える。

## tauri-kit の使い方

`src-tauri/Cargo.toml`:

```toml
tauri-kit = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
# 権限を持つプラグインは、アプリ自身も直接の依存に持つ（tauri-build は、直接の依存からしか権限を見つけない）
tauri-plugin-updater = "2"
tauri-plugin-process = "2"
```

`src-tauri/src/lib.rs`:

```rust
use tauri_kit::{platform::PlatformInfo, BuilderExt};

tauri::Builder::default()
    .with_single_instance() // 最初に。2 つ目の起動は、既存の `main` ウィンドウを前に出す（Android は何もしない）
    .with_platform("__MYAPP_PLATFORM__", &PlatformInfo::detect()) // window.__MYAPP_PLATFORM__ に OS の事実を入れる
    .with_updater() // デスクトップの updater と process（Android は何もしない）
    .invoke_handler(tauri::generate_handler![tauri_kit::commands::open_devtools])
```

- `with_single_instance()` とその下の 2 つは、Windows では、Alt や F10 だけを押してもウィンドウのメニューの操作に移らないようにする（移ると、WebView のページが白いままになったり、止まったりする）。Alt+Space のメニューは開く。ウィンドウにメニューバーがあるアプリでは、Alt でメニューバーを選べなくなる
- `with_single_instance_then(|app| …)`: 2 つ目の起動のときの動きを、アプリが決める
- `with_single_instance_args(|app, args| …)`: 同じで、2 つ目の起動のコマンドライン（`args[0]` はプログラム）も受ける（Kakiume: `--page` で求めたページを開く）。2 つ目のプロセスが待っているあいだに呼ばれるので、重い処理は別のスレッドへ
- `PlatformInfo::detect_with(Some(capabilities))`: アプリごとの方針を `capabilities` に入れる。`init_script(name, &値)` と `platform::plugin(name, &値)` は、直列化できる値なら何でも受ける（アプリが自分の型を使える）
- 名前（`__MYAPP_PLATFORM__`）は、既定の `platform::DEFAULT_GLOBAL_NAME`（`__APP_PLATFORM__`）にすれば、Web 側の `configurePlatform` が要らない
- `open_devtools` は、配布版でも開発者ツールを開く（feature `devtools`。既定で有効）。Web 側は `invoke('open_devtools')`
- `with_updater()` は、Windows では、版が変わって最初に起動したときに、アイコンを読み直すように OS へ伝える（`SHChangeNotify`。更新の後のタスクバーやショートカットに、前の版のアイコンが残らないように。Tauri のインストーラーは伝えない）。伝えた版は、アプリのローカルのデータのフォルダの `shell-notified-version` に記録する
- `with_window_state()`: デスクトップで、`main` ウィンドウが、最後の大きさ・位置・最大化で開く（Android は何もしない）。保存するのは、変化が 1 秒止まったとき、閉じる操作のとき、アプリの終了のとき。最小化・全画面・非表示・画面の外の値は保存しない。前の記録が無く、一度も表示していないウィンドウも保存しない。見えるか・枠・全画面は残さない（トレイに隠すアプリや、自前のタイトルバーのアプリを壊さないため）。アプリが途中で開く他のウィンドウは、残さない（ラベルが毎回違い、使われない記録が増えるだけなので）。保存先はアプリの設定のフォルダの `.window-state.json`。アプリに権限（capabilities）は要らない
- `with_window_state_at(path)`: `with_window_state()` と同じ内容を、指定した絶対パスへ保存する（親フォルダを先に作る）。アプリが明示的に呼ばない限り、既存の保存先は変わらない。空の従来の設定フォルダが作られる場合がある
- `with_window_drag_fix()`: Windows で、`data-tauri-drag-region` や `startDragging` の場所を素早くクリック・タップした後も、ウィンドウをドラッグで移動できるようにする。自前のタイトルバーを持つ Tauri 2 のアプリで呼ぶ。他の OS では何もしない。権限（capabilities）は要らない
  - tao 0.37.3 以降（0.38 系を含む）は、ボタンを離した後にドラッグの開始を要求されると、以後のドラッグをすべて無視する（[tauri-apps/tao#1470](https://github.com/tauri-apps/tao/issues/1470)）。修正の [tauri-apps/tao#1472](https://github.com/tauri-apps/tao/pull/1472) は未マージ。修正を含む tao を使うようになったら、この呼び出しを外す
- `with_session_end()`: Windows で、サインアウト・シャットダウン・再起動が始まった後は、新しいプロセスを始めない（始めると `0xc0000142` のダイアログが出て、サインアウトが止まる）。監視・再起動・定期の確認・終了処理でプロセスを起動するアプリで呼び、起動は `session_end::spawn`・`output`・`status`、または直前の `session_end::check()?` を通す。利用者に向けて起動するプログラムには、`session_end::CREATE_DEFAULT_ERROR_MODE` を付ける。取り消されると、`session_end::ending()` が `false` に戻り、起動できる。他の OS では何もしない。アプリの試験は、dev-dependencies で feature `session-end-test` を有効にし、`session_end::test` でセッションの終了の通知を送って、プロセスが始まらないことを確認する
- `config_watch::watch_jsonc_file(app, path, debounce)`: 親フォルダ（リンクのときはリンク先の親も）を監視して外部編集を検出し、自己書き込み（`ConfigWatcher::update_jsonc_field` または `record_self_write`）を省き、`works-config-changed` / `works-config-error` イベントを通知する（デスクトップのみ）。`update_jsonc_field` は、`on_change` の中からは呼ばない
- `tauri-plugin-single-instance` と `tauri-plugin-window-state` はアプリの依存に要らない（権限が無いので、kit が持つ）

### アイコンの件数のバッジ（Linux）

タスクバーとドックのアイコンに件数を出し、0 で消します。Linux 以外では何もしません。

```rust
#[cfg(any(windows, target_os = "linux"))]
let builder = builder.plugin(tauri_kit::launcher_badge::plugin(&["disnans.desktop", "disnans-app.desktop"]));

// 件数が変わるたびに呼びます。待たずに戻ります
tauri_kit::launcher_badge::set(&app, count);
```

- 名前には、`.deb` が入れる `.desktop` のうち、Tauri が作る `<productName>.desktop`（アプリのメニューからピン留めしたアイコン）と、ウィンドウの app_id と同じ名前のもの（起動中のウィンドウと、そこからピン留めしたアイコン）を渡します。2 つが同じ名前なら 1 つです
- KDE Plasma のタスクマネージャーや Ubuntu の Dock など、Unity の LauncherEntry を読むタスクバーとドックに出ます。それ以外では何も出ません。`libunity` と権限の追加は要りません
- アプリが終了すると（異常終了でも）消えます。plasmashell を再起動したときは、自動で送り直します
- 件数は保存しないので、起動のたびに `set` します。ウィンドウを閉じても、アプリが動いている間は残ります
- KDE の通知の設定でタスクマネージャーのバッジをオフにしている場合と、通知を一時停止している間は出ません

## apk-updater の使い方

`src-tauri/Cargo.toml`（Android だけで使う）:

```toml
[target.'cfg(target_os = "android")'.dependencies]
tauri-plugin-apk-updater = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
```

`src-tauri/tauri.conf.json`: リリースを置くリポジトリを書く。APK の取得と「最新のリリース」の確認は、このリポジトリのものだけを許す。

```json
{ "plugins": { "apk-updater": { "repo": "3pino/offsave" } } }
```

`src-tauri/src/lib.rs`:

```rust
#[cfg(target_os = "android")]
let builder = builder.plugin(tauri_plugin_apk_updater::init());
```

`src-tauri/capabilities/*.json`: 権限 `apk-updater:default` を足す。

JS から呼ぶコマンド（`plugin:apk-updater|…`）:

| コマンド | 引数 | 返り値 |
| --- | --- | --- |
| `can_install` | なし | `{ granted, via, split }`（入れられるか。`via` は `pinohub`（Pinohub が入れる）か `installer`（「不明なアプリのインストール」の許可）。`split` は `download`・`install` がある印） |
| `open_install_settings` | なし | なし（その設定画面を開く） |
| `latest_tag` | なし | `{ tag }`（GitHub の API を使わず、`releases/latest` の転送先から読む） |
| `download` | `{ url, onProgress: Channel<{ downloaded, total }> }` | `{ ready }`。インストールせずに取る。`false` は、何もせず、`download_and_install` を使う印 |
| `install` | なし | `download` で取ったものを入れる。`{ via }`、または `{ again: true }`（`download` をやり直す） |
| `download_and_install` | `{ url, onProgress: Channel<{ downloaded, total }> }` | `{ via }`（Pinohub に頼んだか、取ってインストーラーを開いたか） |

- [Pinohub](https://github.com/3pino/pinohub) が入っていて Shizuku が使えるときは、Pinohub に頼む（pinohub の `development/link.md` の「更新を頼む」）。Pinohub が入れるので、許可もインストーラーの画面も要らない。進み具合は `onProgress` に届き、入れ終わると Android がアプリを入れ替える。Pinohub が失敗したときは、許可があればインストーラーで入れ直す。`install` の後、Pinohub が `downloaded` のまま 30 秒たったときも失敗にする
- `update_download` の無い Pinohub（v0.3.16-beta.10 以前）には、取得とインストールを分けて頼めない（`download` は `{ ready: false }`）
- Pinohub に頼むのは、本物の Pinohub（パッケージ名と署名の証明書。`tauri-plugin-pinohub` と同じ確認の方法）のときだけ。Pinohub 自身の更新は頼まない
- `url` は `https://github.com/<repo>/releases/download/…….apk` だけ通る
- 取ったファイルが zip（APK）でなければ、インストーラーへ渡さずに捨てる
- 署名の照合は Android のインストーラーが行う（今の版と同じ鍵の APK しか入らない）

## haptics の使い方

`src-tauri/Cargo.toml`（Android だけ）:

```toml
[target.'cfg(target_os = "android")'.dependencies]
tauri-plugin-haptics = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
```

`src-tauri/src/lib.rs`: `.plugin(tauri_plugin_haptics::init())`（Android だけ）。`src-tauri/capabilities/*.json` に権限 `haptics:default`。

JS から呼ぶコマンド（`plugin:haptics|…`。普通は `@3pino/app-kit-web/core/haptics` の `createHaptics` が呼ぶ）:

| コマンド | 引数 | やること |
| --- | --- | --- |
| `vibrate` | `{ ms, enabled? }` | 短く振動する（1〜1000 ms、既定 12 ms）。鳴らさないときも成功として返す |
| `set_enabled` | `{ enabled }` | アプリの「操作時の振動」の設定を保存し、WebView の標準の振動（長押しなど）へ反映してから返す |

- 鳴らすのは、アプリの設定がオン、着信音がサイレントでない、集中モードが「すべて許可」のときだけ。読めないものがあれば鳴らさない
- デバイス自身の「タッチ操作の振動」の設定は読まない。用途はタッチだけ（通知・通話・アラームにしない）
- WebView の `navigator.vibrate` は、押している最中（user activation が無い）に拒否されることがあるため、長押しの合図はネイティブで鳴らす

## shizuku の使い方

[Shizuku](https://shizuku.rikka.app/)（と、同じ API で答える Shizuku+ など）を通して、`adb shell` と同じ権限でコマンドを動かす。アプリの Android の設定は、設定画面へ案内せずに、これで付ける。

`src-tauri/Cargo.toml`（Android だけ）:

```toml
[target.'cfg(target_os = "android")'.dependencies]
tauri-plugin-shizuku = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
```

`src-tauri/src/lib.rs`: `.plugin(tauri_plugin_shizuku::init())`（Android だけ）。`src-tauri/capabilities/*.json` に権限 `shizuku:default`。

- マニフェスト（`queries` と `rikka.shizuku.ShizukuProvider`）はライブラリが持つ。アプリのマニフェストとプラグインに書かない（同じ provider が 2 つになる）
- Shizuku の binder は、provider のあるプロセス（アプリの既定のプロセス）に届く。画面を別のプロセスで動かすアプリ（Pinohub）は、JS の命令を使わず、既定のプロセスから Kotlin の `ShizukuShell`・`SettingChecks` を呼ぶ

JS から呼ぶコマンド（`plugin:shizuku|…`。普通は `@3pino/app-kit-web/android` が呼ぶ）:

| コマンド | 引数 | 返り値 |
| --- | --- | --- |
| `status` | なし | `{ state, manager }`。`state` は `not_installed`・`not_running`・`too_old`・`no_permission`・`denied`・`ready`。`manager` は入っている Shizuku のパッケージ（無ければ null） |
| `request` | なし | `status` と同じ（Shizuku の許可の画面を出し、回答を待つ） |
| `open_manager` | なし | `{ opened }`（Shizuku のアプリを開く） |
| `check` | `{ items }` | `status` に `items: [{ id, ok, error }]` を足したもの |
| `fix` | `{ items }` | `check` と同じ。足りないものを Shizuku で付けてから確認し直す（許可がまだなら、先に許可の画面を出す） |
| `open_app_settings` | なし | `{ opened }`（このアプリの「アプリ情報」。shell で変えられないものだけに使う） |
| `watch` | `{ items: [{ id, name }] }` | `check` と同じ。使っている機能に必要な設定を保存し、Pinohub に確認し直させる |
| `take_open_request` | なし | `{ permissions }`（Pinohub の権限の通知から開かれたとき true。一度だけ） |

`items` は設定の名前の配列:

| 名前 | 付いているとき | 付け方 |
| --- | --- | --- |
| `battery` | 電池の最適化の対象外 | `cmd deviceidle whitelist +<pkg>` と `appops set <pkg> RUN_ANY_IN_BACKGROUND allow` |
| `notifications` | 通知を出せる | `pm grant <pkg> android.permission.POST_NOTIFICATIONS`（Android 13 以降。12 以前は付けられない） |
| `secure_settings` | `WRITE_SECURE_SETTINGS` を持つ | `pm grant` |
| `usage_access` | 使用状況へのアクセス | `appops set <pkg> GET_USAGE_STATS allow` |
| `overlay` | 他のアプリの上に表示 | `appops set <pkg> SYSTEM_ALERT_WINDOW allow` |
| `all_files` | すべてのファイルへのアクセス（Android 10 以前は保存領域の権限） | `appops set --uid <pkg> MANAGE_EXTERNAL_STORAGE allow` |
| `permission:<権限>` | その権限を持つ | `pm grant <pkg> <権限>` |
| `accessibility:<クラス>` | そのユーザー補助のサービスが有効 | `settings put secure enabled_accessibility_services …`（他のサービスは残す） |
| `notification_listener:<クラス>` | その通知リスナーが許可されている | `cmd notification allow_listener <pkg>/<クラス>` |
| `device_admin:<クラス>` | そのデバイス管理者が有効 | `dpm set-active-admin --user current <pkg>/<クラス>` |
| `notification_policy` | サイレントモードへのアクセス | `cmd notification allow_dnd <pkg>` |
| `vpn` | VPN の利用が許可されている | `appops set <pkg> ACTIVATE_VPN allow` |
| `shizuku` | Shizuku がこのアプリを拒否していない（Shizuku が停止中の間も true） | `fix` が最初に出す Shizuku の許可の画面 |

- `<クラス>` は完全な名前（`dev.offsave.enforcer.GuardService`）。アプリの ID からの相対の名前にしない
- `error`: `shizuku_<state>`（Shizuku が使えないので付けていない）・`failed: <出力>`（コマンドが失敗した）・`failed`（コマンドは成功したが、付いていない）・`unsupported`（この Android では shell で変えられない）・`unknown`（知らない名前）
- 権限の付与は、利用者が「今後は表示しない」で拒否した印（`user-set`・`user-fixed`）を先に消してから行う

### 権限の通知

アプリを開いていない間の権限の不足は、Pinohub が通知する。アプリに常駐は足さない。

1. アプリは、使っている機能に必要な設定を `watch` に渡す（開いたとき・戻ったとき・必要な設定が変わったとき）。
2. Pinohub は、ライブラリの `content://<アプリの ID>.permissions`（`missing`。Pinohub と adb の shell のみ）で、不足しているものを読む。返り値は `items`（`[{ id, name }]` の JSON）と `front`（アプリが前面にある）。
3. 通知を押すと、Pinohub がアプリを開く。アプリは `take_open_request` を読み、権限の行を表示する。

アプリの Kotlin（自分のプラグイン）から使うときは、`build.gradle.kts` に `implementation(project(":tauri-plugin-shizuku"))` を足す（アプリが直接の依存に持てば、tauri.settings.gradle が組み込む）。

```kotlin
val state = ShizukuShell.state(context)            // ShizukuShell.State
val r = ShizukuShell.exec(listOf("pm", "grant", context.packageName, perm))  // 止まるので、メインスレッドで呼ばない
val result = SettingChecks.fix(context, listOf("battery", "notifications"))   // 同じく
```

- `ShizukuShell.warn` を差し替えると、警告をアプリの記録に回せる

## shared-settings の使い方

Android で、アプリの設定ファイルと、共有ストレージの `/storage/emulated/0/.3pino-works/<アプリ>/settings.jsonc` を同じ内容に保つ。アプリが使うのは中のファイルで、共有のファイルは、ファイルアプリで見る・直す・複写する・同期するためのもの。

`src-tauri/Cargo.toml`（Android だけ）:

```toml
[target.'cfg(target_os = "android")'.dependencies]
tauri-plugin-shared-settings = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
```

`src-tauri/src/lib.rs`: `.plugin(tauri_plugin_shared_settings::init())`（Android だけ）。画面から呼ぶときは、`src-tauri/capabilities/*.json` に権限 `shared-settings:default`。

- 「すべてのファイルへのアクセス」（`MANAGE_EXTERNAL_STORAGE`）は、アプリのマニフェストに書いて、利用者に付けてもらう（shizuku の `all_files`）。無いときと Android 10 以前は、何もしない
- 秘密を含むファイルは渡さない。共有ストレージは、同じ権限を持つ他のアプリが読める
- 起動したとき・画面に戻ったとき・設定を保存した後に呼ぶ。アプリの中のファイルを書く処理と、同時に動かさない

Kotlin（`implementation(project(":tauri-plugin-shared-settings"))`）:

```kotlin
val report = SharedSettings.sync("widfull", file, Spec(items, defaults))
// report.imported: 共有のファイルから取り込んだ項目。report.unreadable: 読み込めない内容がある
```

画面から: `invoke('plugin:shared-settings|sync', { app, file, defaults, items, exclude })` → `{ status, imported, invalid, unreadable, error }`

`defaults` は、何も変えていないときの設定ファイルの内容（JSON）。`exclude` は、共有しないキー。`items` は、アプリが知っている項目:

| 指定 | 意味 |
| --- | --- |
| `path` | キー。オブジェクトの中の設定は `tunnel.port` のように書く |
| `combine` | 記録が無いときのまとめ方: `whole`（既定）・`map`（両方のキー）・`list`（両方の要素） |
| `identity` | `list` で、同じ要素とみなすキー（既定は `["id"]`。`["id", "url"]` は id か url が同じ。`"a+b"` は両方が同じ） |
| `nullable` | `null` を取り込む |
| `valid` | 値の確認（Kotlin だけ） |

比べ方は項目ごと。前にそろえた値のハッシュを、アプリの中のファイルの横の `local/shared-state.json` に持つ。

| 状況 | 扱い |
| --- | --- |
| 共有のファイルだけ変わった | 取り込む |
| アプリの中だけ変わった | 共有のファイルに書く |
| 両方変わった | アプリの値にする。前の共有のファイルは `settings.jsonc.conflict-<時刻>` に残す（3 つまで） |
| 共有のファイルの項目・ファイル・フォルダが消された | 今の値を書き戻す |
| 共有のファイルが読めない・値の型が違う | 書き換えない。アプリは今の値のまま |
| アプリが知らないキー | 残す。取り込まない |
| 記録が無い（初回・再インストール） | 既定のままの項目は共有のファイルの値、変えた項目はアプリの値にする |

## Pinohub の使い方

3pino Works Server のアドレスの管理と通知の配達は、[Pinohub](https://github.com/3pino/pinohub) が引き受ける。アプリは、サーバーの設定を自分では持たず、Pinohub に尋ねる。Pinohub 側の仕様は、pinohub の [development/link.md](https://github.com/3pino/pinohub/blob/main/development/link.md)。

`src-tauri/Cargo.toml`:

```toml
tauri-plugin-pinohub = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
```

`src-tauri/src/lib.rs`: `.plugin(tauri_plugin_pinohub::init())`（すべての OS）。`src-tauri/capabilities/*.json` に権限 `pinohub:default`（読むだけなら `pinohub:allow-server`）。

JS から呼ぶコマンド（`plugin:pinohub|…`）:

| コマンド | 引数 | 返り値 |
| --- | --- | --- |
| `server` | なし | 下の「状態」。Android は Pinohub に尋ねる。PC は起動している Pinohub につなぎ続ける |
| `open` | なし | なし（Pinohub を開く。PC は起動する。無ければダウンロードのページ） |
| `setup` | `{ server }` | なし（Android: 前に自分で持っていたアドレスを Pinohub に渡す。Pinohub が、利用者に尋ねてから使う） |

PC では、状態が変わるたびに画面へイベント `pinohub://server`（中身は状態）を送る（受け取るには `core:event:default` の権限）。Android には無いので、画面が読み直す。画面では `@3pino/app-kit-web/pinohub` を使う。

#### 状態

PC と Android で同じ形。Rust では `tauri_plugin_pinohub::get_server(app)` が同じもの（`Server`）を返す。

| 項目 | 値 |
| --- | --- |
| `phase` | 接続を妨げているもの。下の表 |
| `installed` / `denied` | Pinohub がある（Android は、本物の Pinohub の署名まで確認する）／ Pinohub がこのアプリを拒んだ |
| `url` | サーバーのアドレス。アプリは自分のパス（`/disnans`・`/offsave`）を足して使う |
| `login` / `state` / `error` | Pinohub 自身の接続（`connected`・`connecting`・`off`）と、その失敗の文 |
| `v` / `version` | 受け渡しの版 ／ Pinohub の版（分からなければ空） |
| `tailnet` | `off`・`starting`・`login`・`approval`・`running`・`os`（OS の Tailscale に任せている） |
| `serverPeer` | サーバーのデバイス: `online`・`offline`・`unknown` |
| `problem` | このデバイスからの経路の問題の文（そのまま画面に出せる）。無ければ空 |
| `deviceId` / `deviceName` | このデバイスの Pinohub の ID（サーバーのデバイスの一覧と同じ）／表示する名前（tailnet の名前）。アプリはデバイスの名前を自分で決めず、この名前を使う |
| `overridden` | アドレスが `PINOHUB_SERVER_URL` から |

古い Pinohub（v0.3.16）は `tailnet`・`serverPeer`・`problem` を返さない（空・`unknown`・空）。`deviceId`・`deviceName` は、v0.3.20-beta.3 以前の Pinohub では空。

| `phase` | 意味 | アプリ |
| --- | --- | --- |
| `missing` | Pinohub が無い | 接続しない |
| `old` | Pinohub が 0.3.16 より古い（`-beta` は除いて比べる。版が読めないときは古いとしない） | 接続しない |
| `stopped` | Pinohub が停止中 | 接続しない |
| `unset` | サーバーが未設定 | 接続しない |
| `denied` | Pinohub がこのアプリを拒んだ | 接続しない |
| `connecting` | Pinohub がサーバーに未接続 | 接続する |
| `connected` | Pinohub がサーバーに接続済み | 接続する |

- PC の Pinohub の有無は、Linux はプログラム `pinohub-app`、Windows はアンインストール情報で調べる。停止中は、`url` を Pinohub の設定ファイル（`PINOHUB_CONFIG_DIR`、無ければ `~/.3pino-works/pinohub/`、さらに無ければ従来の `<設定のフォルダ>/pinohub/`）から読む
- PC の版は、Pinohub が記録する `started_version`（停止中はパッケージの版を優先）
- PC の接続先は、Linux は `$XDG_RUNTIME_DIR`、`/run/user/<uid>`、設定のフォルダの順に `pinohub/link.sock` を探す（cron や `sudo -u` からでもつながる）。Windows のパイプは、所有者が本人（か管理者）の場合のみ使う
- `stopped` は一時的なことがある（Pinohub より先にアプリが起動した、Android の v0.3.16 のコアの起動中）。画面はすぐに確定せず、読み取りを続ける（app-kit-web の部品は、少しの間「接続中」を出す）
- 開発では、環境変数 `PINOHUB_SERVER_URL` が Pinohub のアドレスに代わる（PC。画面には出さない）。本番と分けるにはこれを使う。`PINOHUB_CONFIG_DIR` を指定しても、本番の Pinohub が起動中なら、画面と `pc::status` はそのアドレスを使う
- アドレスだけが要る Rust のコードは、`tauri_plugin_pinohub::config::server_url()`（`PINOHUB_SERVER_URL`、無ければ設定ファイル）

#### CLI

Tauri を使わない CLI は、`pinohub-link` を使う。

```toml
pinohub-link = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
```

```rust
let s = pinohub_link::pc::status("disnans"); // PINOHUB_SERVER_URL も見る。応答が無ければ最大 2 秒
if s.phase.blocks() { /* missing・old・stopped・unset を伝える */ } else { /* s.url */ }
```

### メッセージを受ける（Android）

Pinohub のブロードキャスト（サーバーからのメッセージ、サーバーの変更）は、ライブラリの `PushReceiver` が受け、アプリの `PinohubHandler` に渡す。`PushReceiver` は、Pinohub だけが送れる（署名レベルの権限で守る。Android 14 以降は、送信者のパッケージも確認する）。

```kotlin
class MyHandler : PinohubHandler {
  override fun onPush(context: Context, push: Push) { /* push.app・push.data から通知を出す */ }
  override fun onServerChanged(context: Context, server: Server) {}
}
```

アプリの `AndroidManifest.xml`（`<application>` の中）に、ハンドラの名前を書く。引数の無いコンストラクターが要る。

```xml
<meta-data android:name="dev.threepino.pinohub.handler" android:value="com.example.MyHandler" />
```

- 呼ばれるのは、別のスレッド（`goAsync`）。Android が処理を待つのは 10 秒ほど。通知を出すところまでをここで行い、重い取得は、そのあとのサービスに任せる
- アプリは起動していなくてもよい（このために、プロセスが起こされる）
- 通知を出すのは、いつもアプリ。Pinohub は、アプリの代わりに通知を出さない
- 画面（JS）には渡さない。画面があるときは、`server` を読み直す（アプリに戻ったときなど）
- Kotlin の `PinohubLink.server(context)` は、上の項目のうち `phase` と `overridden` を除くものを返す（判定は Rust の側）

### サーバーに送る（Android）

`PinohubLink.up(context, json)` が、サーバーの自分の部分へのメッセージを、Pinohub の接続に乗せて送る（pinohub の `development/link.md` の「サーバーに送る」）。アプリが自分でサーバーにつなぐ代わり。サーバーの応答は、`onPush` に届く（このデバイスだけ）。

- 戻り値は、送れたら `null`。だめなら理由: `absent`（Pinohub が無い）・`old_pinohub`（Pinohub が古い）・`denied`・`not_connected`（Pinohub がサーバーにつながっていない）・`server_old`（サーバーが古い）・`bad_json`・`too_large`（256 KiB まで）
- 送れなかったら、アプリは自分でサーバーにつなぐ。送れても、サーバーが受け取ったとは限らない。応答が来なければ、あとで送り直す
- 少しのあいだ止まるので、メインスレッドでは呼ばない

### 起動中に受け渡す（PC）

PC（Linux・Windows）では、起動しているアプリが、Pinohub にローカルのソケット（Windows は名前付きパイプ）でつなぎ、サーバーからのメッセージを受け、自分のメッセージ（`up`）を送れる（pinohub の `development/link.md` の「起動しているアプリとの受け渡し（PC）」）。

```rust
use tauri_plugin_pinohub::handoff::{self, Event};

let link = handoff::connect("offsave", |event| match event {
    Event::Push(p) => { /* p.data */ }
    Event::Server(s) => { /* s.state（connected など） */ }
    Event::Gone => { /* pinohub が終わった。自分でつなぐ */ }
});
link.up(&serde_json::json!({"type": "heartbeat"})).await?;
```

- Pinohub が動いていない間は、2 秒から 1 分まで、間を空けながらつなぎ直す
- `up` の結果は、送れたら `Ok`。だめなら理由: `not_running`（Pinohub が動いていない）・`timeout`・`not_connected`・`server_old`・`bad_json`。サーバーの応答は `Event::Push` に届く
- 受け取るのは、動いている間だけ。止まっている間のメッセージは届かない
- 状態を読むだけなら不要。`server` コマンドは、別に接続を 1 本持つ（届いたメッセージは読み捨てる）

## dev-ipc と tauri-plugin-dev の使い方

デスクトップの Tauri アプリで、開発者 CLI からのローカル IPC 要求（`screenshot`・`mobile`・`dom`・`eval`）を受けます。`dev-ipc` は Tauri に依存しません。`tauri-plugin-dev` は Tauri 2.13 系（Linux は `webkit2gtk` 3・`gdk` 0.19）が要ります。

`src-tauri/Cargo.toml`:

```toml
[target.'cfg(any(windows, target_os = "linux"))'.dependencies]
tauri-plugin-dev = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
```

`src-tauri/src/lib.rs`:

```rust
#[cfg(any(windows, target_os = "linux"))]
let builder = builder.plugin(tauri_plugin_dev::init("myapp"));
```

`src-tauri/capabilities/*.json`: 権限 `dev:default` を足します。Web 側では `@3pino/app-kit-web/dev` の `startDevCliBridge` を呼びます。

Windows で、アプリが管理者として（昇格して）動作しているとき、または昇格状態を判定できないときは、ローカル IPC を開きません（UAC が無効なコンピュータでも同様です）。

JS から呼ぶコマンド（`plugin:dev|…`）:

| コマンド | 引数 | 返り値 |
| --- | --- | --- |
| `claim_request` | `{ requestId, nonce }` | `boolean`（要求の処理を始めてよいか） |
| `submit_result` | `{ requestId, nonce, payload }` | なし |

## app-paths の使い方

`AppPaths` の `secrets_dir`・`local_dir`・`cache_dir`・`logs_dir`・`models_dir`・`tools_dir` と、アプリ固有のファイルの `managed("名前")` は、`app/名前` があればそれを、無ければ `名前` を返します。どちらも無ければ、`app/` があるときは `app/名前` です。呼ぶたびに調べるので、結果は持ち続けません。

`app_paths::layout` は、PC でこれらを `app/` に移す部品です（Android では何もしません）。

- `hold`: このフォルダを使うプロセスが、起動の最初に呼び、終了まで持ちます。
- `move_into_app`: 改名で移します。コピー・上書き・削除はしません。他のプロセスが使っている間は、何も移しません。`hold` より前、パスを使う前に呼びます。アプリが残したプロセスは、渡した関数で止めます（移す物があるときに呼ばれます）。
- `alone`: `hold` しない古い版が動いている間は移さないよう、`move_into_app` に渡す関数で呼びます（Linux のみ）。CLI など別の名前の実行ファイルも対象にするときは、`alone_without` に名前を渡します。

`app_paths::old` は、統一フォルダへ移した後に残る古い場所を削除する部品です。削除は元に戻せません。

- `Earlier::read`: 移行の記録があったかを、アプリの移行を動かす前に読みます。この起動で移した分は、次の起動で削除します。
- `remove`: 渡された `Item` のうち、条件がそろったものを削除します。指定していないファイルは削除しません。古い版の変更を取り込むアプリは、取り込みが成功してから呼びます。
- `Item::ready`: 移した先のファイルがあり、読めるかをアプリが判断して渡します。
- 削除しない場合: 移行の記録がない、`THREEPINO_WORKS_HOME` か `overrides` の変数がある、ホームフォルダの外、リンクかジャンクションの先、移した先のフォルダ。
- `retired`: 削除を始めた後は `true` です。アプリは、古い場所の内容を取り込みません。

## diag-log の使い方

Tauri に依存しない診断ログのクレートです。保存先は `app-paths` の `logs/` を使います。`secrets/` 配下のファイルとシンボリックリンクは読み書きしません。

- 記録は `SingleProcessLog`（`app.log`・`app.1.log`、各 512 KiB、`app.lock` で排他、既定の待ち上限 200 ms）か、`MultiProcessLog`（`p-<開始 ms>-<pid>.log`・`.1.log`、各 256 KiB、全体 2 MiB / 40 ファイル、`.cleared` で削除時刻を記録）を使います。削除の `clear_logs_dir`・`clear_multi_dir` は `crash.log` も消します。
- `MultiProcessLog` の `secrets/` の判定は、ファイルを開くときと切り替えるときに行います。ログのファイルを作れないフォルダでは、3 行続けて開けなければ、その後は待って再試行せず、1 行につき 1 回のみ開こうとします。
- 1 行は `YYYY-MM-DDTHH:mm:ss.SSS+HH:MM I [scope] message` の形式で、複数プロセス記録では `[<プロセス名>:<pid>:<tid>]` が自動で付きます。秘密の除去は保存時（改行置換と 2,000 文字切り詰めの前）と `build_report` の両方で行います。
- `build_report` が返した `BuiltReport.text` をそのままプレビュー・送信・保存・コピーに使います。サイズは 2 MiB 以下で、読めない追加のログは `(read failed: ...)` として本文に残します。
- `server_payload(summary)` / `server_payload_with_device(summary, device)` で `POST /pinohub/api/reports` 用の JSON 構造体にできます。
- Rust の panic は `install_panic_hook` で `logs/crash.log`（最大 64 KiB・最新 5 件）に秘密を除去して記録し、元の panic 処理も呼びます。Backtrace は、記録を先に書き、記号化が終わってから同じ記録に足します。panic の後も動き続けるスレッド（tokio の task など）は、記号化を待ちません。プロセスが終わる panic（`install_panic_hook` を呼んだスレッドか main スレッド、`panic = "abort"`、巻き戻せない panic）は、元の panic 処理の前に最大 3 秒、後に最大 2 秒待ちます。アプリを動かすスレッドから呼びます（プラグインは `setup` で呼びます）。終了の前に `wait_for_backtraces` を呼ぶと、書き込み中の分を待ちます。
  - 記号化が遅いと、上の時間を超えて、記号化の終わりまで待つことがあります。記号化の間に起きた別の panic も同じです。
  - backtrace を足す前にプロセスが終わると（直後の終了や abort など）、記録は `backtrace: (not resolved)` のままです。
- 秘密の除去の共通フィクスチャは `crates/diag-log/tests/redact_fixtures.json` にあります。

## tauri-plugin-diag の使い方

`diag-log` を使った診断ログの Tauri プラグインです。サーバー送信が不要なアプリは `default-features = false` で `reqwest` を外せます。

`src-tauri/Cargo.toml`:

```toml
tauri-plugin-diag = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
```

`src-tauri/src/lib.rs`:

```rust
use tauri_plugin_diag::DiagConfig;

let diag = DiagConfig::new("myapp", "MyApp", env!("CARGO_PKG_VERSION"))
    .server_url(|ctx| tauri_plugin_pinohub::get_server(ctx.app).ok().map(|s| s.url).filter(|u| !u.is_empty()));
let builder = builder.plugin(tauri_plugin_diag::init(diag));
```

`src-tauri/capabilities/*.json`: 権限 `diag:default` を追加します。Web 側は `@3pino/app-kit-web/diag` を使います。

- `diag_build` で秘密を除去した本文を Rust 内に保持して `reportId` を返します。既定の上限は 384 KiB（UTF-16 で 40 万文字未満）で、主なログの最低量と異常終了の記録を優先して残します。`diag_send`・`diag_save`・`diag_share` は `reportId` のみを受け取り、引数として任意の本文やパスを渡せません。`device` と `summary` も `===== app =====` に入ります。
- `diag_server_status` は `GET /pinohub/api/me` の `reports: true` を確認し、`diag_send` は Rust から `POST /pinohub/api/reports` へ送信します（リダイレクト不可、既定は `no_proxy`）。Pinohub のように SOCKS5 を通すアプリは `.proxy(|ctx| ...)` を渡します。
- 書き込みは専用スレッドと上限付きのキューで行い、専用スレッドは `app.lock` を最大 5 秒待ちます。同じ行が繰り返すときは、書く間隔を10秒、1分、10分と伸ばして、省いた回数を書きます（5分間出なければ、新しい行として扱います）。過剰なログも抑止します。省いた回数のうち未書き込みのものは、プロセスが OS に終了されると失われます。UI 以外のプロセスの `NativeLog` の分は、レポートの作成時には書き込まれないので、サービスの停止時などに `NativeLog.flush()` を呼びます。アプリの終了時（`RunEvent::Exit` / `ExitRequested`）に flush し、書き込み中の backtrace を待ちます。
- `DiagConfig` の各コールバックには `DiagHookContext`（`app` と `logs_dir`）が渡ります。`multi_process`・`logs_dir_override`・`write_filter`・`strip_crash_body`・`context`・`extra_logs`・`extra_sections`・`crash_extra`・`clear_extra`・`open_saved`・`android_process_tag`・`android_notification_channels` を差し込めます。レポート作成中のコールバックの panic は個別に隔離します。
- Fixplor のように本文やパスを残さないアプリは `.strip_crash_body(true)` と `.write_filter(...)` を併用します（panic・Android 異常終了・終了理由の説明から本文・位置・スタックを除きます）。Android で先に `CrashHandler.install(..., stripBody = false)` が呼ばれていても、後からの `stripBody = true` が反映されます。
- Android では専用の `DiagFileProvider`（`${applicationId}.diag.fileprovider`）で共有し、未捕捉例外の記録（`CrashHandler.install`、プロセス内のフラグで二重登録を防止）・サービスや別プロセスから書ける `NativeLog`（`native.log`、スタック付き、重複抑止と期間上限あり）・アプリが独自セクションを登録する `DiagSections`（別スレッドで項目ごとに既定 5 秒の時間上限付き）・終了の理由（`ExitReasons`）・デバイスの状態（`DeviceState`）を提供します。裏のサービスのみで起動するプロセスでは `Application` で `CrashHandler.install` と `NativeLog.init` を呼びます。
- **例外の本文**: `NativeLog.w` / `e` に渡した例外と `CrashHandler` の記録は、型とスタックの場所のみを書きます（原因の例外も同じ）。`org.json` などの例外の本文は、設定やデータの中身を引用するためです。本文に中身が入らないと分かる場合のみ、`includeErrorMessage = true`（`CrashHandler.install` では `includeMessage = true`）を渡します。`message` の引数はそのまま書くので、例外の本文やデータの中身を連結しないでください。logcat には例外の全体が出ます。
- **Rust の panic**: メッセージを記録します。設定やデータの解析の結果に `unwrap` / `expect` を使うと、中身が入ることがあります。
- **権限の範囲**: `diag:default` はウィンドウ単位で `diag_write`・`diag_write_batch`・`diag_set_context`・`diag_build`・`diag_clear`・`diag_send` を許可します。同じ画面で信頼できないスクリプトやプラグイン（Disnans のプラグインなど）を読み込むアプリでは、そのコードも利用者の操作なしで読み取り・削除・送信ができ、`diag_write` と組み合わせて任意の行を含むレポートを送れる点に注意してください。

## tauri-plugin-update-restart の使い方

Linux・Windows のアプリが、更新のときに保存して終了し、新しい版で元の状態に戻ります。通話などの作業の途中のときだけ、確認を求めます。Android のアプリは、保存して中断し、インストールで入れ替わります（[Android](#android)）。

`src-tauri/Cargo.toml`:

```toml
tauri-plugin-update-restart = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
```

`src-tauri/src/lib.rs`: 単一インスタンスとウィンドウの状態のプラグインの後に `.plugin(tauri_plugin_update_restart::init("myapp"))` を足します（Android も同じ）。`src-tauri/capabilities/*.json` に権限 `update-restart:default` を足します。

### 作業の登録と保存（Rust）

```rust
use tauri_plugin_update_restart::{Saved, UpdateRestartExt, WorkKind};

let update = app.update_restart();
let transfer = update.begin(WorkKind::Transfer); // 捨てると、作業の終わりです
update.on_save("queue", |_app| Ok(Saved { state: None, keep: None })); // 5 秒まで
update.on_interrupt(|_app| Ok(())); // 通話の終了、コピーの中止と一時ファイルの削除など。10 秒まで
let saved = update.take("queue"); // 再起動の後
```

- 作業の種類: `Call`（通話中）・`Send`（送信中）・`Transfer`（転送中）・`Files`（ファイル操作中）・`Download`（ダウンロード中）・`Unsaved`（未保存の編集あり）・`Display`（拡張画面の接続中）
- `Saved` の `state` は画面の状態で、10 分より後の起動では戻りません。`keep` は未送信・未保存の内容で、受け取るまで残ります。受け取った後も必要な間は、保存のたびに返します
- `keep` の `None` はまだ受け取っていない内容を残し、`Some` は置き換えます。残すものが無ければ `None` を返します
- `keep` を持つ画面（`set_keep`）の保存が失敗するか 5 秒で終わらないときと、復元ファイルに `keep` を書けないときは、終了しません。画面に出すエラーは「入力中の内容を保存できません」です。失敗した画面と理由は、アプリのログに残り、Android では `prepare` の返り値の `detail` にも入ります
- 背景の画面は、WebView が動かないことがあります。背景にある間は、持っている内容を先に渡します（`set_snapshot`）。依頼に 2 秒で `ack_hook` が返らないときは、その内容を保存の結果とし、中断は待ちません
- Rust の `on_save` が失敗するか 5 秒で終わらないときは、その内容を除いて終了します
- ウィンドウの大きさ・位置・最大化・最小化は、プラグインが戻します。全画面のウィンドウは、大きさと位置を残しません。表示の有無は、起動時にメインスレッドで作るウィンドウのみ戻します。起動が終わって 10 秒より後に作るウィンドウは、最小化せず、仮想デスクトップも移しません。Linux で一度も表示していないウィンドウは、大きさと位置を残しません（復元した値は残します）
- Windows では、表示していたウィンドウを、それぞれ終了の前の仮想デスクトップに戻します。見ている仮想デスクトップは切り替わらず、戻したウィンドウはフォーカスを持ちません（タスクバーのボタンは点滅しません）。非表示だったウィンドウと、戻せなかったウィンドウは、開くときの仮想デスクトップに出ます。Linux では戻しません
- `restored()` が `Some` の起動は、更新の後の再起動です。`--hidden` やフォルダの指定などの起動時の引数は使わず、`restored()` で表示していたウィンドウだけを作って表示します

### JS から呼ぶコマンド（`plugin:update-restart|…`）

| コマンド | 引数 | 返り値 |
| --- | --- | --- |
| `set_work` | `{ kind, active }` | なし。`kind` は `call` などの小文字です |
| `set_keep` | `{ active }` | なし。このウィンドウに、失えない内容（`keep`）があることを伝えます。`true` の間は、`save` の依頼に `finish_hook` が返らないと終了しません |
| `set_hooks` | `{ save, interrupt, onRequest: Channel<{ id, phase }> }` | `{ restored, state, keep }`。このウィンドウが保存した内容を 1 回だけ返します。依頼（`phase` は `save`・`interrupt`）には `finish_hook` で答えます。`save` には、返った内容を反映してから答えます |
| `set_snapshot` | `{ saved: { state?, keep? } \| null }` | なし。背景にある間の、このウィンドウの内容です。前面に戻ったときと、内容を変える前に、`null` で取り下げます |
| `ack_hook` | `{ id }` | なし。依頼を受け取ったことを、すぐ伝えます。伝えた依頼は、`finish_hook` を制限時間まで待ちます |
| `finish_hook` | `{ id, saved?: { state?, keep? }, error?, keepFailed? }` | なし。`keepFailed`（保存できなかった `keep` の名前と理由）を渡すと、終了しません |
| `status` | なし | `{ work: [{ kind, label }], mark, … }` |
| `prepare` | `{ confirmed }` | `{ result: "ready" \| "confirm" \| "busy", status? }`。保存して中断します。`keep` を書けないときはエラーです |
| `abort` | なし | なし。`prepare` の後にインストーラーが起動しなかったときに呼びます。保存して再起動し、元の状態に戻します。この保存に失敗しても再起動します（`prepare` で保存した内容が残ります） |
| `restart` | `{ confirmed }` | `{ result: "restarting" \| "deferred" \| "confirm" \| "busy", status? }`。`deferred` は、作業が終わると自分で再起動します。`keep` を書けないときはエラーです |
| `download_deb` | `{ rid, onEvent }` | deb の `rid`（Linux）。引数の `rid` は updater の `check()` の `Update` です |
| `install_deb` | `{ rid, confirmed }` | `{ result: "installed" \| "cancelled" \| "confirm", status? }`（Linux。`pkexec dpkg -i`） |

### アプリ内の更新ボタン

- `status` の `work` があれば、`label` を並べて確認します。`confirmed` には、その `status` の `mark` を渡します。確認の後に始まった作業があれば、`confirm` が返ります
- Windows: 確認 → ダウンロード → `prepare` → updater の `install()`。失敗したら `abort` します
- Linux: 確認 → `download_deb` → `install_deb` → アプリの後処理 → `restart`
- Linux は、手で deb を入れた場合などに実行ファイルが置き換わると、パッケージの設定が済み、作業が無くなってから自分で再起動します。ウィンドウを表示していてフォーカスが無い間は待ち、フォーカスが来るか、すべてのウィンドウが非表示になってから再起動します。`install_deb` で dpkg が失敗した場合は、`restart` を呼ぶか、Pinohub が再起動を依頼するまで再起動しません

### 他のアプリから終了させる（Pinohub）

```rust
use tauri_plugin_update_restart::client;

let status = client::status("fixplor").await?; // work があれば、確認します
match client::exit("fixplor", Some(&status.mark)).await? {
    client::Exit::Exited(before) => { /* インストールして、もう一度起動します。before.window_visible が偽なら --hidden */ }
    client::Exit::Confirm(now) => { /* 確認の後に始まった作業です。確認して now.mark で呼び直します */ }
}
```

- 起動していないアプリと、このプラグインの無い版は `Error::NotRunning` です。起動はしません
- `keep` を書けないアプリは終了せず、`Error::StillRunning` になります
- Linux は、インストールの後に `client::restart` を呼びます
- `status.exe` がインストール先と違うアプリ（開発中のもの）は、終了させません
- 自分のインストールの間は `hold_restart()` のガードを持ち、途中で再起動しないようにします
- 依頼できるのは同じユーザーだけです。管理者として実行中の Windows のアプリにも届きます

### Android

Android ではアプリを終了させず、保存して中断します（`prepare`）。アプリは、インストールで入れ替わるまで動き続けます。Kotlin のライブラリ（`android/`）は tauri が組み込み、マニフェストに provider（`<applicationId>.updaterestart`）を足します。provider が答えるのは、本物の Pinohub（パッケージ名と署名の証明書）のみです。

- 作業の登録と、保存・中断のフックは、PC と同じ Rust の API と JS のコマンドです。ウィンドウの大きさなどは保存しません
- JS のコマンドは `set_work`・`set_keep`・`set_hooks`・`set_snapshot`・`ack_hook`・`finish_hook`・`status`・`prepare` です。`status` は `{ version, pid, windowVisible, work, mark, closing }`、`prepare` は `{ result: "ready" \| "confirm" \| "busy", status? }` を返します。保存できないときは `{ result: "error", message, detail }` です。`abort`・`restart` はありません
- アプリ内の更新ボタン: 確認 → `tauri-plugin-apk-updater` の `download` → `prepare`（新しい作業があれば、もう一度確認） → `install`（Pinohub に依頼します。無ければシステムのインストーラー）。`download` が `{ ready: false }` の場合は、`prepare` → `download_and_install`
- 更新しなかった場合、`prepare` で保存した `keep` が戻るのは、30 分以内の起動のみです。ただし、起動しないまま別の更新が入ると、古い `keep` が戻ります
- 中断（`on_interrupt`・JS の `interrupt`）では作業のみを終え、常駐の接続などは停止せず、アプリは使える状態のままにします。中断した送信は、動いている画面でも未送信にします
- 画面の無いサービスが行う作業は、Kotlin で登録します。アプリのプラグインの `build.gradle.kts` に `implementation(project(":tauri-plugin-update-restart"))` を足します

```kotlin
val call = UpdateRestart.begin(WorkKind.CALL) { hangUp() } // 括弧の中は、更新の前の中断（10 秒まで）
call.close() // 作業の終わり
```

Pinohub からは `UpdateRestartClient` を使います。止まるので、メインスレッドでは呼びません。マニフェストには、相手のパッケージの `<queries>` が要ります。

```kotlin
// 動いていないアプリには尋ねません（尋ねると、Android がプロセスを起動します）
// pidof の終了コード 1 が「動いていない」です。判定できないときは、動いているとして尋ねます
val running = { ShizukuShell.exec(listOf("pidof", pkg), timeoutSeconds = 5).exitCode != 1 }
when (val answer = UpdateRestartClient.status(context, pkg, running)) {
    is UpdateRestartClient.Answer.Running -> {} // answer.status.work があれば確認します
    UpdateRestartClient.Answer.NotRunning -> {} // 確認も prepare も要りません
    UpdateRestartClient.Answer.Unsupported -> {} // 仕組みの無い版です。今までどおり入れます
    else -> {} // NoReply など。仕組みの無い版と同じ扱いにします
}
// インストールの前に、status.mark を渡して prepare します。Confirm なら確認し直します
// Busy・NoReply・Failed なら、インストールせずに失敗にします
UpdateRestartClient.prepare(context, pkg, mark, running)
```

## tauri-plugin-theme の使い方

テーマは CSS ファイル 1 つ（design-system の CSS 変数を上書きする）で、統一保存フォルダの `shared/` に置きます。

```text
~/.3pino-works/shared/
├ settings.jsonc
└ themes/<名前>.css
```

テーマは複数選択でき、一覧の順に適用します（後のものが優先）。`settings.jsonc` の項目は次のとおりです。

| 項目 | 内容 |
| --- | --- |
| `themes` | 全アプリで使うテーマ |
| `appThemes.<アプリ>` | そのアプリで使うテーマ |
| `order` | 一覧の順番 |
| `apps.<アプリ>` | `appThemes.<アプリ>` の末尾。公開済みのアプリは、これが無いと全アプリと同じにするため、書き続ける |
| `imported` | 取り込んだテーマの ID |

`src-tauri/Cargo.toml`:

```toml
tauri-plugin-theme = { git = "https://github.com/3pino/tauri-kit", tag = "v0.25.4" }
```

`.plugin(tauri_plugin_theme::init("<アプリの id>"))` と、権限 `theme:default` を足します。画面は `@3pino/app-kit-web/theme` が担当します。ファイルを開く方法が特別なアプリは、`tauri_plugin_theme::Builder::new(id).opener(…).build()` で差し替えます。

コマンド（`plugin:theme|…`）は次のとおりです。PC では、ファイルと選択の変更をイベント `theme://changed` で返します。

| コマンド | 引数 |
| --- | --- |
| `get` | |
| `change` | `{ change }`。`{ kind: 'set', scope, theme, on }`・`{ kind: 'same', same }`・`{ kind: 'order', order }` |
| `create` | `{ scope: 'all' \| 'own' }` |
| `open_file` | `{ theme }` |
| `open_folder` | |
| `import` | `{ themes: [{ id, name, css }], selected }` |

Android は Pinohub に問い合わせます（[development/link.md](https://github.com/3pino/pinohub/blob/main/development/link.md)）。使えるコマンドは `get` と `change` で、画面が戻ったときに読み直します。テーマに対応した Pinohub が無い場合は `available: false` です。

## 開発

構成・試験・リリースの手順は [CONTRIBUTING.md](CONTRIBUTING.md) にあります。

## ライセンス

MIT
