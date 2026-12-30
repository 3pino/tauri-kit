//! The themes and which one each app uses, in the unified folder's `shared/`:
//!
//! - `themes/<name>.css`: one theme; the file's name is the theme's name
//! - `settings.jsonc`: `theme` (all apps), `apps.<id>` (one app; absent: the same as all apps) and `imported` (ids
//!   of themes taken over from elsewhere, never taken over again). "" is the standard look.
//!
//! Pinohub Sync keeps these files the same on the user's devices, so they can change at any time.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use app_paths::{fs as paths_fs, jsonc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A new theme's file. Every declaration is a comment: making it changes nothing.
pub const TEMPLATE: &str = "\
/* 保存すると、すぐ反映される。色は light-dark(ライト, ダーク)。
   書き方: https://github.com/3pino/works/blob/main/docs/themes.md */
:root[data-app] {
  /* --accent: light-dark(oklch(0.45 0.11 300), oklch(0.74 0.13 300)); */
  /* --bg: light-dark(oklch(0.97 0.02 90), oklch(0.17 0.02 90)); */
  /* --radius-sm: 2px; */
}
";
/// The name of a new theme (with a number when it is taken).
pub const NEW_NAME: &str = "新しいテーマ";

const THEME: &str = "theme";
const APPS: &str = "apps";
const IMPORTED: &str = "imported";
const UNREADABLE: &str = "テーマの設定ファイルを読み込めません";
const UNSAVED: &str = "テーマを保存できません";

/// The bytes of settings.jsonc (`None`: no file) and its entries.
type Settings = (Option<Vec<u8>>, Map<String, Value>);

/// Which of the two choices: the one for all apps, or this app's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    All,
    Own,
}

/// What the screen shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeState {
    /// Themes can be chosen here.
    pub available: bool,
    /// Theme files can be made and opened here (a PC).
    pub editable: bool,
    /// The theme for all apps.
    pub all: String,
    /// This app's own choice; `None`: the same as all apps.
    pub own: Option<String>,
    /// The themes there are, by name.
    pub themes: Vec<String>,
    /// The theme this app shows: "" for the standard look, also while the chosen file is not there.
    pub applied: String,
    /// The CSS of `applied`.
    pub css: String,
    /// What cannot be read.
    pub error: Option<String>,
}

/// A theme taken over from elsewhere (the themes Disnans kept on the server).
#[derive(Debug, Clone, Deserialize)]
pub struct Import {
    pub id: String,
    pub name: String,
    pub css: String,
}

/// The files of one app's view of the themes.
#[derive(Debug, Clone)]
pub struct Store {
    shared: PathBuf,
    app: String,
}

impl Store {
    /// `shared` is the unified folder's `shared/`; `app` is the app's id (`works/apps.json`).
    pub fn new(shared: PathBuf, app: &str) -> Self {
        Self { shared, app: app.to_owned() }
    }

    pub fn settings_path(&self) -> PathBuf {
        self.shared.join("settings.jsonc")
    }

    pub fn themes_dir(&self) -> PathBuf {
        self.shared.join("themes")
    }

    pub fn theme_path(&self, name: &str) -> PathBuf {
        self.themes_dir().join(format!("{name}.css"))
    }

    /// The names of the themes, sorted.
    pub fn themes(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.themes_dir()) else { return Vec::new() };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .filter_map(|e| theme_name(&e.file_name()))
            .collect();
        names.sort();
        names
    }

    pub fn state(&self) -> ThemeState {
        let mut state = ThemeState { available: true, editable: true, themes: self.themes(), ..ThemeState::default() };
        match self.settings() {
            Ok((_, map)) => {
                state.all = all_of(&map);
                state.own = self.own_of(&map);
            }
            Err(e) => state.error = Some(e),
        }
        let chosen = state.own.clone().unwrap_or_else(|| state.all.clone());
        if state.themes.contains(&chosen) {
            match std::fs::read_to_string(self.theme_path(&chosen)) {
                Ok(css) => {
                    state.css = css;
                    state.applied = chosen;
                }
                Err(_) => state.error = Some("テーマを読み込めません".to_owned()),
            }
        }
        state
    }

    /// Chooses a theme ("" is the standard look). `None` for this app's own choice: the same as all apps.
    pub fn select(&self, scope: Scope, theme: Option<&str>) -> Result<(), String> {
        if theme.is_some_and(|name| !name.is_empty() && !valid_name(name)) {
            return Err(UNSAVED.to_owned());
        }
        self.update(|map| match scope {
            Scope::All => {
                map.insert(THEME.to_owned(), Value::from(theme.unwrap_or_default()));
            }
            Scope::Own => {
                let mut apps = apps_of(map);
                match theme {
                    Some(name) => apps.insert(self.app.clone(), Value::from(name)),
                    None => apps.remove(&self.app),
                };
                map.insert(APPS.to_owned(), Value::Object(apps));
            }
        })
    }

    /// Makes a theme from the template and chooses it where this app takes its look from, so that edits show here.
    pub fn create(&self) -> Result<String, String> {
        let (_, map) = self.settings()?;
        let name = self.free_name(NEW_NAME);
        self.write_theme(&name, TEMPLATE)?;
        let scope = if self.own_of(&map).is_some() { Scope::Own } else { Scope::All };
        self.select(scope, Some(&name))?;
        Ok(name)
    }

    /// Takes themes over once: a theme whose id is in `imported` is left alone, also after the user deleted it or
    /// chose another one. `selected` is the id of the theme this app used: it becomes this app's own theme.
    pub fn import(&self, themes: &[Import], selected: Option<&str>) -> Result<(), String> {
        let (_, map) = self.settings()?;
        let done = imported_of(&map);
        let mut taken = Vec::new();
        let mut chosen = None;
        for theme in themes.iter().filter(|t| !done.contains(&t.id)) {
            let base = file_name_for(&theme.name, &theme.id);
            // The same content is there when another PC's import already arrived
            let name = if std::fs::read_to_string(self.theme_path(&base)).is_ok_and(|css| css == theme.css) {
                base
            } else {
                let name = self.free_name(&base);
                self.write_theme(&name, &theme.css)?;
                name
            };
            if selected == Some(theme.id.as_str()) {
                chosen = Some(name);
            }
            taken.push(theme.id.clone());
        }
        if taken.is_empty() {
            return Ok(());
        }
        self.update(|map| {
            let mut ids = imported_of(map);
            for id in &taken {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
            map.insert(IMPORTED.to_owned(), Value::from(ids));
            if let Some(name) = &chosen {
                let mut apps = apps_of(map);
                if !apps.contains_key(&self.app) {
                    apps.insert(self.app.clone(), Value::from(name.as_str()));
                    map.insert(APPS.to_owned(), Value::Object(apps));
                }
            }
        })
    }

    /// The folders whose changes can change [`Self::state`]: `shared/`, `themes/` and, for the files that are
    /// links (dotfiles), the folders of their targets.
    pub fn watch_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.shared.clone(), self.themes_dir()];
        let themes = self.themes();
        let files = std::iter::once(self.settings_path()).chain(themes.iter().map(|n| self.theme_path(n)));
        for file in files {
            if let Ok(target) = paths_fs::resolve_symlink_target(&file) {
                if target != file {
                    dirs.extend(target.parent().map(Path::to_owned));
                }
            }
        }
        dirs.sort();
        dirs.dedup();
        dirs
    }

    fn own_of(&self, map: &Map<String, Value>) -> Option<String> {
        map.get(APPS)?.get(&self.app)?.as_str().map(str::to_owned)
    }

    fn settings(&self) -> Result<Settings, String> {
        let bytes = match std::fs::read(self.settings_path()) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((None, Map::new())),
            Err(_) => return Err(UNREADABLE.to_owned()),
        };
        if bytes.trim_ascii().is_empty() {
            return Ok((Some(bytes), Map::new()));
        }
        match jsonc::parse_value(&bytes) {
            Ok(Value::Object(map)) => Ok((Some(bytes), map)),
            _ => Err(UNREADABLE.to_owned()),
        }
    }

    /// Changes entries of settings.jsonc, keeping its comments and the other entries. A file that cannot be read
    /// is not written over. The other apps write the same file, hence the lock.
    fn update(&self, change: impl Fn(&mut Map<String, Value>)) -> Result<(), String> {
        let unsaved = |_: io::Error| UNSAVED.to_owned();
        paths_fs::ensure_dir(&self.shared).map_err(unsaved)?;
        let _lock = paths_fs::FileLock::acquire(&self.shared.join("settings.lock")).map_err(unsaved)?;
        // Writers that do not take the lock (an editor, Pinohub Sync) are noticed before the rename
        for _ in 0..3 {
            let (bytes, map) = self.settings()?;
            let mut changed = map.clone();
            change(&mut changed);
            let mut text = match &bytes {
                Some(b) if !b.trim_ascii().is_empty() => {
                    String::from_utf8(b.clone()).map_err(|_| UNREADABLE.to_owned())?
                }
                _ => "{}\n".to_owned(),
            };
            for key in [THEME, APPS, IMPORTED] {
                if let Some(value) = changed.get(key).filter(|v| map.get(key) != Some(*v)) {
                    text = jsonc::set_field(&text, key, value).map_err(|_| UNSAVED.to_owned())?;
                }
            }
            if bytes.as_deref() == Some(text.as_bytes()) {
                return Ok(());
            }
            let written =
                paths_fs::atomic_write_if_unchanged(&self.settings_path(), bytes.as_deref(), text.as_bytes())
                    .map_err(unsaved)?;
            if written == paths_fs::WriteIfUnchanged::Written {
                return Ok(());
            }
        }
        Err(UNSAVED.to_owned())
    }

    fn free_name(&self, base: &str) -> String {
        let free = |name: &str| self.theme_path(name).symlink_metadata().is_err();
        if free(base) {
            return base.to_owned();
        }
        let mut number = 2;
        loop {
            let name = format!("{base} {number}");
            if free(&name) {
                return name;
            }
            number += 1;
        }
    }

    /// Writes a new theme; an existing file is not replaced.
    fn write_theme(&self, name: &str, css: &str) -> Result<(), String> {
        let written = paths_fs::atomic_write_if_unchanged(&self.theme_path(name), None, css.as_bytes())
            .map_err(|_| UNSAVED.to_owned())?;
        match written {
            paths_fs::WriteIfUnchanged::Written => Ok(()),
            paths_fs::WriteIfUnchanged::Changed => Err(UNSAVED.to_owned()),
        }
    }
}

fn all_of(map: &Map<String, Value>) -> String {
    map.get(THEME).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn apps_of(map: &Map<String, Value>) -> Map<String, Value> {
    map.get(APPS).and_then(Value::as_object).cloned().unwrap_or_default()
}

fn imported_of(map: &Map<String, Value>) -> Vec<String> {
    let ids = map.get(IMPORTED).and_then(Value::as_array);
    ids.into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn theme_name(file: &OsStr) -> Option<String> {
    let name = file.to_str()?.strip_suffix(".css")?;
    valid_name(name).then(|| name.to_owned())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\'])
}

/// A file name for a theme's display name, valid on Linux, Windows and Android; `id` when nothing is left.
fn file_name_for(name: &str, id: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() || r#"/\:*?"<>|"#.contains(c) { '-' } else { c })
        .take(64)
        .collect();
    let cleaned = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if valid_name(cleaned) {
        cleaned.to_owned()
    } else {
        id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(dir: &tempfile::TempDir, app: &str) -> Store {
        Store::new(dir.path().join("shared"), app)
    }

    fn theme(id: &str, name: &str, css: &str) -> Import {
        Import { id: id.to_owned(), name: name.to_owned(), css: css.to_owned() }
    }

    #[test]
    fn nothing_there_is_the_standard_look() {
        let dir = tempfile::tempdir().unwrap();
        let state = store(&dir, "fixplor").state();
        assert!(state.available && state.editable);
        assert_eq!(state, ThemeState { available: true, editable: true, ..ThemeState::default() });
    }

    #[test]
    fn own_choice_applies_to_that_app_only() {
        let dir = tempfile::tempdir().unwrap();
        let fixplor = store(&dir, "fixplor");
        let disnans = store(&dir, "disnans");
        std::fs::create_dir_all(fixplor.themes_dir()).unwrap();
        std::fs::write(fixplor.theme_path("さくら"), "a{}").unwrap();
        std::fs::write(fixplor.theme_path("すみ"), "b{}").unwrap();
        std::fs::write(fixplor.settings_path(), "// mine\n{\n  \"theme\": \"\"\n}\n").unwrap();

        fixplor.select(Scope::All, Some("さくら")).unwrap();
        fixplor.select(Scope::Own, Some("すみ")).unwrap();
        assert_eq!(fixplor.state().css, "b{}");
        assert_eq!(fixplor.state().themes, ["さくら", "すみ"]);
        assert_eq!(disnans.state().css, "a{}");
        assert_eq!(disnans.state().own, None);

        // "" for this app is the standard look, whatever all apps use
        fixplor.select(Scope::Own, Some("")).unwrap();
        assert_eq!(fixplor.state().applied, "");
        assert_eq!(fixplor.state().own.as_deref(), Some(""));

        fixplor.select(Scope::Own, None).unwrap();
        assert_eq!(fixplor.state().applied, "さくら");
        assert!(std::fs::read_to_string(fixplor.settings_path()).unwrap().starts_with("// mine\n"));
    }

    #[test]
    fn a_missing_file_shows_the_standard_look_and_keeps_the_choice() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir, "offsave");
        store.select(Scope::All, Some("まだ無い")).unwrap();
        let state = store.state();
        assert_eq!((state.all.as_str(), state.applied.as_str(), state.css.as_str()), ("まだ無い", "", ""));
        assert_eq!(state.error, None);
        assert!(store.select(Scope::All, Some("../x")).is_err());
    }

    #[test]
    fn broken_settings_are_told_and_not_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir, "offsave");
        std::fs::create_dir_all(store.themes_dir()).unwrap();
        std::fs::write(store.settings_path(), "{ broken").unwrap();
        assert_eq!(store.state().error.as_deref(), Some(UNREADABLE));
        assert!(store.select(Scope::All, Some("")).is_err());
        assert!(store.create().is_err());
        assert_eq!(std::fs::read_to_string(store.settings_path()).unwrap(), "{ broken");
        assert!(store.themes().is_empty());
    }

    #[test]
    fn a_new_theme_is_chosen_where_the_app_takes_its_look_from() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir, "pinohub");
        assert_eq!(store.create().unwrap(), NEW_NAME);
        assert_eq!(store.state().all, NEW_NAME);
        assert_eq!(store.state().css, TEMPLATE);

        store.select(Scope::Own, Some("")).unwrap();
        let second = store.create().unwrap();
        assert_eq!(second, format!("{NEW_NAME} 2"));
        let state = store.state();
        assert_eq!((state.all.as_str(), state.own.as_deref()), (NEW_NAME, Some(second.as_str())));
    }

    #[test]
    fn themes_are_taken_over_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir, "disnans");
        std::fs::create_dir_all(store.themes_dir()).unwrap();
        std::fs::write(store.theme_path("すみ"), "old").unwrap();
        let themes = [theme("sakura", "さくら", "a{}"), theme("sumi", "すみ", "b{}")];

        store.import(&themes, Some("sakura")).unwrap();
        assert_eq!(store.themes(), ["さくら", "すみ", "すみ 2"]);
        assert_eq!(store.state().own.as_deref(), Some("さくら"));
        assert_eq!(store.state().all, "");

        std::fs::remove_file(store.theme_path("さくら")).unwrap();
        store.select(Scope::Own, None).unwrap();
        store.import(&themes, Some("sakura")).unwrap();
        assert_eq!(store.themes(), ["すみ", "すみ 2"]);
        assert_eq!(store.state().own, None);
    }

    #[test]
    fn a_theme_already_there_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir, "disnans");
        std::fs::create_dir_all(store.themes_dir()).unwrap();
        std::fs::write(store.theme_path("さくら"), "a{}").unwrap();
        store.import(&[theme("sakura", "さくら", "a{}")], Some("sakura")).unwrap();
        assert_eq!(store.themes(), ["さくら"]);
        assert_eq!(store.state().applied, "さくら");
    }

    #[test]
    fn file_names_are_valid_everywhere() {
        assert_eq!(file_name_for("さくら", "s"), "さくら");
        assert_eq!(file_name_for("a/b: c?", "s"), "a-b- c-");
        assert_eq!(file_name_for(" .. ", "theme-x"), "theme-x");
    }
}
