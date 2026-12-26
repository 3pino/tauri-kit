// On Android, `status` and `prepare` are answered by the Kotlin plugin (android/), the others that exist there in Rust
const COMMANDS: &[&str] = &[
    "set_work",
    "set_keep",
    "set_hooks",
    "set_snapshot",
    "ack_hook",
    "finish_hook",
    "status",
    "prepare",
    "abort",
    "restart",
    "download_deb",
    "install_deb",
];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .build();

    // For `tests/plugin.rs`: a Tauri app imports `TaskDialogIndirect` (through muda), which needs common controls v6,
    // and test executables get no manifest of their own (an app gets one from tauri-build)
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") == "windows" && var("CARGO_CFG_TARGET_ENV") == "msvc" {
        println!("cargo::rustc-link-arg-tests=/MANIFEST:EMBED");
        println!(
            "cargo::rustc-link-arg-tests=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' \
             version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}
