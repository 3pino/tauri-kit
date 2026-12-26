// The commands are implemented in Kotlin (android/). This only generates the permissions.
const COMMANDS: &[&str] = &["can_install", "open_install_settings", "latest_tag", "download_and_install", "download", "install"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).android_path("android").build();
}
