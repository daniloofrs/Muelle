//! Read-only Windows toast notification watcher (`wpndatabase.db`) and
//! native toast-banner suppressor (`ShellExperienceHost.exe`).

use std::{
    collections::{HashMap, VecDeque},
    ffi::{CString, c_char, c_int, c_void},
    io::Read,
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, MAX_PATH, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WPARAM},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
        },
        System::{
            Com::{
                CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize,
            },
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            SystemInformation::GetTickCount64,
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LWIN, VK_RWIN},
            WindowsAndMessaging::{
                GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect,
                GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SW_HIDE, ShowWindow,
                WS_EX_NOACTIVATE, WS_EX_TOPMOST,
            },
        },
    },
    core::{GUID, HRESULT, IUnknown, Interface, PCSTR, PCWSTR, PWSTR, w},
};

const WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED: u64 = 0x0D83_063E_A3BF_1C75;
const CLSID_QUIET_HOURS_SETTINGS: GUID = GUID::from_u128(0xF533_21FA_34F8_4B7F_B9A3_3618_77CB_94CF);
const IID_QUIET_HOURS_SETTINGS: GUID = GUID::from_u128(0x6BFF_4732_81EC_4FFB_AE67_B6C1_BC29_631F);
const SHELL_HOST_CACHE_TTL_MS: u64 = 30_000;
const CORE_WINDOW_CLASS_ASCII: &[u8] = b"Windows.UI.Core.CoreWindow";
const SHELL_HOST_SUFFIX_ASCII: &[u8] = b"\\shellexperiencehost.exe";

static SUPPRESS_PAUSE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static TOAST_SUPPRESSION_ENABLED: AtomicBool = AtomicBool::new(false);
static SHELL_HOST_CACHE_PID: AtomicU32 = AtomicU32::new(0);
static NON_SHELL_HOST_CACHE_PID: AtomicU32 = AtomicU32::new(0);
static SHELL_HOST_CACHE_AT_MS: AtomicU64 = AtomicU64::new(0);

const CHECK_EVERY: Duration = Duration::from_millis(750);
const MAX_HISTORY: usize = 60;
const FILETIME_UNIX_EPOCH_SECS: i64 = 11_644_473_600;
const MAX_AVATAR_BYTES: usize = 512 * 1024;
const AVATAR_TIMEOUT: Duration = Duration::from_secs(3);

/// A toast notification read from Windows' notification database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastNotification {
    pub id: i64,
    pub app_id: String,
    pub title: String,
    pub body: String,
    pub avatar_path: Option<String>,
    pub avatar_circle: bool,
    pub image_path: Option<String>,
    pub arrival_unix_secs: i64,
}

/// Structured fields parsed from a Windows toast XML payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedToast {
    pub title: String,
    pub body: String,
    pub avatar_path: Option<String>,
    pub avatar_circle: bool,
    pub image_path: Option<String>,
}

/// Converts a Windows FILETIME (100-ns ticks since 1601-01-01) to Unix seconds.
#[must_use]
pub fn filetime_to_unix_secs(filetime: i64) -> i64 {
    if filetime <= 0 {
        return 0;
    }
    (filetime / 10_000_000).saturating_sub(FILETIME_UNIX_EPOCH_SECS)
}

/// Parses a Windows toast XML payload for `app_id`.
/// Returns `None` if both title and body are empty.
#[must_use]
pub fn parse_toast_payload(xml: &str, app_id: &str) -> Option<ParsedToast> {
    let mut texts = Vec::new();
    let mut rest = xml;
    while let Some(open) = rest.find("<text") {
        let after_tag = &rest[open..];
        let Some(gt) = after_tag.find('>') else {
            break;
        };
        if after_tag[..gt].ends_with('/') {
            rest = &after_tag[gt + 1..];
            continue;
        }
        let inner_start = &after_tag[gt + 1..];
        let Some(close) = inner_start.find("</text>") else {
            break;
        };
        let raw_text = &inner_start[..close];
        let cleaned = unescape_xml(raw_text).trim().to_owned();
        if !cleaned.is_empty() {
            texts.push(cleaned);
        }
        rest = &inner_start[close + "</text>".len()..];
    }

    if texts.is_empty() {
        return None;
    }

    let title = texts.remove(0);
    let body = texts.join(" · ");
    let (avatar_path, avatar_circle, image_path) = extract_toast_images(xml, app_id);
    Some(ParsedToast {
        title,
        body,
        avatar_path,
        avatar_circle,
        image_path,
    })
}

fn contains_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

fn is_chat_app(app_id: &str) -> bool {
    let bytes = app_id.as_bytes();
    [
        b"whatsapp".as_slice(),
        b"telegram",
        b"discord",
        b"signal",
        b"messenger",
        b"teams",
        b"slack",
        b"element",
        b"viber",
    ]
    .iter()
    .any(|needle| contains_ascii_ignore_case(bytes, needle))
}

fn extract_remote_avatar_url(xml: &str, app_id: &str) -> Option<(String, bool)> {
    if !is_chat_app(app_id) {
        return None;
    }
    let mut rest = xml;
    while let Some(open) = rest.find("<image") {
        let after_tag = &rest[open..];
        let Some(gt) = after_tag.find('>') else {
            break;
        };
        let tag = &after_tag[..gt];
        let placement = xml_attr(tag, "placement").unwrap_or("");
        if placement.eq_ignore_ascii_case("appLogoOverride")
            && let Some(src) = xml_attr(tag, "src")
        {
            let url = unescape_xml(src).trim().to_owned();
            if url.len() > 8 && url.as_bytes()[..8].eq_ignore_ascii_case(b"https://") {
                return Some((url, true));
            }
        }
        rest = &after_tag[gt + 1..];
    }
    None
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

struct AvatarCache {
    dir: Option<PathBuf>,
    client: Option<reqwest::blocking::Client>,
    resolved: HashMap<String, Option<String>>,
}

impl AvatarCache {
    fn new() -> Self {
        let dir = std::env::var_os("LOCALAPPDATA")
            .map(|local| PathBuf::from(local).join("Muelle").join("notif-avatars"));
        let client = reqwest::blocking::Client::builder()
            .timeout(AVATAR_TIMEOUT)
            .connect_timeout(AVATAR_TIMEOUT)
            .build()
            .ok();
        Self {
            dir,
            client,
            resolved: HashMap::new(),
        }
    }

    fn resolve(&mut self, url: &str) -> Option<String> {
        if let Some(cached) = self.resolved.get(url) {
            return cached.clone();
        }
        let result = self.fetch_or_load(url);
        if self.resolved.len() >= 256 {
            self.resolved.clear();
        }
        self.resolved.insert(url.to_owned(), result.clone());
        result
    }

    fn fetch_or_load(&self, url: &str) -> Option<String> {
        let dir = self.dir.as_ref()?;
        let hash = fnv1a_64(url.as_bytes());
        let file_path = dir.join(format!("{hash:016x}.img"));
        if file_path
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        {
            return Some(file_path.to_string_lossy().into_owned());
        }
        let client = self.client.as_ref()?;
        let response = client.get(url).send().ok()?;
        if !response.status().is_success() {
            return None;
        }
        let is_image = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("image/"));
        if !is_image {
            return None;
        }
        let mut bytes = Vec::new();
        response
            .take((MAX_AVATAR_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.is_empty() || bytes.len() > MAX_AVATAR_BYTES {
            return None;
        }
        std::fs::create_dir_all(dir).ok()?;
        let tmp_path = dir.join(format!("{hash:016x}.tmp"));
        std::fs::write(&tmp_path, &bytes).ok()?;
        if std::fs::rename(&tmp_path, &file_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            if !file_path.is_file() {
                return None;
            }
        }
        Some(file_path.to_string_lossy().into_owned())
    }
}

fn extract_toast_images(xml: &str, app_id: &str) -> (Option<String>, bool, Option<String>) {
    let mut avatar_path = None;
    let mut avatar_circle = false;
    let mut hero = None;
    let mut inline_fallback = None;
    let mut rest = xml;
    while let Some(open) = rest.find("<image") {
        let after_tag = &rest[open..];
        let Some(gt) = after_tag.find('>') else {
            break;
        };
        let tag = &after_tag[..gt];
        if let Some(src) = xml_attr(tag, "src") {
            let normalized = normalize_image_src(&unescape_xml(src), app_id);
            if !normalized.is_empty() {
                let placement = xml_attr(tag, "placement").unwrap_or("");
                if placement.eq_ignore_ascii_case("appLogoOverride") {
                    if avatar_path.is_none() {
                        let crop = xml_attr(tag, "hint-crop").unwrap_or("");
                        avatar_circle = crop.eq_ignore_ascii_case("circle") || is_chat_app(app_id);
                        avatar_path = Some(normalized);
                    }
                } else if placement.eq_ignore_ascii_case("hero") {
                    if hero.is_none() {
                        hero = Some(normalized);
                    }
                } else if inline_fallback.is_none() {
                    inline_fallback = Some(normalized);
                }
            }
        }
        rest = &after_tag[gt + 1..];
    }
    (avatar_path, avatar_circle, hero.or(inline_fallback))
}

fn xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let tag_bytes = tag.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0;
    while i + name_bytes.len() + 2 <= tag_bytes.len() {
        if let Some(rel) = tag[i..].find(name) {
            let start = i + rel;
            let after_name = start + name_bytes.len();
            let boundary_ok =
                start == 0 || matches!(tag_bytes[start - 1], b' ' | b'\t' | b'\r' | b'\n');
            if boundary_ok
                && tag_bytes.get(after_name) == Some(&b'=')
                && let Some(&quote @ (b'"' | b'\'')) = tag_bytes.get(after_name + 1)
            {
                let val_start = after_name + 2;
                let val = &tag[val_start..];
                return val.find(quote as char).map(|end| &val[..end]);
            }
            i = after_name.max(start + 1);
        } else {
            break;
        }
    }
    None
}

fn normalize_image_src(src: &str, app_id: &str) -> String {
    let trimmed = src.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ms-appdata:///") {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        return resolve_ms_appdata(trimmed, app_id, &local_app_data).unwrap_or_default();
    }
    let path = if let Some(stripped) = trimmed.strip_prefix("file:///") {
        percent_decode(stripped).replace('/', "\\")
    } else if let Some(stripped) = trimmed.strip_prefix("file://") {
        percent_decode(stripped).replace('/', "\\")
    } else {
        trimmed.to_owned()
    };
    let path_lower = path.to_ascii_lowercase();
    if path_lower.starts_with("http://")
        || path_lower.starts_with("https://")
        || path_lower.starts_with("ms-appx:")
        || path_lower.starts_with("ms-appdata:")
    {
        return String::new();
    }
    path
}

fn resolve_ms_appdata(src: &str, app_id: &str, local_app_data: &str) -> Option<String> {
    if local_app_data.is_empty() {
        return None;
    }
    let pfn = app_id.split('!').next()?;
    if pfn.is_empty()
        || !pfn.contains('_')
        || pfn.contains('/')
        || pfn.contains('\\')
        || pfn.contains("..")
    {
        return None;
    }
    // Strip case-insensitive "ms-appdata:///".
    let prefix_len = "ms-appdata:///".len();
    if src.len() <= prefix_len || !src.as_bytes()[..prefix_len].eq_ignore_ascii_case(b"ms-appdata:///")
    {
        return None;
    }
    let decoded = percent_decode(&src[prefix_len..]).replace('/', "\\");
    let trimmed = decoded.trim_start_matches('\\');
    let (bucket, rest) = trimmed.split_once('\\')?;
    let state_dir = match bucket.to_ascii_lowercase().as_str() {
        "local" => "LocalState",
        "roaming" => "RoamingState",
        "temp" => "TempState",
        "localcache" => "LocalCache",
        _ => return None,
    };
    if rest.is_empty() || rest.split('\\').any(|seg| seg == ".." || seg.is_empty()) {
        return None;
    }
    Some(format!(
        "{}\\Packages\\{pfn}\\{state_dir}\\{rest}",
        local_app_data.trim_end_matches('\\')
    ))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn unescape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

#[derive(Default)]
struct SharedState {
    history: Vec<ToastNotification>,
    pending_new: VecDeque<ToastNotification>,
    dnd: bool,
}

enum WatchCmd {
    Stop,
    SetDnd(bool),
}

/// Watches `wpndatabase.db` in read-only mode, tracks Windows Do Not Disturb
/// state, and notifies `window` with `message` whenever toast notifications or
/// DND state change.
pub struct NotificationWatch {
    shared: Arc<Mutex<SharedState>>,
    cmd: Option<mpsc::Sender<WatchCmd>>,
    thread: Option<JoinHandle<()>>,
}

impl NotificationWatch {
    /// Starts watching Windows toast notifications. Returns `None` if the
    /// database cannot be opened.
    #[must_use]
    pub fn start(window: HWND, message: u32) -> Option<Self> {
        let path = database_path()?;
        let shared = Arc::new(Mutex::new(SharedState::default()));
        let worker_shared = Arc::clone(&shared);
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ready, opened) = mpsc::channel();
        let window_raw = window.0 as isize;
        let thread = thread::Builder::new()
            .name("muelle-notifs".into())
            .spawn(move || {
                crate::power::set_thread_efficiency(true);
                let Some(database) = Database::open(&path) else {
                    let _ = ready.send(false);
                    return;
                };
                let mut avatars = AvatarCache::new();
                let Some(initial) = database.toasts(&mut avatars) else {
                    let _ = ready.send(false);
                    return;
                };
                let mut last_seen_id = initial.iter().map(|n| n.id).max().unwrap_or(0);
                let initial_dnd = query_windows_dnd().unwrap_or(false);
                {
                    let mut guard = worker_shared.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.history = initial;
                    guard.dnd = initial_dnd;
                }
                let _ = ready.send(true);
                // Post initial snapshot so the bell has history and DND state immediately.
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(window_raw as *mut _)),
                        message,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }

                let mut version = database.data_version();
                loop {
                    match cmd_rx.recv_timeout(CHECK_EVERY) {
                        Ok(WatchCmd::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                        Ok(WatchCmd::SetDnd(enabled)) => {
                            let _ = set_windows_dnd(enabled);
                            let confirmed = query_windows_dnd().unwrap_or(enabled);
                            {
                                let mut guard =
                                    worker_shared.lock().unwrap_or_else(PoisonError::into_inner);
                                guard.dnd = confirmed;
                            }
                            // SAFETY: Payload-free notification to the dock's UI window.
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(window_raw as *mut _)),
                                    message,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                            continue;
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                    }

                    let mut should_notify = false;
                    // DND changes arrive via event-driven `quiet::Watch` (`QUIET_CHANGED`),
                    // so this loop only checks SQLite's `data_version()`.

                    let now = database.data_version();
                    if now.is_some() && now != version {
                        version = now;
                        if let Some(read) = database.toasts(&mut avatars) {
                            let mut guard =
                                worker_shared.lock().unwrap_or_else(PoisonError::into_inner);
                            let mut max_id = last_seen_id;
                            let mut arrived = Vec::new();
                            for item in &read {
                                if item.id > last_seen_id {
                                    max_id = max_id.max(item.id);
                                    arrived.push(item.clone());
                                }
                            }
                            last_seen_id = max_id;
                            let changed = guard.history != read || !arrived.is_empty();
                            if changed {
                                guard.history = read;
                                // Queue oldest-first so banners stack newest-on-top naturally.
                                for item in arrived.into_iter().rev() {
                                    guard.pending_new.push_back(item);
                                }
                                should_notify = true;
                            }
                        }
                    }

                    if should_notify {
                        // SAFETY: Payload-free notification to the dock's UI window.
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(window_raw as *mut _)),
                                message,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                }
            })
            .ok()?;

        if opened.recv().unwrap_or(false) {
            Some(Self {
                shared,
                cmd: Some(cmd_tx),
                thread: Some(thread),
            })
        } else {
            let _ = thread.join();
            None
        }
    }

    /// Current toast history, newest first.
    #[must_use]
    pub fn snapshot(&self) -> Vec<ToastNotification> {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .history
            .clone()
    }

    /// Current Windows Do Not Disturb state.
    #[must_use]
    pub fn dnd(&self) -> bool {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dnd
    }

    /// Updates Windows Do Not Disturb state asynchronously via the watcher thread.
    pub fn set_dnd(&self, enabled: bool) {
        {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.dnd = enabled;
        }
        if let Some(cmd) = &self.cmd {
            let _ = cmd.send(WatchCmd::SetDnd(enabled));
        }
    }

    /// Drains newly arrived toasts since the last call, oldest first.
    #[must_use]
    pub fn drain_new(&self) -> Vec<ToastNotification> {
        let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        guard.pending_new.drain(..).collect()
    }
}

impl Drop for NotificationWatch {
    fn drop(&mut self) {
        if let Some(cmd) = self.cmd.take() {
            let _ = cmd.send(WatchCmd::Stop);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Temporarily pauses native toast suppression (e.g. when Muelle intentionally
/// opens Windows Notification Center or Quick Settings).
pub fn pause_toast_suppression(duration: Duration) {
    // SAFETY: `GetTickCount64` has no preconditions.
    let now = unsafe { GetTickCount64() };
    let until = now.saturating_add(duration.as_millis() as u64);
    SUPPRESS_PAUSE_UNTIL_MS.store(until, Ordering::Relaxed);
}

fn toast_suppression_paused() -> bool {
    let until = SUPPRESS_PAUSE_UNTIL_MS.load(Ordering::Relaxed);
    if until == 0 {
        return false;
    }
    // SAFETY: `GetTickCount64` has no preconditions.
    unsafe { GetTickCount64() < until }
}

/// Pure geometry/style filter distinguishing a Windows native toast banner from
/// interactive `ShellExperienceHost` flyouts (Notification Center / Quick Settings).
#[must_use]
pub fn is_toast_banner_window(
    rect: RECT,
    monitor: RECT,
    ex_style: u32,
    dpi: u32,
    is_foreground: bool,
) -> bool {
    if is_foreground {
        return false;
    }
    if (ex_style & (WS_EX_NOACTIVATE.0 | WS_EX_TOPMOST.0)) == 0 {
        return false;
    }
    let scale = (dpi as f32 / 96.0).max(0.5);
    let width_dip = (rect.right - rect.left) as f32 / scale;
    let height_dip = (rect.bottom - rect.top) as f32 / scale;
    let edge_margin = (48.0 * scale).round() as i32;
    let edge_anchored = (monitor.right - rect.right).abs() <= edge_margin
        || (rect.left - monitor.left).abs() <= edge_margin;
    (260.0..=520.0).contains(&width_dip) && height_dip >= 50.0 && edge_anchored
}

/// RAII guard enabling native Windows toast banner suppression
/// (`ShellExperienceHost.exe` non-foreground `Windows.UI.Core.CoreWindow`
/// banners) via the host's existing WinEvent hook (`suppress_toast_if_banner`),
/// avoiding duplicate global `SetWinEventHook` registrations on the UI thread.
pub struct ToastSuppressor;

impl ToastSuppressor {
    /// Enables toast suppression until the returned guard is dropped.
    #[must_use]
    pub fn start() -> Option<Self> {
        TOAST_SUPPRESSION_ENABLED.store(true, Ordering::Release);
        Some(Self)
    }
}

impl Drop for ToastSuppressor {
    fn drop(&mut self) {
        TOAST_SUPPRESSION_ENABLED.store(false, Ordering::Release);
    }
}

/// Hides `hwnd` when toast suppression is active and `hwnd` matches a native
/// Windows toast banner popup (`ShellExperienceHost.exe` non-foreground
/// `Windows.UI.Core.CoreWindow` anchored to a monitor edge).
///
/// Designed to run inline from an existing `OBJID_WINDOW` WinEvent callback:
/// performs zero heap allocations and caches the process check per PID.
pub fn suppress_toast_if_banner(hwnd: HWND) {
    if hwnd.0.is_null()
        || !TOAST_SUPPRESSION_ENABLED.load(Ordering::Acquire)
        || toast_suppression_paused()
    {
        return;
    }
    // SAFETY: Standard Win32 window and key-state inspection calls on a live HWND.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return;
        }
        let mut class_buf = [0u16; 32];
        let len = GetClassNameW(hwnd, &mut class_buf) as usize;
        if len != CORE_WINDOW_CLASS_ASCII.len()
            || !class_buf[..len]
                .iter()
                .zip(CORE_WINDOW_CLASS_ASCII)
                .all(|(&u, &b)| u == u16::from(b))
        {
            return;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || !is_shell_experience_host_cached(pid) {
            return;
        }
        let win_held = (GetAsyncKeyState(i32::from(VK_LWIN.0)) as u16 & 0x8000) != 0
            || (GetAsyncKeyState(i32::from(VK_RWIN.0)) as u16 & 0x8000) != 0;
        if win_held {
            return;
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return;
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return;
        }
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return;
        }
        let dpi = GetDpiForWindow(hwnd).max(96);
        let is_foreground = GetForegroundWindow() == hwnd;
        if is_toast_banner_window(rect, mi.rcMonitor, ex_style, dpi, is_foreground) {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Parses a Windows `IQuietHoursSettings` profile string into a DND boolean.
#[must_use]
pub fn parse_quiet_hours_profile(profile: &str) -> bool {
    let trimmed = profile.trim();
    !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("Microsoft.QuietHoursProfile.Unrestricted")
}

#[repr(C)]
struct IQuietHoursSettingsVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_user_selected_profile: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    put_user_selected_profile: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
}

#[repr(C)]
struct IQuietHoursSettingsRaw {
    vtbl: *const IQuietHoursSettingsVtbl,
}

type NtQueryWnfStateDataFn = unsafe extern "system" fn(
    *const u64,
    *const c_void,
    *const c_void,
    *mut u32,
    *mut c_void,
    *mut u32,
) -> i32;

fn query_windows_dnd_wnf() -> Option<bool> {
    // SAFETY: Loads ntdll.dll from System32 and invokes NtQueryWnfStateData on stack buffers.
    unsafe {
        let library = LoadLibraryExW(w!("ntdll.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let sym = GetProcAddress(library, PCSTR(c"NtQueryWnfStateData".as_ptr().cast()))?;
        let query: NtQueryWnfStateDataFn =
            std::mem::transmute::<Symbol, NtQueryWnfStateDataFn>(sym);
        let state_name = WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED;
        let mut change_stamp = 0u32;
        let mut buf = [0u8; 4];
        let mut size = buf.len() as u32;
        let status = query(
            &raw const state_name,
            std::ptr::null(),
            std::ptr::null(),
            &raw mut change_stamp,
            buf.as_mut_ptr().cast(),
            &raw mut size,
        );
        if status == 0 && size >= 4 {
            Some(u32::from_ne_bytes(buf) != 0)
        } else {
            None
        }
    }
}

fn with_quiet_hours_settings<T>(
    f: impl FnOnce(*mut IQuietHoursSettingsRaw) -> Option<T>,
) -> Option<T> {
    // SAFETY: Initializes COM on this thread (tolerating already-initialized apartments),
    // creates CLSID_QuietHoursSettings out-of-proc, queries IQuietHoursSettings, and cleans up.
    unsafe {
        let init_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit = init_hr == S_OK || init_hr == S_FALSE;
        if init_hr.is_err() && init_hr != RPC_E_CHANGED_MODE {
            return None;
        }
        let result = (|| {
            let unknown: IUnknown =
                CoCreateInstance(&CLSID_QUIET_HOURS_SETTINGS, None, CLSCTX_LOCAL_SERVER).ok()?;
            let mut raw_ptr: *mut c_void = std::ptr::null_mut();
            let qi_hr = unknown.query(&IID_QUIET_HOURS_SETTINGS, &raw mut raw_ptr);
            if qi_hr.is_err() || raw_ptr.is_null() {
                return None;
            }
            let raw = raw_ptr.cast::<IQuietHoursSettingsRaw>();
            let out = f(raw);
            ((*(*raw).vtbl).release)(raw.cast());
            out
        })();
        if should_uninit {
            CoUninitialize();
        }
        result
    }
}

/// Queries whether Windows native Do Not Disturb (Quiet Hours) is active.
#[must_use]
pub fn query_windows_dnd() -> Option<bool> {
    if let Some(active) = query_windows_dnd_wnf() {
        return Some(active);
    }
    with_quiet_hours_settings(|raw| {
        // SAFETY: `raw` is a live IQuietHoursSettings COM interface pointer.
        unsafe {
            let mut profile = PWSTR::null();
            let hr = ((*(*raw).vtbl).get_user_selected_profile)(raw.cast(), &raw mut profile);
            if hr.is_err() || profile.is_null() {
                return None;
            }
            let text = profile.to_string().unwrap_or_default();
            CoTaskMemFree(Some(profile.0.cast()));
            Some(parse_quiet_hours_profile(&text))
        }
    })
}

/// Enables or disables Windows native Do Not Disturb (`IQuietHoursSettings`).
pub fn set_windows_dnd(enabled: bool) -> bool {
    let profile = if enabled {
        w!("Microsoft.QuietHoursProfile.PriorityOnly")
    } else {
        w!("Microsoft.QuietHoursProfile.Unrestricted")
    };
    with_quiet_hours_settings(|raw| {
        // SAFETY: `raw` is a live IQuietHoursSettings COM interface pointer.
        unsafe {
            let hr = ((*(*raw).vtbl).put_user_selected_profile)(raw.cast(), profile);
            Some(hr.is_ok())
        }
    })
    .unwrap_or(false)
}

/// Spawns a background thread to update Windows native Do Not Disturb.
pub fn set_windows_dnd_async(enabled: bool) {
    let _ = thread::Builder::new()
        .name("muelle-dnd-set".into())
        .spawn(move || {
            let _ = set_windows_dnd(enabled);
        });
}

fn path_ends_with_shell_experience_host(path_utf16: &[u16]) -> bool {
    if path_utf16.len() < SHELL_HOST_SUFFIX_ASCII.len() {
        return false;
    }
    let tail = &path_utf16[path_utf16.len() - SHELL_HOST_SUFFIX_ASCII.len()..];
    tail.iter()
        .zip(SHELL_HOST_SUFFIX_ASCII)
        .all(|(&u, &expected)| u <= 0x7F && (u as u8).to_ascii_lowercase() == expected)
}

fn is_shell_experience_host_cached(pid: u32) -> bool {
    // SAFETY: `GetTickCount64` has no preconditions.
    let now = unsafe { GetTickCount64() };
    let cached_at = SHELL_HOST_CACHE_AT_MS.load(Ordering::Relaxed);
    if now.saturating_sub(cached_at) < SHELL_HOST_CACHE_TTL_MS {
        if SHELL_HOST_CACHE_PID.load(Ordering::Relaxed) == pid {
            return true;
        }
        if NON_SHELL_HOST_CACHE_PID.load(Ordering::Relaxed) == pid {
            return false;
        }
    }
    let matched = is_shell_experience_host(pid);
    SHELL_HOST_CACHE_AT_MS.store(now, Ordering::Relaxed);
    if matched {
        SHELL_HOST_CACHE_PID.store(pid, Ordering::Relaxed);
    } else {
        NON_SHELL_HOST_CACHE_PID.store(pid, Ordering::Relaxed);
    }
    matched
}

fn is_shell_experience_host(pid: u32) -> bool {
    // SAFETY: Opens process with limited query rights and closes handle before returning.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; MAX_PATH as usize];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if !ok {
            return false;
        }
        path_ends_with_shell_experience_host(&buf[..size as usize])
    }
}

fn database_path() -> Option<String> {
    let local = std::env::var("LOCALAPPDATA").ok()?;
    Some(format!(
        r"{local}\Microsoft\Windows\Notifications\wpndatabase.db"
    ))
}

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_OPEN_READONLY: c_int = 0x01;
const SQLITE_OPEN_URI: c_int = 0x40;
const SQLITE_OPEN_NOMUTEX: c_int = 0x8000;

type Symbol = unsafe extern "system" fn() -> isize;
type OpenV2 =
    unsafe extern "system" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type PrepareV2 = unsafe extern "system" fn(
    *mut c_void,
    *const c_char,
    c_int,
    *mut *mut c_void,
    *mut *const c_char,
) -> c_int;
type Step = unsafe extern "system" fn(*mut c_void) -> c_int;
type ColumnInt64 = unsafe extern "system" fn(*mut c_void, c_int) -> i64;
type ColumnBlob = unsafe extern "system" fn(*mut c_void, c_int) -> *const c_void;
type ColumnBytes = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type Finalize = unsafe extern "system" fn(*mut c_void) -> c_int;
type Close = unsafe extern "system" fn(*mut c_void) -> c_int;
type BusyTimeout = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;

struct Sqlite {
    open_v2: OpenV2,
    prepare_v2: PrepareV2,
    step: Step,
    column_int64: ColumnInt64,
    column_blob: ColumnBlob,
    column_bytes: ColumnBytes,
    finalize: Finalize,
    close: Close,
    busy_timeout: BusyTimeout,
}

impl Sqlite {
    fn load() -> Option<Self> {
        // SAFETY: Loads winsqlite3.dll from System32 only.
        unsafe {
            let library =
                LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let symbol = |name: &[u8]| GetProcAddress(library, PCSTR(name.as_ptr()));
            Some(Self {
                open_v2: std::mem::transmute::<Symbol, OpenV2>(symbol(b"sqlite3_open_v2\0")?),
                prepare_v2: std::mem::transmute::<Symbol, PrepareV2>(symbol(
                    b"sqlite3_prepare_v2\0",
                )?),
                step: std::mem::transmute::<Symbol, Step>(symbol(b"sqlite3_step\0")?),
                column_int64: std::mem::transmute::<Symbol, ColumnInt64>(symbol(
                    b"sqlite3_column_int64\0",
                )?),
                column_blob: std::mem::transmute::<Symbol, ColumnBlob>(symbol(
                    b"sqlite3_column_blob\0",
                )?),
                column_bytes: std::mem::transmute::<Symbol, ColumnBytes>(symbol(
                    b"sqlite3_column_bytes\0",
                )?),
                finalize: std::mem::transmute::<Symbol, Finalize>(symbol(b"sqlite3_finalize\0")?),
                close: std::mem::transmute::<Symbol, Close>(symbol(b"sqlite3_close\0")?),
                busy_timeout: std::mem::transmute::<Symbol, BusyTimeout>(symbol(
                    b"sqlite3_busy_timeout\0",
                )?),
            })
        }
    }
}

struct Database {
    sqlite: Sqlite,
    connection: *mut c_void,
}

impl Database {
    fn open(path: &str) -> Option<Self> {
        let sqlite = Sqlite::load()?;
        let uri = CString::new(format!("file:{}?mode=ro", path.replace('\\', "/"))).ok()?;
        let mut connection = std::ptr::null_mut();
        // SAFETY: Valid C string URI; closed in Drop.
        let result = unsafe {
            (sqlite.open_v2)(
                uri.as_ptr(),
                &mut connection,
                SQLITE_OPEN_READONLY | SQLITE_OPEN_URI | SQLITE_OPEN_NOMUTEX,
                std::ptr::null(),
            )
        };
        let database = Self { sqlite, connection };
        if result != SQLITE_OK || connection.is_null() {
            return None;
        }
        // SAFETY: Live connection.
        unsafe { (database.sqlite.busy_timeout)(database.connection, 200) };
        database.toasts_raw()?;
        Some(database)
    }

    fn query(&self, sql: &str, mut row: impl FnMut(&Self, *mut c_void)) -> Option<()> {
        let sql = CString::new(sql).ok()?;
        let mut statement = std::ptr::null_mut();
        // SAFETY: Live connection and valid SQL statement finalized below.
        unsafe {
            if (self.sqlite.prepare_v2)(
                self.connection,
                sql.as_ptr(),
                -1,
                &mut statement,
                std::ptr::null_mut(),
            ) != SQLITE_OK
            {
                return None;
            }
            while (self.sqlite.step)(statement) == SQLITE_ROW {
                row(self, statement);
            }
            (self.sqlite.finalize)(statement);
        }
        Some(())
    }

    fn text(&self, statement: *mut c_void, index: c_int) -> String {
        // SAFETY: Column pointer and byte length are valid until next step.
        unsafe {
            let data = (self.sqlite.column_blob)(statement, index);
            let len = (self.sqlite.column_bytes)(statement, index);
            if data.is_null() || len <= 0 {
                return String::new();
            }
            String::from_utf8_lossy(std::slice::from_raw_parts(data.cast::<u8>(), len as usize))
                .into_owned()
        }
    }

    fn int64(&self, statement: *mut c_void, index: c_int) -> i64 {
        // SAFETY: Live statement at SQLITE_ROW.
        unsafe { (self.sqlite.column_int64)(statement, index) }
    }

    fn data_version(&self) -> Option<i64> {
        let mut version = None;
        self.query("PRAGMA data_version", |db, stmt| {
            version = Some(db.int64(stmt, 0));
        })?;
        version
    }

    fn toasts_raw(&self) -> Option<()> {
        let sql = format!(
            "SELECT n.Id, h.PrimaryId, n.Payload, n.ArrivalTime \
             FROM Notification n \
             JOIN NotificationHandler h ON h.RecordId = n.HandlerId \
             WHERE n.Type = 'toast' \
             ORDER BY n.ArrivalTime DESC LIMIT {MAX_HISTORY}"
        );
        self.query(&sql, |_, _| {})
    }

    fn toasts(&self, avatars: &mut AvatarCache) -> Option<Vec<ToastNotification>> {
        let mut items = Vec::new();
        let sql = format!(
            "SELECT n.Id, h.PrimaryId, n.Payload, n.ArrivalTime \
             FROM Notification n \
             JOIN NotificationHandler h ON h.RecordId = n.HandlerId \
             WHERE n.Type = 'toast' \
             ORDER BY n.ArrivalTime DESC LIMIT {MAX_HISTORY}"
        );
        self.query(&sql, |db, stmt| {
            let id = db.int64(stmt, 0);
            let app_id = db.text(stmt, 1);
            let payload = db.text(stmt, 2);
            let arrival = filetime_to_unix_secs(db.int64(stmt, 3));
            if !app_id.is_empty()
                && let Some(parsed) = parse_toast_payload(&payload, &app_id)
            {
                let (avatar_path, avatar_circle) = if parsed.avatar_path.is_some() {
                    (parsed.avatar_path, parsed.avatar_circle)
                } else if let Some((url, circle)) = extract_remote_avatar_url(&payload, &app_id) {
                    (avatars.resolve(&url), circle)
                } else {
                    (None, parsed.avatar_circle)
                };
                items.push(ToastNotification {
                    id,
                    app_id,
                    title: parsed.title,
                    body: parsed.body,
                    avatar_path,
                    avatar_circle,
                    image_path: parsed.image_path,
                    arrival_unix_secs: arrival,
                });
            }
        })?;
        Some(items)
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if !self.connection.is_null() {
            // SAFETY: Owned connection closed once.
            unsafe { (self.sqlite.close)(self.connection) };
        }
    }
}

// SAFETY: Database is owned and used exclusively by the watcher thread.
unsafe impl Send for Database {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_toast_xml_entities_and_image_src() {
        let xml = r#"<toast><visual><binding template="ToastGeneric"><text>Alice &amp; Bob</text><text>Meeting &lt;3pm&gt;</text><text>Room &quot;B&quot;</text><image placement="appLogoOverride" src="file:///C:/Users/Test%20User/avatar.png"/><image placement="hero" src="file:///C:/Users/Test%20User/photo.png"/></binding></visual></toast>"#;
        assert_eq!(
            parse_toast_payload(xml, "com.example.App"),
            Some(ParsedToast {
                title: "Alice & Bob".to_owned(),
                body: "Meeting <3pm> · Room \"B\"".to_owned(),
                avatar_path: Some(r"C:\Users\Test User\avatar.png".to_owned()),
                avatar_circle: false,
                image_path: Some(r"C:\Users\Test User\photo.png".to_owned()),
            })
        );
    }

    #[test]
    fn parses_chat_avatar_circle_and_ms_appdata() {
        let xml = r#"<toast><visual><binding template="ToastGeneric"><text>Danilo</text><text>Oi!</text><image placement="appLogoOverride" hint-crop="circle" src="ms-appdata:///local/profile%20pics/a.jpg"/></binding></visual></toast>"#;
        let parsed = parse_toast_payload(xml, "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App");
        assert!(parsed.is_some());
        if let Some(parsed) = parsed {
            assert!(parsed.avatar_circle);
            assert!(parsed.avatar_path.as_deref().is_some_and(|p| p.ends_with(
                r"\Packages\5319275A.WhatsAppDesktop_cv1g1gvanyjgm\LocalState\profile pics\a.jpg"
            )));
            assert_eq!(parsed.image_path, None);
        }

        // Chat app forces circular avatar even without hint-crop="circle".
        let xml_no_crop = r#"<toast><visual><binding template="ToastGeneric"><text>Danilo</text><image placement="appLogoOverride" src="file:///C:/tmp/pic.png"/></binding></visual></toast>"#;
        let parsed_chat =
            parse_toast_payload(xml_no_crop, "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App");
        assert!(parsed_chat.is_some_and(|p| p.avatar_circle));
    }

    #[test]
    fn rejects_invalid_ms_appdata_and_remote_urls() {
        assert_eq!(
            resolve_ms_appdata(
                "ms-appdata:///local/../secret.png",
                "Pkg_abc!App",
                r"C:\Users\u\AppData\Local"
            ),
            None
        );
        assert_eq!(
            resolve_ms_appdata(
                "ms-appdata:///unknown/a.png",
                "Pkg_abc!App",
                r"C:\Users\u\AppData\Local"
            ),
            None
        );
        assert_eq!(
            resolve_ms_appdata(
                "ms-appdata:///temp/avatar.png",
                "Pkg_abc!App",
                r"C:\Users\u\AppData\Local"
            ),
            Some(r"C:\Users\u\AppData\Local\Packages\Pkg_abc\TempState\avatar.png".to_owned())
        );
        assert_eq!(
            normalize_image_src("https://example.com/a.png", "Pkg_abc!App"),
            ""
        );
    }

    #[test]
    fn empty_toast_returns_none() {
        assert_eq!(
            parse_toast_payload(
                r#"<toast><visual><binding><text>  </text></binding></visual></toast>"#,
                "App"
            ),
            None
        );
    }

    #[test]
    fn converts_filetime_to_unix_secs() {
        // 2026-01-01T00:00:00Z = 1767225600
        let unix = 1_767_225_600i64;
        let ft = (unix + FILETIME_UNIX_EPOCH_SECS) * 10_000_000;
        assert_eq!(filetime_to_unix_secs(ft), unix);
        assert_eq!(filetime_to_unix_secs(0), 0);
    }

    #[test]
    fn toast_banner_window_matches_win10_and_win11_non_foreground() {
        let mon = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        // Win10 compact non-activating banner anchored near bottom-right.
        let win10_banner = RECT {
            left: 1540,
            top: 900,
            right: 1904,
            bottom: 1010,
        };
        assert!(is_toast_banner_window(
            win10_banner,
            mon,
            WS_EX_NOACTIVATE.0,
            96,
            false
        ));
        // Win11 CoreWindow toast host anchored on the right edge (360x984 DIP, WS_EX_TOPMOST).
        let win11_banner = RECT {
            left: 1560,
            top: 28,
            right: 1920,
            bottom: 1012,
        };
        assert!(is_toast_banner_window(
            win11_banner,
            mon,
            WS_EX_TOPMOST.0,
            96,
            false
        ));
        // Interactive Win+N / Win+A flyouts take foreground focus and must stay untouched.
        assert!(!is_toast_banner_window(
            win11_banner,
            mon,
            WS_EX_TOPMOST.0,
            96,
            true
        ));
        // Non-edge-anchored window must not be suppressed.
        let centered = RECT {
            left: 780,
            top: 200,
            right: 1140,
            bottom: 400,
        };
        assert!(!is_toast_banner_window(
            centered,
            mon,
            WS_EX_TOPMOST.0,
            96,
            false
        ));
        // Window without WS_EX_NOACTIVATE or WS_EX_TOPMOST must not be suppressed.
        assert!(!is_toast_banner_window(win10_banner, mon, 0, 96, false));
    }

    #[test]
    fn quiet_hours_profile_parses_dnd_state() {
        assert!(!parse_quiet_hours_profile(
            "Microsoft.QuietHoursProfile.Unrestricted"
        ));
        assert!(parse_quiet_hours_profile(
            "Microsoft.QuietHoursProfile.PriorityOnly"
        ));
        assert!(parse_quiet_hours_profile(
            "Microsoft.QuietHoursProfile.AlarmsOnly"
        ));
        assert!(!parse_quiet_hours_profile("  "));
    }

    #[test]
    fn path_ends_with_shell_experience_host_matches_case_insensitively() {
        let exact: Vec<u16> = r"C:\Windows\SystemApps\ShellExperienceHost.exe"
            .encode_utf16()
            .collect();
        let lower: Vec<u16> = r"C:\windows\systemapps\shellexperiencehost.exe"
            .encode_utf16()
            .collect();
        let other: Vec<u16> = r"C:\Windows\System32\SearchHost.exe"
            .encode_utf16()
            .collect();
        let prefix_spoof: Vec<u16> = r"C:\Temp\FakeShellExperienceHost.exe"
            .encode_utf16()
            .collect();
        assert!(path_ends_with_shell_experience_host(&exact));
        assert!(path_ends_with_shell_experience_host(&lower));
        assert!(!path_ends_with_shell_experience_host(&other));
        assert!(!path_ends_with_shell_experience_host(&exact[..0]));
        assert!(!path_ends_with_shell_experience_host(&prefix_spoof));
    }

    #[test]
    fn extracts_https_avatar_url_only_for_chat_apps() {
        let xml = r#"<toast><visual><binding template="ToastGeneric"><text>Grupo</text><text>Oi</text><image src="https://media-for2-1.cdn.whatsapp.net/pic.jpg?a=1&amp;b=2" placement="appLogoOverride" hint-crop="circle" /></binding></visual></toast>"#;
        assert_eq!(
            extract_remote_avatar_url(xml, "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App"),
            Some((
                "https://media-for2-1.cdn.whatsapp.net/pic.jpg?a=1&b=2".to_owned(),
                true
            ))
        );
        assert_eq!(extract_remote_avatar_url(xml, "com.example.OtherApp"), None);

        let http_xml = r#"<toast><visual><binding><image src="http://example.com/a.jpg" placement="appLogoOverride" /></binding></visual></toast>"#;
        assert_eq!(
            extract_remote_avatar_url(http_xml, "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App"),
            None
        );
        assert_eq!(
            fnv1a_64(b"https://example.com/a.jpg"),
            fnv1a_64(b"https://example.com/a.jpg")
        );
        assert_ne!(
            fnv1a_64(b"https://example.com/a.jpg"),
            fnv1a_64(b"https://example.com/b.jpg")
        );
    }
}
