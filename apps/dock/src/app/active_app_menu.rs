//! macOS-style application menu under the active app's name in the menu bar:
//! New Window, Hide, Hide Others, Always on Top, Move to Next Display, and Quit.

use anyhow::Result;
use muelle_shell::{
    system,
    tracker::{self, TrackedWindow},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetClassNameW, GetWindowLongW, GetWindowRect, HWND_NOTOPMOST, HWND_TOPMOST,
        IsIconic, IsZoomed, PostMessageW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow, ShowWindowAsync, WM_CLOSE,
        WS_EX_TOPMOST,
    },
};

use crate::{
    appearance,
    gfx::Gfx,
    menu::{self, MenuItem},
    strings::text,
};

use super::{App, MENU_TITLE_CHARS, Outside, preferences::explorer_id, shorten};

const GAP: i32 = 6;

const CMD_NEW_WINDOW: u32 = 1;
const CMD_HIDE: u32 = 2;
const CMD_HIDE_OTHERS: u32 = 3;
const CMD_TOPMOST: u32 = 4;
const CMD_MOVE_DISPLAY: u32 = 5;
const CMD_QUIT: u32 = 6;

pub(crate) struct Request {
    gfx: Gfx,
    owner: HWND,
    anchor: POINT,
    look: appearance::Look,
    app_name: String,
    app_id: Option<String>,
    allow_quit: bool,
    front_hwnd: isize,
    app_windows: Vec<isize>,
    other_windows: Vec<isize>,
    displays: Vec<system::Monitor>,
}

/// Returns the next display's work area cyclically after `current`, or `None` for single-monitor setups.
#[must_use]
pub(crate) fn next_display(current: RECT, displays: &[RECT]) -> Option<RECT> {
    if displays.len() <= 1 {
        return None;
    }
    let idx = displays.iter().position(|&d| d == current).unwrap_or(0);
    Some(displays[(idx + 1) % displays.len()])
}

/// Maps `win` from `from` monitor to `to` monitor, preserving size (clamped to `to`)
/// and keeping the window fully inside `to`.
#[must_use]
pub(crate) fn move_rect_to_display(win: RECT, from: RECT, to: RECT) -> RECT {
    let to_w = (to.right - to.left).max(1);
    let to_h = (to.bottom - to.top).max(1);
    let win_w = (win.right - win.left).clamp(120.min(to_w), to_w);
    let win_h = (win.bottom - win.top).clamp(80.min(to_h), to_h);

    let from_w = (from.right - from.left).max(1);
    let from_h = (from.bottom - from.top).max(1);
    let rel_x = win.left - from.left;
    let rel_y = win.top - from.top;
    let scaled_x = (i64::from(rel_x) * i64::from(to_w) / i64::from(from_w)) as i32;
    let scaled_y = (i64::from(rel_y) * i64::from(to_h) / i64::from(from_h)) as i32;

    let left = (to.left + scaled_x).clamp(to.left, (to.right - win_w).max(to.left));
    let top = (to.top + scaled_y).clamp(to.top, (to.bottom - win_h).max(to.top));
    RECT {
        left,
        top,
        right: left + win_w,
        bottom: top + win_h,
    }
}

fn is_desktop_shell_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return true;
    }
    let mut class_buf = [0u16; 64];
    // SAFETY: Read-only class name query into stack buffer.
    let len = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut class_buf) } as usize;
    let class = String::from_utf16_lossy(&class_buf[..len]);
    matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

fn is_topmost(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    // SAFETY: Read-only style query on a window handle.
    let ex = unsafe { GetWindowLongW(HWND(hwnd as *mut _), GWL_EXSTYLE) } as u32;
    (ex & WS_EX_TOPMOST.0) != 0
}

fn minimize_windows(handles: &[isize]) {
    for &h in handles {
        if h != 0 {
            // SAFETY: Non-blocking minimize request so hung targets never stall Muelle's UI.
            unsafe {
                let _ = ShowWindowAsync(HWND(h as *mut _), SW_MINIMIZE);
            }
        }
    }
}

fn move_window_to_next_display(hwnd: isize, displays: &[system::Monitor]) {
    if hwnd == 0 || displays.len() <= 1 {
        return;
    }
    let target_hwnd = HWND(hwnd as *mut _);
    // SAFETY: Standard Win32 window queries and ShowWindow/SetWindowPos calls.
    unsafe {
        if IsIconic(target_hwnd).as_bool() {
            return;
        }
        let Some(from_screen) = system::window_screen(hwnd) else {
            return;
        };
        let screens: Vec<RECT> = displays.iter().map(|m| m.screen).collect();
        let Some(to_screen) = next_display(from_screen, &screens) else {
            return;
        };
        let work_of = |screen: RECT| {
            displays
                .iter()
                .find(|m| m.screen == screen)
                .map(|m| RECT {
                    left: m.work_left,
                    top: m.work_top,
                    right: m.work_right,
                    bottom: m.work_bottom,
                })
                .unwrap_or(screen)
        };
        let from_work = work_of(from_screen);
        let to_work = work_of(to_screen);

        let zoomed = IsZoomed(target_hwnd).as_bool();
        if zoomed {
            let _ = ShowWindow(target_hwnd, SW_RESTORE);
        }
        let mut win_rect = RECT::default();
        if GetWindowRect(target_hwnd, &mut win_rect).is_err() {
            if zoomed {
                let _ = ShowWindow(target_hwnd, SW_MAXIMIZE);
            }
            return;
        }
        let dst = move_rect_to_display(win_rect, from_work, to_work);
        let _ = SetWindowPos(
            target_hwnd,
            None,
            dst.left,
            dst.top,
            dst.right - dst.left,
            dst.bottom - dst.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if zoomed {
            let _ = ShowWindow(target_hwnd, SW_MAXIMIZE);
        }
    }
}

fn menu_label(verb: &str, app_name: &str) -> String {
    let escaped = shorten(app_name, MENU_TITLE_CHARS).replace('&', "&&");
    format!("{verb} {escaped}")
}

pub(crate) fn show(req: Request) -> Option<Outside> {
    let strings = text();
    let topmost = is_topmost(req.front_hwnd);
    let mut items = Vec::new();
    if req.app_id.is_some() {
        items.push(MenuItem::action(CMD_NEW_WINDOW, strings.app_new_window));
        items.push(MenuItem::Separator);
    }
    items.push(MenuItem::action(
        CMD_HIDE,
        menu_label(strings.app_hide, &req.app_name),
    ));
    items.push(MenuItem::Action {
        command: CMD_HIDE_OTHERS,
        label: strings.app_hide_others.to_owned(),
        checked: false,
        enabled: !req.other_windows.is_empty(),
        icon: None,
    });
    items.push(MenuItem::Separator);
    items.push(MenuItem::Action {
        command: CMD_TOPMOST,
        label: strings.app_always_on_top.to_owned(),
        checked: topmost,
        enabled: req.front_hwnd != 0,
        icon: None,
    });
    if req.displays.len() > 1 {
        items.push(MenuItem::action(CMD_MOVE_DISPLAY, strings.app_move_display));
    }
    if req.allow_quit {
        items.push(MenuItem::Separator);
        items.push(MenuItem::action(
            CMD_QUIT,
            menu_label(strings.app_quit, &req.app_name),
        ));
    }

    let chosen = menu::show_below(&req.gfx, req.owner, &items, req.anchor, req.look)?;
    match chosen {
        CMD_NEW_WINDOW => req.app_id.map(Outside::Open),
        CMD_HIDE => {
            minimize_windows(&req.app_windows);
            None
        }
        CMD_HIDE_OTHERS => {
            minimize_windows(&req.other_windows);
            None
        }
        CMD_TOPMOST => {
            if req.front_hwnd != 0 {
                let insert_after = if topmost {
                    HWND_NOTOPMOST
                } else {
                    HWND_TOPMOST
                };
                // SAFETY: Toggles WS_EX_TOPMOST without moving, resizing, or activating.
                unsafe {
                    let _ = SetWindowPos(
                        HWND(req.front_hwnd as *mut _),
                        Some(insert_after),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
            None
        }
        CMD_MOVE_DISPLAY => {
            move_window_to_next_display(req.front_hwnd, &req.displays);
            None
        }
        CMD_QUIT if req.allow_quit => {
            for &h in &req.app_windows {
                if h != 0 && !is_desktop_shell_window(h) {
                    // SAFETY: Posts polite WM_CLOSE to each window of the active app.
                    unsafe {
                        let _ =
                            PostMessageW(Some(HWND(h as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
            }
            None
        }
        _ => None,
    }
}

impl App {
    pub(super) fn active_app_menu(&mut self, button: RECT) -> Result<Option<Outside>> {
        if self.menu_open {
            return Ok(None);
        }
        let front = {
            let fg = tracker::foreground_window();
            if fg != 0 && fg != self.input.0 as isize && fg != self.visual.0 as isize {
                fg
            } else {
                super::LAST_FRONT.load(std::sync::atomic::Ordering::Acquire)
            }
        };
        if front == 0 || is_desktop_shell_window(front) {
            return Ok(None);
        }
        let tracked: Option<&TrackedWindow> = self.windows.iter().find(|w| w.hwnd == front);
        let Some(tracked) = tracked else {
            return Ok(None);
        };
        let app_id = Some(tracked.app_id.clone());
        let allow_quit = tracked.app_id != explorer_id();
        let app_name = self
            .menubar
            .as_ref()
            .map(crate::menubar::MenuBar::app_name)
            .filter(|s| !s.is_empty())
            .or_else(|| self.names.get(&tracked.app_id).cloned())
            .unwrap_or_default();
        if app_name.is_empty() {
            return Ok(None);
        }

        let app_windows: Vec<isize> = self
            .windows
            .iter()
            .filter(|w| w.app_id == tracked.app_id)
            .map(|w| w.hwnd)
            .collect();
        let app_windows = if app_windows.is_empty() {
            vec![front]
        } else {
            app_windows
        };

        let other_windows: Vec<isize> = self
            .windows
            .iter()
            .filter(|w| !w.minimized && !app_windows.contains(&w.hwnd))
            .map(|w| w.hwnd)
            .collect();

        self.close_preview();
        self.suspend_companion();
        self.close_group_view();
        self.close_folder_stack();
        let owner = self
            .menubar
            .as_mut()
            .map(|bar| bar.bar_at(button).window())
            .unwrap_or(self.input);
        if let Some(bar) = &mut self.menubar {
            bar.dismiss_panels(&self.gfx)?;
            bar.bar_at(button).set_active_app_held(&self.gfx, true)?;
        }
        self.menu_open = true;
        self.render()?;

        Ok(Some(Outside::ActiveAppMenu(Request {
            gfx: self.gfx.clone(),
            owner,
            anchor: POINT {
                x: button.left,
                y: button.bottom + GAP,
            },
            look: appearance::menu_bar(),
            app_name,
            app_id,
            allow_quit,
            front_hwnd: front,
            app_windows,
            other_windows,
            displays: system::monitors(),
        })))
    }

    pub(super) fn active_app_menu_closed(&mut self) -> Result<()> {
        if let Some(bar) = &mut self.menubar {
            bar.each_bar(|bar| bar.set_active_app_held(&self.gfx, false))?;
        }
        self.after_menu()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_display_cycles_across_multiple_monitors_and_returns_none_for_single() {
        let m1 = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let m2 = RECT {
            left: -2560,
            top: 0,
            right: 0,
            bottom: 1600,
        };
        assert_eq!(next_display(m1, &[m1]), None);
        assert_eq!(next_display(m1, &[m1, m2]), Some(m2));
        assert_eq!(next_display(m2, &[m1, m2]), Some(m1));
    }

    #[test]
    fn move_rect_to_display_preserves_size_and_clamps_to_smaller_target() {
        let large = RECT {
            left: -2560,
            top: 0,
            right: 0,
            bottom: 1600,
        };
        let small = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let win = RECT {
            left: -500,
            top: 200,
            right: 1700,  // 2200 wide (> 1920)
            bottom: 1400, // 1200 tall (> 1080)
        };
        let moved = move_rect_to_display(win, large, small);
        assert_eq!(moved.right - moved.left, 1920);
        assert_eq!(moved.bottom - moved.top, 1080);
        assert!(moved.left >= small.left && moved.right <= small.right);
        assert!(moved.top >= small.top && moved.bottom <= small.bottom);
    }

    #[test]
    fn menu_label_escapes_ampersands() {
        assert_eq!(menu_label("Hide", "AT&T"), "Hide AT&&T");
    }
}
