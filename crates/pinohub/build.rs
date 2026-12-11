// `server` is answered in Rust (the config file on a PC) or by the Kotlin plugin (Android); `open` and
// `setup` by Kotlin only. This generates the permissions for all three.
const COMMANDS: &[&str] = &["server", "open", "setup"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).android_path("android").build();
}
