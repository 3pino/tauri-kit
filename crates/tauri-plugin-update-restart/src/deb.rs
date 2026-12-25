//! Installs a deb with `pkexec dpkg -i`. Cancelling the password prompt ends it: the updater's own install would ask for
//! the password again with kdialog or zenity. Also tells whether dpkg has set a package up.
//!
//! The programs are named by their full paths: `pkexec` looks a name up in the caller's `PATH`, and what it finds runs
//! as root.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

const PKEXEC: &str = "/usr/bin/pkexec";
const DPKG: &str = "/usr/bin/dpkg";
const DPKG_QUERY: &str = "/usr/bin/dpkg-query";

#[derive(Debug, PartialEq, Eq)]
pub enum Installed {
    Done,
    /// The password prompt was dismissed: nothing changed
    Cancelled,
    /// dpkg failed: files may have been replaced without the package being set up
    Failed(String),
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

/// Blocks until the user has answered the password prompt and dpkg is done. An error: dpkg did not run.
pub fn install(bytes: &[u8]) -> Result<Installed, String> {
    check(bytes)?;
    let dir = tempfile::Builder::new()
        .prefix("3pino-update-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|e| format!("cannot make a folder for the package: {e}"))?;
    let package = dir.path().join("update.deb");
    fs::write(&package, bytes).map_err(|e| format!("cannot write the package: {e}"))?;
    let output = Command::new(PKEXEC)
        .args([DPKG, "-i"])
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
            Ok(Installed::Failed(format!(
                "dpkg failed: {}",
                tail.join(" ")
            )))
        }
    }
}

/// Whether the package that installed `file` is set up: false while dpkg works on it and after dpkg failed on it. True
/// where there is no dpkg.
pub fn configured(file: &Path) -> bool {
    if !Path::new(DPKG_QUERY).exists() {
        return true;
    }
    let Some(listing) = query(&["-S".as_ref(), file.as_os_str()]) else {
        return false;
    };
    let Some(package) = package_of(&listing) else {
        return false;
    };
    let format = "-f=${db:Status-Status}";
    query(&["-W".as_ref(), format.as_ref(), package.as_ref()]).is_some_and(|s| is_set_up(&s))
}

fn query(args: &[&OsStr]) -> Option<String> {
    let output = Command::new(DPKG_QUERY)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The package in what `dpkg-query -S` lists: `app: /usr/bin/app`, `app:amd64: …` or `app, other: …`
fn package_of(listing: &str) -> Option<&str> {
    let line = listing.lines().find(|line| !line.contains("diversion "))?;
    let (packages, _) = line.split_once(": ")?;
    packages.split(", ").next()
}

/// Triggers that are still to run (menus, icon caches) do not keep the app from starting
fn is_set_up(status: &str) -> bool {
    matches!(
        status.trim(),
        "installed" | "triggers-awaited" | "triggers-pending"
    )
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
            Ok(Installed::Failed("dpkg failed: b c d".to_owned()))
        );
        assert!(matches!(outcome(None, b""), Ok(Installed::Failed(_))));
    }

    #[test]
    fn a_package_is_set_up_once_dpkg_is_done_with_it() {
        assert_eq!(package_of("app: /usr/bin/app\n"), Some("app"));
        assert_eq!(
            package_of("lib:amd64, lib:i386: /usr/share/x\n"),
            Some("lib:amd64")
        );
        assert_eq!(
            package_of("diversion by dash from: /bin/sh\nbash: /bin/sh\n"),
            Some("bash")
        );
        assert_eq!(package_of(""), None);
        for status in ["installed\n", "triggers-pending", "triggers-awaited"] {
            assert!(is_set_up(status), "{status}");
        }
        for status in ["unpacked", "half-configured", "half-installed", ""] {
            assert!(!is_set_up(status), "{status}");
        }
    }

    #[test]
    fn dpkg_is_asked_about_the_package_of_a_file() {
        if !Path::new(DPKG_QUERY).exists() {
            return;
        }
        assert!(configured(Path::new(DPKG)));
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(!configured(file.path()));
    }
}
