//! Read-only Windows toast notification watcher (`wpndatabase.db`) and
//! native toast-banner suppressor (`ShellExperienceHost.exe`).

use std::{
    collections::VecDeque,
    ffi::{CString, c_char, c_int, c_void},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, MAX_PATH, RECT, WPARAM},
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        },
        System::{
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                EVENT_OBJECT_SHOW, GWL_EXSTYLE, GetClassNameW, GetWindowLongW, GetWindowRect,
                GetWindowThreadProcessId, OBJID_WINDOW, PostMessageW, SW_HIDE, ShowWindow,
                WINEVENT_OUTOFCONTEXT, WS_EX_NOACTIVATE,
            },
        },
    },
    core::{PCSTR, PWSTR, w},
};

const CHECK_EVERY: Duration = Duration::from_millis(300);
const MAX_HISTORY: usize = 60;
const FILETIME_UNIX_EPOCH_SECS: i64 = 11_644_473_600;

/// A toast notification read from Windows' notification database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastNotification {
    pub id: i64,
    pub app_id: String,
    pub title: String,
    pub body: String,
    pub image_path: Option<String>,
    pub arrival_unix_secs: i64,
}

/// Converts a Windows FILETIME (100-ns ticks since 1601-01-01) to Unix seconds.
#[must_use]
pub fn filetime_to_unix_secs(filetime: i64) -> i64 {
    if filetime <= 0 {
        return 0;
    }
    (filetime / 10_000_000).saturating_sub(FILETIME_UNIX_EPOCH_SECS)
}

/// Parses a Windows toast XML payload into `(title, body, optional_image_path)`.
/// Returns `None` if both title and body are empty.
#[must_use]
pub fn parse_toast_payload(xml: &str) -> Option<(String, String, Option<String>)> {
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
    let image_path = extract_toast_image(xml);
    Some((title, body, image_path))
}

fn extract_toast_image(xml: &str) -> Option<String> {
    let mut fallback = None;
    let mut rest = xml;
    while let Some(open) = rest.find("<image") {
        let after_tag = &rest[open..];
        let Some(gt) = after_tag.find('>') else {
            break;
        };
        let tag = &after_tag[..gt];
        if let Some(src) = xml_attr(tag, "src") {
            let normalized = normalize_image_src(&unescape_xml(src));
            if !normalized.is_empty() {
                let placement = xml_attr(tag, "placement").unwrap_or("");
                if placement.eq_ignore_ascii_case("appLogoOverride")
                    || placement.eq_ignore_ascii_case("hero")
                {
                    return Some(normalized);
                }
                if fallback.is_none() {
                    fallback = Some(normalized);
                }
            }
        }
        rest = &after_tag[gt + 1..];
    }
    fallback
}

fn xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle_dq = format!("{name}=\"");
    if let Some(pos) = tag.find(&needle_dq) {
        let val = &tag[pos + needle_dq.len()..];
        return val.find('"').map(|end| &val[..end]);
    }
    let needle_sq = format!("{name}='");
    if let Some(pos) = tag.find(&needle_sq) {
        let val = &tag[pos + needle_sq.len()..];
        return val.find('\'').map(|end| &val[..end]);
    }
    None
}

fn normalize_image_src(src: &str) -> String {
    let trimmed = src.trim();
    let path = if let Some(stripped) = trimmed.strip_prefix("file:///") {
        percent_decode(stripped).replace('/', "\\")
    } else if let Some(stripped) = trimmed.strip_prefix("file://") {
        percent_decode(stripped).replace('/', "\\")
    } else {
        trimmed.to_owned()
    };
    if path.starts_with("http://")
        || path.starts_with("https://")
        || path.starts_with("ms-appx:")
        || path.starts_with("ms-appdata:")
    {
        return String::new();
    }
    path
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
}

/// Watches `wpndatabase.db` in read-only mode and notifies `window` with
/// `message` whenever toast notifications are added or removed.
pub struct NotificationWatch {
    shared: Arc<Mutex<SharedState>>,
    stop: Option<mpsc::Sender<()>>,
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
        let (stop, stopped) = mpsc::channel();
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
                let Some(initial) = database.toasts() else {
                    let _ = ready.send(false);
                    return;
                };
                let mut last_seen_id = initial.iter().map(|n| n.id).max().unwrap_or(0);
                {
                    let mut guard = worker_shared.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.history = initial;
                }
                let _ = ready.send(true);
                // Post initial snapshot so the bell has history immediately.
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
                    match stopped.recv_timeout(CHECK_EVERY) {
                        Err(RecvTimeoutError::Timeout) => {}
                        _ => return,
                    }
                    let now = database.data_version();
                    if now.is_some() && now != version {
                        version = now;
                        if let Some(read) = database.toasts() {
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
                                drop(guard);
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
                    }
                }
            })
            .ok()?;

        if opened.recv().unwrap_or(false) {
            Some(Self {
                shared,
                stop: Some(stop),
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

    /// Drains newly arrived toasts since the last call, oldest first.
    #[must_use]
    pub fn drain_new(&self) -> Vec<ToastNotification> {
        let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        guard.pending_new.drain(..).collect()
    }
}

impl Drop for NotificationWatch {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Pure geometry/style filter distinguishing a Windows native toast banner from
/// interactive `ShellExperienceHost` flyouts (Notification Center / Quick Settings).
#[must_use]
pub fn is_toast_banner_rect(rect: RECT, monitor: RECT, ex_style: u32, dpi: u32) -> bool {
    if (ex_style & WS_EX_NOACTIVATE.0) == 0 {
        return false;
    }
    let scale = (dpi as f32 / 96.0).max(0.5);
    let width_dip = (rect.right - rect.left) as f32 / scale;
    let height_dip = (rect.bottom - rect.top) as f32 / scale;
    let mon_height_dip = ((monitor.bottom - monitor.top).max(1)) as f32 / scale;
    (260.0..=520.0).contains(&width_dip)
        && (50.0..=480.0).contains(&height_dip)
        && height_dip < mon_height_dip * 0.55
}

/// Suppresses native Windows toast banner popups (`ShellExperienceHost.exe`
/// non-activating `Windows.UI.Core.CoreWindow` banners) while keeping `Win+N`
/// Notification Center and `Win+A` Quick Settings untouched.
pub struct ToastSuppressor {
    hook: HWINEVENTHOOK,
}

impl ToastSuppressor {
    /// Installs an out-of-context `EVENT_OBJECT_SHOW` hook on the caller's UI thread.
    #[must_use]
    pub fn start() -> Option<Self> {
        // SAFETY: Callback matches WINEVENTPROC; hook is unhooked in Drop on the same thread.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_SHOW,
                None,
                Some(on_object_show),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if hook.is_invalid() {
            None
        } else {
            Some(Self { hook })
        }
    }
}

impl Drop for ToastSuppressor {
    fn drop(&mut self) {
        if !self.hook.is_invalid() {
            // SAFETY: Hook was created by SetWinEventHook on this thread.
            unsafe {
                let _ = UnhookWinEvent(self.hook);
            }
        }
    }
}

unsafe extern "system" fn on_object_show(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || hwnd.0.is_null() {
        return;
    }
    // SAFETY: Standard Win32 window inspection calls.
    unsafe {
        let mut class_buf = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut class_buf) as usize;
        if len == 0 {
            return;
        }
        let class_name = String::from_utf16_lossy(&class_buf[..len]);
        if class_name != "Windows.UI.Core.CoreWindow" {
            return;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || !is_shell_experience_host(pid) {
            return;
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return;
        }
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return;
        }
        let dpi = GetDpiForWindow(hwnd).max(96);
        if is_toast_banner_rect(rect, mi.rcMonitor, ex_style, dpi) {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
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
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..size as usize]));
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("ShellExperienceHost.exe"))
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
        database.toasts()?;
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

    fn toasts(&self) -> Option<Vec<ToastNotification>> {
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
                && let Some((title, body, image_path)) = parse_toast_payload(&payload)
            {
                items.push(ToastNotification {
                    id,
                    app_id,
                    title,
                    body,
                    image_path,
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
        let xml = r#"<toast><visual><binding template="ToastGeneric"><text>Alice &amp; Bob</text><text>Meeting &lt;3pm&gt;</text><text>Room &quot;B&quot;</text><image placement="appLogoOverride" src="file:///C:/Users/Test%20User/avatar.png"/></binding></visual></toast>"#;
        assert_eq!(
            parse_toast_payload(xml),
            Some((
                "Alice & Bob".to_owned(),
                "Meeting <3pm> · Room \"B\"".to_owned(),
                Some(r"C:\Users\Test User\avatar.png".to_owned())
            ))
        );
    }

    #[test]
    fn empty_toast_returns_none() {
        assert_eq!(
            parse_toast_payload(
                r#"<toast><visual><binding><text>  </text></binding></visual></toast>"#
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
    fn toast_banner_rect_filters_size_and_noactivate() {
        let mon = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let banner = RECT {
            left: 1540,
            top: 900,
            right: 1904,
            bottom: 1010,
        };
        assert!(is_toast_banner_rect(banner, mon, WS_EX_NOACTIVATE.0, 96));
        assert!(!is_toast_banner_rect(banner, mon, 0, 96));
        // Full-height notification center flyout must never be suppressed.
        let panel = RECT {
            left: 1520,
            top: 60,
            right: 1910,
            bottom: 1040,
        };
        assert!(!is_toast_banner_rect(panel, mon, WS_EX_NOACTIVATE.0, 96));
    }
}
