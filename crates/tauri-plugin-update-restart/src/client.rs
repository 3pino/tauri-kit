//! Asks a running app to quit or restart for an update, as Pinohub does.
//!
//! Nothing here starts an app: one that is not running (or does not have the plugin) is [`Error::NotRunning`].

use std::fmt;
use std::io;
use std::time::Duration;

use dev_ipc::local;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

use crate::desktop::{DESKTOP_TIMEOUT, EXIT_GRACE};
use crate::hooks::{INTERRUPT_TIMEOUT, SAVE_TIMEOUT};
use crate::protocol::{Command, MAX_LINE_BYTES, PROTOCOL_VERSION, Reply, Request, Status};
use crate::server::{ACK_TIMEOUT, CHANNEL, OPTIONS};

const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const EXIT_TIMEOUT: Duration = Duration::from_secs(30);

// An app ends within its limits before `exit` gives up: waiting for the acknowledgement, reading the windows and
// saving (one limit each), asking for their virtual desktops, interrupting, then forcing itself to end
const _: () = assert!(
    ACK_TIMEOUT.as_secs()
        + 2 * SAVE_TIMEOUT.as_secs()
        + DESKTOP_TIMEOUT.as_secs()
        + INTERRUPT_TIMEOUT.as_secs()
        + EXIT_GRACE.as_secs()
        < EXIT_TIMEOUT.as_secs()
);

#[derive(Debug)]
pub enum Error {
    /// Nothing listens: the app is not running, or its version does not have the plugin
    NotRunning,
    /// The app did not answer in time
    NoReply,
    /// The app is quitting but was still running after 30 seconds
    StillRunning,
    /// The app refused the request (`busy`: another update is in progress)
    Refused {
        code: String,
        message: String,
    },
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => f.write_str("the app is not running"),
            Self::NoReply => f.write_str("the app did not answer"),
            Self::StillRunning => f.write_str("the app did not quit"),
            Self::Refused { code, message } => write!(f, "the app refused ({code}): {message}"),
            Self::Io(e) => write!(f, "cannot talk to the app: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// The outcome of [`exit`].
#[derive(Debug)]
pub enum Exit {
    /// The app saved and its process ended. The status is from before it closed
    Exited(Status),
    /// Work is in progress: ask the user, then call `exit` again with `status.mark`
    Confirm(Status),
}

/// The outcome of [`restart`].
#[derive(Debug)]
pub enum Restart {
    /// The app saves and restarts
    Restarting(Status),
    /// The executable has not been replaced
    NotReplaced(Status),
    /// Work that was not confirmed is in progress. The app restarts by itself once it ends
    Confirm(Status),
}

/// The endpoint of the running app `app_id`.
pub fn endpoint(app_id: &str) -> Result<local::Endpoint, Error> {
    local::endpoint(app_id, CHANNEL).map_err(|e| Error::Io(io::Error::other(e.to_string())))
}

pub async fn status(app_id: &str) -> Result<Status, Error> {
    status_at(&endpoint(app_id)?).await
}

/// Asks the app to save and quit, and waits until its process has ended. `confirmed` is the `mark` of the status whose
/// work the user agreed to interrupt.
pub async fn exit(app_id: &str, confirmed: Option<&str>) -> Result<Exit, Error> {
    exit_at(&endpoint(app_id)?, confirmed).await
}

/// Linux: asks the app to save and restart, after its executable has been replaced.
pub async fn restart(app_id: &str, confirmed: Option<&str>) -> Result<Restart, Error> {
    restart_at(&endpoint(app_id)?, confirmed).await
}

pub async fn status_at(endpoint: &local::Endpoint) -> Result<Status, Error> {
    match send(endpoint, Command::Status).await?.0 {
        Reply::Status { status } => Ok(status),
        other => Err(unexpected(other)),
    }
}

pub async fn exit_at(endpoint: &local::Endpoint, confirmed: Option<&str>) -> Result<Exit, Error> {
    exit_within(endpoint, confirmed, EXIT_TIMEOUT).await
}

pub(crate) async fn exit_within(
    endpoint: &local::Endpoint,
    confirmed: Option<&str>,
    limit: Duration,
) -> Result<Exit, Error> {
    let command = Command::Exit {
        confirmed: confirmed.map(str::to_owned),
    };
    let (reply, mut stream) = send(endpoint, command).await?;
    match reply {
        Reply::Exiting { status } => {
            let deadline = Instant::now() + limit;
            acknowledge(&mut stream).await;
            // The app keeps the connection open until its process ends
            tokio::time::timeout_at(deadline, closed(&mut stream))
                .await
                .map_err(|_| Error::StillRunning)?;
            if !process_ended(status.pid, deadline).await {
                return Err(Error::StillRunning);
            }
            Ok(Exit::Exited(status))
        }
        Reply::Confirm { status } => Ok(Exit::Confirm(status)),
        other => Err(unexpected(other)),
    }
}

pub async fn restart_at(
    endpoint: &local::Endpoint,
    confirmed: Option<&str>,
) -> Result<Restart, Error> {
    let command = Command::Restart {
        confirmed: confirmed.map(str::to_owned),
    };
    let (reply, mut stream) = send(endpoint, command).await?;
    match reply {
        Reply::Restarting { status } => {
            acknowledge(&mut stream).await;
            Ok(Restart::Restarting(status))
        }
        Reply::NotReplaced { status } => Ok(Restart::NotReplaced(status)),
        Reply::Confirm { status } => Ok(Restart::Confirm(status)),
        other => Err(unexpected(other)),
    }
}

async fn send(
    endpoint: &local::Endpoint,
    command: Command,
) -> Result<(Reply, local::ClientStream), Error> {
    let exchange = async {
        let mut stream = local::connect(endpoint, OPTIONS).await.map_err(|e| {
            if local::is_not_running(&e) {
                Error::NotRunning
            } else {
                Error::Io(e)
            }
        })?;
        let request = Request {
            v: PROTOCOL_VERSION,
            command,
        };
        let mut line = serde_json::to_vec(&request).map_err(|e| Error::Io(e.into()))?;
        line.push(b'\n');
        write(&mut stream, &line).await.map_err(Error::Io)?;
        let reply = local::read_line(&mut stream, MAX_LINE_BYTES)
            .await
            .map_err(Error::Io)?
            .ok_or_else(|| Error::Io(io::ErrorKind::UnexpectedEof.into()))?;
        let reply = serde_json::from_slice::<Reply>(&reply).map_err(|e| Error::Io(e.into()))?;
        Ok::<_, Error>((reply, stream))
    };
    tokio::time::timeout(REPLY_TIMEOUT, exchange)
        .await
        .map_err(|_| Error::NoReply)?
}

fn unexpected(reply: Reply) -> Error {
    match reply {
        Reply::Error { code, message } => Error::Refused { code, message },
        other => Error::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected reply: {other:?}"),
        )),
    }
}

async fn write<S: AsyncWrite + Unpin>(stream: &mut S, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(bytes).await?;
    stream.flush().await
}

/// Tells the app that the reply has arrived, so that it may close.
async fn acknowledge<S: AsyncWrite + Unpin>(stream: &mut S) {
    // An app that does not get this closes anyway after a moment
    let _ = write(stream, b"\n").await;
}

/// Reads until the app closes the connection.
async fn closed<S: AsyncRead + Unpin>(stream: &mut S) {
    let mut buf = [0u8; 64];
    while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
}

/// Whether the process `pid` ended before `deadline`.
#[cfg(target_os = "linux")]
async fn process_ended(pid: u32, deadline: Instant) -> bool {
    loop {
        if gone(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(target_os = "linux")]
fn gone(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        // `pid (name) state …`: Z and X have ended but are not reaped yet
        Ok(stat) => stat
            .rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with(['Z', 'X'])),
        // 3 (ESRCH): ended while being read
        Err(e) => e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(3),
    }
}

#[cfg(windows)]
async fn process_ended(pid: u32, deadline: Instant) -> bool {
    let limit = deadline.saturating_duration_since(Instant::now());
    tokio::task::spawn_blocking(move || wait_for_process(pid, limit))
        .await
        .unwrap_or(false)
}

#[cfg(windows)]
fn wait_for_process(pid: u32, limit: Duration) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    // SAFETY: no pointers; the handle, if any, is closed below
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        // SAFETY: reads this thread's last error
        if unsafe { GetLastError() } != ERROR_INVALID_PARAMETER {
            // A process with the administrator's rights may not be opened. The closed connection said that it is
            // quitting, so give it a moment
            std::thread::sleep(Duration::from_millis(500));
        }
        return true;
    }
    let millis = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: a live handle opened above
    let ended = unsafe { WaitForSingleObject(process, millis) } == WAIT_OBJECT_0;
    // SAFETY: closed once
    unsafe { CloseHandle(process) };
    ended
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::{Child, Command as Process};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use tokio::sync::mpsc;

    use super::*;
    use crate::protocol::WorkKind;
    use crate::server::{App, bind, bind_keeping, serve};
    use crate::work::{Phase, Purpose, Works};

    const LONG: Duration = Duration::from_secs(60);

    struct FakeApp {
        works: Works,
        pid: u32,
        replaced: AtomicBool,
        /// How often a restart was asked for
        asked: AtomicUsize,
        /// The connections of the requests that close the app, dropped when it "quits"
        held: Arc<Mutex<Vec<local::ServerStream>>>,
        quits: bool,
        left: mpsc::UnboundedSender<Purpose>,
    }

    impl App for FakeApp {
        fn works(&self) -> &Works {
            &self.works
        }

        fn replaced(&self) -> bool {
            self.replaced.load(Ordering::SeqCst)
        }

        fn status(&self) -> Status {
            let mut status = Status {
                app_id: "fake".to_owned(),
                version: "1.0.0".to_owned(),
                pid: self.pid,
                exe: PathBuf::from("fake"),
                window_visible: true,
                work: Vec::new(),
                mark: String::new(),
                replaced: self.replaced(),
                closing: false,
            };
            self.works.snapshot().apply(&mut status);
            status
        }

        fn restart_asked(&self) {
            self.asked.fetch_add(1, Ordering::SeqCst);
        }

        fn leave(self: Arc<Self>, purpose: Purpose) {
            if self.quits {
                self.held.lock().unwrap().clear();
            }
            self.left.send(purpose).unwrap();
        }
    }

    struct Fixture {
        app: Arc<FakeApp>,
        endpoint: local::Endpoint,
        left: mpsc::UnboundedReceiver<Purpose>,
        _server: local::Server,
        _dir: tempfile::TempDir,
    }

    fn endpoint_in(dir: &std::path::Path) -> local::Endpoint {
        #[cfg(unix)]
        {
            local::Endpoint::from_path(dir.join("app").join("u.sock"))
        }
        #[cfg(windows)]
        {
            let _ = dir;
            local::Endpoint::from_pipe_name(format!(
                r"\\.\pipe\3pino-works-test-{}",
                dev_ipc::new_secret().unwrap()
            ))
        }
    }

    /// A process that has ended. While this lives, Windows gives its pid to no other process.
    struct Ended(Child);

    impl Ended {
        fn new() -> Self {
            let mut child = if cfg!(windows) {
                Process::new("cmd").args(["/c", "exit"]).spawn().unwrap()
            } else {
                Process::new("true").spawn().unwrap()
            };
            child.wait().unwrap();
            Self(child)
        }

        fn id(&self) -> u32 {
            self.0.id()
        }
    }

    /// A folder that passes the checks of the socket's parents.
    fn private_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir
    }

    fn fixture(pid: u32, quits: bool) -> Fixture {
        let dir = private_dir();
        let endpoint = endpoint_in(dir.path());
        let (sender, left) = mpsc::unbounded_channel();
        let held = Arc::new(Mutex::new(Vec::new()));
        let app = Arc::new(FakeApp {
            works: Works::new("test"),
            pid,
            replaced: AtomicBool::new(false),
            asked: AtomicUsize::new(0),
            held: held.clone(),
            quits,
            left: sender,
        });
        let keep = move |stream| held.lock().unwrap().push(stream);
        let server = bind_keeping(endpoint.clone(), app.clone(), keep).unwrap();
        Fixture {
            app,
            endpoint,
            left,
            _server: server,
            _dir: dir,
        }
    }

    #[tokio::test]
    async fn an_idle_app_quits_when_asked() {
        let child = Ended::new();
        let mut fixture = fixture(child.id(), true);
        let status = status_at(&fixture.endpoint).await.unwrap();
        assert!(status.work.is_empty());
        let Exit::Exited(before) = exit_within(&fixture.endpoint, None, LONG).await.unwrap() else {
            panic!("no work to confirm");
        };
        assert_eq!(before.pid, child.id());
        assert!(before.closing);
        assert_eq!(fixture.left.recv().await, Some(Purpose::Exit));
    }

    #[tokio::test]
    async fn work_is_interrupted_only_as_confirmed() {
        let child = Ended::new();
        let mut fixture = fixture(child.id(), true);
        fixture.app.works.set_window("main", WorkKind::Call, true);

        let Exit::Confirm(asked) = exit_within(&fixture.endpoint, None, LONG).await.unwrap() else {
            panic!("a call is in progress");
        };
        assert_eq!(asked.work[0].kind, "call");
        assert_eq!(asked.work[0].label, "通話中");
        assert!(!asked.closing);

        // Another kind of work starts while the user reads the confirmation
        fixture.app.works.start(WorkKind::Transfer);
        let Exit::Confirm(again) = exit_within(&fixture.endpoint, Some(&asked.mark), LONG)
            .await
            .unwrap()
        else {
            panic!("new work");
        };
        assert_eq!(again.work.len(), 2);
        assert!(fixture.left.try_recv().is_err(), "nothing was done");

        let Exit::Exited(_) = exit_within(&fixture.endpoint, Some(&again.mark), LONG)
            .await
            .unwrap()
        else {
            panic!("confirmed");
        };
        assert_eq!(fixture.left.recv().await, Some(Purpose::Exit));
    }

    #[tokio::test]
    async fn an_app_that_does_not_quit_is_reported() {
        // The connection stays open
        let child = Ended::new();
        let stays = fixture(child.id(), false);
        let short = Duration::from_millis(200);
        assert!(matches!(
            exit_within(&stays.endpoint, None, short).await,
            Err(Error::StillRunning)
        ));
        // The connection closes but the process (this test) runs on
        let running = fixture(std::process::id(), true);
        assert!(matches!(
            exit_within(&running.endpoint, None, Duration::from_secs(2)).await,
            Err(Error::StillRunning)
        ));
    }

    #[tokio::test]
    async fn a_second_request_waits_for_the_first() {
        let child = Ended::new();
        let fixture = fixture(child.id(), false);
        fixture.app.works.close(Purpose::Exit, None).unwrap();
        // Already quitting: waits for it, too
        assert!(matches!(
            exit_within(&fixture.endpoint, None, Duration::from_millis(200)).await,
            Err(Error::StillRunning)
        ));
        fixture.app.replaced.store(true, Ordering::SeqCst);
        let refused = restart_at(&fixture.endpoint, None).await;
        assert!(matches!(refused, Err(Error::Refused { code, .. }) if code == "busy"));
    }

    #[tokio::test]
    async fn restarting_needs_a_replaced_executable() {
        let mut fixture = fixture(std::process::id(), true);
        assert!(matches!(
            restart_at(&fixture.endpoint, None).await.unwrap(),
            Restart::NotReplaced(_)
        ));
        assert_eq!(fixture.app.asked.load(Ordering::SeqCst), 0);
        fixture.app.replaced.store(true, Ordering::SeqCst);
        let guard = fixture.app.works.start(WorkKind::Files);
        assert!(matches!(
            restart_at(&fixture.endpoint, None).await.unwrap(),
            Restart::Confirm(_)
        ));
        // Taken note of also when work has to end first
        assert_eq!(fixture.app.asked.load(Ordering::SeqCst), 1);
        fixture.app.works.finish(guard, WorkKind::Files);
        assert!(matches!(
            restart_at(&fixture.endpoint, None).await.unwrap(),
            Restart::Restarting(_)
        ));
        assert_eq!(fixture.left.recv().await, Some(Purpose::Restart));
    }

    #[tokio::test]
    async fn an_app_that_is_not_running_is_not_started() {
        let dir = private_dir();
        let endpoint = endpoint_in(dir.path());
        assert!(matches!(status_at(&endpoint).await, Err(Error::NotRunning)));
    }

    #[tokio::test]
    async fn a_client_that_says_nothing_more_still_closes_the_app() {
        let dir = private_dir();
        let endpoint = endpoint_in(dir.path());
        let (sender, mut left) = mpsc::unbounded_channel();
        let app = Arc::new(FakeApp {
            works: Works::new("test"),
            pid: std::process::id(),
            replaced: AtomicBool::new(false),
            asked: AtomicUsize::new(0),
            held: Arc::default(),
            quits: true,
            left: sender,
        });
        let _server = bind(endpoint.clone(), app).unwrap();
        let mut stream = local::connect(&endpoint, OPTIONS).await.unwrap();
        write(&mut stream, b"{\"v\":1,\"cmd\":\"exit\"}\n")
            .await
            .unwrap();
        assert_eq!(left.recv().await, Some(Purpose::Exit));
    }

    #[tokio::test]
    async fn a_client_that_gives_up_does_not_close_the_app() {
        let mut fixture = fixture(std::process::id(), true);
        let (mut client, server) = tokio::io::duplex(1024);
        write(&mut client, b"{\"v\":1,\"cmd\":\"exit\"}\n")
            .await
            .unwrap();
        drop(client);
        serve(fixture.app.clone(), server, |_| panic!("nothing to keep")).await;
        assert_eq!(fixture.app.works.phase(), Phase::Running);
        assert!(fixture.left.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_request_that_is_not_understood_is_refused() {
        let fixture = fixture(std::process::id(), true);
        let mut stream = local::connect(&fixture.endpoint, OPTIONS).await.unwrap();
        write(&mut stream, b"{\"v\":2,\"cmd\":\"status\"}\n")
            .await
            .unwrap();
        let reply = local::read_line(&mut stream, MAX_LINE_BYTES)
            .await
            .unwrap()
            .unwrap();
        let reply: Reply = serde_json::from_slice(&reply).unwrap();
        assert!(matches!(reply, Reply::Error { code, .. } if code == "unsupported"));
    }
}
