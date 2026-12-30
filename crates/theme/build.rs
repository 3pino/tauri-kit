const COMMANDS: &[&str] = &["get", "select", "create", "open_file", "open_folder", "import"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).build();
}
