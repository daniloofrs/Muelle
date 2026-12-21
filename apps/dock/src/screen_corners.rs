//! Optional rounded display corners drawn as four tiny click-through
//! `WS_POPUP` layered windows per monitor (similar to Windhawk's
//! `monitor-rounded-edges` mod, without DWM injection or external tools).
//!
//! Each corner window covers only `R×R` physical pixels, renders a static
//! premultiplied BGRA bitmap via `UpdateLayeredWindow` only when radius, DPI,
//! or curve style changes, and uses zero timers and zero DirectComposition
//! targets (0% idle CPU). Windows hide automatically on any monitor showing a
//! fullscreen app, and are destroyed completely when the feature is disabled.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use anyhow::Result;
use muelle_config::ScreenCornerStyle;
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::Gdi::{
            AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
            CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
            HBITMAP, SelectObject,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, RegisterClassW,
            SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSIZE, SWP_SHOWWINDOW,
            SetWindowPos, ULW_ALPHA, UpdateLayeredWindow, WINDOW_EX_STYLE, WNDCLASSW,
            WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_EX_TOPMOST,
            WS_POPUP,
        },
    },
    core::w,
};

const CORNER_CLASS: windows::core::PCWSTR = w!("MuelleScreenCorner");
const CORNER_EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_LAYERED.0
        | WS_EX_TRANSPARENT.0
        | WS_EX_NOACTIVATE.0
        | WS_EX_TOOLWINDOW.0
        | WS_EX_TOPMOST.0,
);
const MIN_RADIUS_PX: i32 = 4;
const MAX_RADIUS_PX: i32 = 128;
const SUPERSAMPLE: usize = 4;

// Currently visible corner HWNDs on the UI thread, so the menu bar can keep
// top corners above itself immediately after its own `HWND_TOPMOST` raises.
thread_local! {
    static LIVE_VISIBLE_HWNDS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

static CLASS_REGISTERED: OnceLock<bool> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[cfg(test)]
const ALL_CORNERS: [Corner; 4] = [
    Corner::TopLeft,
    Corner::TopRight,
    Corner::BottomLeft,
    Corner::BottomRight,
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayCornerSpec {
    pub screen: RECT,
    pub scale: F32Bits,
    pub visible: bool,
}

/// Hashable/Eq wrapper for display DPI scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct F32Bits(u32);

impl F32Bits {
    pub fn new(value: f32) -> Self {
        Self(value.to_bits())
    }

    pub fn get(self) -> f32 {
        f32::from_bits(self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RenderKey {
    size: i32,
    style: ScreenCornerStyle,
}

struct CornerWindow {
    hwnd: HWND,
    corner: Corner,
    rendered: Option<RenderKey>,
    pos: Option<(i32, i32)>,
    visible: bool,
}

impl CornerWindow {
    fn create(corner: Corner) -> Result<Self> {
        ensure_class_registered();
        // SAFETY: Registers/uses a lightweight popup class and creates a tiny
        // click-through layered HWND owned by the dock UI thread.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None)?;
            CreateWindowExW(
                CORNER_EX_STYLE,
                CORNER_CLASS,
                w!("Muelle"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )?
        };
        Ok(Self {
            hwnd,
            corner,
            rendered: None,
            pos: None,
            visible: false,
        })
    }

    fn sync(&mut self, screen: RECT, key: RenderKey, visible: bool) -> Result<()> {
        let rect = corner_rect(screen, key.size, self.corner);
        let pos = (rect.left, rect.top);
        let needs_bitmap = self.rendered != Some(key);
        if needs_bitmap {
            apply_corner_bitmap(self.hwnd, pos, key, self.corner)?;
            self.rendered = Some(key);
            self.pos = Some(pos);
        }
        let needs_move = self.pos != Some(pos);
        let needs_vis = self.visible != visible;
        if needs_move || needs_vis || needs_bitmap {
            let mut flags = SWP_NOACTIVATE | SWP_NOREDRAW;
            if !needs_move {
                flags |= SWP_NOMOVE;
            }
            if !needs_bitmap {
                flags |= SWP_NOSIZE;
            }
            flags |= if visible {
                SWP_SHOWWINDOW
            } else {
                SWP_HIDEWINDOW
            };
            // SAFETY: `self.hwnd` is owned by this struct on the UI thread.
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    pos.0,
                    pos.1,
                    key.size,
                    key.size,
                    flags,
                )?;
            }
            self.pos = Some(pos);
            self.visible = visible;
        }
        Ok(())
    }

    fn raise(&self) {
        if !self.visible {
            return;
        }
        // SAFETY: `self.hwnd` is a live window owned by this struct on the UI thread.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOREDRAW,
            );
        }
    }
}

impl Drop for CornerWindow {
    fn drop(&mut self) {
        // SAFETY: Destroys the owned popup window on the UI thread.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

struct MonitorCorners {
    windows: [CornerWindow; 4],
}

impl MonitorCorners {
    fn create() -> Result<Self> {
        Ok(Self {
            windows: [
                CornerWindow::create(Corner::TopLeft)?,
                CornerWindow::create(Corner::TopRight)?,
                CornerWindow::create(Corner::BottomLeft)?,
                CornerWindow::create(Corner::BottomRight)?,
            ],
        })
    }

    fn sync(&mut self, screen: RECT, key: RenderKey, visible: bool) -> Result<()> {
        for window in &mut self.windows {
            window.sync(screen, key, visible)?;
        }
        Ok(())
    }

    fn raise(&self) {
        for window in &self.windows {
            window.raise();
        }
    }
}

/// Keyed by `(left, top, right, bottom)` so hot-plugging HDMI creates/removes
/// only the affected monitor's corner overlays.
type MonitorKey = (i32, i32, i32, i32);

#[derive(Default)]
pub struct ScreenCorners {
    monitors: HashMap<MonitorKey, MonitorCorners>,
}

impl ScreenCorners {
    pub fn sync(
        &mut self,
        enabled: bool,
        style: ScreenCornerStyle,
        radius_logical: u32,
        displays: &[DisplayCornerSpec],
    ) -> Result<()> {
        if !enabled || displays.is_empty() {
            self.clear();
            return Ok(());
        }

        let active_keys: Vec<MonitorKey> = displays.iter().map(|d| rect_key(d.screen)).collect();
        self.monitors.retain(|k, _| active_keys.contains(k));

        for spec in displays {
            let mkey = rect_key(spec.screen);
            let entry = match self.monitors.entry(mkey) {
                std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => v.insert(MonitorCorners::create()?),
            };
            let key = RenderKey {
                size: radius_px(radius_logical, spec.scale.get()),
                style,
            };
            entry.sync(spec.screen, key, spec.visible)?;
        }

        self.refresh_live_list();
        Ok(())
    }

    pub fn raise_all(&self) {
        for monitor in self.monitors.values() {
            monitor.raise();
        }
    }

    pub fn clear(&mut self) {
        self.monitors.clear();
        LIVE_VISIBLE_HWNDS.with(|list| list.borrow_mut().clear());
    }

    fn refresh_live_list(&self) {
        LIVE_VISIBLE_HWNDS.with(|list| {
            let mut list = list.borrow_mut();
            list.clear();
            for monitor in self.monitors.values() {
                for win in &monitor.windows {
                    if win.visible {
                        list.push(win.hwnd.0 as isize);
                    }
                }
            }
        });
    }
}

impl Drop for ScreenCorners {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Raises all currently visible screen-corner windows above `HWND_TOPMOST`
/// siblings (e.g., right after the menu bar repositions itself). Zero-cost
/// no-op when disabled or when no corners are visible.
pub fn raise_visible() {
    LIVE_VISIBLE_HWNDS.with(|list| {
        for &raw in list.borrow().iter() {
            let hwnd = HWND(raw as *mut _);
            // SAFETY: List contains only live corner HWNDs owned by `ScreenCorners`
            // on this UI thread, updated on every `sync()` and cleared on `clear()`/`Drop`.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOREDRAW,
                );
            }
        }
    });
}

fn ensure_class_registered() {
    CLASS_REGISTERED.get_or_init(|| {
        // SAFETY: Registers the lightweight popup window class once.
        unsafe {
            if let Ok(instance) = GetModuleHandleW(None) {
                let _ = RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(corner_wndproc),
                    hInstance: instance.into(),
                    lpszClassName: CORNER_CLASS,
                    ..Default::default()
                });
            }
        }
        true
    });
}

fn rect_key(rect: RECT) -> MonitorKey {
    (rect.left, rect.top, rect.right, rect.bottom)
}

fn radius_px(logical: u32, scale: f32) -> i32 {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    ((logical as f32) * scale)
        .round()
        .clamp(MIN_RADIUS_PX as f32, MAX_RADIUS_PX as f32) as i32
}

fn corner_rect(screen: RECT, size: i32, corner: Corner) -> RECT {
    match corner {
        Corner::TopLeft => RECT {
            left: screen.left,
            top: screen.top,
            right: screen.left + size,
            bottom: screen.top + size,
        },
        Corner::TopRight => RECT {
            left: screen.right - size,
            top: screen.top,
            right: screen.right,
            bottom: screen.top + size,
        },
        Corner::BottomLeft => RECT {
            left: screen.left,
            top: screen.bottom - size,
            right: screen.left + size,
            bottom: screen.bottom,
        },
        Corner::BottomRight => RECT {
            left: screen.right - size,
            top: screen.bottom - size,
            right: screen.right,
            bottom: screen.bottom,
        },
    }
}

/// Generates a premultiplied BGRA 32-bit alpha mask (`#000000` with variable alpha)
/// for the given corner by mirroring a single `TopLeft` supersampled evaluation.
fn build_corner_bgra(size: i32, style: ScreenCornerStyle, corner: Corner) -> Vec<u8> {
    let s = size.max(1) as usize;
    let r = s as f32;
    let inv_samples = 1.0 / (SUPERSAMPLE * SUPERSAMPLE) as f32;
    let mut top_left_alpha = vec![0u8; s * s];

    for y in 0..s {
        for x in 0..s {
            let mut outside = 0u32;
            for sy in 0..SUPERSAMPLE {
                let py = y as f32 + (sy as f32 + 0.5) / SUPERSAMPLE as f32;
                let dy = (r - py).max(0.0) / r;
                for sx in 0..SUPERSAMPLE {
                    let px = x as f32 + (sx as f32 + 0.5) / SUPERSAMPLE as f32;
                    let dx = (r - px).max(0.0) / r;
                    let metric = match style {
                        ScreenCornerStyle::Circle => dx * dx + dy * dy,
                        // Superellipse n = 4 gives a continuous macOS-like squircle arc.
                        ScreenCornerStyle::Squircle => {
                            let dx2 = dx * dx;
                            let dy2 = dy * dy;
                            dx2 * dx2 + dy2 * dy2
                        }
                    };
                    if metric > 1.0 {
                        outside += 1;
                    }
                }
            }
            let alpha = (outside as f32 * inv_samples * 255.0).round().clamp(0.0, 255.0) as u8;
            top_left_alpha[y * s + x] = alpha;
        }
    }

    let mut bgra = vec![0u8; s * s * 4];
    for y in 0..s {
        let src_y = match corner {
            Corner::TopLeft | Corner::TopRight => y,
            Corner::BottomLeft | Corner::BottomRight => s - 1 - y,
        };
        for x in 0..s {
            let src_x = match corner {
                Corner::TopLeft | Corner::BottomLeft => x,
                Corner::TopRight | Corner::BottomRight => s - 1 - x,
            };
            let alpha = top_left_alpha[src_y * s + src_x];
            let idx = (y * s + x) * 4;
            // Premultiplied black: B=0, G=0, R=0, A=alpha.
            bgra[idx + 3] = alpha;
        }
    }
    bgra
}

fn apply_corner_bitmap(hwnd: HWND, pos: (i32, i32), key: RenderKey, corner: Corner) -> Result<()> {
    let pixels = build_corner_bgra(key.size, key.style, corner);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: key.size,
            // Negative height = top-down DIB matching `build_corner_bgra` row order.
            biHeight: -key.size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    // SAFETY: Creates a temporary memory DC and 32-bit DIB section, copies the
    // premultiplied BGRA corner mask into it, pushes it via `UpdateLayeredWindow`,
    // and releases all GDI handles immediately.
    unsafe {
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            anyhow::bail!("CreateCompatibleDC failed for screen corner");
        }
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bitmap: HBITMAP = match CreateDIBSection(Some(mem_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) => bmp,
            Err(err) => {
                let _ = DeleteDC(mem_dc);
                return Err(err.into());
            }
        };
        if bits.is_null() {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(mem_dc);
            anyhow::bail!("CreateDIBSection returned null buffer");
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len());
        let old = SelectObject(mem_dc, bitmap.into());
        let dst = POINT { x: pos.0, y: pos.1 };
        let size = SIZE {
            cx: key.size,
            cy: key.size,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let result = UpdateLayeredWindow(
            hwnd,
            None,
            Some(&dst),
            Some(&size),
            Some(mem_dc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(mem_dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        result?;
    }
    Ok(())
}

unsafe extern "system" fn corner_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Standard fallback for a static click-through layered popup window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circle_and_squircle_masks_keep_corner_opaque_and_inner_transparent() {
        for style in [ScreenCornerStyle::Circle, ScreenCornerStyle::Squircle] {
            let size = 16;
            for corner in ALL_CORNERS {
                let bgra = build_corner_bgra(size, style, corner);
                assert_eq!(bgra.len(), (size * size * 4) as usize);
                let alpha_at = |x: usize, y: usize| bgra[(y * size as usize + x) * 4 + 3];
                let s = size as usize - 1;
                match corner {
                    Corner::TopLeft => {
                        assert_eq!(alpha_at(0, 0), 255);
                        assert_eq!(alpha_at(s, s), 0);
                    }
                    Corner::TopRight => {
                        assert_eq!(alpha_at(s, 0), 255);
                        assert_eq!(alpha_at(0, s), 0);
                    }
                    Corner::BottomLeft => {
                        assert_eq!(alpha_at(0, s), 255);
                        assert_eq!(alpha_at(s, 0), 0);
                    }
                    Corner::BottomRight => {
                        assert_eq!(alpha_at(s, s), 255);
                        assert_eq!(alpha_at(0, 0), 0);
                    }
                }
            }
        }
    }

    #[test]
    fn squircle_leaves_more_visible_screen_than_circle() {
        let size = 32;
        let circle = build_corner_bgra(size, ScreenCornerStyle::Circle, Corner::TopLeft);
        let squircle = build_corner_bgra(size, ScreenCornerStyle::Squircle, Corner::TopLeft);
        let circle_opaque: u32 = circle.iter().skip(3).step_by(4).map(|&a| u32::from(a)).sum();
        let squircle_opaque: u32 = squircle.iter().skip(3).step_by(4).map(|&a| u32::from(a)).sum();
        assert!(
            squircle_opaque < circle_opaque,
            "expected squircle ({squircle_opaque}) to cover less corner area than circle ({circle_opaque})"
        );
    }

    #[test]
    fn corner_rects_align_with_monitor_edges() {
        let screen = RECT {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        let tl = corner_rect(screen, 16, Corner::TopLeft);
        let tr = corner_rect(screen, 16, Corner::TopRight);
        let bl = corner_rect(screen, 16, Corner::BottomLeft);
        let br = corner_rect(screen, 16, Corner::BottomRight);
        assert_eq!((tl.left, tl.top, tl.right, tl.bottom), (1920, 0, 1936, 16));
        assert_eq!((tr.left, tr.top, tr.right, tr.bottom), (3824, 0, 3840, 16));
        assert_eq!((bl.left, bl.top, bl.right, bl.bottom), (1920, 1064, 1936, 1080));
        assert_eq!((br.left, br.top, br.right, br.bottom), (3824, 1064, 3840, 1080));
    }
}
