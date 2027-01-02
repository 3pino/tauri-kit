//! The themes and which of them each app uses, in the unified folder's `shared/`:
//!
//! - `themes/<name>.css`: one theme; the file's name is the theme's name
//! - `settings.jsonc`:
//!   - `themes`: the themes of all apps, applied in this order (a later one wins)
//!   - `appThemes.<id>`: the themes of one app which does not follow all apps
//!   - `order`: the order of the list; a theme not in it comes after, by name
//!   - `apps.<id>`: the last of `appThemes.<id>` ("" when there is none). Released apps tell by it that an app has
//!     its own themes, so it is still written. An app with neither follows all apps.
//!   - `theme` (and an `apps.<id>` which does not match its list): the choice of a version with one theme. It counts
//!     over the list. `theme` is no longer written, and is nulled when the list of all apps is.
//!   - `imported`: ids of themes taken over from elsewhere, never taken over again
//!
//! Pinohub Sync keeps these files the same on the user's devices, so they can change at any time.
//!
//! The theme plugin and `3pino-works theme` both write through this crate, so it does not depend on Tauri.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

pub use app_paths::WorksHome;
use app_paths::{fs as paths_fs, jsonc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A new theme's file. Every declaration is a comment: making it changes nothing.
pub const TEMPLATE: &str = "\
/* 保存すると、すぐ反映される。色は light-dark(ライト, ダーク)。
   変えられるもの: https://github.com/3pino/works/blob/main/docs/themes.md
   AI に作らせるときは「3pino-works theme guide を読んで」と伝える。 */
:root[data-app] {
  /* --accent: light-dark(oklch(0.45 0.11 300), oklch(0.74 0.13 300)); */
  /* --bg: light-dark(oklch(0.97 0.02 90), oklch(0.17 0.02 90)); */
  /* --font: 'Noto Serif CJK JP', 'Yu Mincho', serif; */
  /* --space-6: 16px; */
  /* --radius-sm: 2px; */
}
";
/// The name of a new theme (with a number when it is taken).
pub const NEW_NAME: &str = "新しいテーマ";

const THEMES: &str = "themes";
const THEME: &str = "theme";
const APP_THEMES: &str = "appThemes";
const APPS: &str = "apps";
const ORDER: &str = "order";
const IMPORTED: &str = "imported";
/// The entries written here; the others stay as they are.
const WRITTEN: [&str; 6] = [THEMES, THEME, APP_THEMES, APPS, ORDER, IMPORTED];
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

/// A change of the choices, as the screen makes it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Change {
    /// Turns one theme on or off. This app's own, while it follows all apps, starts from theirs.
    Set { scope: Scope, theme: String, on: bool },
    /// This app follows all apps, or has its own themes (starting from theirs).
    Same { same: bool },
    Order { order: Vec<String> },
}

/// What the screen shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeState {
    /// Themes can be chosen here.
    pub available: bool,
    /// Theme files can be made and opened here (a PC).
    pub editable: bool,
    /// The list: the themes there are and the chosen ones, in the order they apply (a later one wins).
    pub themes: Vec<String>,
    /// The chosen ones in `themes` whose file is not there.
    pub missing: Vec<String>,
    /// On for all apps.
    pub all: Vec<String>,
    /// On for this app; `None`: it follows all apps.
    pub own: Option<Vec<String>>,
    /// What this app shows, in the order they apply.
    pub applied: Vec<String>,
    /// The CSS of each of `applied`.
    pub css: Vec<String>,
    /// What cannot be read.
    pub error: Option<String>,
}

/// A theme taken over from elsewhere (the themes Disnans kept on the server). The import can be removed once every
/// PC has opened Disnans 0.2.107 or later.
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

    /// The apps which have their own themes, whichever app this is.
    pub fn apps_with_own(&self) -> Result<Vec<String>, String> {
        let (_, map) = self.settings()?;
        Ok(apps_in(&map).into_iter().filter(|app| self.for_app(app).own_of(&map).is_some()).collect())
    }

    fn for_app(&self, app: &str) -> Self {
        Self::new(self.shared.clone(), app)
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

    pub fn file_of(&self, name: &str) -> Option<PathBuf> {
        let path = self.theme_path(name);
        (valid_name(name) && path.is_file()).then_some(path)
    }

    /// The names of the theme files.
    pub fn files(&self) -> BTreeSet<String> {
        let Ok(entries) = std::fs::read_dir(self.themes_dir()) else { return BTreeSet::new() };
        entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .filter_map(|e| theme_name(&e.file_name()))
            .collect()
    }

    pub fn state(&self) -> ThemeState {
        let mut state = ThemeState { available: true, editable: true, ..ThemeState::default() };
        let (mut all, mut own, mut order) = (Vec::new(), None, Vec::new());
        match self.settings() {
            Ok((_, map)) => {
                all = all_of(&map);
                own = self.own_of(&map);
                order = order_of(&map);
            }
            Err(e) => state.error = Some(e),
        }
        let files = self.files();
        let mut names = files.clone();
        names.extend(all.iter().chain(own.iter().flatten()).cloned());
        state.themes = in_order(names, &order);
        state.missing = state.themes.iter().filter(|n| !files.contains(*n)).cloned().collect();
        let listed = |on: &[String]| state.themes.iter().filter(|n| on.contains(n)).cloned().collect::<Vec<_>>();
        state.all = listed(&all);
        state.own = own.map(|own| listed(&own));
        for name in state.own.as_ref().unwrap_or(&state.all) {
            if !files.contains(name) {
                continue;
            }
            match std::fs::read_to_string(self.theme_path(name)) {
                Ok(css) => {
                    state.applied.push(name.clone());
                    state.css.push(css);
                }
                Err(_) => state.error = Some("テーマを読み込めません".to_owned()),
            }
        }
        state
    }

    pub fn change(&self, change: &Change) -> Result<(), String> {
        let named = match change {
            Change::Set { theme, .. } => valid_name(theme),
            Change::Order { order } => order.iter().all(|n| valid_name(n)),
            Change::Same { .. } => true,
        };
        if !named {
            return Err(UNSAVED.to_owned());
        }
        self.update(|map| self.apply(map, change))
    }

    /// Makes a theme from the template, puts it at the end of the list (where it wins) and turns it on in `scope`:
    /// in all apps' when this app follows them, so that edits show here.
    pub fn create(&self, scope: Scope) -> Result<String, String> {
        // Settings which cannot be read are told before a file is made
        self.settings()?;
        let mut order = self.state().themes;
        let name = self.free_name(NEW_NAME);
        self.write_theme(&name, TEMPLATE)?;
        order.push(name.clone());
        self.update(|map| {
            let scope = if self.own_of(map).is_some() { scope } else { Scope::All };
            self.apply(map, &Change::Order { order: order.clone() });
            self.apply(map, &Change::Set { scope, theme: name.clone(), on: true });
        })?;
        Ok(name)
    }

    /// Takes themes over once: a theme whose id is in `imported` is left alone, also after the user deleted it or
    /// chose another one. `selected` is the id of the theme this app used: it becomes this app's own theme.
    pub fn import(&self, themes: &[Import], selected: Option<&str>) -> Result<(), String> {
        let (_, map) = self.settings()?;
        let done = strings(map.get(IMPORTED));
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
            let mut ids = strings(map.get(IMPORTED));
            for id in &taken {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
            map.insert(IMPORTED.to_owned(), Value::from(ids));
            if let Some(name) = &chosen {
                if self.own_of(map).is_none() {
                    self.put_own(map, Some(std::slice::from_ref(name)));
                }
            }
        })
    }

    /// The folders whose changes can change [`Self::state`]: `shared/`, `themes/` and, for the files that are
    /// links (dotfiles), the folders of their targets.
    pub fn watch_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.shared.clone(), self.themes_dir()];
        let themes = self.files();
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

    fn apply(&self, map: &mut Map<String, Value>, change: &Change) {
        let order = order_of(map);
        match change {
            Change::Set { scope, theme, on } => {
                let mut names = match scope {
                    Scope::All => all_of(map),
                    Scope::Own => self.own_of(map).unwrap_or_else(|| all_of(map)),
                };
                names.retain(|n| n != theme);
                if *on {
                    names.push(theme.clone());
                }
                let names = sorted(&names, &order);
                match scope {
                    Scope::All => put_all(map, &names),
                    Scope::Own => self.put_own(map, Some(&names)),
                }
            }
            Change::Same { same: true } => self.put_own(map, None),
            Change::Same { same: false } => {
                if self.own_of(map).is_none() {
                    let names = sorted(&all_of(map), &order);
                    self.put_own(map, Some(&names));
                }
            }
            Change::Order { order: shown } => {
                let order = merged(&order, shown);
                // Every list goes into the new order, so that its last one stays the one which wins
                if map.contains_key(THEMES) || map.contains_key(THEME) {
                    let names = sorted(&all_of(map), &order);
                    put_all(map, &names);
                }
                for app in apps_in(map) {
                    let other = self.for_app(&app);
                    if let Some(names) = other.own_of(map) {
                        other.put_own(map, Some(&sorted(&names, &order)));
                    }
                }
                map.insert(ORDER.to_owned(), Value::from(order));
            }
        }
    }

    fn own_of(&self, map: &Map<String, Value>) -> Option<Vec<String>> {
        let list = map.get(APP_THEMES).and_then(|lists| lists.get(&self.app));
        let last = map.get(APPS).and_then(|apps| apps.get(&self.app)).and_then(Value::as_str);
        (list.is_some() || last.is_some()).then(|| chosen(list, last))
    }

    /// This app's own themes, or (`None`) that it follows all apps.
    fn put_own(&self, map: &mut Map<String, Value>, names: Option<&[String]>) {
        let entries = [
            (APPS, names.map(|names| Value::from(names.last().cloned().unwrap_or_default()))),
            (APP_THEMES, names.map(|names| Value::from(names.to_vec()))),
        ];
        for (key, value) in entries {
            let mut object = map.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
            match value {
                Some(value) => {
                    object.insert(self.app.clone(), value);
                }
                None => {
                    if object.remove(&self.app).is_none() {
                        continue;
                    }
                }
            }
            map.insert(key.to_owned(), Value::Object(object));
        }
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
            for key in WRITTEN {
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

/// The theme names of an entry, each once.
fn strings(value: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for text in value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if !out.iter().any(|seen| seen == text) {
            out.push(text.to_owned());
        }
    }
    out
}

/// The ids which settings.jsonc has something about.
fn apps_in(map: &Map<String, Value>) -> BTreeSet<String> {
    [APPS, APP_THEMES]
        .iter()
        .filter_map(|key| map.get(*key).and_then(Value::as_object))
        .flat_map(|object| object.keys().cloned())
        .collect()
}

fn order_of(map: &Map<String, Value>) -> Vec<String> {
    strings(map.get(ORDER))
}

/// The themes of `list`, unless `last` (what a version with one theme writes) no longer matches it.
fn chosen(list: Option<&Value>, last: Option<&str>) -> Vec<String> {
    let names = list.map(|list| strings(Some(list)));
    let names = match (names, last) {
        (Some(names), None) => names,
        (Some(names), Some(last)) if names.last().map_or("", String::as_str) == last => names,
        (_, last) => last.map(str::to_owned).into_iter().collect(),
    };
    names.into_iter().filter(|n| valid_name(n)).collect()
}

fn all_of(map: &Map<String, Value>) -> Vec<String> {
    chosen(map.get(THEMES), map.get(THEME).and_then(Value::as_str))
}

fn put_all(map: &mut Map<String, Value>, names: &[String]) {
    map.insert(THEMES.to_owned(), Value::from(names.to_vec()));
    // A `theme` left as it is would count over the new list
    if let Some(theme) = map.get_mut(THEME) {
        *theme = Value::Null;
    }
}

/// Those of `order` first, then the others by name.
fn in_order(mut names: BTreeSet<String>, order: &[String]) -> Vec<String> {
    let mut sorted: Vec<String> = order.iter().filter_map(|n| names.take(n)).collect();
    sorted.extend(names);
    sorted
}

fn sorted(names: &[String], order: &[String]) -> Vec<String> {
    in_order(names.iter().cloned().collect(), order)
}

/// `order` with the `shown` names put where those names were; its others (files not here) keep their places.
fn merged(order: &[String], shown: &[String]) -> Vec<String> {
    let shown = strings(Some(&Value::from(shown.to_vec())));
    let mut next = shown.iter();
    let mut out: Vec<String> = order
        .iter()
        .filter_map(|name| if shown.contains(name) { next.next().cloned() } else { Some(name.clone()) })
        .collect();
    out.extend(next.cloned());
    out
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
    use serde_json::json;

    fn store(dir: &tempfile::TempDir, app: &str) -> Store {
        Store::new(dir.path().join("shared"), app)
    }

    /// A store whose themes folder holds `names`; each file's content is its name.
    fn with_themes(dir: &tempfile::TempDir, app: &str, names: &[&str]) -> Store {
        let store = store(dir, app);
        std::fs::create_dir_all(store.themes_dir()).unwrap();
        for name in names {
            std::fs::write(store.theme_path(name), name).unwrap();
        }
        store
    }

    fn theme(id: &str, name: &str, css: &str) -> Import {
        Import { id: id.to_owned(), name: name.to_owned(), css: css.to_owned() }
    }

    fn set(scope: Scope, theme: &str, on: bool) -> Change {
        Change::Set { scope, theme: theme.to_owned(), on }
    }

    fn order(names: &[&str]) -> Change {
        Change::Order { order: names.iter().map(|n| (*n).to_owned()).collect() }
    }

    fn settings(store: &Store) -> Value {
        jsonc::parse_value(&std::fs::read(store.settings_path()).unwrap()).unwrap()
    }

    #[test]
    fn nothing_there_is_the_standard_look() {
        let dir = tempfile::tempdir().unwrap();
        let state = store(&dir, "fixplor").state();
        assert_eq!(state, ThemeState { available: true, editable: true, ..ThemeState::default() });
    }

    #[test]
    fn several_themes_apply_in_the_list_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = with_themes(&dir, "fixplor", &["a", "b", "c"]);
        store.change(&set(Scope::All, "c", true)).unwrap();
        store.change(&set(Scope::All, "a", true)).unwrap();
        let state = store.state();
        assert_eq!(state.themes, ["a", "b", "c"]);
        assert_eq!(state.all, ["a", "c"]);
        assert_eq!(state.applied, ["a", "c"]);
        assert_eq!(state.css, ["a", "c"]);
        assert!(settings(&store).get("theme").is_none());

        // Dragged below: it wins now
        store.change(&order(&["c", "b", "a"])).unwrap();
        assert_eq!(store.state().css, ["c", "a"]);
        assert_eq!(settings(&store)["themes"], json!(["c", "a"]));

        store.change(&set(Scope::All, "c", false)).unwrap();
        store.change(&set(Scope::All, "a", false)).unwrap();
        assert!(store.state().applied.is_empty());
    }

    #[test]
    fn own_themes_apply_to_that_app_only() {
        let dir = tempfile::tempdir().unwrap();
        let fixplor = with_themes(&dir, "fixplor", &["a", "b"]);
        let disnans = store(&dir, "disnans");
        std::fs::write(fixplor.settings_path(), "// mine\n{\n  \"theme\": \"\"\n}\n").unwrap();
        fixplor.change(&set(Scope::All, "a", true)).unwrap();

        // Off "the same as all apps": it starts from theirs
        fixplor.change(&Change::Same { same: false }).unwrap();
        assert_eq!(fixplor.state().own, Some(vec!["a".to_owned()]));
        fixplor.change(&set(Scope::Own, "b", true)).unwrap();
        fixplor.change(&set(Scope::Own, "a", false)).unwrap();
        assert_eq!(disnans.apps_with_own().unwrap(), ["fixplor"]);
        assert_eq!(fixplor.state().applied, ["b"]);
        assert_eq!(disnans.state().applied, ["a"]);
        assert_eq!(disnans.state().own, None);

        fixplor.change(&set(Scope::Own, "b", false)).unwrap();
        assert_eq!(fixplor.state().own, Some(Vec::new()));
        assert!(fixplor.state().applied.is_empty());

        fixplor.change(&Change::Same { same: true }).unwrap();
        assert_eq!(fixplor.state().applied, ["a"]);
        assert!(settings(&fixplor)["apps"].get("fixplor").is_none());
        assert!(std::fs::read_to_string(fixplor.settings_path()).unwrap().starts_with("// mine\n"));
    }

    #[test]
    fn a_choice_of_a_version_with_one_theme_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = with_themes(&dir, "fixplor", &["a", "b", "c"]);
        std::fs::write(store.settings_path(), r#"{"theme":"a","apps":{"fixplor":""}}"#).unwrap();
        assert_eq!(store.state().all, ["a"]);
        assert_eq!(store.state().own, Some(Vec::new()));

        store.change(&set(Scope::All, "b", true)).unwrap();
        store.change(&set(Scope::Own, "b", true)).unwrap();
        store.change(&set(Scope::Own, "c", true)).unwrap();
        assert_eq!(store.state().all, ["a", "b"]);
        assert_eq!(settings(&store)["theme"], Value::Null);

        // The older version writes only its own entries
        let mut old = settings(&store);
        old["theme"] = json!("c");
        old["apps"]["fixplor"] = json!("a");
        std::fs::write(store.settings_path(), old.to_string()).unwrap();
        assert_eq!(store.state().all, ["c"]);
        assert_eq!(store.state().own, Some(vec!["a".to_owned()]));
    }

    #[test]
    fn an_apps_own_list_is_enough_and_is_reordered() {
        let dir = tempfile::tempdir().unwrap();
        let store = with_themes(&dir, "fixplor", &["a", "b"]);
        std::fs::write(store.settings_path(), r#"{"appThemes":{"fixplor":["a","b"]}}"#).unwrap();
        assert_eq!(store.state().own, Some(vec!["a".to_owned(), "b".to_owned()]));

        store.change(&order(&["b", "a"])).unwrap();
        assert_eq!(settings(&store)["appThemes"]["fixplor"], json!(["b", "a"]));
        assert_eq!(settings(&store)["apps"]["fixplor"], "a");
    }

    #[test]
    fn the_order_keeps_themes_which_are_not_here() {
        let dir = tempfile::tempdir().unwrap();
        let store = with_themes(&dir, "fixplor", &["a", "b"]);
        std::fs::write(store.settings_path(), r#"{"order":["b","later","a"],"themes":["gone"],"theme":"gone"}"#)
            .unwrap();
        let state = store.state();
        assert_eq!(state.themes, ["b", "a", "gone"]);
        assert_eq!(state.missing, ["gone"]);
        assert_eq!((state.all.len(), state.applied.len()), (1, 0));
        assert_eq!(state.error, None);

        store.change(&order(&["a", "b", "gone"])).unwrap();
        assert_eq!(settings(&store)["order"], json!(["a", "later", "b", "gone"]));
        assert!(store.change(&set(Scope::All, "../x", true)).is_err());
    }

    #[test]
    fn broken_settings_are_told_and_not_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let store = with_themes(&dir, "offsave", &[]);
        std::fs::write(store.settings_path(), "{ broken").unwrap();
        assert_eq!(store.state().error.as_deref(), Some(UNREADABLE));
        assert!(store.change(&Change::Same { same: false }).is_err());
        assert!(store.create(Scope::All).is_err());
        assert_eq!(std::fs::read_to_string(store.settings_path()).unwrap(), "{ broken");
        assert!(store.files().is_empty());
    }

    #[test]
    fn a_new_theme_is_the_last_and_on() {
        let dir = tempfile::tempdir().unwrap();
        // A name which sorts after the new one's
        let store = with_themes(&dir, "pinohub", &["龍"]);
        store.change(&set(Scope::All, "龍", true)).unwrap();
        // "This app" while it follows all apps: in theirs
        assert_eq!(store.create(Scope::Own).unwrap(), NEW_NAME);
        assert_eq!(store.state().all, ["龍", NEW_NAME]);
        assert_eq!(store.state().css, ["龍", TEMPLATE]);
        assert_eq!(store.state().own, None);

        store.change(&Change::Same { same: false }).unwrap();
        let second = store.create(Scope::Own).unwrap();
        assert_eq!(second, format!("{NEW_NAME} 2"));
        let state = store.state();
        assert_eq!(state.themes.last(), Some(&second));
        assert_eq!(state.all, ["龍", NEW_NAME]);
        assert_eq!(state.own.unwrap().last(), Some(&second));
    }

    #[test]
    fn themes_are_taken_over_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = with_themes(&dir, "disnans", &[]);
        std::fs::write(store.theme_path("すみ"), "old").unwrap();
        let themes = [theme("sakura", "さくら", "a{}"), theme("sumi", "すみ", "b{}")];

        store.import(&themes, Some("sakura")).unwrap();
        assert_eq!(store.files().into_iter().collect::<Vec<_>>(), ["さくら", "すみ", "すみ 2"]);
        assert_eq!(store.state().own, Some(vec!["さくら".to_owned()]));
        assert!(store.state().all.is_empty());

        std::fs::remove_file(store.theme_path("さくら")).unwrap();
        store.change(&Change::Same { same: true }).unwrap();
        store.import(&themes, Some("sakura")).unwrap();
        assert_eq!(store.files().into_iter().collect::<Vec<_>>(), ["すみ", "すみ 2"]);
        assert_eq!(store.state().own, None);
    }

    #[test]
    fn a_theme_already_there_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let store = with_themes(&dir, "disnans", &[]);
        std::fs::write(store.theme_path("さくら"), "a{}").unwrap();
        store.import(&[theme("sakura", "さくら", "a{}")], Some("sakura")).unwrap();
        assert_eq!(store.files().len(), 1);
        assert_eq!(store.state().applied, ["さくら"]);
    }

    #[test]
    fn file_names_are_valid_everywhere() {
        assert_eq!(file_name_for("さくら", "s"), "さくら");
        assert_eq!(file_name_for("a/b: c?", "s"), "a-b- c-");
        assert_eq!(file_name_for(" .. ", "theme-x"), "theme-x");
    }
}
