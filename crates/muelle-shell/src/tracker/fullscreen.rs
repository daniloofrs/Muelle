//! Whether a full-screen app, or the lock screen, covers a display.

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::{
            ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO,
            MonitorFromWindow,
        },
        System::Threading::GetCurrentProcessId,
        UI::WindowsAndMessaging::{
            EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetForegroundWindow,
            GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
            IsWindowVisible, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
            WS_MAXIMIZE,
        },
    },
    core::BOOL,
};

use super::{covers, is_cloaked, is_desktop, is_switch_transient, is_task_switcher, process_image};

/// Returns `true` if the foreground window covers the entire `screen`
/// (for example, video, presentation, or game). The desktop does not count,
/// and neither does a normally maximized window: its content still starts
/// below the title bar. Custom-frame apps may retain maximize/resize style
/// bits in full screen, so measure their content instead of those styles.
#[must_use]
pub fn foreground_is_fullscreen(screen: RECT) -> bool {
    // SAFETY: Read-only queries on the foreground window.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() || is_desktop(hwnd) || is_task_switcher(hwnd) {
            return false;
        }
        // A window that is not on screen covers nothing. Right after signing
        // in, the foreground is often a shell host (Start, Search, the text
        // input host) whose screen-sized window is hidden or cloaked; taken
        // for a full-screen app, it kept the dock and the bar hidden.
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || is_cloaked(hwnd) {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() || is_launcher(hwnd) {
            return false;
        }
        // The same hosts also keep a screen-sized surface on screen while
        // Explorer is still starting, before the shell cloaks it: the dock
        // hid for 12 s after sign-in behind an empty CoreWindow. They are
        // never an app the user plays or watches full screen.
        if process_image(pid).is_some_and(|image| is_shell_overlay_host(&image)) {
            return false;
        }
        fullscreen_owner_chain(hwnd, screen)
    }
}

/// Whether `screen` shows an app full screen, even when the user works on
/// another display. The window in front counts first; otherwise the top app
/// window on `screen` decides. Without this, clicking on one display brought
/// the menu bar back over a game or video still full screen on the other.
/// What the user opened in front of the game itself, such as Start with the
/// Windows key, takes them out of it: the bar shows, as the taskbar would.
#[must_use]
pub fn display_is_fullscreen(screen: RECT) -> bool {
    foreground_is_fullscreen(screen)
        || (!foreground_is_on(screen)
            && top_window_on(screen).is_some_and(|hwnd| fullscreen_owner_chain(hwnd, screen)))
}

/// Whether the user works on `screen`: the window in front is one they see
/// there. The desktop spans every display, so it says nothing.
fn foreground_is_on(screen: RECT) -> bool {
    // SAFETY: Read-only queries on the foreground window.
    let front = unsafe { GetForegroundWindow() };
    window_is_on(front, screen)
}

/// By its display and not by its rectangle: a maximized window reaches a few
/// pixels into the display beside it.
pub(super) fn window_is_on(hwnd: HWND, screen: RECT) -> bool {
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: Read-only queries with a stack output of the size it states.
    unsafe {
        !hwnd.is_invalid()
            && !is_desktop(hwnd)
            && !is_switch_transient(hwnd)
            && IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && !is_cloaked(hwnd)
            && GetMonitorInfoW(
                MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            )
            .as_bool()
            && monitor.rcMonitor == screen
    }
}

/// The highest window in z-order that shows on `screen` and could be an app
/// the user looks at: not ours, not a shell overlay, and not a tool, click-
/// through or always-on-top overlay window (unless that one fills the screen).
fn top_window_on(screen: RECT) -> Option<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` points to the Vec below, alive for the whole
        // synchronous enumeration.
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(hwnd) };
        true.into()
    }
    let mut all: Vec<HWND> = Vec::new();
    // SAFETY: Read-only queries; EnumWindows lists top-level windows from the
    // top of the z-order down, and the Vec outlives the call.
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&raw mut all as isize));
        let own = GetCurrentProcessId();
        for hwnd in all {
            if !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
                || is_cloaked(hwnd)
                || is_desktop(hwnd)
                || is_task_switcher(hwnd)
            {
                continue;
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() || !intersects(rect, screen) {
                continue;
            }
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) != 0 {
                continue;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == own || process_image(pid).is_some_and(|image| is_shell_overlay_host(&image)) {
                continue;
            }
            // Picture-in-picture and other floating overlays stay above the
            // app the display shows; look past them.
            if ex & WS_EX_TOPMOST.0 != 0 && !fills_screen(hwnd, screen) {
                continue;
            }
            return Some(hwnd);
        }
    }
    None
}

pub(super) fn intersects(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// Windows' own overlay hosts: input panels, Start, Search, the shell's
/// flyouts. Not the lock screen, which really covers the desktop.
pub(super) fn is_shell_overlay_host(image: &str) -> bool {
    const HOSTS: [&str; 5] = [
        "TextInputHost.exe",
        "ShellExperienceHost.exe",
        "StartMenuExperienceHost.exe",
        "SearchHost.exe",
        "ShellHost.exe",
    ];
    let name = image.rsplit(['\\', '/']).next().unwrap_or(image);
    // Only Windows' copies: an app cannot borrow the name from elsewhere.
    let system = image
        .get(..11)
        .is_some_and(|root| root.eq_ignore_ascii_case(r"C:\Windows\"));
    system && HOSTS.iter().any(|host| name.eq_ignore_ascii_case(host))
}

/// Whether the lock screen is in front: Windows' own LockApp.
#[must_use]
pub fn foreground_is_lock_screen() -> bool {
    let mut pid = 0u32;
    // SAFETY: Read-only queries of the foreground window and its process id.
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
    }
    process_image(pid).is_some_and(|image| is_lock_app(&image))
}

pub(super) fn is_lock_app(image: &str) -> bool {
    let name = image.rsplit(['\\', '/']).next().unwrap_or(image);
    // Only Windows' copy, as for the overlay hosts.
    let system = image
        .get(..11)
        .is_some_and(|root| root.eq_ignore_ascii_case(r"C:\Windows\"));
    system && name.eq_ignore_ascii_case("LockApp.exe")
}

/// Muelle's full-screen launcher, which runs in a process of its own and keeps
/// the dock and the bar on screen.
pub fn is_launcher(hwnd: HWND) -> bool {
    let mut class = [0u16; 32];
    // SAFETY: Reads into the buffer passed.
    let length =
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, &mut class) };
    let length = usize::try_from(length).unwrap_or(0);
    String::from_utf16_lossy(&class[..length]) == "MuelleSearchWindow"
}

pub(super) fn fullscreen_owner_chain(mut hwnd: HWND, screen: RECT) -> bool {
    // A player's floating playback controls can take focus while their owner
    // stays full screen. Follow only that owner chain, never unrelated windows.
    // SAFETY: Read-only queries; bound traversal even if a window changes owners.
    unsafe {
        for _ in 0..16 {
            if IsWindowVisible(hwnd).as_bool()
                && !IsIconic(hwnd).as_bool()
                && !is_cloaked(hwnd)
                && fills_screen(hwnd, screen)
            {
                return true;
            }
            let Ok(owner) = GetWindow(hwnd, GW_OWNER) else {
                break;
            };
            if owner.is_invalid() {
                break;
            }
            hwnd = owner;
        }
    }
    false
}

pub(super) fn rect_matches_screen(rect: RECT, screen: RECT) -> bool {
    (rect.left - screen.left).abs() <= 1
        && (rect.top - screen.top).abs() <= 1
        && (rect.right - screen.right).abs() <= 1
        && (rect.bottom - screen.bottom).abs() <= 1
}

pub(super) fn rects_overlap_substantially(a: RECT, b: RECT) -> bool {
    const MIN_OVERLAP_PX: i32 = 16;
    let width = a.right.min(b.right) - a.left.max(b.left);
    let height = a.bottom.min(b.bottom) - a.top.max(b.top);
    width > MIN_OVERLAP_PX && height > MIN_OVERLAP_PX
}

/// Returns `true` if `screen` currently has a visible top-most window filling
/// the display (for example, a full-screen video on a secondary display while
/// the user interacts with another monitor).
#[must_use]
pub fn screen_has_fullscreen(screen: RECT) -> bool {
    if foreground_is_fullscreen(screen) {
        return true;
    }
    struct Walk {
        screen: RECT,
        current_pid: u32,
        fullscreen: bool,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` points to `Walk` on `screen_has_fullscreen`'s stack for the
        // duration of `EnumWindows`.
        let walk = unsafe { &mut *(data.0 as *mut Walk) };
        // SAFETY: Read-only window queries on top-level windows in Z-order.
        unsafe {
            if hwnd.is_invalid()
                || is_desktop(hwnd)
                || is_task_switcher(hwnd)
                || !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
                || is_cloaked(hwnd)
            {
                return BOOL(1);
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) != 0 {
                return BOOL(1);
            }
            // Picture-in-picture and other floating overlays stay above the
            // app the display shows; look past them.
            if ex_style & WS_EX_TOPMOST.0 != 0 && !fills_screen(hwnd, walk.screen) {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == walk.current_pid {
                return BOOL(1);
            }
            if process_image(pid).is_some_and(|image| is_shell_overlay_host(&image)) {
                return BOOL(1);
            }
            // Use the visible DWM frame so an adjacent monitor's maximized window
            // (whose invisible 8px resize border bleeds into `walk.screen`) never
            // hijacks Z-order detection for this display.
            let Some(rect) = super::visible_rect(hwnd.0 as isize) else {
                return BOOL(1);
            };
            if !rects_overlap_substantially(rect, walk.screen) {
                return BOOL(1);
            }
            walk.fullscreen = fullscreen_owner_chain(hwnd, walk.screen);
            BOOL(0)
        }
    }
    // SAFETY: `EnumWindows` visits top-level windows in Z-order (top to bottom)
    // synchronously on the calling thread.
    let mut walk = Walk {
        screen,
        current_pid: unsafe { GetCurrentProcessId() },
        fullscreen: false,
    };
    let _ = unsafe { EnumWindows(Some(visit), LPARAM((&raw mut walk) as isize)) };
    walk.fullscreen
}

pub(super) fn fills_screen(hwnd: HWND, screen: RECT) -> bool {
    // SAFETY: Read-only queries with stack outputs; none sends a synchronous
    // message to the app, so a hung player cannot block the dock here.
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() || !covers(rect, screen) {
            return false;
        }
        // Browsers can draw their title bar inside the client area. When
        // normally maximized they still overflow the screen by the invisible
        // resize border; full-screen content fits the monitor itself.
        if GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_MAXIMIZE.0 != 0
            && !rect_matches_screen(rect, screen)
        {
            return false;
        }
        if GetClientRect(hwnd, &mut rect).is_err() {
            return false;
        }
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        let mut bottom_right = POINT {
            x: rect.right,
            y: rect.bottom,
        };
        ClientToScreen(hwnd, &mut top_left).as_bool()
            && ClientToScreen(hwnd, &mut bottom_right).as_bool()
            && content_fills(
                RECT {
                    left: top_left.x,
                    top: top_left.y,
                    right: bottom_right.x,
                    bottom: bottom_right.y,
                },
                screen,
            )
    }
}

/// Whether the content of a window that covers `screen` fills it too. Some
/// borderless games are as large as the display but sit a window border up and
/// to the left of it (Dota 2, issue #508).
pub(super) fn content_fills(content: RECT, screen: RECT) -> bool {
    /// The border of a window at 300 % scaling.
    const BORDER: i32 = 24;
    covers(content, screen)
        || (content.right - content.left >= screen.right - screen.left
            && content.bottom - content.top >= screen.bottom - screen.top
            && (0..=BORDER).contains(&(screen.left - content.left))
            && (0..=BORDER).contains(&(screen.top - content.top)))
}
