# 開発の手引き

最終更新: v0.25.0

tauri-kit（3pino Works のアプリが共通で使う Tauri の部品）の開発とリリースの手順です。使い方は [README.md](README.md) にあります。共通のルール・リリースの手順は [3pino/works](https://github.com/3pino/works) に従います。

## 構成

- `crates/kit/`: `lib.rs` の定型（単一インスタンス・更新の登録・デバイスの事実・開発者ツール・ウィンドウの状態）、ウィンドウの状態の保存（`window_keep.rs`。実際のウィンドウの試験 `tests/window_keep.rs` は Windows のみ）と、サインアウト中にプロセスを起動しないための見張り（`session_end.rs`。試験 `tests/session_end.rs` は Windows のみ）と、更新の後にアイコンを読み直すように Windows へ伝える処理（`shell_notify.rs`。通知が届くことの試験は Windows のみ）と、Alt でページが白くなる・止まるのを防ぐ hook（`alt_menu.rs`。試験は Windows のみ）と、ドラッグの不具合の回避（`window_drag.rs`。試験は Windows のみで、CI の `test-windows` が動かす。`tests/` は実際の Tauri のアプリを作るので、`build.rs` が試験の exe にマニフェストを付ける）
- `crates/apk-updater/`・`crates/haptics/`・`crates/shizuku/`・`crates/shared-settings/`・`crates/pinohub/`・`crates/tauri-plugin-diag/`: Tauri のプラグイン（Rust と Kotlin）
- `crates/pinohub-link/`: Pinohub が持つアドレスと状態の読み取り（Tauri 非依存。`crates/pinohub` の中身で、CLI も使う）。状態の判定は `judge.rs`、版の判定は `version.rs`
- `crates/app-paths/`: 統一保存フォルダのパス解決・権限付き作成・原子的書き込み・移行の補助・移した後の古い場所の削除・JSONC（Tauri 非依存）
- `crates/diag-log/`: 診断ログの保存・切り替え・秘密の除去・レポートの組み立て・panic の記録（Tauri 非依存）
- `crates/dev-ipc/`: 開発者 CLI のローカル IPC プロトコルと通信（Tauri 非依存）。通信（`local`）は `tauri-plugin-update-restart` も使う
- `crates/conditions/`: デバイスの条件を書ける指定の一覧の解析・判定・編集（依存なし。構文は [README](crates/conditions/README.md)）。Pinohub の同期の処理とサーバーが使う
- `crates/theme/`: テーマのプラグイン。変更の監視は `watch.rs`（PC のみ）、Android は Pinohub に問い合わせる Kotlin（`android/`）
- `crates/theme-store/`: テーマのファイルと選択の読み書き（Tauri 非依存）。プラグインと、Pinohub の CLI が使う
- `crates/tauri-plugin-dev/`: デスクトップ向けの開発者 CLI プラグイン（Rust と、eval 用の JS）
- `crates/tauri-plugin-update-restart/`: 更新のときの終了と復元のプラグイン（Rust と Kotlin。`tests/` はモックのランタイムの Tauri のアプリを作るので、`build.rs` が試験の exe にマニフェストを付ける。Android は、Kotlin が JNI（`src/android.rs` と `RustBridge.kt`）で Rust に尋ねる）
- `android-check/`: 各プラグインの Kotlin をコンパイルし、単体の試験を動かす Gradle のプロジェクト（[Kotlin の試験](#kotlin-の試験)）

## テスト・検査

```sh
git config core.hooksPath .githooks                         # 一度だけ。commit の前に check-typos --staged（誤字・画面の言葉）を動かす
npx --yes -p github:3pino/works#v0.29.9 check-docs
npx --yes -p github:3pino/works#v0.29.9 check-typos
npx --yes -p github:3pino/works#v0.29.9 check-pins
node --test crates/tauri-plugin-dev/js/*.test.mjs
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Linux の `cargo test` は、`launcher_badge` の試験で `dbus-daemon` を使います（試験用のバスを起動するので、画面には何も出ません）。

push の前には、`.githooks/pre-push` が CI の検査のうちコンパイルの要らないものを動かします。

Android の版（Android Gradle plugin・Gradle・compileSdk・Java）は works の `android.json` にそろえる（`check-pins` が確認する）。

## Kotlin の試験

`android-check/` が、各プラグインの Kotlin を Android の SDK と tauri の Android のライブラリでコンパイルし、単体の試験を動かす（Rust のビルド・APK・実機は使わない）。CI の `android` が、PR と `main` への push のたびに動かす。Android Gradle Plugin と Kotlin の版は、アプリの Android プロジェクトとそろえる（`android-check/build.gradle.kts`）。

```sh
export TAURI_ANDROID_DIR="$(dirname "$(cargo metadata --format-version 1 | jq -r '.packages[] | select(.name == "tauri") | .manifest_path')")/mobile/android"
gradle -p android-check :tauri-plugin-apk-updater:testDebugUnitTest :tauri-plugin-diag:testDebugUnitTest :tauri-plugin-haptics:testDebugUnitTest :tauri-plugin-pinohub:testDebugUnitTest :tauri-plugin-shared-settings:testDebugUnitTest :tauri-plugin-shizuku:testDebugUnitTest :tauri-plugin-theme:testDebugUnitTest :tauri-plugin-update-restart:testDebugUnitTest
```

- `gradle` は 9.9 以降（アプリの `gen/android/gradlew` を `-p` つきで使ってもよい）。`ANDROID_HOME` に、`platforms;android-37.0` が必要（compileSdk は works の android.json と同じ 37）
- プラグインを足したら、`android-check/settings.gradle.kts` と CI のタスクにも足す
- 取り込むアプリの Android プロジェクトでも、`cd src-tauri/gen/android && ./gradlew :tauri-plugin-apk-updater:testDebugUnitTest` のように動かせる

## リリース

アプリは、タグ（`tag = "vX.Y.Z"`）で tauri-kit を読む。変更を `main` に入れ、CI が通ったら、タグを付ける。タグの push でも CI が動き、古い固定があれば失敗する（README の例の、tauri-kit 自身への固定は、タグの後に上げる）。

```sh
git tag vX.Y.Z && git push origin vX.Y.Z
```

そのあと、各アプリの `Cargo.toml` のタグを上げ（`check-pins --fix`）、`cargo update -p tauri-kit` で `Cargo.lock` を更新する。
