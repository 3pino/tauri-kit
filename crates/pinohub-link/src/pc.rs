//! A PC (Linux and Windows): whether pinohub is installed and running, what it says on its connection for running
//! apps, and starting it.
//!
//! - Installed: Linux, the program `pinohub-app` (the deb `pinohub`); Windows, the installer's uninstall entry
//!   `pinohub`.
//! - Running: it can be connected to (`<runtime folder>/pinohub/link.sock`, `\\.\pipe\pinohub-link-<SID>`).

use crate::protocol::{self, Line, MAX_LINE};
use crate::{config, judge, Phase, Server};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// How long pinohub may take to say its first line.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);
/// How soon [`watch`] tries again while pinohub cannot be connected to: it grows from the first to the second.
const RETRY_FIRST: Duration = Duration::from_millis(500);
const RETRY_LAST: Duration = Duration::from_secs(3);

/// pinohub as installed on this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// What starts it; None when the OS names no program.
    pub program: Option<PathBuf>,
    /// The package's version; None when the OS does not say.
    pub version: Option<String>,
}

/// None: pinohub is not installed.
pub fn installed() -> Option<Installed> {
    imp::installed()
}

/// Starts pinohub; when it runs already, this opens its window. An error when it is not installed.
pub fn launch() -> io::Result<()> {
    let program = installed()
        .and_then(|i| i.program)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "pinohub is not installed"))?;
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    imp::detach(&mut command);
    let mut child = command.spawn()?;
    // Collected when it ends (at once, when pinohub ran already), so that no zombie is left
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// What is known of pinohub now, with [handoff] as what it said (None: it cannot be connected to).
fn facts(handoff: Option<Server>) -> judge::Pc {
    let started_version = config::started_version();
    // The package is asked about only when pinohub does not answer or has not recorded its version
    let installed = (handoff.is_none() || started_version.is_none())
        .then(installed)
        .flatten();
    judge::Pc {
        installed: installed.is_some(),
        installed_version: installed.and_then(|i| i.version),
        started_version,
        config_url: config::file_server_url(),
        handoff,
    }
}

/// What pinohub says now, asked once (blocks for up to two seconds): the same answer as the screen's, for a CLI and
/// for Rust code. [app] is the app's name on the server.
pub fn status(app: &str) -> Server {
    if let Some(url) = config::override_url() {
        return Server::overridden(url);
    }
    judge::pc(facts(ask(app)))
}

/// Where pinohub listens.
#[cfg(unix)]
pub use imp::socket_path;

/// Where pinohub listens.
#[cfg(windows)]
pub use imp::pipe_name;

/// pinohub's first line, on a connection made for it.
fn ask(app: &str) -> Option<Server> {
    let (answer, answered) = mpsc::channel();
    let app = app.to_owned();
    // A read of a pipe has no time limit: it runs on its own thread, which is left behind if pinohub hangs
    std::thread::spawn(move || {
        let _ = answer.send(imp::open_to_ask().ok().and_then(|stream| first_line(stream, &app)));
    });
    answered.recv_timeout(ANSWER_TIMEOUT).ok().flatten()
}

fn first_line<S: Read + Write>(mut stream: S, app: &str) -> Option<Server> {
    writeln!(stream, "{}", protocol::hello(app)).ok()?;
    server_of(&read_line(&mut BufReader::new(stream))?)
}

fn server_of(line: &[u8]) -> Option<Server> {
    match protocol::parse(&serde_json::from_slice(line).ok()?)? {
        Line::Server(server) => Some(server),
        _ => None,
    }
}

/// One line, without the newline. None: the end, or a line too long.
fn read_line<R: BufRead>(r: &mut R) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let n = r
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut line)
        .ok()?;
    if n == 0 || line.len() > MAX_LINE {
        return None;
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    Some(line)
}

/// Tells [on_change] what pinohub says, at once and at each change, for as long as the program runs (a thread of its
/// own). Messages pinohub hands on this connection are read and dropped: an app that wants them connects itself
/// (`tauri_plugin_pinohub::handoff`).
pub fn watch<F>(app: impl Into<String>, on_change: F)
where
    F: FnMut(Server) + Send + 'static,
{
    let app = app.into();
    std::thread::spawn(move || watch_with(&app, imp::open, facts, on_change));
}

fn watch_with<S: Read + Write>(
    app: &str,
    open: impl Fn() -> io::Result<S>,
    facts: impl Fn(Option<Server>) -> judge::Pc,
    mut on_change: impl FnMut(Server),
) {
    let mut told: Option<Server> = None;
    let mut tell = |server: Server| {
        if told.as_ref() != Some(&server) {
            told = Some(server.clone());
            on_change(server);
        }
    };
    let mut wait = RETRY_FIRST;
    loop {
        let mut old = false;
        if let Ok(mut stream) = open() {
            if writeln!(stream, "{}", protocol::hello(app)).is_ok() {
                let mut r = BufReader::new(stream);
                while let Some(line) = read_line(&mut r) {
                    if let Some(server) = server_of(&line) {
                        let server = judge::pc(facts(Some(server)));
                        old = server.phase == Phase::Old;
                        tell(server);
                        // Asked again on a new connection: just after an update, pinohub listens a moment before
                        // it records its new version
                        if old {
                            break;
                        }
                        wait = RETRY_FIRST;
                    }
                }
            }
        }
        if !old {
            tell(judge::pc(facts(None)));
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(RETRY_LAST);
    }
}

#[cfg(unix)]
mod imp {
    use super::{Installed, ANSWER_TIMEOUT};
    use std::io;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Mutex;
    use std::time::SystemTime;

    const PROGRAM: &str = "pinohub-app";
    const PACKAGE: &str = "pinohub";

    /// `<runtime folder>/pinohub/link.sock` (`$XDG_RUNTIME_DIR`; without one, the config folder).
    pub fn socket_path() -> Option<PathBuf> {
        let base = dirs::runtime_dir().or_else(dirs::config_dir)?;
        Some(base.join("pinohub").join("link.sock"))
    }

    pub fn open() -> io::Result<UnixStream> {
        let path = socket_path().ok_or_else(|| io::Error::other("no folder for the socket"))?;
        UnixStream::connect(path)
    }

    /// For one question: its thread ends when pinohub does not answer.
    pub fn open_to_ask() -> io::Result<UnixStream> {
        let stream = open()?;
        stream.set_read_timeout(Some(ANSWER_TIMEOUT))?;
        Ok(stream)
    }

    /// Its own process group: a signal to the app's (a terminal closing) does not end pinohub.
    pub fn detach(command: &mut Command) {
        command.process_group(0);
    }

    fn program() -> Option<PathBuf> {
        let installed = Path::new("/usr/bin").join(PROGRAM);
        if installed.is_file() {
            return Some(installed);
        }
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|folder| folder.join(PROGRAM))
            .find(|file| file.is_file())
    }

    /// `ii <tab> 0.3.16` of `dpkg-query`; None when the package is not installed.
    pub(super) fn dpkg_version(out: &str) -> Option<String> {
        let (status, version) = out.lines().next()?.split_once('\t')?;
        let version = version.trim();
        (status.trim() == "ii" && !version.is_empty()).then(|| version.to_string())
    }

    /// The package's version, asked again only when the program's file changes: [`super::watch`] looks every few
    /// seconds while pinohub does not run.
    fn package_version(program: &Path) -> Option<String> {
        type Seen = Option<(Option<SystemTime>, u64, String)>;
        static SEEN: Mutex<Seen> = Mutex::new(None);
        // A program somewhere else is not the package's
        if program.parent() != Some(Path::new("/usr/bin")) {
            return None;
        }
        let file = program.metadata().ok()?;
        let (changed, size) = (file.modified().ok(), file.len());
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((c, s, version)) = seen.as_ref() {
            if (*c, *s) == (changed, size) {
                return Some(version.clone());
            }
        }
        let out = Command::new("dpkg-query")
            .args(["-W", "-f=${db:Status-Abbrev}\t${Version}\n", PACKAGE])
            .stdin(Stdio::null())
            .output()
            .ok()?;
        let version = dpkg_version(&String::from_utf8_lossy(&out.stdout))?;
        *seen = Some((changed, size, version.clone()));
        Some(version)
    }

    pub fn installed() -> Option<Installed> {
        let program = program()?;
        let version = package_version(&program);
        Some(Installed {
            program: Some(program),
            version,
        })
    }
}

#[cfg(windows)]
mod imp {
    use super::Installed;
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_PIPE_BUSY, ERROR_SUCCESS, HANDLE};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\pinohub";
    const PROGRAM: &str = "pinohub-app.exe";
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// The user's SID as text (`S-1-5-21-…`).
    fn user_sid() -> io::Result<String> {
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
            let mut buf = vec![0u8; len as usize];
            let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as *mut c_void, len, &mut len);
            CloseHandle(token);
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut text: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let n = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text as *mut c_void);
            Ok(sid)
        }
    }

    /// `\\.\pipe\pinohub-link-<the user's SID>`.
    pub fn pipe_name() -> io::Result<String> {
        Ok(format!(r"\\.\pipe\pinohub-link-{}", user_sid()?))
    }

    pub fn open() -> io::Result<File> {
        let name = pipe_name()?;
        let open = || OpenOptions::new().read(true).write(true).open(&name);
        match open() {
            // Every instance is taken for a moment: pinohub makes the next one at once
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                std::thread::sleep(Duration::from_millis(100));
                open()
            }
            opened => opened,
        }
    }

    pub fn open_to_ask() -> io::Result<File> {
        open()
    }

    pub fn detach(command: &mut Command) {
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    /// A text value of the uninstall entry.
    fn value(root: HKEY, name: &str) -> Option<String> {
        let (key, name) = (wide(UNINSTALL), wide(name));
        let mut buf = [0u16; 1024];
        let mut bytes = std::mem::size_of_val(&buf) as u32;
        let status = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr() as *mut c_void,
                &mut bytes,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let text = String::from_utf16_lossy(&buf[..(bytes as usize / 2).min(buf.len())]);
        let text = text.trim_end_matches('\0').trim().trim_matches('"');
        (!text.is_empty()).then(|| text.to_string())
    }

    /// Installed for this user, or else for every user of the PC.
    pub fn installed() -> Option<Installed> {
        [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().find_map(|root| {
            let version = value(root, "DisplayVersion")?;
            let program = value(root, "InstallLocation").map(|folder| {
                let name = value(root, "MainBinaryName").unwrap_or_else(|| PROGRAM.into());
                PathBuf::from(folder).join(name)
            });
            Some(Installed {
                program: program.filter(|p| p.is_file()),
                version: Some(version),
            })
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::{UnixListener, UnixStream};

    #[test]
    fn dpkg_says_only_an_installed_package() {
        assert_eq!(imp::dpkg_version("ii \t0.3.16\n").as_deref(), Some("0.3.16"));
        assert_eq!(imp::dpkg_version("ii \t0.3.16-beta.1\n").as_deref(), Some("0.3.16-beta.1"));
        assert_eq!(imp::dpkg_version("rc \t0.3.16\n"), None);
        assert_eq!(imp::dpkg_version(""), None);
    }

    #[test]
    fn each_change_pinohub_says_is_told_once_and_its_end_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("link.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn({
            let path = path.clone();
            move || {
                watch_with(
                    "disnans",
                    || UnixStream::connect(&path),
                    |handoff| judge::Pc {
                        handoff,
                        installed: true,
                        installed_version: Some("0.3.16".into()),
                        started_version: Some("0.3.16".into()),
                        config_url: Some("http://s:8100".into()),
                    },
                    move |server| {
                        let _ = tx.send(server);
                    },
                )
            }
        });

        // pinohub's side
        let (stream, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        assert_eq!(read_line(&mut lines).unwrap(), protocol::hello("disnans").into_bytes());
        let mut w = stream;
        let ready = r#"{"type":"ready","v":1,"url":"http://s:8100","state":"connecting","login":""}"#;
        writeln!(w, "{ready}").unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().phase, Phase::Connecting);
        // The same again, a message and a change
        writeln!(w, "{ready}").unwrap();
        writeln!(w, r#"{{"type":"push","v":1,"app":"disnans","seq":1,"at":2,"data":{{}}}}"#).unwrap();
        writeln!(w, r#"{{"type":"server","v":1,"url":"http://s:8100","state":"connected","login":"a"}}"#).unwrap();
        let connected = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((connected.phase, connected.login.as_str()), (Phase::Connected, "a"));

        // pinohub goes away: stopped, with the address from its file
        std::fs::remove_file(&path).unwrap();
        drop((w, lines, listener));
        let stopped = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((stopped.phase, stopped.url.as_str()), (Phase::Stopped, "http://s:8100"));
    }

    #[test]
    fn the_first_line_is_the_answer() {
        let (mine, theirs) = UnixStream::pair().unwrap();
        let pinohub = std::thread::spawn(move || {
            let mut lines = BufReader::new(theirs.try_clone().unwrap());
            read_line(&mut lines).unwrap();
            let mut w = theirs;
            writeln!(w, r#"{{"type":"ready","v":1,"url":"","state":"off","login":""}}"#).unwrap();
        });
        assert_eq!(first_line(mine, "disnans").unwrap().phase, Phase::Unset);
        pinohub.join().unwrap();
    }
}
