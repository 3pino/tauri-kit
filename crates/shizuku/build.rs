// The commands are implemented in Kotlin (android/). This only generates the permissions.
const COMMANDS: &[&str] = &[
    "status",
    "request",
    "open_manager",
    "check",
    "fix",
    "open_app_settings",
    "watch",
    "take_open_request",
];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).android_path("android").build();
}
