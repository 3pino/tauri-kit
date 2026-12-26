//! Android: nothing quits the app for an update. It saves and interrupts (`prepare`), and the install replaces it.
//!
//! The Kotlin library (`android/`) answers Pinohub (a content provider) and the webview's `status` and `prepare`, and
//! adds the work of the app's native parts. It asks this side through JNI (`RustBridge.kt`), which needs no activity.

use std::collections::BTreeMap;

use tauri::{Manager, Runtime};

use crate::hooks::SaveError;
use crate::protocol::PrepareOutcome;
use crate::restore::Geometry;
use crate::state::{Shared, now_ms};
use crate::work::{Purpose, Refusal};

#[cfg(target_os = "android")]
pub(crate) use bridge::{attach, register};

impl<R: Runtime> Shared<R> {
    /// As the plugin is set up, before anything is taken or saved: what a `prepare` saved is dropped if no update
    /// followed it (see [`Store::expire_unless_updated`](crate::restore::Store::expire_unless_updated)).
    pub(crate) fn drop_out_of_date(&self) {
        let version = self.app.package_info().version.to_string();
        self.store.expire_unless_updated(&version, now_ms());
    }

    /// Saves and interrupts, and goes on running until the install replaces the app. So it can prepare again, after work
    /// that started since or an install that failed.
    pub(crate) async fn prepare_in_place(
        &self,
        confirmed: Option<&str>,
    ) -> Result<PrepareOutcome, SaveError> {
        match self.works.close(Purpose::Prepare, confirmed) {
            Ok(()) => {}
            Err(Refusal::Confirm(snapshot)) => {
                let mut status = self.status_of(false, false);
                snapshot.apply(&mut status);
                return Ok(PrepareOutcome::Confirm { status });
            }
            Err(Refusal::Closing(_) | Refusal::Prepared) => return Ok(PrepareOutcome::Busy),
        }
        self.store.start_closing();
        // Only that they were open: Android places them, and nothing hides them
        let windows: BTreeMap<String, Geometry> = self
            .app
            .webview_windows()
            .into_keys()
            .map(|label| {
                let geometry = Geometry {
                    visible: true,
                    ..Geometry::default()
                };
                (label, geometry)
            })
            .collect();
        // Without a screen (only services run), nothing is said about windows: an empty list would tell the next start,
        // which the user makes by opening the app, to open none
        let windows = Some(windows).filter(|windows| !windows.is_empty());
        let saved = self.save_now(windows).await;
        if let Err(e) = &saved {
            self.log.warn(&e.detail());
        }
        self.store.reopen();
        self.works.cancel(Purpose::Prepare);
        saved.map(|()| PrepareOutcome::Ready)
    }

    /// A window of this start is made: there is nothing to place.
    #[cfg(target_os = "android")]
    pub(crate) fn restore_window(&self, window: &tauri::Window<R>) {
        self.store.take_geometry(window.label());
    }
}

/// What connects this side to the Kotlin library.
#[cfg(target_os = "android")]
mod bridge {
    use std::error::Error;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use jni::JNIEnv;
    use jni::objects::{JObject, JString};
    use jni::sys::jstring;
    use serde::Deserialize;
    use serde::de::DeserializeOwned;
    use tauri::Runtime;
    use tauri::plugin::PluginApi;

    use crate::hooks::SaveError;
    use crate::logging::Log;
    use crate::protocol::{PrepareOutcome, Status};
    use crate::state::{Shared, lock, restore_file_in};

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Dirs {
        files_dir: PathBuf,
    }

    /// Registers the Kotlin plugin, and returns where the app keeps what to restore, and its log.
    pub(crate) fn register<R: Runtime, C: DeserializeOwned>(
        api: &PluginApi<R, C>,
        app_id: &str,
    ) -> Result<(Option<PathBuf>, Log), Box<dyn Error>> {
        let plugin =
            api.register_android_plugin("dev.threepino.updaterestart", "UpdateRestartPlugin")?;
        let dirs: Dirs = plugin.run_mobile_plugin("filesDir", ())?;
        let paths = app_paths::WorksHome::from_android_files_dir(dirs.files_dir)
            .and_then(|home| home.app(app_id));
        Ok(match paths {
            Ok(paths) => (Some(restore_file_in(&paths)), Log::in_dir(paths.logs_dir())),
            Err(e) => {
                eprintln!("update restart: nothing is restored: {e}");
                (None, Log::default())
            }
        })
    }

    /// The running plugin, for the JNI functions (which cannot name the runtime).
    trait Running: Send + Sync {
        fn status(&self) -> Status;
        fn prepare(&self, confirmed: Option<&str>) -> Result<PrepareOutcome, SaveError>;
    }

    impl<R: Runtime> Running for Shared<R> {
        fn status(&self) -> Status {
            // The Kotlin side knows whether the app is on screen
            self.status_of(false, false)
        }

        fn prepare(&self, confirmed: Option<&str>) -> Result<PrepareOutcome, SaveError> {
            tauri::async_runtime::block_on(self.prepare_in_place(confirmed))
        }
    }

    static RUNNING: Mutex<Option<Arc<dyn Running>>> = Mutex::new(None);

    pub(crate) fn attach<R: Runtime>(shared: Arc<Shared<R>>) {
        shared.drop_out_of_date();
        *lock(&RUNNING) = Some(shared);
    }

    fn error(message: &str) -> String {
        serde_json::json!({ "result": "error", "message": message }).to_string()
    }

    /// Null before the plugin is set up. A panic must not go on into Java (it would end the app): it is answered as an
    /// error.
    fn answer(
        env: JNIEnv<'_>,
        ask: impl FnOnce(&dyn Running) -> serde_json::Result<String>,
    ) -> jstring {
        let Some(running) = lock(&RUNNING).clone() else {
            return std::ptr::null_mut();
        };
        let reply = match catch_unwind(AssertUnwindSafe(|| ask(running.as_ref()))) {
            Ok(Ok(reply)) => reply,
            Ok(Err(e)) => error(&e.to_string()),
            Err(_) => error("the app failed"),
        };
        env.new_string(reply)
            .map_or(std::ptr::null_mut(), JString::into_raw)
    }

    /// `RustBridge.nativeStatus()`: the status of this side as JSON.
    #[allow(non_snake_case)]
    #[no_mangle]
    pub extern "system" fn Java_dev_threepino_updaterestart_RustBridge_nativeStatus<'local>(
        env: JNIEnv<'local>,
        _bridge: JObject<'local>,
    ) -> jstring {
        answer(env, |running| serde_json::to_string(&running.status()))
    }

    /// `RustBridge.nativePrepare(confirmed)`: the outcome as JSON. `confirmed` is empty for none. Blocks while it saves
    /// and interrupts.
    #[allow(non_snake_case)]
    #[no_mangle]
    pub extern "system" fn Java_dev_threepino_updaterestart_RustBridge_nativePrepare<'local>(
        mut env: JNIEnv<'local>,
        _bridge: JObject<'local>,
        confirmed: JString<'local>,
    ) -> jstring {
        // Not readable: nothing is confirmed
        let confirmed: String = env
            .get_string(&confirmed)
            .map(Into::into)
            .unwrap_or_default();
        answer(env, |running| {
            let confirmed = Some(confirmed.as_str()).filter(|mark| !mark.is_empty());
            match running.prepare(confirmed) {
                Ok(outcome) => serde_json::to_string(&outcome),
                // With what could not be saved and why, for whoever asked to record
                Err(e) => Ok(serde_json::json!({
                    "result": "error",
                    "message": e.to_string(),
                    "detail": e.detail(),
                })
                .to_string()),
            }
        })
    }
}

/// The part that needs no Android, with the mock runtime (Linux only: on Windows a test binary of the library has no
/// manifest for a Tauri app).
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;
    use tauri::test::MockRuntime;
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    use super::*;
    use crate::logging::Log;
    use crate::protocol::WorkKind;
    use crate::restore::{RestoredWindow, Saved, Store};
    use crate::state::{UpdateRestart, now_ms};
    use crate::work::Phase;

    struct Fixture {
        _app: tauri::App<MockRuntime>,
        shared: Arc<Shared<MockRuntime>>,
        interrupts: Arc<AtomicUsize>,
    }

    /// An app with a window, a draft that must not be lost, and something to interrupt.
    fn fixture(file: PathBuf) -> Fixture {
        let fixture = fixture_without_window(file);
        WebviewWindowBuilder::new(&fixture._app, "main", WebviewUrl::default())
            .build()
            .expect("window");
        fixture
    }

    fn fixture_without_window(file: PathBuf) -> Fixture {
        let app = tauri::test::mock_app();
        let shared = Arc::new(Shared::new(
            app.handle().clone(),
            "kit-android-test".to_owned(),
            Some(file),
            Log::default(),
        ));
        // As the plugin's setup does
        shared.drop_out_of_date();
        let update = UpdateRestart(shared.clone());
        update.on_save("page", |_| {
            Ok(Saved {
                state: None,
                keep: Some(json!("draft")),
            })
        });
        let interrupts = Arc::new(AtomicUsize::new(0));
        let count = interrupts.clone();
        update.on_interrupt(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        Fixture {
            _app: app,
            shared,
            interrupts,
        }
    }

    #[test]
    fn preparing_saves_interrupts_and_goes_on_running() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("update-restart.json");
        let fixture = fixture(file.clone());
        let shared = &fixture.shared;
        let update = UpdateRestart(shared.clone());
        let _call = update.begin(WorkKind::Call);

        tauri::async_runtime::block_on(async {
            let asked = shared.prepare_in_place(None).await.unwrap();
            let PrepareOutcome::Confirm { status } = asked else {
                panic!("a call is in progress: {asked:?}");
            };
            assert_eq!(status.work[0].kind, "call");
            assert!(!file.exists(), "nothing is done without a confirmation");

            let prepared = shared.prepare_in_place(Some(&status.mark)).await.unwrap();
            assert_eq!(prepared, PrepareOutcome::Ready);
            assert_eq!(fixture.interrupts.load(Ordering::SeqCst), 1);
            // Nothing quits the app
            assert_eq!(shared.works.phase(), Phase::Running);

            // Asked about work that started since, and saved again (after an install that failed)
            let _send = update.begin(WorkKind::Send);
            let asked = shared.prepare_in_place(Some(&status.mark)).await.unwrap();
            let PrepareOutcome::Confirm { status: now } = asked else {
                panic!("new work: {asked:?}");
            };
            let prepared = shared.prepare_in_place(Some(&now.mark)).await.unwrap();
            assert_eq!(prepared, PrepareOutcome::Ready);
            assert_eq!(fixture.interrupts.load(Ordering::SeqCst), 2);
        });

        // What the next start brings back
        let next = Store::load(Some(file), now_ms());
        let main = RestoredWindow {
            label: "main".to_owned(),
            visible: true,
        };
        assert_eq!(next.launch(), Some(&[main][..]));
        assert_eq!(next.take_rust("page").keep, Some(json!("draft")));
    }

    #[test]
    fn what_prepare_saved_is_brought_back_days_later_only_by_another_version() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("update-restart.json");
        let fixture = fixture(file.clone());
        let prepared = tauri::async_runtime::block_on(fixture.shared.prepare_in_place(None));
        assert_eq!(prepared.unwrap(), PrepareOutcome::Ready);
        let saved = std::fs::read(&file).unwrap();

        let days_later = now_ms() + 3 * 24 * 60 * 60 * 1000;
        let start = |version: &str| {
            std::fs::write(&file, &saved).unwrap();
            let next = Store::load(Some(file.clone()), days_later);
            next.expire_unless_updated(version, days_later);
            next.take_rust("page").keep
        };
        let version = fixture.shared.app.package_info().version.to_string();
        // Still the same version: the install was cancelled
        assert_eq!(start(&version), None);
        assert_eq!(start(&format!("{version}-beta.1")), Some(json!("draft")));
    }

    #[test]
    fn without_a_screen_the_next_start_is_not_told_which_windows_to_open() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("update-restart.json");
        let fixture = fixture_without_window(file.clone());

        let prepared = tauri::async_runtime::block_on(fixture.shared.prepare_in_place(None));
        assert_eq!(prepared.unwrap(), PrepareOutcome::Ready);

        let next = Store::load(Some(file), now_ms());
        assert_eq!(next.launch(), None);
        assert_eq!(next.take_rust("page").keep, Some(json!("draft")));
    }

    /// Nothing else checks that the names agree before a device runs it
    #[test]
    fn the_jni_functions_are_named_as_kotlin_asks_for_them() {
        let plugin = include_str!(
            "../android/src/main/java/dev/threepino/updaterestart/UpdateRestartPlugin.kt"
        );
        for name in ["fun filesDir(", "\"filesDir\""] {
            assert!(plugin.contains(name), "{name}");
        }
        let kotlin =
            include_str!("../android/src/main/java/dev/threepino/updaterestart/RustBridge.kt");
        let rust = include_str!("android.rs");
        let names: Vec<&str> = kotlin
            .split("external fun ")
            .skip(1)
            .filter_map(|rest| rest.split('(').next())
            .collect();
        assert_eq!(names, ["nativeStatus", "nativePrepare"]);
        for name in names {
            let symbol = format!("fn Java_dev_threepino_updaterestart_RustBridge_{name}<");
            assert!(rust.contains(&symbol), "{symbol}");
        }
    }

    #[test]
    fn nothing_is_interrupted_when_what_must_not_be_lost_cannot_be_saved() {
        // A file where the folder goes: nothing can be written there
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let fixture = fixture(file.join("update-restart.json"));

        let prepared = tauri::async_runtime::block_on(fixture.shared.prepare_in_place(None));
        assert!(prepared.is_err());
        assert_eq!(fixture.interrupts.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.shared.works.phase(), Phase::Running);
    }
}
