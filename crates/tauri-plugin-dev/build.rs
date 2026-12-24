const COMMANDS: &[&str] = &["claim_request", "submit_result"];

fn main() {
    tauri_plugin::Builder::new(COMMANDS).build();
}
