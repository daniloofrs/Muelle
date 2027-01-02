//! Capturing a live wallpaper host (such as Wallpaper Engine or Lively
//! Wallpaper) attached under `Progman` or a background `WorkerW` (#518).
//!
//! Unlike a whole-screen capture, `PrintWindow(..., PW_RENDERFULLCONTENT)` on
//! the desktop host window reads only the live wallpaper layer and ignores any
//! application windows on top of the desktop.

use std::{ffi::c_void, mem::size_of};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
            SelectObject,
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        System::Threading::GetCurrentProcessId,
        UI::WindowsAndMessaging::{
            EnumChildWindows, FindWindowExW, FindWindowW, GetWindowRect, GetWindowThreadProcessId,
            IsWindowVisible,
        },
    },
    core::{BOOL, w},
};

use crate::icons::IconImage;

const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);
const MAX_PREVIEW_SIDE: u32 = 384;
const MAX_HOST_PIXELS: u64 = 40_000_000;

/// Returns `true` when a third-party live wallpaper window is actively hosted
/// behind the desktop icons on `monitor`.
pub(super) fn has_host(monitor: RECT) -> bool {
    find_host(monitor).is_some()
}

/// Captures the live wallpaper hosted on `monitor`, downscaled to at most
/// [`MAX_PREVIEW_SIDE`] pixels per side. Returns `None` when no live wallpaper
/// is attached or if the capture fails, letting the caller fall back to the
/// static Windows wallpaper file.
pub(super) fn capture(monitor: RECT) -> Option<IconImage> {
    let host = find_host(monitor)?;
    let mut host_rect = RECT::default();
    // SAFETY: Read-only rect query on a live desktop host window.
    unsafe { GetWindowRect(host, &mut host_rect) }.ok()?;
    let width = host_rect.right - host_rect.left;
    let height = host_rect.bottom - host_rect.top;
    if width <= 0 || height <= 0 || (width as u64) * (height as u64) > MAX_HOST_PIXELS {
        return None;
    }

    struct ScreenDc(HDC);
    impl Drop for ScreenDc {
        fn drop(&mut self) {
            // SAFETY: Releases the screen DC acquired with `GetDC(None)`.
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
    struct MemDc(HDC);
    impl Drop for MemDc {
        fn drop(&mut self) {
            // SAFETY: Deletes our compatible memory DC.
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
    struct Dib(HBITMAP);
    impl Drop for Dib {
        fn drop(&mut self) {
            // SAFETY: Deletes our DIB section once unselected.
            unsafe {
                let _ = DeleteObject(HGDIOBJ::from(self.0));
            }
        }
    }
    struct Selected {
        dc: HDC,
        previous: HGDIOBJ,
    }
    impl Drop for Selected {
        fn drop(&mut self) {
            // SAFETY: Restores the DC's original bitmap before deletion.
            unsafe {
                let _ = SelectObject(self.dc, self.previous);
            }
        }
    }

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative height yields a top-down BGRA DIB matching `IconImage`.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    // SAFETY: All GDI handles are owned by the RAII guards above and released
    // in reverse order before returning. `bits` remains valid while `dib` is
    // alive and holds `width * height * 4` bytes.
    unsafe {
        let screen_dc = ScreenDc(GetDC(None));
        if screen_dc.0.is_invalid() {
            return None;
        }
        let mem_dc = MemDc(CreateCompatibleDC(Some(screen_dc.0)));
        if mem_dc.0.is_invalid() {
            return None;
        }
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib =
            Dib(CreateDIBSection(Some(mem_dc.0), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?);
        if bits.is_null() {
            return None;
        }
        let previous = SelectObject(mem_dc.0, HGDIOBJ::from(dib.0));
        if previous.is_invalid() {
            return None;
        }
        let _selected = Selected {
            dc: mem_dc.0,
            previous,
        };
        if !PrintWindow(host, mem_dc.0, PW_RENDERFULLCONTENT).as_bool() {
            return None;
        }
        let byte_len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), byte_len);
        crop_and_downscale(
            pixels,
            width as u32,
            height as u32,
            host_rect,
            monitor,
            MAX_PREVIEW_SIDE,
        )
    }
}

/// Finds the top-level desktop host (`WorkerW` or `Progman`) that holds a
/// visible third-party live wallpaper child window covering `monitor`.
///
/// Prefers a wallpaper-only `WorkerW` (no `SHELLDLL_DefView`) when present so
/// desktop icons are excluded, and checks `Progman` for Windows 11 24H2+
/// raised-desktop hosts.
fn find_host(monitor: RECT) -> Option<HWND> {
    // SAFETY: Read-only top-level window enumeration and PID queries.
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).ok()?;
        let mut shell_pid = 0u32;
        GetWindowThreadProcessId(progman, Some(&mut shell_pid));
        if shell_pid == 0 {
            return None;
        }
        let own_pid = GetCurrentProcessId();

        let mut after = None;
        while let Ok(worker) = FindWindowExW(None, after, w!("WorkerW"), None) {
            after = Some(worker);
            let mut pid = 0u32;
            GetWindowThreadProcessId(worker, Some(&mut pid));
            if pid != shell_pid || !IsWindowVisible(worker).as_bool() {
                continue;
            }
            if FindWindowExW(Some(worker), None, w!("SHELLDLL_DefView"), None).is_ok() {
                continue;
            }
            if has_foreign_child_covering(worker, shell_pid, own_pid, monitor) {
                return Some(worker);
            }
        }

        if IsWindowVisible(progman).as_bool()
            && has_foreign_child_covering(progman, shell_pid, own_pid, monitor)
        {
            return Some(progman);
        }
        None
    }
}

fn has_foreign_child_covering(root: HWND, shell_pid: u32, own_pid: u32, monitor: RECT) -> bool {
    struct Search {
        shell_pid: u32,
        own_pid: u32,
        monitor: RECT,
        found: bool,
    }
    unsafe extern "system" fn visit(child: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to `Search` on the caller's stack for the
        // duration of `EnumChildWindows`.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        // SAFETY: Read-only window queries on enumerated children.
        unsafe {
            if !IsWindowVisible(child).as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(child, Some(&mut pid));
            if pid == 0 || pid == search.shell_pid || pid == search.own_pid {
                return BOOL(1);
            }
            let mut rect = RECT::default();
            if GetWindowRect(child, &mut rect).is_ok() && covers_monitor(rect, search.monitor) {
                search.found = true;
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let mut search = Search {
        shell_pid,
        own_pid,
        monitor,
        found: false,
    };
    // SAFETY: Synchronous child enumeration with a live stack pointer.
    unsafe {
        let _ = EnumChildWindows(Some(root), Some(visit), LPARAM((&raw mut search) as isize));
    }
    search.found
}

/// Whether `child` covers at least 75% of both dimensions of `monitor`
/// (handles per-monitor wallpaper windows as well as single spanning ones).
fn covers_monitor(child: RECT, monitor: RECT) -> bool {
    let mon_w = monitor.right - monitor.left;
    let mon_h = monitor.bottom - monitor.top;
    if mon_w <= 0 || mon_h <= 0 {
        return false;
    }
    let inter_w = (child.right.min(monitor.right) - child.left.max(monitor.left)).max(0);
    let inter_h = (child.bottom.min(monitor.bottom) - child.top.max(monitor.top)).max(0);
    i64::from(inter_w) * 4 >= i64::from(mon_w) * 3 && i64::from(inter_h) * 4 >= i64::from(mon_h) * 3
}

/// Crops `monitor` out of a captured `host` BGRA surface and downscales it to
/// fit within `max_side`, forcing opaque alpha (`255`) for every pixel.
fn crop_and_downscale(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    host: RECT,
    monitor: RECT,
    max_side: u32,
) -> Option<IconImage> {
    if src_w == 0 || src_h == 0 || max_side == 0 {
        return None;
    }
    let needed = (src_w as usize)
        .checked_mul(src_h as usize)?
        .checked_mul(4)?;
    if bgra.len() < needed {
        return None;
    }
    let crop_left = (monitor.left - host.left).clamp(0, src_w as i32) as u32;
    let crop_top = (monitor.top - host.top).clamp(0, src_h as i32) as u32;
    let crop_right = (monitor.right - host.left).clamp(crop_left as i32, src_w as i32) as u32;
    let crop_bottom = (monitor.bottom - host.top).clamp(crop_top as i32, src_h as i32) as u32;
    let crop_w = crop_right.saturating_sub(crop_left);
    let crop_h = crop_bottom.saturating_sub(crop_top);
    if crop_w == 0 || crop_h == 0 {
        return None;
    }

    let divisor = crop_w.max(crop_h).max(max_side);
    let dst_w = ((u64::from(crop_w) * u64::from(max_side)) / u64::from(divisor)).max(1) as u32;
    let dst_h = ((u64::from(crop_h) * u64::from(max_side)) / u64::from(divisor)).max(1) as u32;

    let mut out = Vec::with_capacity((dst_w * dst_h * 4) as usize);
    for dy in 0..dst_h {
        let y0 = crop_top + (u64::from(dy) * u64::from(crop_h) / u64::from(dst_h)) as u32;
        let y1 = (crop_top + (u64::from(dy + 1) * u64::from(crop_h) / u64::from(dst_h)) as u32)
            .max(y0 + 1)
            .min(crop_bottom);
        for dx in 0..dst_w {
            let x0 = crop_left + (u64::from(dx) * u64::from(crop_w) / u64::from(dst_w)) as u32;
            let x1 = (crop_left
                + (u64::from(dx + 1) * u64::from(crop_w) / u64::from(dst_w)) as u32)
                .max(x0 + 1)
                .min(crop_right);
            let (mut sum_b, mut sum_g, mut sum_r, mut count) = (0u64, 0u64, 0u64, 0u64);
            for sy in y0..y1 {
                let row = sy as usize * src_w as usize;
                for sx in x0..x1 {
                    let offset = (row + sx as usize) * 4;
                    sum_b += u64::from(bgra[offset]);
                    sum_g += u64::from(bgra[offset + 1]);
                    sum_r += u64::from(bgra[offset + 2]);
                    count += 1;
                }
            }
            out.push((sum_b / count) as u8);
            out.push((sum_g / count) as u8);
            out.push((sum_r / count) as u8);
            out.push(255);
        }
    }
    Some(IconImage {
        width: dst_w,
        height: dst_h,
        bgra: out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn covers_monitor_accepts_per_monitor_and_spanning_live_wallpapers() {
        let primary = rect(0, 0, 1920, 1080);
        let left_display = rect(-1920, 0, 0, 1080);
        // Exact per-monitor child window.
        assert!(covers_monitor(primary, primary));
        assert!(covers_monitor(left_display, left_display));
        // Spanning live wallpaper across both displays.
        assert!(covers_monitor(rect(-1920, 0, 1920, 1080), primary));
        assert!(covers_monitor(rect(-1920, 0, 1920, 1080), left_display));
        // Unrelated display or small widget window is ignored.
        assert!(!covers_monitor(left_display, primary));
        assert!(!covers_monitor(rect(100, 100, 500, 400), primary));
    }

    #[test]
    fn crop_and_downscale_extracts_target_monitor_from_negative_multi_monitor_host() {
        // Two 8x4 monitors side-by-side: left (-8..0) is blue, right (0..8) is red.
        let host = rect(-8, 0, 8, 4);
        let mut bgra = Vec::with_capacity(16 * 4 * 4);
        for _y in 0..4 {
            for x in 0..16 {
                if x < 8 {
                    // Left monitor: blue with zero alpha (as GDI PrintWindow can leave).
                    bgra.extend_from_slice(&[240, 20, 10, 0]);
                } else {
                    // Right monitor: red.
                    bgra.extend_from_slice(&[10, 30, 220, 0]);
                }
            }
        }

        let Some(left) = crop_and_downscale(&bgra, 16, 4, host, rect(-8, 0, 0, 4), 4) else {
            panic!("left monitor crop missing");
        };
        assert_eq!((left.width, left.height), (4, 2));
        assert!(
            left.bgra
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| *px == [240, 20, 10, 255])
        );

        let Some(right) = crop_and_downscale(&bgra, 16, 4, host, rect(0, 0, 8, 4), 4) else {
            panic!("right monitor crop missing");
        };
        assert_eq!((right.width, right.height), (4, 2));
        assert!(
            right
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| *px == [10, 30, 220, 255])
        );
    }
}
