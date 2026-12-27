// The command is implemented in Kotlin (android/). This only generates the permissions.
const COMMANDS: &[&str] = &["sync"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).android_path("android").build();
}
