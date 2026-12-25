//! Installs a deb with `pkexec dpkg -i`. Cancelling the password prompt ends it: the updater's own install would ask for
//! the password again with kdialog or zenity.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

#[derive(Debug, PartialEq, Eq)]
pub enum Installed {
    Done,
    /// The password prompt was dismissed: nothing changed
    Cancelled,
}

/// A downloaded and verified package, held for the webview as a resource.
pub struct Package(pub Vec<u8>);

impl tauri::Resource for Package {}

pub fn check(bytes: &[u8]) -> Result<(), String> {
    if bytes.starts_with(b"!<arch>\ndebian-binary") {
        Ok(())
    } else {
        Err("the update is not a deb package".to_owned())
    }
}

/// Blocks until the user has answered the password prompt and dpkg is done.
pub fn install(bytes: &[u8]) -> Result<Installed, String> {
    check(bytes)?;
    let dir = tempfile::Builder::new()
        .prefix("3pino-update-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|e| format!("cannot make a folder for the package: {e}"))?;
    let package = dir.path().join("update.deb");
    fs::write(&package, bytes).map_err(|e| format!("cannot write the package: {e}"))?;
    let output = Command::new("pkexec")
        .args(["dpkg", "-i"])
        .arg(package)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run pkexec: {e}"))?;
    outcome(output.status.code(), &output.stderr)
}

fn outcome(code: Option<i32>, stderr: &[u8]) -> Result<Installed, String> {
    match code {
        Some(0) => Ok(Installed::Done),
        // pkexec: the password prompt was dismissed
        Some(126) => Ok(Installed::Cancelled),
        // pkexec: not authorized
        Some(127) => Err("pkexec could not authorize the installation".to_owned()),
        _ => {
            let stderr = String::from_utf8_lossy(stderr);
            let mut tail: Vec<&str> = stderr.lines().rev().take(3).collect();
            tail.reverse();
            Err(format!("dpkg failed: {}", tail.join(" ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_deb_is_installed() {
        assert!(check(b"!<arch>\ndebian-binary   ").is_ok());
        assert!(check(b"MZ\x90").is_err());
        assert!(check(b"").is_err());
    }

    #[test]
    fn dismissing_the_password_prompt_is_not_an_error() {
        assert_eq!(outcome(Some(0), b""), Ok(Installed::Done));
        assert_eq!(outcome(Some(126), b""), Ok(Installed::Cancelled));
        assert!(outcome(Some(127), b"").is_err());
        assert_eq!(
            outcome(Some(1), b"a\nb\nc\nd\n"),
            Err("dpkg failed: b c d".to_owned())
        );
        assert!(outcome(None, b"").is_err());
    }
}
