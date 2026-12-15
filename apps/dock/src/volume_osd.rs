//! Apple-style Liquid Glass volume OSD overlay triggered by hardware volume keys.
//!
//! Owns an independent click-through topmost popup (`MuelleVolumeOsd`) so it
//! never steals focus from games, fullscreen apps, or other windows.

use std::sync::Once;

use anyhow::Result;
use muelle_config::VolumeOsdPosition;
use muelle_shell::{status::Volume, system};
use windows::{
    UI::{
        Color,
        Composition::{
            CompositionRoundedRectangleGeometry, ContainerVisual, Desktop::DesktopWindowTarget,
        },
    },
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        System::{LibraryLoader::GetModuleHandleW, WinRT::Composition::ICompositorDesktopInterop},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, HTTRANSPARENT,
            HWND_TOPMOST, KillTimer, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
            SetTimer, SetWindowPos, ShowWindow, WM_NCHITTEST, WM_TIMER, WNDCLASSW, WS_EX_LAYERED,
            WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            WS_EX_TRANSPARENT, WS_POPUP,
        },
    },
    core::{Interface, PCWSTR, w},
};
use windows_numerics::{Vector2, Vector3};

use crate::{
    gfx::{Gfx, Ink},
    menubar::glyph,
};

const OSD_CLASS: PCWSTR = w!("MuelleVolumeOsd");
const OSD_WIDTH: f32 = 224.0;
const OSD_HEIGHT: f32 = 48.0;
const OSD_TOP_OFFSET: f32 = 48.0;
const OSD_BOTTOM_OFFSET: f32 = 84.0;
const OSD_SIDE_OFFSET: f32 = 20.0;
const OSD_HIDE_TIMER: usize = 15;
const OSD_HIDE_DELAY_MS: u32 = 1_400;

static REGISTER_OSD_CLASS: Once = Once::new();

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color {
        A: a,
        R: r,
        G: g,
        B: b,
    }
}

/// Computes the physical-pixel rectangle of the Volume OSD pill on `monitor`
/// according to `position`.
#[must_use]
pub fn osd_frame_rect(monitor: RECT, scale: f32, position: VolumeOsdPosition) -> RECT {
    let scale = scale.max(0.5);
    let width = (OSD_WIDTH * scale).round() as i32;
    let height = (OSD_HEIGHT * scale).round() as i32;
    let top_margin = (OSD_TOP_OFFSET * scale).round() as i32;
    let bottom_margin = (OSD_BOTTOM_OFFSET * scale).round() as i32;
    let side_margin = (OSD_SIDE_OFFSET * scale).round() as i32;

    let monitor_width = (monitor.right - monitor.left).max(width);
    let left = match position {
        VolumeOsdPosition::Top | VolumeOsdPosition::Bottom => {
            monitor.left + (monitor_width - width) / 2
        }
        VolumeOsdPosition::TopLeft | VolumeOsdPosition::BottomLeft => (monitor.left + side_margin)
            .min(monitor.right - width)
            .max(monitor.left),
        VolumeOsdPosition::TopRight | VolumeOsdPosition::BottomRight => {
            (monitor.right - side_margin - width).max(monitor.left)
        }
    };
    let top = match position {
        VolumeOsdPosition::Top | VolumeOsdPosition::TopLeft | VolumeOsdPosition::TopRight => {
            (monitor.top + top_margin)
                .min(monitor.bottom - height - 8)
                .max(monitor.top)
        }
        VolumeOsdPosition::Bottom
        | VolumeOsdPosition::BottomLeft
        | VolumeOsdPosition::BottomRight => {
            (monitor.bottom - bottom_margin - height).max(monitor.top + 8)
        }
    };
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// Returns the monitor under the cursor (or the primary monitor).
#[must_use]
pub fn active_monitor() -> Option<system::Monitor> {
    let mut pt = POINT::default();
    // SAFETY: GetCursorPos writes to a valid stack-allocated POINT.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    system::monitor_at(pt).or_else(system::primary_monitor)
}

/// Click-through DirectComposition overlay for the hardware volume OSD.
pub struct VolumeOsd {
    hwnd: HWND,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
}

impl VolumeOsd {
    /// Creates the hidden, click-through overlay window and its composition target.
    pub fn new(gfx: &Gfx) -> Result<Self> {
        let instance = unsafe { GetModuleHandleW(None)? };
        REGISTER_OSD_CLASS.call_once(|| {
            // SAFETY: Registers a static WndProc for MuelleVolumeOsd once per process.
            unsafe {
                let _ = RegisterClassW(&WNDCLASSW {
                    hInstance: instance.into(),
                    lpszClassName: OSD_CLASS,
                    lpfnWndProc: Some(osd_wnd_proc),
                    ..Default::default()
                });
            }
        });

        let hwnd = unsafe {
            // SAFETY: Standard popup layered/transparent/no-activate window owned by this thread.
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                OSD_CLASS,
                w!(""),
                WS_POPUP,
                -32000,
                -32000,
                1,
                1,
                None,
                None,
                Some(instance.into()),
                None,
            )?
        };

        let _ = system::enable_host_backdrop(hwnd.0 as isize);
        system::set_window_transitions(hwnd.0 as isize, false);

        // SAFETY: `hwnd` is alive on this thread and will be destroyed in `Drop`.
        let target = unsafe {
            gfx.compositor
                .cast::<ICompositorDesktopInterop>()?
                .CreateDesktopWindowTarget(hwnd, true)?
        };
        let root = gfx.compositor.CreateContainerVisual()?;
        target.SetRoot(&root)?;

        Ok(Self {
            hwnd,
            _target: target,
            root,
        })
    }

    /// Shows or updates the OSD pill on `monitor` and resets its auto-hide timer.
    pub fn show(
        &mut self,
        gfx: &Gfx,
        volume: Volume,
        monitor: system::Monitor,
        light: bool,
        position: VolumeOsdPosition,
    ) -> Result<()> {
        let scale = monitor.scale;
        let rect = osd_frame_rect(monitor.screen, scale, position);
        let width = (rect.right - rect.left) as f32;
        let height = (rect.bottom - rect.top) as f32;

        self.root.SetSize(Vector2::new(width, height))?;
        self.render(gfx, volume, scale, width, height, light)?;

        // SAFETY: Repositions without activating or stealing focus, and arms auto-hide timer.
        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
            SetTimer(Some(self.hwnd), OSD_HIDE_TIMER, OSD_HIDE_DELAY_MS, None);
        }
        Ok(())
    }

    /// Immediately hides the OSD window and cancels its timer.
    pub fn hide(&mut self) {
        // SAFETY: `self.hwnd` is owned by this thread.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), OSD_HIDE_TIMER);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn render(
        &self,
        gfx: &Gfx,
        volume: Volume,
        scale: f32,
        width: f32,
        height: f32,
        light: bool,
    ) -> Result<()> {
        let c = &gfx.compositor;
        let layers = self.root.Children()?;
        layers.RemoveAll()?;

        let px = |v: f32| (v * scale).round();
        let radius = height / 2.0;

        // Liquid Glass pill background with clipped rounded geometry.
        let clip_geom: CompositionRoundedRectangleGeometry = c.CreateRoundedRectangleGeometry()?;
        clip_geom.SetSize(Vector2::new(width, height))?;
        clip_geom.SetCornerRadius(Vector2::new(radius, radius))?;
        let clip = c.CreateGeometricClipWithGeometry(&clip_geom)?;

        let glass = c.CreateSpriteVisual()?;
        glass.SetSize(Vector2::new(width, height))?;
        glass.SetClip(&clip)?;
        let tint = if light {
            rgba(248, 250, 255, 118)
        } else {
            rgba(24, 28, 36, 138)
        };
        if let Ok(brush) = gfx.liquid_glass_brush(16.0, 1.35, tint) {
            glass.SetBrush(&brush)?;
        } else {
            glass.SetBrush(&c.CreateColorBrushWithColor(tint)?)?;
        }
        layers.InsertAtTop(&glass)?;

        // Subtle specular rim border.
        let border_geom = c.CreateRoundedRectangleGeometry()?;
        border_geom.SetOffset(Vector2::new(0.5, 0.5))?;
        border_geom.SetSize(Vector2::new(
            (width - 1.0).max(0.0),
            (height - 1.0).max(0.0),
        ))?;
        border_geom.SetCornerRadius(Vector2::new(radius, radius))?;
        let border_shape = c.CreateSpriteShapeWithGeometry(&border_geom)?;
        let border_color = if light {
            rgba(255, 255, 255, 115)
        } else {
            rgba(228, 238, 255, 48)
        };
        border_shape.SetStrokeBrush(&c.CreateColorBrushWithColor(border_color)?)?;
        border_shape.SetStrokeThickness(1.0)?;
        let border_vis = c.CreateShapeVisual()?;
        border_vis.SetSize(Vector2::new(width, height))?;
        border_vis.Shapes()?.Append(&border_shape)?;
        layers.InsertAtTop(&border_vis)?;

        let ink = if light { Ink::Dark } else { Ink::Light };
        let speaker = if volume.muted {
            glyph::MUTE
        } else {
            glyph::VOLUME[usize::from(volume.level.min(3))]
        };
        let icon = gfx.glyph_brush(&[(speaker, 1.0)], scale * 1.05, ink)?;
        let icon_x = px(16.0);
        let icon_vis = c.CreateSpriteVisual()?;
        icon_vis.SetSize(Vector2::new(icon.width, icon.height))?;
        icon_vis.SetOffset(Vector3::new(
            icon_x,
            ((height - icon.height) / 2.0).round(),
            0.0,
        ))?;
        icon_vis.SetBrush(&icon.brush)?;
        if volume.muted {
            icon_vis.SetOpacity(0.68)?;
        }
        layers.InsertAtTop(&icon_vis)?;

        let pct_text = if volume.muted {
            "0%".to_owned()
        } else {
            format!("{}%", volume.percent)
        };
        let label = gfx.text_brush_sized(&pct_text, scale, 12.0, true, ink)?;
        let label_x = width - px(16.0) - label.width;
        let label_vis = c.CreateSpriteVisual()?;
        label_vis.SetSize(Vector2::new(label.width, label.height))?;
        label_vis.SetOffset(Vector3::new(
            label_x.round(),
            ((height - label.height) / 2.0).round(),
            0.0,
        ))?;
        label_vis.SetBrush(&label.brush)?;
        label_vis.SetOpacity(if volume.muted { 0.55 } else { 0.92 })?;
        layers.InsertAtTop(&label_vis)?;

        // Rounded volume track between speaker icon and percentage.
        let track_left = icon_x + icon.width + px(12.0);
        let track_right = (label_x - px(12.0)).max(track_left + px(24.0));
        let track_width = track_right - track_left;
        let track_height = px(5.0).max(4.0);
        let track_top = ((height - track_height) / 2.0).round();
        let track_radius = track_height / 2.0;

        let track_geom = c.CreateRoundedRectangleGeometry()?;
        track_geom.SetSize(Vector2::new(track_width, track_height))?;
        track_geom.SetCornerRadius(Vector2::new(track_radius, track_radius))?;
        let track_shape = c.CreateSpriteShapeWithGeometry(&track_geom)?;
        let track_bg = if light {
            rgba(0, 0, 0, 38)
        } else {
            rgba(255, 255, 255, 42)
        };
        track_shape.SetFillBrush(&c.CreateColorBrushWithColor(track_bg)?)?;
        let track_vis = c.CreateShapeVisual()?;
        track_vis.SetSize(Vector2::new(track_width, track_height))?;
        track_vis.SetOffset(Vector3::new(track_left.round(), track_top, 0.0))?;
        track_vis.Shapes()?.Append(&track_shape)?;
        layers.InsertAtTop(&track_vis)?;

        let fill_frac = if volume.muted {
            0.0
        } else {
            f32::from(volume.percent.min(100)) / 100.0
        };
        let fill_width = (track_width * fill_frac).round();
        if fill_width > 0.0 {
            let fill_geom = c.CreateRoundedRectangleGeometry()?;
            fill_geom.SetSize(Vector2::new(fill_width, track_height))?;
            fill_geom.SetCornerRadius(Vector2::new(track_radius, track_radius))?;
            let fill_shape = c.CreateSpriteShapeWithGeometry(&fill_geom)?;
            let fill_color = if light {
                rgba(24, 24, 28, 220)
            } else {
                rgba(255, 255, 255, 238)
            };
            fill_shape.SetFillBrush(&c.CreateColorBrushWithColor(fill_color)?)?;
            let fill_vis = c.CreateShapeVisual()?;
            fill_vis.SetSize(Vector2::new(fill_width, track_height))?;
            fill_vis.SetOffset(Vector3::new(track_left.round(), track_top, 0.0))?;
            fill_vis.Shapes()?.Append(&fill_shape)?;
            layers.InsertAtTop(&fill_vis)?;
        }

        Ok(())
    }
}

impl Drop for VolumeOsd {
    fn drop(&mut self) {
        let _ = self._target.SetRoot(None);
        // SAFETY: `self.hwnd` is owned by this struct on the UI thread.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), OSD_HIDE_TIMER);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn osd_wnd_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_TIMER if w.0 == OSD_HIDE_TIMER => {
            // SAFETY: Auto-hide timer belongs to this OSD window.
            unsafe {
                let _ = KillTimer(Some(hwnd), OSD_HIDE_TIMER);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        // SAFETY: Default handling for other window messages.
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osd_frame_rect_positions_on_primary_and_secondary_monitors() {
        let primary = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let rect = osd_frame_rect(primary, 1.0, VolumeOsdPosition::Bottom);
        assert_eq!(rect.right - rect.left, 224);
        assert_eq!(rect.bottom - rect.top, 48);
        assert_eq!(rect.left, (1920 - 224) / 2);
        assert_eq!(rect.bottom, 1080 - 84);

        let top = osd_frame_rect(primary, 1.0, VolumeOsdPosition::Top);
        assert_eq!(top.left, (1920 - 224) / 2);
        assert_eq!(top.top, 48);

        let top_left = osd_frame_rect(primary, 1.0, VolumeOsdPosition::TopLeft);
        assert_eq!(top_left.left, 20);
        assert_eq!(top_left.top, 48);

        let top_right = osd_frame_rect(primary, 1.0, VolumeOsdPosition::TopRight);
        assert_eq!(top_right.right, 1920 - 20);
        assert_eq!(top_right.top, 48);

        let bottom_left = osd_frame_rect(primary, 1.0, VolumeOsdPosition::BottomLeft);
        assert_eq!(bottom_left.left, 20);
        assert_eq!(bottom_left.bottom, 1080 - 84);

        let bottom_right = osd_frame_rect(primary, 1.0, VolumeOsdPosition::BottomRight);
        assert_eq!(bottom_right.right, 1920 - 20);
        assert_eq!(bottom_right.bottom, 1080 - 84);

        let secondary = RECT {
            left: -2560,
            top: 0,
            right: 0,
            bottom: 1600,
        };
        let rect2 = osd_frame_rect(secondary, 1.5, VolumeOsdPosition::Bottom);
        assert_eq!(rect2.right - rect2.left, 336);
        assert_eq!(rect2.bottom - rect2.top, 72);
        assert_eq!(rect2.left, -2560 + (2560 - 336) / 2);
        assert_eq!(rect2.bottom, 1600 - 126);
    }
}
