// The commands are implemented in Kotlin (android/). This only generates the permissions.
const COMMANDS: &[&str] = &["vibrate", "set_enabled"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).android_path("android").build();
}
