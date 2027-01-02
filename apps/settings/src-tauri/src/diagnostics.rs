//! "Copy diagnostics": what a bug report needs to reproduce a problem, the
//! Muelle version, Windows build, displays, settings and the last times the
//! dock froze, without the user's location or name. Nothing leaves the computer: the text goes to the
//! clipboard, and the user decides where to paste it.

use muelle_shell::tracker::normalize_id;
use serde_json::Value;

/// Settings that say where the user is. Their values are replaced, not
/// dropped, so a report still shows that a location was set.
const LOCATION_KEYS: [&str; 3] = ["weatherLocation", "weatherAutoCity", "weatherCity"];
const REMOVED: &str = "<removed>";
/// Stands for the profile folder, so paths work on another computer.
const PROFILE: &str = "%USERPROFILE%";

/// Replaces `needle` in `text`, ignoring ASCII and Unicode case.
fn replace_ignoring_case(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    let lower_text = text.to_lowercase();
    let lower_needle = needle.to_lowercase();
    // Lowercasing can change byte lengths outside ASCII; then fall back to
    // an exact replacement rather than cut a character in half.
    if lower_text.len() != text.len() || lower_needle.len() != needle.len() {
        return text.replace(needle, with);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = 0;
    for (at, _) in lower_text.match_indices(&lower_needle) {
        if at < rest {
            continue;
        }
        out.push_str(&text[rest..at]);
        out.push_str(with);
        rest = at + needle.len();
    }
    out.push_str(&text[rest..]);
    out
}

/// Who the report must not name: the profile folder, then the user name
/// wherever else it shows (a pinned app on another drive, a music folder).
pub(crate) struct Redactor {
    profile: Option<String>,
    user: Option<String>,
}

impl Redactor {
    fn from_environment() -> Self {
        Self::new(
            std::env::var("USERPROFILE").ok(),
            std::env::var("USERNAME").ok(),
        )
    }

    pub(crate) fn new(profile: Option<String>, user: Option<String>) -> Self {
        Self {
            profile: profile.filter(|path| path.len() > 3),
            // A very short name would also match ordinary words and paths.
            user: user.filter(|name| name.chars().count() >= 3),
        }
    }

    pub(crate) fn text(&self, text: &str) -> String {
        let mut text = text.to_owned();
        if let Some(profile) = &self.profile {
            text = replace_ignoring_case(&text, profile, "%USERPROFILE%");
            text = replace_ignoring_case(&text, &profile.replace('\\', "/"), "%USERPROFILE%");
        }
        if let Some(user) = &self.user {
            text = replace_ignoring_case(&text, user, "USER");
        }
        text
    }

    /// The same value with only its paths made portable.
    fn paths(&self, value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(&text)),
            Value::Array(items) => Value::Array(items.into_iter().map(|v| self.paths(v)).collect()),
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(key, value)| (self.text(&key), self.paths(value)))
                    .collect(),
            ),
            other => other,
        }
    }

    /// The settings with location values replaced and the user's name taken
    /// out of every string and key (app ids are paths, and keys hold them).
    pub(crate) fn config(&self, value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(&text)),
            Value::Array(items) => {
                Value::Array(items.into_iter().map(|v| self.config(v)).collect())
            }
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(key, value)| {
                        let value = if LOCATION_KEYS.contains(&key.as_str()) && !value.is_null() {
                            Value::String(REMOVED.to_owned())
                        } else {
                            self.config(value)
                        };
                        (self.text(&key), value)
                    })
                    .collect(),
            ),
            other => other,
        }
    }
}

fn displays() -> String {
    let monitors = muelle_shell::system::monitors();
    if monitors.is_empty() {
        return "- (unknown)\n".to_owned();
    }
    let mut lines = String::new();
    for (index, monitor) in monitors.iter().enumerate() {
        let rect = monitor.screen;
        lines.push_str(&format!(
            "- {}×{} at {:.0}%, position {},{}{}\n",
            rect.right - rect.left,
            rect.bottom - rect.top,
            monitor.scale * 100.0,
            rect.left,
            rect.top,
            if index == 0 { " (primary)" } else { "" },
        ));
    }
    lines
}

fn config_json(redactor: &Redactor) -> String {
    let path = muelle_config::default_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return "(no config.json yet: default settings)".to_owned();
        }
        Err(error) => return format!("(config.json could not be read: {:?})", error.kind()),
    };
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
        Ok(value) => serde_json::to_string_pretty(&redactor.config(value))
            .unwrap_or_else(|_| "(config.json could not be written out)".to_owned()),
        // Unreadable JSON is itself a clue; its contents could hold anything,
        // so only say where it broke.
        Err(error) => format!(
            "(config.json is not valid JSON: line {}, column {})",
            error.line(),
            error.column()
        ),
    }
}

/// How the lines of the log about a dock that froze or ended badly begin, and
/// the one that says which version started. They name actions of the dock and
/// programs, never windows, files or songs, as other lines may.
const HANG_LINES: [&str; 7] = [
    "inicio, versión",
    "la interfaz",
    "bloqueo:",
    "memoria:",
    "el dock terminó",
    "dispositivo gráfico perdido",
    "fallo gráfico repetido",
];
const KEPT_LINES: usize = 30;

/// The last lines of `log` about a freeze. None if it has only starts.
fn hangs(log: &str) -> Option<String> {
    // "2026-12-29 20:27:38.983 " comes before the text.
    let about = |line: &str| {
        let text = line.splitn(3, ' ').nth(2)?;
        HANG_LINES.iter().position(|start| text.starts_with(start))
    };
    let lines: Vec<&str> = log.lines().filter(|line| about(line).is_some()).collect();
    if !lines.iter().any(|line| about(line) != Some(0)) {
        return None;
    }
    Some(lines[lines.len().saturating_sub(KEPT_LINES)..].join("\n"))
}

/// The log is kept across restarts, in two files; the older one goes first.
fn read_log() -> String {
    let Some(folder) = std::env::var_os("LOCALAPPDATA") else {
        return String::new();
    };
    let folder = std::path::Path::new(&folder).join("Muelle");
    ["muelle.old.log", "muelle.log"]
        .iter()
        .filter_map(|name| std::fs::read(folder.join(name)).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .collect()
}

pub(crate) fn report(version: &str) -> String {
    let redactor = Redactor::from_environment();
    format!(
        "**Muelle:** {version}\n**Windows:** {windows}\n**Displays:**\n{displays}\n\
         <details><summary>config.json (location and user name removed)</summary>\n\n\
         ```json\n{config}\n```\n\n</details>\n{hangs}",
        windows = muelle_shell::system::windows_version(),
        displays = displays(),
        config = config_json(&redactor),
        hangs = hangs(&read_log()).map_or(String::new(), |lines| format!(
            "\n<details><summary>muelle.log: freezes</summary>\n\n\
             ```text\n{}\n```\n\n</details>\n",
            redactor.text(&lines)
        )),
    )
}

/// The settings in pasted text: the JSON block of a "Copy diagnostics"
/// report, or a whole config.json. Values the report removed are left out,
/// and `%USERPROFILE%` points at this computer's profile again.
pub(crate) fn settings_from(
    text: &str,
    profile: Option<&str>,
) -> Result<serde_json::Map<String, Value>, String> {
    let text = text.trim().trim_start_matches('\u{feff}');
    if text.is_empty() {
        return Err("empty".into());
    }
    let json = match text.find("```json") {
        Some(start) => {
            let body = &text[start + "```json".len()..];
            body.find("```").map_or(body, |end| &body[..end])
        }
        None => text,
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(json.trim()) else {
        return Err("invalid".into());
    };
    fn restore(value: Value, profile: Option<&str>) -> Value {
        match value {
            Value::String(text) => Value::String(match profile {
                Some(profile) => text.replace(PROFILE, profile),
                None => text,
            }),
            Value::Array(items) => {
                Value::Array(items.into_iter().map(|v| restore(v, profile)).collect())
            }
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(key, value)| {
                        // Such a key is an app, by the id the dock gives it.
                        let key = match profile {
                            Some(profile) if key.contains(PROFILE) => {
                                normalize_id(&key.replace(PROFILE, profile))
                            }
                            _ => key,
                        };
                        (key, restore(value, profile))
                    })
                    .collect(),
            ),
            other => other,
        }
    }
    Ok(map
        .into_iter()
        .filter(|(_, value)| value.as_str() != Some(REMOVED))
        .map(|(key, value)| (key, restore(value, profile)))
        .collect())
}

/// Applies pasted settings. Pinned apps, groups, folders and recents stay:
/// they are this computer's, and Settings never writes them. The current
/// file is copied to `config.json.before-import` first.
#[tauri::command]
pub async fn import_settings(text: String) -> Result<muelle_config::Config, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let profile = std::env::var("USERPROFILE").ok();
        let patch = settings_from(&text, profile.as_deref())?;
        let path = muelle_config::default_path();
        keep_previous(&path)?;
        let config = muelle_config::update_preferences(&path, patch).map_err(|error| {
            muelle_shell::log::line(&format!("importar ajustes: {error}"));
            "invalid".to_owned()
        })?;
        muelle_shell::dock_link::notify_config_changed();
        Ok(config)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// What a backup holds (issue #511): everything the user set up, pins,
/// groups and folders too. Left out is what belongs to this computer: recent
/// apps, the taskbar's pins and where it was located.
fn backup_of(
    config: &muelle_config::Config,
    profile: Option<String>,
) -> serde_json::Result<String> {
    const OWN: [&str; 4] = [
        "recent",
        "taskbarPins",
        "weatherLocation",
        "weatherAutoCity",
    ];
    let mut value = Redactor::new(profile, None).paths(serde_json::to_value(config)?);
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|key, _| !OWN.contains(&key.as_str()));
    }
    serde_json::to_string_pretty(&value)
}

/// The settings of a backup, its apps under the ids this computer gives them.
fn backup_from(
    text: &str,
    profile: Option<&str>,
) -> Result<serde_json::Map<String, Value>, String> {
    let mut fields = settings_from(text, profile)?;
    // Any other JSON file would be taken as a backup with nothing in it.
    if !fields.contains_key("version") || !fields.contains_key("iconSize") {
        return Err("invalid".into());
    }
    let normalize = |apps: &mut Value| {
        for app in apps.as_array_mut().into_iter().flatten() {
            if let Value::String(id) = app {
                *id = normalize_id(id);
            }
        }
    };
    if let Some(pinned) = fields.get_mut("pinned") {
        normalize(pinned);
    }
    if let Some(Value::Array(groups)) = fields.get_mut("groups") {
        groups
            .iter_mut()
            .filter_map(|group| group.get_mut("apps"))
            .for_each(normalize);
    }
    Ok(fields)
}

fn keep_previous(path: &std::path::Path) -> Result<(), String> {
    if path.exists() {
        std::fs::copy(path, path.with_extension("json.before-import"))
            .map_err(|_| "backup".to_owned())?;
    }
    Ok(())
}

fn owner_of(window: &tauri::WebviewWindow) -> isize {
    window
        .hwnd()
        .map(|hwnd| hwnd.0 as isize)
        .unwrap_or_default()
}

/// Saves the settings to a file the user chooses. `false` if they cancel.
/// `kind` names the file type in the language Settings shows.
#[tauri::command]
pub async fn save_backup(window: tauri::WebviewWindow, kind: String) -> Result<bool, String> {
    let owner = owner_of(&window);
    tauri::async_runtime::spawn_blocking(move || {
        let config = muelle_config::load(&muelle_config::default_path())
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        let text = backup_of(&config, std::env::var("USERPROFILE").ok())
            .map_err(|error| error.to_string())?;
        let Some(file) = muelle_shell::folder::save_backup(owner, "Muelle.json", &kind) else {
            return Ok(false);
        };
        std::fs::write(file, text).map_err(|error| error.to_string())?;
        Ok(true)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Restores a file from [`save_backup`]. `None` if the user cancels. The
/// current settings are copied to `config.json.before-import` first.
#[tauri::command]
pub async fn restore_backup(
    window: tauri::WebviewWindow,
    kind: String,
) -> Result<Option<muelle_config::Config>, String> {
    let owner = owner_of(&window);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(file) = muelle_shell::folder::pick_backup(owner, &kind) else {
            return Ok(None);
        };
        let text = std::fs::read(file).map_err(|error| error.to_string())?;
        let text = String::from_utf8(text).map_err(|_| "invalid".to_owned())?;
        let backup = backup_from(&text, std::env::var("USERPROFILE").ok().as_deref())?;
        let path = muelle_config::default_path();
        keep_previous(&path)?;
        let config = muelle_config::restore_backup(&path, backup).map_err(|error| {
            muelle_shell::log::line(&format!("restaurar ajustes: {error}"));
            "invalid".to_owned()
        })?;
        muelle_shell::dock_link::notify_config_restored();
        Ok(Some(config))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// The report as text, for the front end to put on the clipboard.
#[tauri::command]
pub async fn diagnostics(app: tauri::AppHandle) -> Result<String, String> {
    let version = app.package_info().version.to_string();
    tauri::async_runtime::spawn_blocking(move || report(&version))
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn redactor() -> Redactor {
        Redactor::new(
            Some(r"C:\Users\Brandon".to_owned()),
            Some("Brandon".to_owned()),
        )
    }

    #[test]
    fn a_report_brings_the_freezes_of_the_log_and_nothing_else() {
        let started = "2026-12-29 08:00:00.000 inicio, versión 0.1.56\n";
        let other = "2026-12-29 08:01:00.000 carátula: C:/Music/song.mp3\n";
        assert_eq!(hangs(&format!("{started}{other}")), None);
        let frozen = "2026-12-29 09:00:00.000 bloqueo: la interfaz estaba en «x»";
        assert_eq!(
            hangs(&format!("{started}{other}{frozen}\ncut")),
            Some(format!("{started}{frozen}"))
        );
        let many = format!("{started}{}", format!("{frozen}\n").repeat(100));
        assert_eq!(hangs(&many).map(|kept| kept.lines().count()), Some(30));
    }

    #[test]
    fn a_backup_brings_the_dock_to_another_computer() {
        let config = muelle_config::Config {
            pinned: vec![
                r"c:\users\ana\app.exe".into(),
                "shell:AppsFolder\\X!App".into(),
                "muelle:group:1".into(),
            ],
            groups: vec![muelle_config::DockGroup {
                id: "muelle:group:1".into(),
                apps: vec![r"c:\users\ana\two.exe".into()],
            }],
            recent: vec!["recent.exe".into()],
            shortcuts_folder: Some(r"C:\Users\Ana\Tools".into()),
            icon_size: 60,
            ..Default::default()
        };
        let text = backup_of(&config, Some(r"C:\Users\Ana".into())).unwrap_or_default();
        assert!(!text.to_lowercase().contains("ana") && !text.contains("recent.exe"));
        let fields = backup_from(&text, Some(r"D:\Users\Luz")).unwrap_or_default();
        assert_eq!(
            fields["pinned"],
            json!([
                r"d:\users\luz\app.exe",
                "shell:AppsFolder\\X!App",
                "muelle:group:1"
            ])
        );
        assert_eq!(
            fields["groups"][0]["apps"],
            json!([r"d:\users\luz\two.exe"])
        );
        assert_eq!(fields["shortcutsFolder"], json!(r"D:\Users\Luz\Tools"));
        assert_eq!(fields["iconSize"], json!(60));
        for other in ["{}", r#"{"name":"package"}"#, "no"] {
            assert!(backup_from(other, None).is_err());
        }
    }

    #[test]
    fn location_values_are_replaced_and_paths_lose_the_user_name() {
        let config = json!({
            "pinned": [r"c:\users\brandon\appdata\local\discord\app-1.0\discord.exe",
                       r"D:\Games\Brandon\game.exe"],
            "iconTileColors": { r"c:\users\brandon\app.exe": "#ffffff" },
            "weatherLocation": { "latitudeE2": 4071, "longitudeE2": -7401 },
            "weatherAutoCity": { "label": "New York" },
            "weatherCity": null,
            "menuBarMusicFolder": "C:/Users/Brandon/Music",
            "iconSize": 48,
        });
        let clean = redactor().config(config);
        assert_eq!(clean["weatherLocation"], json!("<removed>"));
        assert_eq!(clean["weatherAutoCity"], json!("<removed>"));
        assert_eq!(clean["weatherCity"], Value::Null);
        assert_eq!(
            clean["pinned"],
            json!([
                r"%USERPROFILE%\appdata\local\discord\app-1.0\discord.exe",
                r"D:\Games\USER\game.exe"
            ])
        );
        assert_eq!(
            clean["iconTileColors"],
            json!({ r"%USERPROFILE%\app.exe": "#ffffff" })
        );
        assert_eq!(clean["menuBarMusicFolder"], json!("%USERPROFILE%/Music"));
        assert_eq!(clean["iconSize"], json!(48));
        let text = clean.to_string().to_lowercase();
        assert!(!text.contains("brandon") && !text.contains("4071") && !text.contains("new york"));
    }

    #[test]
    #[ignore = "reads this machine's settings and displays"]
    fn the_live_report_names_no_user_and_no_location() {
        let report = report("test");
        println!("{report}");
        if let Ok(user) = std::env::var("USERNAME") {
            assert!(!report.to_lowercase().contains(&user.to_lowercase()));
        }
        assert!(report.contains("**Windows:** Windows ") && report.contains("(primary)"));
    }

    #[test]
    fn a_pasted_report_imports_its_settings_without_the_removed_values() -> Result<(), String> {
        let report = "**Muelle:** 0.1.38\n<details><summary>config.json</summary>\n\n```json\n\
            {\"iconSize\": 64, \"weatherLocation\": \"<removed>\", \
             \"menuBarMusicFolder\": \"%USERPROFILE%\\\\Music\"}\n```\n\n</details>\n";
        let settings = settings_from(report, Some(r"C:\Users\Ana"))?;
        assert_eq!(settings.get("iconSize"), Some(&json!(64)));
        assert!(!settings.contains_key("weatherLocation"));
        assert_eq!(
            settings.get("menuBarMusicFolder"),
            Some(&json!(r"C:\Users\Ana\Music"))
        );
        Ok(())
    }

    #[test]
    fn a_plain_config_imports_and_anything_else_is_refused() -> Result<(), String> {
        let settings = settings_from("\u{feff}{\"dockPosition\": \"left\"}", None)?;
        assert_eq!(settings.get("dockPosition"), Some(&json!("left")));
        assert_eq!(settings_from("  ", None), Err("empty".to_owned()));
        assert_eq!(settings_from("not json", None), Err("invalid".to_owned()));
        assert_eq!(settings_from("[1, 2]", None), Err("invalid".to_owned()));
        Ok(())
    }

    #[test]
    fn a_short_user_name_is_left_alone() {
        let redactor = Redactor::new(None, Some("al".to_owned()));
        assert_eq!(
            redactor.text(r"C:\Program Files\Calendar"),
            r"C:\Program Files\Calendar"
        );
    }

    #[test]
    fn replacement_ignores_case_and_keeps_the_rest() {
        assert_eq!(replace_ignoring_case("aXbxc", "x", "-"), "a-b-c");
        assert_eq!(replace_ignoring_case("abc", "", "-"), "abc");
    }
}
