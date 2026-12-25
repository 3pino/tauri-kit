//! Whether the executable of the running process has been replaced (a package installed over it).

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a new executable stays unchanged before the app restarts into it by itself, so that it does not restart
/// while the package is still being installed
pub const SETTLE: Duration = Duration::from_secs(10);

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
}
