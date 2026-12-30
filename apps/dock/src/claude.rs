//! Claude Code notices. Claude Code runs `muelle --claude-hook`, which leaves
//! small files for the menu bar. It never answers anything: permissions and
//! questions are answered in Claude Code's own window.

use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, WPARAM},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        UI::WindowsAndMessaging::{
            EnumWindows, FindWindowW, GetForegroundWindow, GetWindowThreadProcessId,
            IsWindowVisible, PostMessageW, WM_APP,
        },
    },
    core::{BOOL, PCWSTR},
};

mod sound;

pub use sound::Chime;

/// Tells the dock that the notices changed.
pub const CHANGED: u32 = WM_APP + 40;
/// The command line that makes Muelle act as Claude Code's hook.
pub const FLAG: &str = "--claude-hook";
/// Used by the uninstaller: takes the hooks out of Claude Code's settings.
pub const REMOVE_FLAG: &str = "--remove-claude-hooks";
/// The command line that makes Muelle act as Antigravity's hook.
pub const ANTIGRAVITY_FLAG: &str = "--antigravity-hook";
/// Takes Muelle's hooks out of Antigravity's `~/.gemini/config/hooks.json`.
pub const ANTIGRAVITY_REMOVE_FLAG: &str = "--remove-antigravity-hooks";
const ANTIGRAVITY_HOOK_KEY: &str = "muelle-notices";

/// How long a request for the user stays.
const ASK_SHOWN: Duration = Duration::from_secs(10);
/// How long a finished notice stays.
const DONE_SHOWN: Duration = Duration::from_secs(4);
/// How long a notice waits for a full-screen app to leave.
const HELD: Duration = Duration::from_secs(10 * 60);
const INPUT_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    #[default]
    Claude,
    Antigravity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Permission,
    Question,
    Done,
    Error,
}

impl Kind {
    fn shown(self) -> Duration {
        match self {
            Self::Permission | Self::Question => ASK_SHOWN,
            Self::Done | Self::Error => DONE_SHOWN,
        }
    }
}

/// Where the notices can go now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outlet {
    Shown,
    /// Hidden for now: the newest notice waits.
    Hidden,
    /// Nowhere to show them: they are dropped.
    Nowhere,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    #[serde(default)]
    pub source: Source,
    pub key: String,
    pub session: String,
    pub kind: Kind,
    pub project: String,
    /// Tells apart the tool calls of a session.
    fingerprint: u64,
    /// The window Claude Code or Antigravity runs in, or zero.
    pub window: isize,
    created_ms: u64,
    expires_ms: u64,
    /// Waiting to be seen: its time on screen has not started.
    #[serde(default)]
    held: bool,
}

fn directory() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Muelle\\claude"))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn ask_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("ask-{key}.json"))
}

/// Readers never see a half-written file.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, path)
}

fn read_notices(dir: &Path) -> Vec<Notice> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("ask-") && name.ends_with(".json")
        })
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str(&text).ok())
        .collect()
}

fn remove(dir: &Path, key: &str) {
    let _ = std::fs::remove_file(ask_path(dir, key));
}

fn write(dir: &Path, notice: &Notice) -> bool {
    serde_json::to_string(notice)
        .is_ok_and(|text| write_atomic(&ask_path(dir, &notice.key), &text).is_ok())
}

/// The notice to show: the newest. Expired ones are dropped.
fn pick(dir: &Path, now: u64) -> Option<Notice> {
    let (expired, live): (Vec<_>, Vec<_>) = read_notices(dir)
        .into_iter()
        .partition(|notice| notice.expires_ms <= now);
    for notice in expired {
        remove(dir, &notice.key);
    }
    live.into_iter().max_by_key(|notice| notice.created_ms)
}

/// The notice to show now. With nowhere to show it, or with Claude Code
/// already in front, there is nothing to say and they are dropped.
pub fn next(outlet: Outlet) -> Option<Notice> {
    let dir = directory()?;
    choose(&dir, now_ms(), outlet, in_front)
}

fn choose(
    dir: &Path,
    now: u64,
    outlet: Outlet,
    in_front: impl Fn(&Notice) -> bool,
) -> Option<Notice> {
    while let Some(mut notice) = pick(dir, now) {
        if outlet == Outlet::Nowhere || in_front(&notice) {
            remove(dir, &notice.key);
            continue;
        }
        if outlet == Outlet::Hidden {
            hold(dir, notice);
            return None;
        }
        if notice.held {
            notice.held = false;
            notice.expires_ms = now + notice.kind.shown().as_millis() as u64;
            write(dir, &notice);
        }
        return Some(notice);
    }
    None
}

/// Keeps a notice until there is a bar to show it on, instead of older ones.
fn hold(dir: &Path, mut notice: Notice) {
    for older in read_notices(dir) {
        if older.key != notice.key {
            remove(dir, &older.key);
        }
    }
    if !notice.held {
        notice.held = true;
        notice.expires_ms = notice.created_ms + HELD.as_millis() as u64;
        write(dir, &notice);
    }
}

/// Has the dock look at the notices again, once it is done with this event.
pub fn recheck() {
    if let Some(dock) = dock_window() {
        notify(dock);
    }
}

/// Brings the window Claude Code runs in to the front, and closes the notice.
pub fn open(notice: &Notice) {
    if notice.window != 0 {
        muelle_shell::launcher::activate(&[notice.window]);
    }
    dismiss(notice);
}

/// Closes a notice.
pub fn dismiss(notice: &Notice) {
    if let Some(dir) = directory() {
        remove(&dir, &notice.key);
    }
}

/// Whether the user is already in the application where Claude Code runs.
pub fn in_front(notice: &Notice) -> bool {
    let process = |window: HWND| {
        let mut process = 0;
        // SAFETY: A stale or null handle only leaves `process` at zero.
        unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
        process
    };
    // SAFETY: Takes no arguments and only returns a handle.
    let front = process(unsafe { GetForegroundWindow() });
    notice.window != 0 && front != 0 && front == process(HWND(notice.window as *mut _))
}

// ---- The hook: a short-lived process started by Claude Code ----

/// `muelle --claude-hook`. It never fails the hook.
pub fn hook_main() {
    let mut input = Vec::new();
    if std::io::stdin()
        .take(INPUT_LIMIT)
        .read_to_end(&mut input)
        .is_err()
    {
        return;
    }
    let text = String::from_utf8_lossy(&input);
    let Ok(event) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else {
        return;
    };
    if !enabled() {
        return;
    }
    handle(&event);
}

/// `muelle --antigravity-hook`. Always emits `{}` on stdout to satisfy
/// Antigravity's strict protojson hook contract and never fails the hook.
pub fn antigravity_hook_main() {
    let mut input = Vec::new();
    if std::io::stdin()
        .take(INPUT_LIMIT)
        .read_to_end(&mut input)
        .is_ok()
    {
        let text = String::from_utf8_lossy(&input);
        if let Ok(event) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
            && antigravity_enabled()
        {
            handle_antigravity(&event);
        }
    }
    println!("{{}}");
}

fn antigravity_enabled() -> bool {
    matches!(
        muelle_config::load(&muelle_config::default_path()),
        Ok(Some(config)) if config.menu_bar && config.menu_bar_island_antigravity_notices
    )
}

fn antigravity_cwd(event: &Value) -> &str {
    let cwd = field(event, "cwd");
    if !cwd.is_empty() {
        return cwd;
    }
    event
        .get("workspacePaths")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn handle_antigravity(event: &Value) {
    let session = safe(field(event, "conversationId"));
    let Some(dir) = directory() else {
        return;
    };
    if session.is_empty() {
        return;
    }
    let session_key = format!("ag-{session}");
    match field(event, "hookEventName") {
        "PreToolUse" => {
            let key = format!("{session_key}-{}", std::process::id());
            show_with_source(
                &dir,
                event,
                Source::Antigravity,
                antigravity_cwd(event),
                key,
                session_key,
                Kind::Question,
                ASK_SHOWN,
            );
        }
        "Stop" => {
            clear(&dir, &session_key, |_| true);
            match field(event, "terminationReason") {
                "USER_CANCELED" => {
                    if let Some(dock) = dock_window() {
                        notify(dock);
                    }
                }
                "ERROR" => {
                    let key = format!("{session_key}-err");
                    show_with_source(
                        &dir,
                        event,
                        Source::Antigravity,
                        antigravity_cwd(event),
                        key,
                        session_key,
                        Kind::Error,
                        ASK_SHOWN,
                    );
                }
                _ => {
                    let key = format!("{session_key}-done");
                    show_with_source(
                        &dir,
                        event,
                        Source::Antigravity,
                        antigravity_cwd(event),
                        key,
                        session_key,
                        Kind::Done,
                        DONE_SHOWN,
                    );
                }
            }
        }
        "PostToolUse" => {
            if clear(&dir, &session_key, |_| true)
                && let Some(dock) = dock_window()
            {
                notify(dock);
            }
        }
        _ => {}
    }
}

fn enabled() -> bool {
    matches!(
        muelle_config::load(&muelle_config::default_path()),
        Ok(Some(config)) if config.claude_notices()
    )
}

fn field<'a>(event: &'a Value, name: &str) -> &'a str {
    event.get(name).and_then(Value::as_str).unwrap_or_default()
}

/// Only these characters become part of a file name.
fn safe(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(64)
        .collect()
}

fn project(cwd: &str) -> String {
    cwd.trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn fingerprint(event: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    field(event, "tool_name").hash(&mut hasher);
    event
        .get("tool_input")
        .map(Value::to_string)
        .hash(&mut hasher);
    hasher.finish()
}

fn handle(event: &Value) {
    let session = safe(field(event, "session_id"));
    let Some(dir) = directory() else {
        return;
    };
    if session.is_empty() {
        return;
    }
    let name = field(event, "hook_event_name");
    match name {
        "PermissionRequest" => {
            // Questions and plans also arrive as permission requests.
            let kind = match field(event, "tool_name") {
                "AskUserQuestion" | "ExitPlanMode" => Kind::Question,
                _ => Kind::Permission,
            };
            let key = format!("{session}-{}", std::process::id());
            show(&dir, event, key, session, kind);
        }
        "Stop" => {
            clear(&dir, &session, |_| true);
            let key = format!("{session}-done");
            show(&dir, event, key, session, Kind::Done);
        }
        // The user answered in Claude Code's own window, or moved on.
        "PostToolUse" | "UserPromptSubmit" => {
            let ran = (name == "PostToolUse").then(|| fingerprint(event));
            if clear(&dir, &session, |notice| {
                ran.is_none_or(|ran| notice.kind == Kind::Done || notice.fingerprint == ran)
            }) && let Some(dock) = dock_window()
            {
                notify(dock);
            }
        }
        _ => {}
    }
}

/// Drops this session's notices that match; whether there were any.
fn clear(dir: &Path, session: &str, matches: impl Fn(&Notice) -> bool) -> bool {
    let mut any = false;
    for notice in read_notices(dir) {
        if notice.session == session && matches(&notice) {
            remove(dir, &notice.key);
            any = true;
        }
    }
    any
}

fn show(dir: &Path, event: &Value, key: String, session: String, kind: Kind) {
    show_with_source(
        dir,
        event,
        Source::Claude,
        field(event, "cwd"),
        key,
        session,
        kind,
        kind.shown(),
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "Internal helper sharing notice creation between Claude and Antigravity hooks"
)]
fn show_with_source(
    dir: &Path,
    event: &Value,
    source: Source,
    cwd: &str,
    key: String,
    session: String,
    kind: Kind,
    _shown: Duration,
) {
    let Some(dock) = dock_window() else {
        return;
    };
    let now = now_ms();
    let window = {
        let ancestor = host_window();
        if ancestor != 0 || source == Source::Claude {
            ancestor
        } else {
            antigravity_window()
        }
    };
    let notice = Notice {
        source,
        key,
        session,
        kind,
        project: project(cwd),
        fingerprint: fingerprint(event),
        window,
        created_ms: now,
        expires_ms: now + kind.shown().as_millis() as u64,
        held: false,
    };
    if write(dir, &notice) {
        notify(dock);
    }
}

fn antigravity_window() -> isize {
    let mut windows: Vec<(u32, isize)> = Vec::new();
    // SAFETY: The vector outlives the synchronous enumeration.
    unsafe {
        let _ = EnumWindows(
            Some(titled_windows),
            LPARAM(&mut windows as *mut _ as isize),
        );
    }
    let processes = processes();
    windows
        .into_iter()
        .find(|(pid, _)| {
            processes
                .get(pid)
                .is_some_and(|(_, name)| name == "antigravity.exe")
        })
        .map_or(0, |(_, hwnd)| hwnd)
}

fn dock_window() -> Option<HWND> {
    // SAFETY: A static class name; the handle is only used to post messages.
    unsafe { FindWindowW(muelle_shell::dock_link::DOCK_WINDOW_CLASS, PCWSTR::null()).ok() }
}

fn notify(dock: HWND) {
    // SAFETY: Posting a message without data to another window.
    unsafe {
        let _ = PostMessageW(Some(dock), CHANGED, WPARAM(0), LPARAM(0));
    }
}

/// Every process with its parent and executable name.
fn processes() -> HashMap<u32, (u32, String)> {
    let mut processes = HashMap::new();
    // SAFETY: The snapshot handle is closed below; the entry carries its size.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return processes;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_lowercase();
            processes.insert(entry.th32ProcessID, (entry.th32ParentProcessID, name));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    processes
}

unsafe extern "system" fn titled_windows(window: HWND, found: LPARAM) -> BOOL {
    // SAFETY: `found` is the vector `host_window` passes for this enumeration.
    unsafe {
        let found = &mut *(found.0 as *mut Vec<(u32, isize)>);
        if IsWindowVisible(window).as_bool() && muelle_shell::tracker::has_title(window) {
            let mut process = 0;
            GetWindowThreadProcessId(window, Some(&mut process));
            found.push((process, window.0 as isize));
        }
    }
    BOOL(1)
}

/// The window of the closest ancestor that has one: the terminal, editor or
/// app Claude Code runs in.
fn host_window() -> isize {
    let mut windows: Vec<(u32, isize)> = Vec::new();
    // SAFETY: The vector outlives the synchronous enumeration.
    unsafe {
        let _ = EnumWindows(
            Some(titled_windows),
            LPARAM(&mut windows as *mut _ as isize),
        );
    }
    let processes = processes();
    let mut process = std::process::id();
    for _ in 0..10 {
        let Some((parent, _)) = processes.get(&process) else {
            break;
        };
        process = *parent;
        // Its windows are folders, not where Claude Code runs.
        if processes
            .get(&process)
            .is_none_or(|(_, name)| name == "explorer.exe")
        {
            break;
        }
        if let Some((_, window)) = windows.iter().find(|(owner, _)| *owner == process) {
            return *window;
        }
    }
    0
}

// ---- Claude Code's settings ----

/// The hooks the notices need: event and its time limit in seconds. Claude
/// Code waits for none of them.
const HOOKS: [(&str, u64); 4] = [
    ("PermissionRequest", 10),
    ("Stop", 10),
    ("PostToolUse", 10),
    ("UserPromptSubmit", 10),
];

/// Adds or removes Muelle's hooks in `~/.gemini/config/hooks.json`, off the UI
/// thread. Nothing happens without `~/.gemini/config`.
pub fn sync_antigravity_settings(enabled: bool) {
    let _ = std::thread::Builder::new()
        .name("muelle-ag-settings".into())
        .spawn(move || apply_antigravity_settings(enabled));
}

/// `muelle --remove-antigravity-hooks`.
pub fn remove_antigravity_settings() {
    apply_antigravity_settings(false);
    muelle_shell::log::flush();
}

fn apply_antigravity_settings(enabled: bool) {
    let Some(home) = std::env::var_os("USERPROFILE") else {
        return;
    };
    let folder = PathBuf::from(home).join(".gemini\\config");
    if !folder.is_dir() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe = exe.to_string_lossy().into_owned();
    match edit_antigravity_file(&folder.join("hooks.json"), enabled.then_some(&exe)) {
        Ok(true) => muelle_shell::log::line(if enabled {
            "avisos de Antigravity: activados en hooks.json"
        } else {
            "avisos de Antigravity: quitados de hooks.json"
        }),
        Ok(false) => {}
        Err(error) => muelle_shell::log::line(&format!("avisos de Antigravity: {error}")),
    }
}

fn edit_antigravity_file(path: &Path, exe: Option<&String>) -> Result<bool, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(error) => return Err(error.to_string()),
    };
    let mut root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|error| format!("hooks.json no es JSON válido: {error}"))?;
    let Some(object) = root.as_object_mut() else {
        return Err("hooks.json no es un objeto".into());
    };
    let before = object.clone();
    if let Some(exe) = exe {
        let cmd = format!("\"{exe}\" {ANTIGRAVITY_FLAG}");
        let handler = json!({ "type": "command", "command": cmd, "timeout": 5 });
        object.insert(
            ANTIGRAVITY_HOOK_KEY.to_owned(),
            json!({
                "Stop": [handler],
                "PreToolUse": [{ "matcher": "ask_question", "hooks": [handler] }],
                "PostToolUse": [{ "matcher": "ask_question", "hooks": [handler] }]
            }),
        );
    } else {
        object.remove(ANTIGRAVITY_HOOK_KEY);
    }
    if *object == before {
        return Ok(false);
    }
    let backup = path.with_extension("json.bak-muelle");
    if path.exists() && !backup.exists() {
        std::fs::copy(path, backup).map_err(|error| error.to_string())?;
    }
    let mut text = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())?;
    text.push('\n');
    write_atomic(path, &text).map_err(|error| error.to_string())?;
    Ok(true)
}

/// Adds or removes Muelle's hooks in `~/.claude/settings.json`, off the UI
/// thread. Nothing happens without Claude Code.
pub fn sync_settings(enabled: bool) {
    let _ = std::thread::Builder::new()
        .name("muelle-claude-settings".into())
        .spawn(move || apply_settings(enabled));
}

/// `muelle --remove-claude-hooks`: nothing stays pointing at a deleted file.
pub fn remove_settings() {
    apply_settings(false);
    muelle_shell::log::flush();
}

fn apply_settings(enabled: bool) {
    let Some(home) = std::env::var_os("USERPROFILE") else {
        return;
    };
    let folder = PathBuf::from(home).join(".claude");
    if !folder.is_dir() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe = exe.to_string_lossy().into_owned();
    match edit_file(&folder.join("settings.json"), enabled.then_some(&exe)) {
        Ok(true) => muelle_shell::log::line(if enabled {
            "avisos de Claude Code: activados en su configuración"
        } else {
            "avisos de Claude Code: quitados de su configuración"
        }),
        Ok(false) => {}
        Err(error) => muelle_shell::log::line(&format!("avisos de Claude Code: {error}")),
    }
}

/// Whether the file changed. A file that is not a JSON object is left alone,
/// and the first change keeps a copy of it.
fn edit_file(path: &Path, exe: Option<&String>) -> Result<bool, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(error) => return Err(error.to_string()),
    };
    let mut root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|error| format!("settings.json no es JSON válido: {error}"))?;
    let Some(object) = root.as_object_mut() else {
        return Err("settings.json no es un objeto".into());
    };
    let before = object.clone();
    edit(object, exe.map(String::as_str))?;
    if *object == before {
        return Ok(false);
    }
    let backup = path.with_extension("json.bak-muelle");
    if path.exists() && !backup.exists() {
        std::fs::copy(path, backup).map_err(|error| error.to_string())?;
    }
    let mut text = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())?;
    text.push('\n');
    write_atomic(path, &text).map_err(|error| error.to_string())?;
    Ok(true)
}

fn ours(hook: &Value) -> bool {
    hook.get("args")
        .and_then(Value::as_array)
        .is_some_and(|args| args.iter().any(|arg| arg.as_str() == Some(FLAG)))
}

/// Takes Muelle's hooks out and, with an executable, puts them back after
/// everyone else's.
fn edit(root: &mut Map<String, Value>, exe: Option<&str>) -> Result<(), String> {
    if let Some(hooks) = root.get_mut("hooks") {
        let events = hooks.as_object_mut().ok_or("\"hooks\" no es un objeto")?;
        let mut emptied = Vec::new();
        for (event, groups) in events.iter_mut() {
            let Some(groups) = groups.as_array_mut() else {
                continue;
            };
            let mut removed = false;
            groups.retain_mut(|group| {
                let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                    return true;
                };
                let count = list.len();
                list.retain(|hook| !ours(hook));
                removed |= list.len() != count;
                count == 0 || !list.is_empty()
            });
            if removed && groups.is_empty() {
                emptied.push(event.clone());
            }
        }
        for event in &emptied {
            events.shift_remove(event);
        }
        if !emptied.is_empty() && events.is_empty() {
            root.shift_remove("hooks");
        }
    }
    let Some(exe) = exe else {
        return Ok(());
    };
    let events = root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or("\"hooks\" no es un objeto")?;
    for (event, timeout) in HOOKS {
        let hook = json!({
            "type": "command",
            "command": exe,
            "args": [FLAG],
            "timeout": timeout,
            "async": true,
        });
        events
            .entry(event)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| format!("hooks.{event} no es una lista"))?
            .push(json!({ "hooks": [hook] }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result};

    fn temporary(name: &str) -> Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("muelle-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    pub(super) fn notice(key: &str, kind: Kind, created_ms: u64, expires_ms: u64) -> Notice {
        Notice {
            source: Source::Claude,
            key: key.into(),
            session: key.into(),
            kind,
            project: String::new(),
            fingerprint: 0,
            window: 0,
            created_ms,
            expires_ms,
            held: false,
        }
    }

    #[test]
    fn a_notice_behind_a_full_screen_app_gets_its_whole_time_afterwards() -> Result<()> {
        let dir = temporary("claude-held")?;
        let away = |_: &Notice| false;
        assert!(write(&dir, &notice("old", Kind::Permission, 0, 10_000)));
        assert!(write(&dir, &notice("done", Kind::Done, 1_000, 5_000)));
        assert_eq!(choose(&dir, 1_100, Outlet::Hidden, away), None);
        assert!(!ask_path(&dir, "old").exists(), "only the newest waits");

        // Long after its four seconds, the bar comes back.
        let shown = choose(&dir, 60_000, Outlet::Shown, away).context("sin aviso")?;
        assert_eq!((shown.key.as_str(), shown.expires_ms), ("done", 64_000));
        // Looking again neither changes it nor gives it more time.
        assert_eq!(choose(&dir, 63_999, Outlet::Shown, away), Some(shown));
        assert_eq!(choose(&dir, 64_000, Outlet::Shown, away), None);
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn a_held_notice_is_dropped_when_answered_old_or_turned_off() -> Result<()> {
        let dir = temporary("claude-held-drop")?;
        let away = |_: &Notice| false;
        let limit = HELD.as_millis() as u64;
        let hold_one = || {
            assert!(write(&dir, &notice("ask", Kind::Permission, 0, 10_000)));
            assert_eq!(choose(&dir, 1, Outlet::Hidden, away), None);
            assert!(ask_path(&dir, "ask").exists());
        };
        hold_one();
        assert!(clear(&dir, "ask", |_| true), "answered in Claude Code");
        assert_eq!(choose(&dir, 2, Outlet::Shown, away), None);
        hold_one();
        assert_eq!(choose(&dir, limit, Outlet::Shown, away), None);
        hold_one();
        assert_eq!(choose(&dir, 2, Outlet::Nowhere, away), None);
        assert!(!ask_path(&dir, "ask").exists(), "turned off");
        hold_one();
        assert_eq!(choose(&dir, 2, Outlet::Shown, |_| true), None);
        assert!(!ask_path(&dir, "ask").exists(), "already in front");
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn the_newest_notice_wins_and_expired_ones_are_dropped() -> Result<()> {
        let dir = temporary("claude-pick")?;
        for notice in [
            notice("done", Kind::Done, 30, 100),
            notice("late", Kind::Permission, 20, 100),
            notice("early", Kind::Permission, 10, 100),
            notice("old", Kind::Permission, 1, 50),
        ] {
            let text = serde_json::to_string(&notice)?;
            write_atomic(&ask_path(&dir, &notice.key), &text)?;
        }
        assert_eq!(pick(&dir, 60).context("sin aviso")?.key, "done");
        assert!(!ask_path(&dir, "old").exists());
        assert_eq!(pick(&dir, 100), None);
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn the_hooks_are_added_once_and_removed_without_touching_the_rest() -> Result<()> {
        let dir = temporary("claude-settings")?;
        let path = dir.join("settings.json");
        let original = "{\n  \"model\": \"opus\",\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"mine.exe\"\n          }\n        ]\n      }\n    ]\n  },\n  \"env\": {}\n}\n";
        std::fs::write(&path, original)?;
        let exe = "C:\\Muelle\\muelle.exe".to_owned();
        assert!(edit_file(&path, Some(&exe)).map_err(anyhow::Error::msg)?);
        assert!(!edit_file(&path, Some(&exe)).map_err(anyhow::Error::msg)?);
        let added: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        assert_eq!(
            added["hooks"]["Stop"]
                .as_array()
                .context("sin lista")?
                .len(),
            2
        );
        assert_eq!(
            added["hooks"]["PermissionRequest"][0]["hooks"][0]["args"][0],
            FLAG
        );
        assert!(edit_file(&path, None).map_err(anyhow::Error::msg)?);
        assert_eq!(std::fs::read_to_string(&path)?, original);
        // Without Muelle's hooks there is nothing to rewrite.
        assert!(!edit_file(&path, None).map_err(anyhow::Error::msg)?);
        std::fs::write(&path, "not json")?;
        assert!(edit_file(&path, Some(&exe)).is_err());
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }

    #[test]
    fn antigravity_hooks_add_idempotently_and_remove_cleanly() -> Result<()> {
        let dir = temporary("antigravity-hooks")?;
        let path = dir.join("hooks.json");
        let original = "{\n  \"other\": {\n    \"enabled\": true\n  }\n}\n";
        std::fs::write(&path, original)?;
        let exe = "C:\\Muelle\\muelle.exe".to_owned();
        assert!(edit_antigravity_file(&path, Some(&exe)).map_err(anyhow::Error::msg)?);
        assert!(!edit_antigravity_file(&path, Some(&exe)).map_err(anyhow::Error::msg)?);
        let added: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        assert_eq!(added["other"]["enabled"], true);
        assert_eq!(added[ANTIGRAVITY_HOOK_KEY]["Stop"][0]["type"], "command");
        assert!(
            added[ANTIGRAVITY_HOOK_KEY]["PreToolUse"][0]["matcher"]
                .as_str()
                .is_some_and(|m| m == "ask_question")
        );
        assert!(edit_antigravity_file(&path, None).map_err(anyhow::Error::msg)?);
        assert_eq!(std::fs::read_to_string(&path)?, original);
        assert!(!edit_antigravity_file(&path, None).map_err(anyhow::Error::msg)?);
        let _ = std::fs::remove_dir_all(dir);
        Ok(())
    }
}
