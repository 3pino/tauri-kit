# tauri-kit

3pino のアプリ共通の、Tauri（Rust・Kotlin）のプラグイン。

| クレート | 役目 |
| --- | --- |
| [`tauri-kit`](crates/kit) | アプリの `lib.rs` の定型: 単一インスタンス・デスクトップの更新・デバイスの事実の注入・開発者ツール |
| [`tauri-plugin-apk-updater`](crates/apk-updater) | Android で、GitHub Releases の APK を取って、インストーラーを開く |

crates.io には出さない。git の依存（タグ指定）で取り込む。JS 側の呼び出し（`@3pino/app-kit-web/updater`）と、版を揃える。

## tauri-kit の使い方

`src-tauri/Cargo.toml`:

```toml
tauri-kit = { git = "https://github.com/3pino/tauri-kit", tag = "v0.2.0" }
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
- `PlatformInfo::detect_with(Some(capabilities))`: アプリごとの方針を `capabilities` に入れる。`init_script(name, &値)` と `platform::plugin(name, &値)` は、直列化できる値なら何でも受ける（アプリが自分の型を使える）
- 名前（`__MYAPP_PLATFORM__`）は、既定の `platform::DEFAULT_GLOBAL_NAME`（`__APP_PLATFORM__`）にすれば、Web 側の `configurePlatform` が要らない
- `open_devtools` は、配布版でも開発者ツールを開く（feature `devtools`。既定で有効）。Web 側は `invoke('open_devtools')`
- `tauri-plugin-single-instance` はアプリの依存に要らない（権限が無いので、kit が持つ）

## apk-updater の使い方

`src-tauri/Cargo.toml`（Android だけで使う）:

```toml
[target.'cfg(target_os = "android")'.dependencies]
tauri-plugin-apk-updater = { git = "https://github.com/3pino/tauri-kit", tag = "v0.1.0" }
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
| `can_install` | なし | `{ granted }`（「不明なアプリのインストール」の許可） |
| `open_install_settings` | なし | なし（その設定画面を開く） |
| `latest_tag` | なし | `{ tag }`（GitHub の API を使わず、`releases/latest` の転送先から読む） |
| `download_and_install` | `{ url, onProgress: Channel<{ downloaded, total }> }` | なし（取って、インストーラーを開く） |

- `url` は `https://github.com/<repo>/releases/download/…….apk` だけ通る
- 取ったファイルが zip（APK）でなければ、インストーラーへ渡さずに捨てる
- 署名の照合は Android のインストーラーが行う（今の版と同じ鍵の APK しか入らない）

### Kotlin の試験

アプリの Android プロジェクトから動かす。

```sh
cd src-tauri/gen/android && ./gradlew :tauri-plugin-apk-updater:testDebugUnitTest
```

## ライセンス

MIT
