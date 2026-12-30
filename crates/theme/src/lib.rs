//! The themes of the 3pino Works apps (3pino Works): a theme is one CSS file which overrides design-system's
//! variables; one is chosen for all apps, and an app can have its own. The files are in the unified folder
//! (`store`), and each running app hears the changes ([`CHANGED_EVENT`], `watch`).
//!
//! On Android the files are pinohub's to read: the Kotlin plugin asks it (`android/`), themes are only chosen
//! (`editable: false`), and the screen asks again when it comes back (nothing is heard).
//!
//! Commands (`plugin:theme|…`): `get`, `select` `{ scope: "all" | "own", theme: string | null }`, `create`,
//! `open_file`, `open_folder` and `import` `{ themes: [{ id, name, css }], selected }`. All but the two `open_*`
//! answer a [`ThemeState`].
//!
//! Usage in an app: `.plugin(tauri_plugin_theme::init("<app id>"))`, the permission `theme:default`, and
//! `@3pino/app-kit-web/theme` on the screen. Without a pinohub which has them, a phone has no themes
//! (`available: false`).

mod store;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod watch;

use std::path::{Path, PathBuf};

use tauri::{
    plugin::{Builder as PluginBuilder, TauriPlugin},
    AppHandle, Manager, Runtime,
};

pub use store::{Import, Scope, ThemeState};
use store::Store;

/// The event a screen hears when what it shows changed; the payload is a [`ThemeState`].
pub const CHANGED_EVENT: &str = "theme://changed";

type Opener<R> = Box<dyn Fn(&AppHandle<R>, &Path) -> Result<(), String> + Send + Sync>;

struct Themes<R: Runtime> {
    store: Option<Store>,
    opener: Opener<R>,
}

/// The plugin with its defaults. `app` is the app's id (`works/apps.json`).
pub fn init<R: Runtime>(app: &'static str) -> TauriPlugin<R> {
    Builder::new(app).build()
}

pub struct Builder<R: Runtime> {
    app: &'static str,
    opener: Opener<R>,
}

impl<R: Runtime> Builder<R> {
    pub fn new(app: &'static str) -> Self {
        Self { app, opener: Box::new(|_, path| open_default(path)) }
    }

    /// How a theme file or the themes' folder is opened, for an app which opens files its own way.
    pub fn opener(mut self, opener: impl Fn(&AppHandle<R>, &Path) -> Result<(), String> + Send + Sync + 'static) -> Self {
        self.opener = Box::new(opener);
        self
    }

    pub fn build(self) -> TauriPlugin<R> {
        let Builder { app: id, opener } = self;
        PluginBuilder::new("theme")
            .invoke_handler(tauri::generate_handler![get, select, create, open_file, open_folder, import])
            .setup(move |app, api| {
                #[cfg(target_os = "android")]
                app.manage(phone::Plugin(api.register_android_plugin("dev.threepino.theme", "ThemePlugin")?));
                #[cfg(not(target_os = "android"))]
                let _ = api;
                let store = store(id);
                if let Some(store) = &store {
                    start_watching(app, store);
                }
                app.manage(Themes { store, opener });
                Ok(())
            })
            .build()
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn store(app: &str) -> Option<Store> {
    let home = app_paths::WorksHome::resolve().map_err(|e| eprintln!("[theme] {e}")).ok()?;
    Some(Store::new(home.shared(), app))
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn store(_app: &str) -> Option<Store> {
    None
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn start_watching<R: Runtime>(app: &AppHandle<R>, store: &Store) {
    use tauri::Emitter;

    // So that the folder can be watched and opened before the first theme
    if let Err(e) = app_paths::fs::ensure_dir(&store.themes_dir()) {
        eprintln!("[theme] cannot make the themes folder ({e})");
    }
    let app = app.clone();
    if let Err(e) = watch::start(store.clone(), move |state| {
        let _ = app.emit(CHANGED_EVENT, state);
    }) {
        eprintln!("[theme] cannot watch the themes ({e})");
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn start_watching<R: Runtime>(_app: &AppHandle<R>, _store: &Store) {}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn open_default(path: &Path) -> Result<(), String> {
    open::that_detached(path).map_err(|e| e.to_string())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn open_default(_path: &Path) -> Result<(), String> {
    Err("unavailable".to_owned())
}

fn with_store<R: Runtime>(app: &AppHandle<R>) -> Result<Store, String> {
    app.state::<Themes<R>>().store.clone().ok_or_else(|| "themes are not available here".to_owned())
}

fn open_path<R: Runtime>(app: &AppHandle<R>, path: PathBuf) -> Result<(), String> {
    (app.state::<Themes<R>>().opener)(app, &path)
}

/// A phone's: the Kotlin plugin asks pinohub.
#[cfg(target_os = "android")]
mod phone {
    use serde::{Deserialize, Serialize};
    use tauri::{plugin::PluginHandle, AppHandle, Manager, Runtime};

    use super::{Scope, ThemeState};

    pub struct Plugin<R: Runtime>(pub PluginHandle<R>);

    #[derive(Serialize)]
    struct Choice {
        scope: Scope,
        theme: Option<String>,
    }

    #[derive(Deserialize)]
    struct Chosen {
        state: Option<ThemeState>,
        error: Option<String>,
    }

    pub fn get<R: Runtime>(app: &AppHandle<R>) -> ThemeState {
        let plugin = app.state::<Plugin<R>>();
        plugin.0.run_mobile_plugin("get", ()).unwrap_or_else(|e| {
            eprintln!("[theme] {e}");
            ThemeState::default()
        })
    }

    pub fn select<R: Runtime>(app: &AppHandle<R>, scope: Scope, theme: Option<String>) -> Result<ThemeState, String> {
        let plugin = app.state::<Plugin<R>>();
        let chosen: Chosen =
            plugin.0.run_mobile_plugin("select", Choice { scope, theme }).map_err(|e| e.to_string())?;
        chosen.state.ok_or_else(|| chosen.error.unwrap_or_default())
    }
}

#[tauri::command]
async fn get<R: Runtime>(app: AppHandle<R>) -> ThemeState {
    #[cfg(target_os = "android")]
    return phone::get(&app);
    #[cfg(not(target_os = "android"))]
    app.state::<Themes<R>>().store.as_ref().map(Store::state).unwrap_or_default()
}

#[tauri::command]
async fn select<R: Runtime>(app: AppHandle<R>, scope: Scope, theme: Option<String>) -> Result<ThemeState, String> {
    #[cfg(target_os = "android")]
    return phone::select(&app, scope, theme);
    #[cfg(not(target_os = "android"))]
    {
        let store = with_store(&app)?;
        store.select(scope, theme.as_deref())?;
        Ok(store.state())
    }
}

#[tauri::command]
async fn create<R: Runtime>(app: AppHandle<R>) -> Result<ThemeState, String> {
    let store = with_store(&app)?;
    store.create()?;
    Ok(store.state())
}

#[tauri::command]
async fn import<R: Runtime>(
    app: AppHandle<R>,
    themes: Vec<Import>,
    selected: Option<String>,
) -> Result<ThemeState, String> {
    let store = with_store(&app)?;
    store.import(&themes, selected.as_deref())?;
    Ok(store.state())
}

/// Opens the file of the theme this app shows.
#[tauri::command]
async fn open_file<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let store = with_store(&app)?;
    let applied = store.state().applied;
    if applied.is_empty() {
        return Err("no theme".to_owned());
    }
    open_path(&app, store.theme_path(&applied))
}

#[tauri::command]
async fn open_folder<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let dir = with_store(&app)?.themes_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    open_path(&app, dir)
}
