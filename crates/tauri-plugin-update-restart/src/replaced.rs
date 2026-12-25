//! Whether the executable of the running process has been replaced (a package installed over it), and whether the app
//! may then restart by itself.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::deb::Installed;

/// How long a new executable stays unchanged before the app restarts into it by itself, so that it does not restart
/// while the package is still being installed
pub const SETTLE: Duration = Duration::from_secs(10);
/// How long after `install_deb` the app waits for `restart` before it may restart by itself
const INSTALL_WAIT: Duration = Duration::from_secs(5 * 60);
/// How long after what must not be lost could not be saved before the next try
const SAVE_RETRY_WAIT: Duration = Duration::from_secs(5 * 60);

/// What keeps the app from restarting by itself.
#[derive(Debug, Default)]
pub struct SelfRestart {
    /// dpkg failed: the app does not restart by itself until a restart is asked for, as the new version may not start
    install_failed: bool,
    not_before: Option<Instant>,
}

impl SelfRestart {
    /// `install_deb` ran.
    pub fn installed(&mut self, outcome: &Installed, now: Instant) {
        match outcome {
            // The app restarts after what it does with the new version
            Installed::Done => {
                self.install_failed = false;
                self.not_before = Some(now + INSTALL_WAIT);
            }
            Installed::Failed(_) => self.install_failed = true,
            Installed::Cancelled => {}
        }
    }

    /// The app or Pinohub asked for a restart.
    pub fn asked(&mut self) {
        *self = Self::default();
    }

    pub fn not_saved(&mut self, now: Instant) {
        self.not_before = Some(now + SAVE_RETRY_WAIT);
    }

    pub fn allowed(&self, now: Instant) -> bool {
        !self.install_failed && self.not_before.is_none_or(|at| now >= at)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    /// Device and inode
    file: (u64, u64),
    len: u64,
    modified: (i64, i64),
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    Some(Stamp {
        file: (meta.dev(), meta.ino()),
        len: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
    })
}

pub struct Watch {
    path: PathBuf,
    /// The device and inode of the running executable
    running: (u64, u64),
    /// The new executable, and since when it has not changed
    candidate: Option<(Stamp, Instant)>,
}

impl Watch {
    pub fn new(path: PathBuf, running: &fs::Metadata) -> Self {
        Self {
            path,
            running: (running.dev(), running.ino()),
            candidate: None,
        }
    }

    /// For this process, if a package installed its executable (under `/usr`).
    pub fn of_current_exe() -> Option<Self> {
        let path = std::env::current_exe().ok()?;
        if !path.starts_with("/usr") {
            return None;
        }
        // The running file itself, even after the path points to another
        let running = fs::metadata("/proc/self/exe").ok()?;
        Some(Self::new(path, &running))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the path now holds another file. False when it is gone (the package was removed).
    pub fn replaced(&self) -> bool {
        stamp(&self.path).is_some_and(|s| s.file != self.running)
    }

    /// [`replaced`](Self::replaced), and unchanged for [`SETTLE`] since the first call that saw it.
    pub fn settled(&mut self, now: Instant) -> bool {
        let Some(new) = stamp(&self.path).filter(|s| s.file != self.running) else {
            self.candidate = None;
            return false;
        };
        match self.candidate {
            Some((seen, since)) if seen == new => now.saturating_duration_since(since) >= SETTLE,
            _ => {
                self.candidate = Some((new, now));
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_executable_is_taken_once_it_stays_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("app");
        fs::write(&exe, "old").unwrap();
        let mut watch = Watch::new(exe.clone(), &fs::metadata(&exe).unwrap());
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        assert!(!watch.replaced());
        assert!(!watch.settled(at(0)));

        // As dpkg does: the new file is written beside the old one and renamed over it
        let new = dir.path().join("app.dpkg-new");
        fs::write(&new, "new").unwrap();
        fs::rename(&new, &exe).unwrap();
        assert!(watch.replaced());
        assert!(!watch.settled(at(1)));
        assert!(!watch.settled(at(10)));
        assert!(watch.settled(at(11)));

        // Changed again: wait again
        fs::write(&exe, "newer").unwrap();
        assert!(!watch.settled(at(12)));
        assert!(!watch.settled(at(21)));
        assert!(watch.settled(at(22)));

        fs::remove_file(&exe).unwrap();
        assert!(!watch.replaced());
        assert!(!watch.settled(at(60)));
    }

    #[test]
    fn a_test_binary_is_not_watched() {
        assert!(Watch::of_current_exe().is_none());
    }

    #[test]
    fn after_dpkg_failed_it_restarts_only_once_asked() {
        let now = Instant::now();
        let later = now + Duration::from_secs(24 * 60 * 60);
        let mut restart = SelfRestart::default();
        assert!(restart.allowed(now));

        restart.installed(&Installed::Failed("dpkg failed".to_owned()), now);
        assert!(!restart.allowed(later));
        // Trying again and dismissing the password prompt changes nothing
        restart.installed(&Installed::Cancelled, now);
        assert!(!restart.allowed(later));
        restart.asked();
        assert!(restart.allowed(now));

        // An install that succeeds leaves the restart to the app for a while
        restart.installed(&Installed::Failed("dpkg failed".to_owned()), now);
        restart.installed(&Installed::Done, now);
        assert!(!restart.allowed(now));
        assert!(restart.allowed(later));

        restart.asked();
        restart.not_saved(now);
        assert!(!restart.allowed(now));
        assert!(restart.allowed(later));
    }
}
