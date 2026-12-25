//! The count on an app's icons in the taskbar and docks (Linux). [`plugin`] keeps it, [`set`] shows a number and 0
//! takes it away, and so does the end of the app.
//!
//! It goes out as the `Update` signal of `com.canonical.Unity.LauncherEntry` on the session bus, which KDE Plasma's
//! task manager, Ubuntu's dock and other docks read; libunity is not needed. Where nothing reads it, nothing is shown,
//! and without a session bus nothing happens. On other systems every call does nothing.
//!
//! What is sent follows how KDE reads it (plasma-desktop `applets/taskmanager/smartlauncherbackend.cpp`,
//! plasma-workspace `libtaskmanager/tasktools.cpp`):
//! - A taskbar icon is found by the name of its `.desktop` file, and one app can have icons of two names (see
//!   [`LauncherBadge::new`]), so each name is sent a signal.
//! - A count goes away when its sender leaves the bus (the app ended or crashed), but KDE remembers one name for each
//!   sender, so each name is sent on a connection of its own.
//! - A taskbar that starts again knows no count: it is sent again when `com.canonical.Unity` gets an owner.

use tauri::{plugin::TauriPlugin, AppHandle, Manager, RunEvent, Runtime};

/// The Tauri plugin: keeps a [`LauncherBadge`] for `desktop_ids` (see [`LauncherBadge::new`]) and takes the badge
/// away when the app ends. It has no commands, so it needs no permissions.
pub fn plugin<R: Runtime, S: AsRef<str>>(desktop_ids: &[S]) -> TauriPlugin<R> {
    let desktop_ids: Vec<String> = desktop_ids.iter().map(|id| id.as_ref().to_owned()).collect();
    tauri::plugin::Builder::<R>::new("tauri-kit-launcher-badge")
        .setup(move |app, _| {
            app.manage(LauncherBadge::new(&desktop_ids));
            Ok(())
        })
        .on_event(|app, event| {
            if matches!(event, RunEvent::Exit) {
                if let Some(badge) = app.try_state::<LauncherBadge>() {
                    badge.clear();
                }
            }
        })
        .build()
}

/// Shows `count` on the app's icons; 0 takes the badge away. Needs [`plugin`] (without it nothing happens) and returns
/// at once, so it can be called on the UI thread.
pub fn set<R: Runtime>(app: &AppHandle<R>, count: u32) {
    if let Some(badge) = app.try_state::<LauncherBadge>() {
        badge.set(count);
    }
}

/// One app's badge. [`plugin`] keeps one in a Tauri app; a program without it can keep its own.
pub struct LauncherBadge {
    #[cfg(target_os = "linux")]
    requests: std::sync::mpsc::Sender<linux::Request>,
}

impl LauncherBadge {
    /// `desktop_ids`: the names of the `.desktop` files the app installs, e.g. `["pinohub.desktop",
    /// "pinohub-app.desktop"]`: `<productName>.desktop` (made by Tauri; a launcher pinned from the application menu
    /// uses it) and the one named like the window's app_id on Wayland (the binary's name, or the identifier with
    /// `app.enableGTKAppId`; the window and a launcher pinned from it use it). Where the two are the same, one name.
    /// The taskbar ignores a name that no installed file has.
    pub fn new<S: AsRef<str>>(desktop_ids: &[S]) -> Self {
        Self::at(None, desktop_ids)
    }

    /// Like [`new`](Self::new), on the bus at `address` instead of the session bus (the tests use one of their own).
    fn at<S: AsRef<str>>(address: Option<String>, desktop_ids: &[S]) -> Self {
        #[cfg(target_os = "linux")]
        {
            let desktop_ids = desktop_ids.iter().map(|id| id.as_ref().to_owned()).collect();
            Self {
                requests: linux::start(address, desktop_ids),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (address, desktop_ids);
            Self {}
        }
    }

    /// Shows `count`; 0 takes the badge away. Returns at once: a thread of the badge sends it.
    pub fn set(&self, count: u32) {
        #[cfg(target_os = "linux")]
        let _ = self.requests.send(linux::Request::Count(count));
        #[cfg(not(target_os = "linux"))]
        let _ = count;
    }

    /// Takes the badge away and waits until that is sent, a second at most: for the end of the program.
    pub fn clear(&self) {
        #[cfg(target_os = "linux")]
        {
            let (done, sent) = std::sync::mpsc::channel();
            if self.requests.send(linux::Request::Clear(done)).is_ok() {
                let _ = sent.recv_timeout(std::time::Duration::from_secs(1));
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::thread;

    use zbus::blocking::{connection, fdo::DBusProxy, Connection};
    use zbus::zvariant::Value;

    /// The name a taskbar or dock owns while it reads the signals (KDE Plasma's task manager, Ubuntu's dock).
    const TASKBAR: &str = "com.canonical.Unity";

    pub(super) enum Request {
        Count(u32),
        /// A taskbar took [`TASKBAR`]: it knows no count yet.
        TaskbarStarted,
        /// Take the badge away and answer when that is sent.
        Clear(Sender<()>),
    }

    /// Starts the thread that sends, so that D-Bus never blocks the caller.
    pub(super) fn start(address: Option<String>, desktop_ids: Vec<String>) -> Sender<Request> {
        let (requests, received) = channel();
        let worker = Worker {
            address,
            desktop_ids,
            requests: requests.clone(),
            connections: Vec::new(),
            failed: false,
        };
        let spawned = thread::Builder::new()
            .name("launcher-badge".into())
            .spawn(move || worker.run(received));
        if let Err(e) = spawned {
            eprintln!("tauri-kit: cannot show the launcher badge: {e}");
        }
        requests
    }

    struct Worker {
        address: Option<String>,
        desktop_ids: Vec<String>,
        /// Where the watcher of [`TASKBAR`] sends.
        requests: Sender<Request>,
        /// One for each desktop file (see the module's doc), made at the first count.
        connections: Vec<Connection>,
        /// The last count was not sent (written once, not for every count).
        failed: bool,
    }

    impl Worker {
        fn run(mut self, requests: Receiver<Request>) {
            let mut count = 0;
            for request in requests {
                match request {
                    Request::Count(new) => {
                        count = new;
                        self.send(count);
                    }
                    // A taskbar that has just started shows no badge: only a count has to be sent again
                    Request::TaskbarStarted if count > 0 => self.send(count),
                    Request::TaskbarStarted => {}
                    Request::Clear(done) => {
                        if count > 0 {
                            count = 0;
                            self.send(count);
                        }
                        let _ = done.send(());
                    }
                }
            }
        }

        fn send(&mut self, count: u32) {
            match self.try_send(count) {
                Ok(()) => self.failed = false,
                Err(e) => {
                    // Without a session bus, for one: the next count tries again
                    if !self.failed {
                        eprintln!("tauri-kit: cannot show the launcher badge: {e}");
                    }
                    self.failed = true;
                    self.connections.clear();
                }
            }
        }

        fn try_send(&mut self, count: u32) -> zbus::Result<()> {
            if self.connections.is_empty() {
                self.connections = self.connect()?;
            }
            for (connection, desktop_id) in self.connections.iter().zip(&self.desktop_ids) {
                update(connection, desktop_id, count)?;
            }
            Ok(())
        }

        fn connect(&self) -> zbus::Result<Vec<Connection>> {
            let connections = self
                .desktop_ids
                .iter()
                .map(|_| match &self.address {
                    Some(address) => connection::Builder::address(address.as_str())?.build(),
                    None => Connection::session(),
                })
                .collect::<zbus::Result<Vec<_>>>()?;
            // Watched before the first count goes out, so that a taskbar that starts after it is not missed
            if let Some(connection) = connections.first() {
                self.watch_taskbar(connection)?;
            }
            Ok(connections)
        }

        /// Asks for the count again each time a taskbar takes [`TASKBAR`], until the connection ends.
        fn watch_taskbar(&self, connection: &Connection) -> zbus::Result<()> {
            let changes = DBusProxy::new(connection)?.receive_name_owner_changed_with_args(&[(0, TASKBAR)])?;
            let requests = self.requests.clone();
            thread::Builder::new()
                .name("launcher-badge-watch".into())
                .spawn(move || {
                    for change in changes {
                        let started = change.args().is_ok_and(|a| a.new_owner().is_some());
                        if started && requests.send(Request::TaskbarStarted).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|e| zbus::Error::Failure(e.to_string()))?;
            Ok(())
        }
    }

    /// The `Update` signal for one desktop file, as libunity sends it.
    fn update(connection: &Connection, desktop_id: &str, count: u32) -> zbus::Result<()> {
        let app_uri = format!("application://{desktop_id}");
        let properties = HashMap::from([
            ("count", Value::from(i64::from(count))),
            ("count-visible", Value::from(count > 0)),
        ]);
        connection.emit_signal(
            None::<&str>,
            "/com/canonical/unity/launcherentry/tauri_kit",
            "com.canonical.Unity.LauncherEntry",
            "Update",
            &(app_uri.as_str(), properties),
        )
    }
}

/// The signals are received on a message bus of the test's own (`dbus-daemon`): nothing reaches the screen the tests
/// run on.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::collections::{BTreeSet, HashMap};
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{channel, Receiver};
    use std::thread;
    use std::time::Duration;

    use zbus::blocking::{connection, Connection, MessageIterator};
    use zbus::message::Type;
    use zbus::zvariant::OwnedValue;
    use zbus::MatchRule;

    use super::LauncherBadge;

    const IDS: [&str; 2] = ["pinohub.desktop", "pinohub-app.desktop"];

    /// A bus for the test alone, without the system's service files and AppArmor check (a sandbox may not let
    /// dbus-daemon ask AppArmor, and then every call fails).
    const BUS_CONFIG: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <apparmor mode="disabled"/>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#;

    struct Bus {
        daemon: Child,
        address: String,
    }

    impl Bus {
        fn start() -> Self {
            let config = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(config.path(), BUS_CONFIG).unwrap();
            let mut daemon = Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config.path().display()))
                .args(["--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .expect("dbus-daemon: the tests need a bus of their own");
            // The address is printed once the config is read, so the file can go afterwards
            let mut address = String::new();
            BufReader::new(daemon.stdout.take().unwrap())
                .read_line(&mut address)
                .unwrap();
            assert!(!address.trim().is_empty(), "dbus-daemon did not start");
            Self {
                daemon,
                address: address.trim().to_owned(),
            }
        }

        fn connect(&self) -> Connection {
            connection::Builder::address(self.address.as_str())
                .unwrap()
                .build()
                .unwrap()
        }

        fn badge(&self) -> LauncherBadge {
            LauncherBadge::at(Some(self.address.clone()), &IDS)
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    /// One signal as a taskbar receives it.
    #[derive(Debug)]
    struct Update {
        sender: String,
        app: String,
        count: i64,
        visible: bool,
    }

    fn listen(bus: &Bus) -> Receiver<Update> {
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface("com.canonical.Unity.LauncherEntry")
            .unwrap()
            .member("Update")
            .unwrap()
            .build();
        let messages = MessageIterator::for_match_rule(rule, &bus.connect(), None).unwrap();
        let (updates, received) = channel();
        thread::spawn(move || {
            for message in messages {
                let Ok(message) = message else { break };
                let body = message.body();
                let (app, properties): (String, HashMap<String, OwnedValue>) = body.deserialize().unwrap();
                let update = Update {
                    sender: message.header().sender().unwrap().to_string(),
                    app,
                    count: i64::try_from(&properties["count"]).unwrap(),
                    visible: bool::try_from(&properties["count-visible"]).unwrap(),
                };
                if updates.send(update).is_err() {
                    break;
                }
            }
        });
        received
    }

    fn next(updates: &Receiver<Update>) -> Update {
        updates.recv_timeout(Duration::from_secs(10)).expect("a signal")
    }

    /// One count: a signal for each desktop file, each from a sender of its own (KDE keeps one name for a sender).
    fn assert_count(updates: &Receiver<Update>, count: i64) {
        let both = [next(updates), next(updates)];
        let apps: BTreeSet<&str> = both.iter().map(|u| u.app.as_str()).collect();
        assert_eq!(
            apps,
            BTreeSet::from(["application://pinohub-app.desktop", "application://pinohub.desktop"])
        );
        assert_ne!(both[0].sender, both[1].sender, "{both:?}");
        for update in &both {
            assert_eq!((update.count, update.visible), (count, count > 0), "{update:?}");
        }
    }

    fn assert_quiet(updates: &Receiver<Update>) {
        let more = updates.recv_timeout(Duration::from_millis(500));
        assert!(more.is_err(), "{more:?}");
    }

    #[test]
    fn a_count_is_sent_for_each_desktop_file_and_0_takes_it_away() {
        let bus = Bus::start();
        let updates = listen(&bus);
        let badge = bus.badge();
        badge.set(3);
        assert_count(&updates, 3);
        badge.set(12);
        assert_count(&updates, 12);
        badge.set(0);
        assert_count(&updates, 0);
        assert_quiet(&updates);
    }

    #[test]
    fn a_taskbar_that_starts_gets_the_count_again() {
        let bus = Bus::start();
        let updates = listen(&bus);
        let badge = bus.badge();
        badge.set(2);
        assert_count(&updates, 2);
        let taskbar = bus.connect();
        taskbar.request_name("com.canonical.Unity").unwrap();
        assert_count(&updates, 2);
        // Without a count there is nothing to send again
        badge.set(0);
        assert_count(&updates, 0);
        taskbar.release_name("com.canonical.Unity").unwrap();
        let restarted = bus.connect();
        restarted.request_name("com.canonical.Unity").unwrap();
        assert_quiet(&updates);
    }

    #[test]
    fn clearing_sends_0_before_it_returns() {
        let bus = Bus::start();
        let updates = listen(&bus);
        let badge = bus.badge();
        badge.set(5);
        assert_count(&updates, 5);
        badge.clear();
        assert_count(&updates, 0);
        // Nothing is left to take away
        badge.clear();
        assert_quiet(&updates);
    }

    #[test]
    fn without_a_bus_nothing_happens() {
        let badge = LauncherBadge::at(Some("unix:path=/nonexistent/launcher-badge".into()), &IDS);
        badge.set(3);
        badge.clear();
    }
}
