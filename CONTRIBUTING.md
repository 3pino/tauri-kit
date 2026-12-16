# 開発の手引き

tauri-kit（3pino Works のアプリが共通で使う Tauri の部品）の開発とリリースの手順です。使い方は [README.md](README.md) にあります。共通のルール・リリースの手順は [3pino/works](https://github.com/3pino/works) に従います。

## 構成

- `crates/kit/`: `lib.rs` の定型（単一インスタンス・更新の登録・デバイスの事実・開発者ツール・ウィンドウの状態）
- `crates/apk-updater/`・`crates/haptics/`・`crates/shizuku/`・`crates/pinohub/`: Tauri のプラグイン（Rust と Kotlin）
- `android-check/`: 各プラグインの Kotlin をコンパイルし、単体の試験を動かす Gradle のプロジェクト（[README.md の「Kotlin の試験」](README.md#kotlin-の試験)）

## テスト・検査

```sh
git config core.hooksPath .githooks                         # 一度だけ。commit の前に check-typos --staged（誤字・画面の言葉）を動かす
npx --yes -p github:3pino/works#v0.17.3 check-docs
npx --yes -p github:3pino/works#v0.17.3 check-typos
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Kotlin の試験は [README.md の「Kotlin の試験」](README.md#kotlin-の試験)。Android の版（Android Gradle plugin・Gradle・compileSdk・Java）は works の `android.json` にそろえる（`check-pins` が確かめる）。

## リリース

アプリは、タグ（`tag = "vX.Y.Z"`）で tauri-kit を読む。変更を `main` に入れ、CI が通ったら、タグを付ける。

```sh
git tag vX.Y.Z && git push origin vX.Y.Z
```

そのあと、各アプリの `Cargo.toml` のタグを上げ（`check-pins --fix`）、`cargo update -p tauri-kit` で `Cargo.lock` を更新する。
