const COMMANDS: &[&str] = &["get", "change", "create", "open_file", "open_folder", "import"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).android_path("android").build();
}
