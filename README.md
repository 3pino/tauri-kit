# tauri-kit

3pino のアプリ共通の、Tauri（Rust・Kotlin）のプラグイン。

| クレート | 役目 |
| --- | --- |
| [`tauri-plugin-apk-updater`](crates/apk-updater) | Android で、GitHub Releases の APK を取って、インストーラーを開く |

crates.io には出さない。git の依存（タグ指定）で取り込む。JS 側の呼び出し（`@3pino/app-kit-web/updater`）と、版を揃える。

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
