// `diag_write` is handled asynchronously by a background writer thread in Rust.
// `diag_build`, `diag_clear`, `diag_save`, `diag_share`, `diag_open_saved`, `diag_server_status`,
// and `diag_send` enforce that previewed content and uploaded/saved/shared content are identical.
const COMMANDS: &[&str] = &[
    "diag_write",
    "diag_write_batch",
    "diag_set_context",
    "diag_build",
    "diag_clear",
    "diag_save",
    "diag_share",
    "diag_open_saved",
    "diag_server_status",
    "diag_send",
    "diag_progress",
];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .build();
}
