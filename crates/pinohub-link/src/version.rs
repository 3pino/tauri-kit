//! Whether a pinohub is new enough. A wrong answer here locks every user out, so only a version that is clearly
//! older counts as old: what cannot be read does not.

/// The oldest pinohub the apps work with. A pre-release of it (`0.3.16-beta.1`) counts as it.
pub const MIN_VERSION: &str = "0.3.16";

/// The numbers of a version, without what follows them (`-beta.1`, `~beta.1`, `+build`, a Debian revision):
/// `v0.3.16-beta.11` -> `[0, 3, 16]`. None: not a version (fewer than two numbers).
fn numbers(version: &str) -> Option<[u64; 3]> {
    let version = version.trim();
    let version = version.strip_prefix('v').unwrap_or(version);
    let core = version
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .next()?;
    let mut out = [0; 3];
    let mut count = 0;
    for part in core.split('.').take(3) {
        if part.is_empty() {
            break;
        }
        out[count] = part.parse().ok()?;
        count += 1;
    }
    (count >= 2).then_some(out)
}

/// Whether [version] is at least [`MIN_VERSION`], leaving the pre-release part out. None: not a version.
pub fn is_supported(version: &str) -> Option<bool> {
    Some(numbers(version)? >= numbers(MIN_VERSION)?)
}

/// Clearly older than [`MIN_VERSION`].
pub fn is_old(version: &str) -> bool {
    is_supported(version) == Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_and_betas_are_compared_by_their_numbers() {
        for supported in [
            "0.3.16",
            "0.3.16-beta.1",
            "0.3.16-beta.11",
            "0.3.16~beta.1",
            "0.3.16+build.1",
            "0.3.16-1",
            "v0.3.16",
            " 0.3.16\n",
            "0.3.17-beta.1",
            "0.3.100",
            "0.10.0",
            "0.4.0-beta.1",
            "1.0.0",
        ] {
            assert_eq!(is_supported(supported), Some(true), "{supported}");
        }
        for old in ["0.3.15", "0.3.15-beta.2", "0.3.9", "0.3.0", "v0.2.2", "0.3", "0.0.1"] {
            assert_eq!(is_supported(old), Some(false), "{old}");
            assert!(is_old(old), "{old}");
        }
    }

    #[test]
    fn development_builds_are_not_locked_out() {
        // A build made outside a release keeps the version of the files, or has Tauri's "1.0" (no tauri.properties)
        for supported in ["0.3.16", "0.3.16-dev", "0.3.16-debug", "1.0"] {
            assert_eq!(is_supported(supported), Some(true), "{supported}");
        }
    }

    #[test]
    fn what_cannot_be_read_is_not_old() {
        for unknown in ["", "dev", "beta", "3", "1:0.3.16", "-0.3.15", "99999999999999999999.0.0"] {
            assert_eq!(is_supported(unknown), None, "{unknown:?}");
            assert!(!is_old(unknown), "{unknown:?}");
        }
    }
}
