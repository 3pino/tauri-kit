// Compiles the Android side of the plugins and runs their unit tests, without Rust, an app or a device.
// The CI runs it (.github/workflows/ci.yml); locally, see "Kotlin の試験" in CONTRIBUTING.md.
rootProject.name = "tauri-kit-android-check"

val plugins = mapOf(
    ":tauri-plugin-apk-updater" to "../crates/apk-updater/android",
    ":tauri-plugin-diag" to "../crates/tauri-plugin-diag/android",
    ":tauri-plugin-haptics" to "../crates/haptics/android",
    ":tauri-plugin-pinohub" to "../crates/pinohub/android",
    ":tauri-plugin-shared-settings" to "../crates/shared-settings/android",
    ":tauri-plugin-shizuku" to "../crates/shizuku/android",
    ":tauri-plugin-theme" to "../crates/theme/android",
    ":tauri-plugin-update-restart" to "../crates/tauri-plugin-update-restart/android",
)
for ((name, dir) in plugins) {
    include(name)
    project(name).projectDir = file(dir)
}

// The Android library of the tauri crate: its mobile/android directory (`cargo metadata` finds it), or the copy
// that a cargo build of a plugin may leave in android/.tauri/tauri-api
val apiDir: File = requireNotNull(
    System.getenv("TAURI_ANDROID_DIR")?.let(::file)
        ?: plugins.values.map { file("$it/.tauri/tauri-api") }.firstOrNull { it.resolve("build.gradle.kts").isFile },
) { "Set TAURI_ANDROID_DIR to the mobile/android directory of the tauri crate (see CONTRIBUTING.md)" }
require(apiDir.resolve("build.gradle.kts").isFile) { "TAURI_ANDROID_DIR has no build.gradle.kts: $apiDir" }
include(":tauri-android")
project(":tauri-android").projectDir = apiDir
