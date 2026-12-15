# tauri-kit

3pino のアプリ共通の、Tauri（Rust・Kotlin）のプラグイン。

| クレート | 役目 |
| --- | --- |
| [`tauri-kit`](crates/kit) | アプリの `lib.rs` の定型: 単一インスタンス・デスクトップの更新・デバイスの事実の注入・開発者ツール |
| [`tauri-plugin-apk-updater`](crates/apk-updater) | Android で、GitHub Releases の APK を取って、インストーラーを開く |
| [`tauri-plugin-haptics`](crates/haptics) | Android で、操作の合図の短い振動（ネイティブ）。アプリの設定・サイレント・集中モードで止める |
| [`tauri-plugin-pinohub`](crates/pinohub) | pinohub との連携: サーバーのアドレスを尋ねる（Android は pinohub に、PC は設定ファイル）。Android では、pinohub が渡す通知を受ける |

crates.io には出さない。git の依存（タグ指定）で取り込む。JS 側の呼び出し（`@3pino/app-kit-web/updater`）と、版を揃える。

## tauri-kit の使い方

`src-tauri/Cargo.toml`:

```toml
tauri-kit = { git = "https://github.com/3pino/tauri-kit", tag = "v0.6.1" }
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

- `with_single_instance_then(|app| …)`: 2 つ目の起動のときの動きを、アプリが決める
- `with_single_instance_args(|app, args| …)`: 同じで、2 つ目の起動のコマンドライン（`args[0]` はプログラム）も受ける（kakiume: `--page` で求めたページを開く）。2 つ目のプロセスが待っているあいだに呼ばれるので、重い処理は別のスレッドへ
- `PlatformInfo::detect_with(Some(capabilities))`: アプリごとの方針を `capabilities` に入れる。`init_script(name, &値)` と `platform::plugin(name, &値)` は、直列化できる値なら何でも受ける（アプリが自分の型を使える）
- 名前（`__MYAPP_PLATFORM__`）は、既定の `platform::DEFAULT_GLOBAL_NAME`（`__APP_PLATFORM__`）にすれば、Web 側の `configurePlatform` が要らない
- `open_devtools` は、配布版でも開発者ツールを開く（feature `devtools`。既定で有効）。Web 側は `invoke('open_devtools')`
- `tauri-plugin-single-instance` はアプリの依存に要らない（権限が無いので、kit が持つ）

## apk-updater の使い方

`src-tauri/Cargo.toml`（Android だけで使う）:

```toml
[target.'cfg(target_os = "android")'.dependencies]
tauri-plugin-apk-updater = { git = "https://github.com/3pino/tauri-kit", tag = "v0.6.1" }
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
| `can_install` | なし | `{ granted, via }`（入れられるか。`via` は `pinohub`（pinohub が入れる）か `installer`（「不明なアプリのインストール」の許可）） |
| `open_install_settings` | なし | なし（その設定画面を開く） |
| `latest_tag` | なし | `{ tag }`（GitHub の API を使わず、`releases/latest` の転送先から読む） |
| `download_and_install` | `{ url, onProgress: Channel<{ downloaded, total }> }` | `{ via }`（pinohub に頼んだか、取ってインストーラーを開いたか） |

- [pinohub](https://github.com/3pino/pinohub) が入っていて Shizuku が使えるときは、pinohub に頼む（pinohub の `docs/link.md` の「更新を頼む」）。pinohub が入れるので、許可もインストーラーの画面も要らない。進み具合は `onProgress` に届き、入れ終わると Android がアプリを入れ替える。pinohub が失敗したときは、許可があればインストーラーで入れ直す
- pinohub に頼むのは、本物の pinohub（パッケージ名と署名の証明書。`tauri-plugin-pinohub` と同じ確認の方法）のときだけ
- `url` は `https://github.com/<repo>/releases/download/…….apk` だけ通る
- 取ったファイルが zip（APK）でなければ、インストーラーへ渡さずに捨てる
- 署名の照合は Android のインストーラーが行う（今の版と同じ鍵の APK しか入らない）

Kotlin の試験は、下の「Kotlin の試験」。

## haptics の使い方

`src-tauri/Cargo.toml`（Android だけ）:

```toml
[target.'cfg(target_os = "android")'.dependencies]
tauri-plugin-haptics = { git = "https://github.com/3pino/tauri-kit", tag = "v0.6.1" }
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
- Kotlin の試験: 下の「Kotlin の試験」

## pinohub の使い方

3pino Works Server のアドレスの管理と通知の配達は、[pinohub](https://github.com/3pino/pinohub) が引き受ける。アプリは、サーバーの設定を自分では持たず、pinohub に尋ねる。pinohub 側の決まりは、pinohub の [docs/link.md](https://github.com/3pino/pinohub/blob/main/docs/link.md)。

`src-tauri/Cargo.toml`:

```toml
tauri-plugin-pinohub = { git = "https://github.com/3pino/tauri-kit", tag = "v0.6.1" }
```

`src-tauri/src/lib.rs`: `.plugin(tauri_plugin_pinohub::init())`（すべての OS）。`src-tauri/capabilities/*.json` に権限 `pinohub:default`（読むだけなら `pinohub:allow-server`）。

JS から呼ぶコマンド（`plugin:pinohub|…`）:

| コマンド | 引数 | 返り値 |
| --- | --- | --- |
| `server` | なし | `{ installed, denied, v, url, login, state, error }`。Android は pinohub に尋ねる。PC は pinohub の設定ファイル（`<設定のフォルダ>/pinohub/config.json`）を読む（`url` だけ。`state` は `unknown`） |
| `open` | なし | なし（Android: pinohub を開く。無ければダウンロードのページ） |
| `setup` | `{ server }` | なし（Android: 前に自分で持っていたアドレスを pinohub に渡す。pinohub が、利用者に尋ねてから使う） |

- `url` が空なら、サーバーは未設定。`installed` が偽なら、pinohub が無い（Android は、本物の pinohub の署名まで確認する）。アプリは、その画面で「pinohub で設定」を出す
- アプリは、`url` に自分のパス（`/disnans`・`/offsave`）を足して使う
- Rust だけで足りるとき（PC のアプリ）は、`tauri_plugin_pinohub::config::server_url()` が設定ファイルを直接読む

### メッセージを受ける（Android）

pinohub のブロードキャスト（サーバーからのメッセージ、サーバーの変更）は、ライブラリの `PushReceiver` が受け、アプリの `PinohubHandler` に渡す。`PushReceiver` は、pinohub だけが送れる（署名レベルの権限で守る。Android 14 以降は、送り主のパッケージも見る）。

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
- 通知を出すのは、いつもアプリ。pinohub は、アプリの代わりに通知を出さない
- 画面（JS）には渡さない。画面があるときは、`server` を読み直す（アプリに戻ったときなど）

### サーバーに送る（Android）

`PinohubLink.up(context, json)` が、サーバーの自分の部分へのメッセージを、pinohub の接続に乗せて送る（pinohub の docs/link.md の「サーバーに送る」）。アプリが自分でサーバーにつなぐ代わり。サーバーの答えは、`onPush` に届く（このデバイスだけ）。

- 答えは、送れたら `null`。だめなら理由: `absent`（pinohub が無い）・`old_pinohub`（pinohub が古い）・`denied`・`not_connected`（pinohub がサーバーにつながっていない）・`server_old`（サーバーが古い）・`bad_json`・`too_large`（256 KiB まで）
- 送れなかったら、アプリは自分でサーバーにつなぐ。送れても、サーバーが受け取ったとは限らない。答えが来なければ、あとで送り直す
- 少しのあいだ止まるので、メインスレッドでは呼ばない
- Kotlin の試験: 下の「Kotlin の試験」

### 起動中に受け渡す（PC）

PC では、起動しているアプリが、pinohub にローカルのソケット（Windows は名前付きパイプ）でつなぎ、サーバーからのメッセージを受け、自分のメッセージ（`up`）を送れる（pinohub の docs/link.md の「起動しているアプリとの受け渡し（PC）」）。

```rust
use tauri_plugin_pinohub::handoff::{self, Event};

let link = handoff::connect("offsave", |event| match event {
    Event::Push(p) => { /* p.data */ }
    Event::Server(s) => { /* s.state（connected など） */ }
    Event::Gone => { /* pinohub が終わった。自分でつなぐ */ }
});
link.up(&serde_json::json!({"type": "heartbeat"})).await?;
```

- pinohub が動いていない間は、2 秒から 1 分まで、間を空けながらつなぎ直す
- `up` の答えは、送れたら `Ok`。だめなら理由: `not_running`（pinohub が動いていない）・`timeout`・`not_connected`・`server_old`・`bad_json`。サーバーの答えは `Event::Push` に届く
- 受け取るのは、動いている間だけ。止まっている間のメッセージは届かない

## Kotlin の試験

`android-check/` が、各プラグインの Kotlin を Android の SDK と tauri の Android のライブラリでコンパイルし、単体の試験を動かす（Rust のビルド・APK・実機は使わない）。CI の `android` が、push のたびに動かす。Android Gradle Plugin と Kotlin の版は、アプリの Android プロジェクトとそろえる（`android-check/build.gradle.kts`）。

```sh
export TAURI_ANDROID_DIR="$(dirname "$(cargo metadata --format-version 1 | jq -r '.packages[] | select(.name == "tauri") | .manifest_path')")/mobile/android"
gradle -p android-check :tauri-plugin-apk-updater:testDebugUnitTest :tauri-plugin-haptics:testDebugUnitTest :tauri-plugin-pinohub:testDebugUnitTest
```

- `gradle` は 9.9 以降（アプリの `gen/android/gradlew` を `-p` つきで使ってもよい）。`ANDROID_HOME` に、`platforms;android-36` が要る
- プラグインを足したら、`android-check/settings.gradle.kts` と CI のタスクにも足す
- 取り込むアプリの Android プロジェクトでも、`cd src-tauri/gen/android && ./gradlew :tauri-plugin-apk-updater:testDebugUnitTest` のように動かせる

## ライセンス

MIT
