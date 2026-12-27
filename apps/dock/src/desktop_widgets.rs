//! Native macOS Sonoma/Sequoia-style Desktop Widgets (`MuelleDesktopWidget`).
//!
//! Each widget owns an independent DirectComposition popup window pinned to
//! `HWND_BOTTOM` (`WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP`)
//! with a `WM_WINDOWPOSCHANGING` guard so clicking or dragging never raises a
//! widget above normal application windows.

pub mod grid;
pub mod render;

use std::{cell::RefCell, rc::Rc, sync::Once};

use anyhow::Result;
use muelle_config::{
    DesktopWidgetKind, DesktopWidgetPlacement, DesktopWidgetSize, DesktopWidgetStyle,
};
use windows::{
    UI::Composition::{ContainerVisual, Desktop::DesktopWindowTarget},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::PtInRect,
        System::{LibraryLoader::GetModuleHandleW, WinRT::Composition::ICompositorDesktopInterop},
        UI::{
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW, FindWindowW,
                GW_HWNDPREV, GWLP_USERDATA, GetCursorPos, GetSystemMetrics, GetWindow,
                GetWindowLongPtrW, GetWindowRect, HWND_BOTTOM, HWND_NOTOPMOST, IDC_ARROW,
                IsWindowVisible, LoadCursorW, MA_NOACTIVATE, PostMessageW, RegisterClassW,
                SM_CXDRAG, SM_CYDRAG, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                SWP_NOZORDER, SetCursor, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOWPOS,
                WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
                WM_NCDESTROY, WM_RBUTTONUP, WM_SETCURSOR, WM_WINDOWPOSCHANGING, WNDCLASSW,
                WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_POPUP,
            },
        },
    },
    core::{Interface, PCWSTR, w},
};

use self::{
    grid::{ResolvedWidget, resolve_layout},
    render::{MediaHit, WidgetDataSnapshot, WidgetLayers, media_hit_rects, paint_widget},
};
use crate::{gfx::Gfx, strings::Strings};

const WIDGET_CLASS: PCWSTR = w!("MuelleDesktopWidget");
static REGISTER_WIDGET_CLASS: Once = Once::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaAction {
    Prev = 0,
    PlayPause = 1,
    Next = 2,
}

impl MediaAction {
    #[must_use]
    pub fn from_wparam(w: usize) -> Option<Self> {
        match w {
            0 => Some(Self::Prev),
            1 => Some(Self::PlayPause),
            2 => Some(Self::Next),
            _ => None,
        }
    }
}

struct DragState {
    start_cursor: POINT,
    start_rect: RECT,
    active: bool,
}

struct WidgetWinState {
    hwnd: HWND,
    owner: HWND,
    index: usize,
    kind: DesktopWidgetKind,
    size: DesktopWidgetSize,
    scale: f32,
    locked: bool,
    rect: RECT,
    context_msg: u32,
    moved_msg: u32,
    media_msg: u32,
    drag: Option<DragState>,
}

struct LiveWidget {
    id: String,
    kind: DesktopWidgetKind,
    size: DesktopWidgetSize,
    monitor: usize,
    col: i32,
    row: i32,
    rect: RECT,
    scale: f32,
    hwnd: HWND,
    target: DesktopWindowTarget,
    root: ContainerVisual,
    layers: WidgetLayers,
    state: Rc<RefCell<WidgetWinState>>,
}

impl LiveWidget {
    fn teardown(&self) {
        let _ = self
            .target
            .SetRoot(None::<&windows::UI::Composition::Visual>);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Manages all live Desktop Widget windows on the desktop.
pub struct DesktopWidgets {
    enabled: bool,
    style: DesktopWidgetStyle,
    locked: bool,
    desktop_focused: bool,
    data: WidgetDataSnapshot,
    live: Vec<LiveWidget>,
}

impl Default for DesktopWidgets {
    fn default() -> Self {
        Self {
            enabled: false,
            style: DesktopWidgetStyle::Auto,
            locked: false,
            desktop_focused: true,
            data: WidgetDataSnapshot::default(),
            live: Vec::new(),
        }
    }
}

impl Drop for DesktopWidgets {
    fn drop(&mut self) {
        self.clear();
    }
}

impl DesktopWidgets {
    pub fn clear(&mut self) {
        for widget in self.live.drain(..) {
            widget.teardown();
        }
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[must_use]
    pub fn has_any_kind(&self, kinds: &[DesktopWidgetKind]) -> bool {
        self.enabled && self.live.iter().any(|w| kinds.contains(&w.kind))
    }

    #[must_use]
    pub fn needs_system_tick(&self) -> bool {
        self.enabled
            && self.live.iter().any(|w| {
                matches!(
                    w.kind,
                    DesktopWidgetKind::System | DesktopWidgetKind::Battery
                )
            })
    }

    #[must_use]
    pub fn widget_id_at(&self, index: usize) -> Option<&str> {
        self.live.get(index).map(|w| w.id.as_str())
    }

    /// Synchronizes live widget windows with the current config, monitor list,
    /// theme, and data snapshot.
    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &mut self,
        gfx: &Gfx,
        owner: HWND,
        enabled: bool,
        style: DesktopWidgetStyle,
        locked: bool,
        items: &[DesktopWidgetPlacement],
        monitors: &[(RECT, f32)],
        mut data: WidgetDataSnapshot,
        strings: &Strings,
        context_msg: u32,
        moved_msg: u32,
        media_msg: u32,
    ) {
        self.enabled = enabled;
        self.style = style;
        self.locked = locked;
        data.dimmed = style == DesktopWidgetStyle::Auto && !self.desktop_focused;
        self.data = data;

        if !enabled || items.is_empty() || monitors.is_empty() {
            self.clear();
            return;
        }

        let resolved = resolve_layout(items, monitors);

        // Rebuild if the set/order of IDs changed; otherwise update in place.
        let same_ids = self.live.len() == resolved.len()
            && self
                .live
                .iter()
                .zip(resolved.iter())
                .all(|(l, r)| l.id == r.id);

        if !same_ids {
            self.clear();
            for (idx, item) in resolved.iter().enumerate() {
                if let Ok(live) = create_live_widget(
                    gfx,
                    owner,
                    idx,
                    item,
                    locked,
                    &self.data,
                    strings,
                    context_msg,
                    moved_msg,
                    media_msg,
                ) {
                    self.live.push(live);
                }
            }
            return;
        }

        for (idx, (live, item)) in self.live.iter_mut().zip(resolved.iter()).enumerate() {
            let geom_changed = live.rect != item.rect
                || (live.scale - item.scale.0).abs() > 0.01
                || live.size != item.size
                || live.kind != item.kind;
            live.kind = item.kind;
            live.size = item.size;
            live.monitor = item.monitor;
            live.col = item.col;
            live.row = item.row;
            live.rect = item.rect;
            live.scale = item.scale.0;

            {
                let mut st = live.state.borrow_mut();
                st.index = idx;
                st.kind = item.kind;
                st.size = item.size;
                st.scale = item.scale.0;
                st.locked = locked;
                st.rect = item.rect;
            }

            let mut actual_rect = RECT::default();
            let window_moved = unsafe { GetWindowRect(live.hwnd, &mut actual_rect) }
                .is_ok_and(|()| actual_rect != item.rect);
            let hidden = unsafe { !IsWindowVisible(live.hwnd).as_bool() };
            let insert_after = desktop_insert_after(live.hwnd);

            if hidden {
                unsafe {
                    let _ = ShowWindow(live.hwnd, SW_SHOWNOACTIVATE);
                }
            }
            if geom_changed || window_moved || hidden {
                unsafe {
                    let _ = SetWindowPos(
                        live.hwnd,
                        Some(insert_after),
                        item.rect.left,
                        item.rect.top,
                        (item.rect.right - item.rect.left).max(1),
                        (item.rect.bottom - item.rect.top).max(1),
                        SWP_NOACTIVATE,
                    );
                }
            } else {
                // Re-anchor above Progman/WorkerW without resizing or stealing focus.
                unsafe {
                    let _ = SetWindowPos(
                        live.hwnd,
                        Some(insert_after),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
            let w = (item.rect.right - item.rect.left).max(1) as u32;
            let h = (item.rect.bottom - item.rect.top).max(1) as u32;
            let _ = paint_widget(
                gfx,
                &live.root,
                &mut live.layers,
                live.kind,
                live.size,
                w,
                h,
                live.scale,
                &self.data,
                strings,
            );
        }
    }

    pub fn set_desktop_focused(&mut self, gfx: &Gfx, focused: bool, strings: &Strings) {
        if self.desktop_focused == focused {
            return;
        }
        self.desktop_focused = focused;
        let next_dimmed = self.style == DesktopWidgetStyle::Auto && !focused;
        if self.data.dimmed == next_dimmed {
            return;
        }
        self.data.dimmed = next_dimmed;
        self.repaint_all(gfx, strings);
    }

    pub fn update_data(
        &mut self,
        gfx: &Gfx,
        mut data: WidgetDataSnapshot,
        strings: &Strings,
        kinds_filter: Option<&[DesktopWidgetKind]>,
    ) {
        if !self.enabled || self.live.is_empty() {
            return;
        }
        data.dimmed = self.style == DesktopWidgetStyle::Auto && !self.desktop_focused;
        for live in &mut self.live {
            if kinds_filter.is_some_and(|kinds| !kinds.contains(&live.kind)) {
                continue;
            }
            if self.data.same_for_kind(&data, live.kind) {
                continue;
            }
            let w = (live.rect.right - live.rect.left).max(1) as u32;
            let h = (live.rect.bottom - live.rect.top).max(1) as u32;
            let _ = paint_widget(
                gfx,
                &live.root,
                &mut live.layers,
                live.kind,
                live.size,
                w,
                h,
                live.scale,
                &data,
                strings,
            );
        }
        self.data = data;
    }

    pub fn repaint_all(&mut self, gfx: &Gfx, strings: &Strings) {
        if !self.enabled {
            return;
        }
        for live in &mut self.live {
            let w = (live.rect.right - live.rect.left).max(1) as u32;
            let h = (live.rect.bottom - live.rect.top).max(1) as u32;
            let _ = paint_widget(
                gfx,
                &live.root,
                &mut live.layers,
                live.kind,
                live.size,
                w,
                h,
                live.scale,
                &self.data,
                strings,
            );
        }
    }

    pub fn refresh_backdrops(&self, gfx: &Gfx) {
        for live in &self.live {
            let _ = gfx.refresh_window_backdrops(live.hwnd, &live.root);
        }
    }

    pub fn reset_backdrops(&self, gfx: &Gfx) {
        for live in &self.live {
            let _ = gfx.reset_window_backdrops(live.hwnd, &live.root);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_live_widget(
    gfx: &Gfx,
    owner: HWND,
    index: usize,
    item: &ResolvedWidget,
    locked: bool,
    data: &WidgetDataSnapshot,
    strings: &Strings,
    context_msg: u32,
    moved_msg: u32,
    media_msg: u32,
) -> Result<LiveWidget> {
    register_widget_class();

    let state = Rc::new(RefCell::new(WidgetWinState {
        hwnd: HWND::default(),
        owner,
        index,
        kind: item.kind,
        size: item.size,
        scale: item.scale.0,
        locked,
        rect: item.rect,
        context_msg,
        moved_msg,
        media_msg,
        drag: None,
    }));

    let raw_state = Rc::into_raw(state.clone());
    let width = (item.rect.right - item.rect.left).max(1);
    let height = (item.rect.bottom - item.rect.top).max(1);

    let instance = unsafe { GetModuleHandleW(None)? };
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            WIDGET_CLASS,
            w!("MuelleDesktopWidget"),
            WS_POPUP,
            item.rect.left,
            item.rect.top,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            Some(raw_state as *const std::ffi::c_void),
        )
    };
    let hwnd = match hwnd {
        Ok(hwnd) => hwnd,
        Err(err) => {
            unsafe {
                drop(Rc::from_raw(raw_state));
            }
            return Err(err.into());
        }
    };

    state.borrow_mut().hwnd = hwnd;

    if muelle_shell::system::is_windows_11() {
        let _ = muelle_shell::system::enable_host_backdrop(hwnd.0 as isize);
    }

    let target = unsafe {
        gfx.compositor
            .cast::<ICompositorDesktopInterop>()?
            .CreateDesktopWindowTarget(hwnd, false)?
    };
    let root = gfx.compositor.CreateContainerVisual()?;
    target.SetRoot(&root)?;
    let mut layers = WidgetLayers::new(gfx, &root)?;
    paint_widget(
        gfx,
        &root,
        &mut layers,
        item.kind,
        item.size,
        width as u32,
        height as u32,
        item.scale.0,
        data,
        strings,
    )?;

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            Some(desktop_insert_after(hwnd)),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }

    Ok(LiveWidget {
        id: item.id.clone(),
        kind: item.kind,
        size: item.size,
        monitor: item.monitor,
        col: item.col,
        row: item.row,
        rect: item.rect,
        scale: item.scale.0,
        hwnd,
        target,
        root,
        layers,
        state,
    })
}

/// Finds the Z-order anchor that keeps a desktop widget strictly above the
/// wallpaper/icons host (`Progman` / `WorkerW` containing `SHELLDLL_DefView`)
/// yet strictly below every normal application window.
fn desktop_insert_after(self_hwnd: HWND) -> HWND {
    // SAFETY: Read-only Win32 window enumeration on the shell desktop hosts.
    unsafe {
        let mut host = None;
        if let Ok(progman) = FindWindowW(w!("Progman"), None)
            && !progman.0.is_null()
            && FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
                .is_ok_and(|v| !v.0.is_null())
        {
            host = Some(progman);
        }
        if host.is_none() {
            let mut prev = None;
            while let Ok(worker) = FindWindowExW(None, prev, w!("WorkerW"), None) {
                if worker.0.is_null() {
                    break;
                }
                if FindWindowExW(Some(worker), None, w!("SHELLDLL_DefView"), None)
                    .is_ok_and(|v| !v.0.is_null())
                {
                    host = Some(worker);
                    break;
                }
                prev = Some(worker);
            }
        }
        let Some(shell_host) = host else {
            return HWND_BOTTOM;
        };
        let mut candidate = GetWindow(shell_host, GW_HWNDPREV);
        while let Ok(win) = candidate {
            if win.0.is_null() {
                break;
            }
            if win != self_hwnd && IsWindowVisible(win).as_bool() {
                let ex_style =
                    GetWindowLongPtrW(win, windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE)
                        as u32;
                if ex_style & WS_EX_TOPMOST.0 == 0 {
                    return win;
                }
            }
            candidate = GetWindow(win, GW_HWNDPREV);
        }
        HWND_NOTOPMOST
    }
}

fn register_widget_class() {
    REGISTER_WIDGET_CLASS.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(widget_wndproc),
            hInstance: instance.into(),
            lpszClassName: WIDGET_CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

fn lparam_point(lparam: LPARAM) -> POINT {
    let raw = lparam.0 as u32;
    POINT {
        x: (raw & 0xFFFF) as i16 as i32,
        y: ((raw >> 16) & 0xFFFF) as i16 as i32,
    }
}

unsafe extern "system" fn widget_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    const WM_NCCREATE: u32 = 0x0081;
    if msg == WM_NCCREATE {
        let cs = unsafe {
            &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW)
        };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WidgetWinState>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if msg == WM_NCDESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Rc::from_raw(ptr));
        }
        return LRESULT(0);
    }

    unsafe {
        Rc::increment_strong_count(ptr);
    }
    let state_rc = unsafe { Rc::from_raw(ptr) };
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_WINDOWPOSCHANGING => {
            // Keep desktop widgets above Progman/WorkerW but behind normal windows.
            let wp = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
            wp.flags &= !SWP_NOZORDER;
            wp.hwndInsertAfter = desktop_insert_after(hwnd);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            unsafe {
                if let Ok(cursor) = LoadCursorW(None, IDC_ARROW) {
                    let _ = SetCursor(Some(cursor));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let pt = lparam_point(lparam);
            let (kind, size, scale, rect, locked, owner, media_msg) = {
                let st = state_rc.borrow();
                (
                    st.kind,
                    st.size,
                    st.scale,
                    st.rect,
                    st.locked,
                    st.owner,
                    st.media_msg,
                )
            };
            let mut handled_media = false;
            if kind == DesktopWidgetKind::Media {
                let w = (rect.right - rect.left) as f32;
                let h = (rect.bottom - rect.top) as f32;
                for (hit, hit_rect) in media_hit_rects(size, w, h, scale) {
                    if unsafe { PtInRect(&hit_rect, pt).as_bool() } {
                        let action = match hit {
                            MediaHit::Prev => MediaAction::Prev,
                            MediaHit::PlayPause => MediaAction::PlayPause,
                            MediaHit::Next => MediaAction::Next,
                        };
                        unsafe {
                            let _ = PostMessageW(
                                Some(owner),
                                media_msg,
                                WPARAM(action as usize),
                                LPARAM(0),
                            );
                        }
                        handled_media = true;
                        break;
                    }
                }
            }
            if !handled_media && !locked {
                let mut cursor = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cursor);
                    let _ = SetCapture(hwnd);
                }
                state_rc.borrow_mut().drag = Some(DragState {
                    start_cursor: cursor,
                    start_rect: rect,
                    active: false,
                });
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut cursor = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut cursor);
            }
            let thresh_x = unsafe { GetSystemMetrics(SM_CXDRAG) }.max(4);
            let thresh_y = unsafe { GetSystemMetrics(SM_CYDRAG) }.max(4);
            let next_pos = {
                let mut st = state_rc.borrow_mut();
                if let Some(drag) = st.drag.as_mut() {
                    let dx = cursor.x - drag.start_cursor.x;
                    let dy = cursor.y - drag.start_cursor.y;
                    if !drag.active && (dx.abs() >= thresh_x || dy.abs() >= thresh_y) {
                        drag.active = true;
                    }
                    drag.active
                        .then_some((drag.start_rect.left + dx, drag.start_rect.top + dy))
                } else {
                    None
                }
            };
            if let Some((nx, ny)) = next_pos {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(desktop_insert_after(hwnd)),
                        nx,
                        ny,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (drag, owner, moved_msg, index) = {
                let mut st = state_rc.borrow_mut();
                (st.drag.take(), st.owner, st.moved_msg, st.index)
            };
            if let Some(drag) = drag {
                unsafe {
                    let _ = ReleaseCapture();
                }
                if drag.active {
                    let mut cursor = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut cursor);
                    }
                    let dx = cursor.x - drag.start_cursor.x;
                    let dy = cursor.y - drag.start_cursor.y;
                    let w = drag.start_rect.right - drag.start_rect.left;
                    let h = drag.start_rect.bottom - drag.start_rect.top;
                    let cx = drag.start_rect.left + dx + w / 2;
                    let cy = drag.start_rect.top + dy + h / 2;
                    let packed = ((cy as i16 as u16 as usize) << 16) | (cx as i16 as u16 as usize);
                    unsafe {
                        let _ = PostMessageW(
                            Some(owner),
                            moved_msg,
                            WPARAM(index),
                            LPARAM(packed as isize),
                        );
                    }
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let drag = state_rc.borrow_mut().drag.take();
            if let Some(drag) = drag
                && drag.active
            {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(desktop_insert_after(hwnd)),
                        drag.start_rect.left,
                        drag.start_rect.top,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (owner, context_msg, index) = {
                let st = state_rc.borrow();
                (st.owner, st.context_msg, st.index)
            };
            let mut cursor = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut cursor);
            }
            let packed =
                ((cursor.y as i16 as u16 as usize) << 16) | (cursor.x as i16 as u16 as usize);
            unsafe {
                let _ = PostMessageW(
                    Some(owner),
                    context_msg,
                    WPARAM(index),
                    LPARAM(packed as isize),
                );
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
