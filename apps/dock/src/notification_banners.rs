//! macOS-style floating Liquid Glass notification banner stack.
//!
//! Owns an independent topmost popup (`MuelleNotifBanners`) that never steals
//! focus (`WS_EX_NOACTIVATE`), lets clicks pass through outside visible cards
//! (`HTTRANSPARENT`), stacks up to 3 banners, pauses expiry on hover, shows a
//! circular `×` close button on hover, and posts `click_msg` to `owner` when
//! a banner body is clicked.

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::Once,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use muelle_config::NotificationPosition;
use muelle_shell::{
    icons::{self, IconImage},
    imagery, names,
    notifications::ToastNotification,
    system,
};
use windows::{
    UI::{
        Color,
        Composition::{
            CompositionRoundedRectangleGeometry, ContainerVisual, Desktop::DesktopWindowTarget,
        },
    },
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::ScreenToClient,
        System::{LibraryLoader::GetModuleHandleW, WinRT::Composition::ICompositorDesktopInterop},
        UI::{
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW,
                HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, KillTimer, MA_NOACTIVATE, PostMessageW,
                RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetTimer,
                SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_LBUTTONUP, WM_MOUSEACTIVATE,
                WM_MOUSEMOVE, WM_NCDESTROY, WM_NCHITTEST, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
                WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_POPUP,
            },
        },
    },
    core::{Interface, PCWSTR, w},
};
use windows_numerics::{Vector2, Vector3};

use crate::{
    gfx::{Gfx, Ink},
    strings,
};

const BANNER_CLASS: PCWSTR = w!("MuelleNotifBanners");
const MAX_VISIBLE_BANNERS: usize = 3;
const BANNER_WIDTH: f32 = 344.0;
const BANNER_HEIGHT: f32 = 76.0;
const BANNER_GAP: f32 = 10.0;
const TOP_OFFSET: f32 = 42.0;
const BOTTOM_OFFSET: f32 = 84.0;
const SIDE_OFFSET: f32 = 16.0;
const BANNER_LIFETIME: Duration = Duration::from_secs(5);
const TICK_TIMER_ID: usize = 21;
const TICK_INTERVAL_MS: u32 = 250;
const WM_MOUSELEAVE: u32 = 0x02A3;

static REGISTER_BANNER_CLASS: Once = Once::new();

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color {
        A: a,
        R: r,
        G: g,
        B: b,
    }
}

/// Computes the physical-pixel bounding rectangle for `count` stacked banners
/// on `monitor` according to `position`.
#[must_use]
pub fn banner_stack_rect(
    monitor: RECT,
    scale: f32,
    position: NotificationPosition,
    count: usize,
) -> RECT {
    let scale = scale.max(0.5);
    let visible = count.clamp(1, MAX_VISIBLE_BANNERS);
    let width = (BANNER_WIDTH * scale).round() as i32;
    let card_h = (BANNER_HEIGHT * scale).round() as i32;
    let gap = (BANNER_GAP * scale).round() as i32;
    let total_h = visible as i32 * card_h + (visible as i32 - 1) * gap;
    let top_margin = (TOP_OFFSET * scale).round() as i32;
    let bottom_margin = (BOTTOM_OFFSET * scale).round() as i32;
    let side_margin = (SIDE_OFFSET * scale).round() as i32;

    let left = match position {
        NotificationPosition::TopRight | NotificationPosition::BottomRight => {
            (monitor.right - side_margin - width).max(monitor.left)
        }
        NotificationPosition::TopLeft | NotificationPosition::BottomLeft => (monitor.left
            + side_margin)
            .min(monitor.right - width)
            .max(monitor.left),
    };
    let top = match position {
        NotificationPosition::TopRight | NotificationPosition::TopLeft => (monitor.top
            + top_margin)
            .min(monitor.bottom - total_h - 8)
            .max(monitor.top),
        NotificationPosition::BottomRight | NotificationPosition::BottomLeft => {
            (monitor.bottom - bottom_margin - total_h).max(monitor.top + 8)
        }
    };
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + total_h,
    }
}

/// Formats a notification arrival timestamp into a short relative string.
#[must_use]
pub fn format_relative_time(arrival_unix_secs: i64, now_label: &str) -> String {
    if arrival_unix_secs <= 0 {
        return now_label.to_owned();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let delta = (now - arrival_unix_secs).max(0);
    if delta < 60 {
        now_label.to_owned()
    } else if delta < 3_600 {
        format!("{}m", delta / 60)
    } else if delta < 86_400 {
        format!("{}h", delta / 3_600)
    } else {
        format!("{}d", delta / 86_400)
    }
}

/// Resolves human-friendly display name and icon for a Windows `AppUserModelID`.
pub fn resolve_app_meta(app_id: &str, icon_px: u32) -> (String, Option<IconImage>) {
    let target = if app_id.contains('\\') || app_id.starts_with("shell:") {
        app_id.to_owned()
    } else {
        format!("shell:AppsFolder\\{app_id}")
    };
    let display = names::shell_display_name(&target)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            let fallback = names::display_name(app_id);
            if let Some((pkg, _)) = fallback.split_once('!') {
                pkg.split('.').next_back().unwrap_or(pkg).to_owned()
            } else {
                fallback
            }
        });
    let icon = icons::load_icon(&target, icon_px)
        .ok()
        .or_else(|| icons::load_icon(app_id, icon_px).ok());
    (display, icon)
}

/// Loads and decodes a local toast attachment image into an `IconImage`.
pub fn load_toast_thumbnail(path: &str, size: u32) -> Option<IconImage> {
    let bytes = std::fs::read(path).ok()?;
    imagery::decode(&bytes, size, 4096 * 4096)
}

/// Splits body text into at most two lines of roughly `max_chars` characters.
#[must_use]
pub fn split_body_lines(body: &str, max_chars: usize) -> (String, Option<String>) {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= max_chars {
        return (trimmed.to_owned(), None);
    }
    let split_at = chars[..max_chars]
        .iter()
        .rposition(|c| c.is_whitespace())
        .filter(|&idx| idx > max_chars / 3)
        .unwrap_or(max_chars);
    let line1: String = chars[..split_at].iter().collect();
    let rest: String = chars[split_at..].iter().collect();
    let line2 = rest.trim().to_owned();
    (
        line1.trim_end().to_owned(),
        (!line2.is_empty()).then_some(line2),
    )
}

#[derive(Clone)]
struct ActiveBanner {
    notif: ToastNotification,
    elapsed: Duration,
    last_tick: Instant,
}

#[derive(Clone, Copy)]
struct CardRect {
    id: i64,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    close_left: f32,
    close_top: f32,
    close_right: f32,
    close_bottom: f32,
}

struct CachedMeta {
    name: String,
    icon: Option<IconImage>,
}

struct BannerInner {
    hwnd: HWND,
    owner: HWND,
    click_msg: u32,
    gfx: Gfx,
    root: ContainerVisual,
    active: VecDeque<ActiveBanner>,
    cards: Vec<CardRect>,
    hovered_id: Option<i64>,
    monitor: system::Monitor,
    position: NotificationPosition,
    light: bool,
    meta_cache: HashMap<String, CachedMeta>,
    thumb_cache: HashMap<String, Option<IconImage>>,
    clicked_apps: HashMap<i64, String>,
}

impl BannerInner {
    fn app_meta(&mut self, app_id: &str) -> (String, Option<IconImage>) {
        if let Some(cached) = self.meta_cache.get(app_id) {
            return (cached.name.clone(), cached.icon.clone());
        }
        let (name, icon) = resolve_app_meta(app_id, 64);
        self.meta_cache.insert(
            app_id.to_owned(),
            CachedMeta {
                name: name.clone(),
                icon: icon.clone(),
            },
        );
        (name, icon)
    }

    fn thumb(&mut self, path: &str) -> Option<IconImage> {
        if let Some(cached) = self.thumb_cache.get(path) {
            return cached.clone();
        }
        let decoded = load_toast_thumbnail(path, 64);
        self.thumb_cache.insert(path.to_owned(), decoded.clone());
        decoded
    }

    fn dismiss(&mut self, id: i64) {
        self.active.retain(|b| b.notif.id != id);
        if self.hovered_id == Some(id) {
            self.hovered_id = None;
        }
        let _ = self.relayout_and_render();
    }

    fn tick(&mut self) {
        if self.active.is_empty() {
            return;
        }
        let now = Instant::now();
        let hovered = self.hovered_id;
        for item in &mut self.active {
            let dt = now.saturating_duration_since(item.last_tick);
            item.last_tick = now;
            if hovered != Some(item.notif.id) {
                item.elapsed += dt;
            }
        }
        let before = self.active.len();
        self.active.retain(|b| b.elapsed < BANNER_LIFETIME);
        if self.active.len() != before {
            if let Some(h) = self.hovered_id
                && !self.active.iter().any(|b| b.notif.id == h)
            {
                self.hovered_id = None;
            }
            let _ = self.relayout_and_render();
        }
    }

    fn relayout_and_render(&mut self) -> Result<()> {
        if self.active.is_empty() {
            self.cards.clear();
            // SAFETY: Owned window on this UI thread.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TICK_TIMER_ID);
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            return Ok(());
        }

        let visible_count = self.active.len().min(MAX_VISIBLE_BANNERS);
        let scale = self.monitor.scale.max(0.5);
        let rect = banner_stack_rect(self.monitor.screen, scale, self.position, visible_count);
        let width = (rect.right - rect.left) as f32;
        let height = (rect.bottom - rect.top) as f32;

        self.root.SetSize(Vector2::new(width, height))?;
        let layers = self.root.Children()?;
        layers.RemoveAll()?;
        self.cards.clear();

        let c = self.gfx.compositor.clone();
        let px = |v: f32| (v * scale).round();
        let card_h = px(BANNER_HEIGHT);
        let gap = px(BANNER_GAP);
        let radius = px(16.0);
        let ink = if self.light { Ink::Dark } else { Ink::Light };
        let tint = if self.light {
            rgba(248, 250, 255, 138)
        } else {
            rgba(24, 28, 36, 152)
        };
        let border_color = if self.light {
            rgba(255, 255, 255, 130)
        } else {
            rgba(228, 238, 255, 52)
        };
        let now_label = strings::text().notifications_now;

        let visible_items: Vec<ToastNotification> = self
            .active
            .iter()
            .take(MAX_VISIBLE_BANNERS)
            .map(|b| b.notif.clone())
            .collect();

        for (idx, notif) in visible_items.iter().enumerate() {
            let y = idx as f32 * (card_h + gap);
            let close_size = px(20.0);
            let close_left = px(6.0);
            let close_top = y + px(6.0);
            self.cards.push(CardRect {
                id: notif.id,
                left: 0.0,
                top: y,
                right: width,
                bottom: y + card_h,
                close_left,
                close_top,
                close_right: close_left + close_size,
                close_bottom: close_top + close_size,
            });

            // Rounded Liquid Glass background
            let clip_geom: CompositionRoundedRectangleGeometry =
                c.CreateRoundedRectangleGeometry()?;
            clip_geom.SetSize(Vector2::new(width, card_h))?;
            clip_geom.SetCornerRadius(Vector2::new(radius, radius))?;
            let clip = c.CreateGeometricClipWithGeometry(&clip_geom)?;

            let glass = c.CreateSpriteVisual()?;
            glass.SetSize(Vector2::new(width, card_h))?;
            glass.SetOffset(Vector3::new(0.0, y, 0.0))?;
            glass.SetClip(&clip)?;
            if let Ok(brush) = self.gfx.liquid_glass_brush(16.0, 1.35, tint) {
                glass.SetBrush(&brush)?;
            } else {
                glass.SetBrush(&c.CreateColorBrushWithColor(tint)?)?;
            }
            layers.InsertAtTop(&glass)?;

            // Specular border
            let border_geom = c.CreateRoundedRectangleGeometry()?;
            border_geom.SetOffset(Vector2::new(0.5, 0.5))?;
            border_geom.SetSize(Vector2::new(
                (width - 1.0).max(0.0),
                (card_h - 1.0).max(0.0),
            ))?;
            border_geom.SetCornerRadius(Vector2::new(radius, radius))?;
            let border_shape = c.CreateSpriteShapeWithGeometry(&border_geom)?;
            border_shape.SetStrokeBrush(&c.CreateColorBrushWithColor(border_color)?)?;
            border_shape.SetStrokeThickness(1.0)?;
            let border_vis = c.CreateShapeVisual()?;
            border_vis.SetSize(Vector2::new(width, card_h))?;
            border_vis.SetOffset(Vector3::new(0.0, y, 0.0))?;
            border_vis.Shapes()?.Append(&border_shape)?;
            layers.InsertAtTop(&border_vis)?;

            // App icon or contact avatar (36x36) with optional mini app badge.
            let (app_name, app_icon) = self.app_meta(&notif.app_id);
            let icon_side = px(36.0);
            let icon_x = px(14.0);
            let icon_y = y + ((card_h - icon_side) / 2.0).round();
            if let Some(avatar_path) = notif.avatar_path.as_deref()
                && let Some(avatar) = self.thumb(avatar_path)
                && let Ok(avatar_brush) = self.gfx.icon_brush(&avatar, icon_side as u32)
            {
                let avatar_radius = if notif.avatar_circle {
                    icon_side / 2.0
                } else {
                    px(8.0)
                };
                let avatar_clip_geom = c.CreateRoundedRectangleGeometry()?;
                avatar_clip_geom.SetSize(Vector2::new(icon_side, icon_side))?;
                avatar_clip_geom.SetCornerRadius(Vector2::new(avatar_radius, avatar_radius))?;
                let avatar_clip = c.CreateGeometricClipWithGeometry(&avatar_clip_geom)?;
                let avatar_vis = c.CreateSpriteVisual()?;
                avatar_vis.SetSize(Vector2::new(icon_side, icon_side))?;
                avatar_vis.SetOffset(Vector3::new(icon_x, icon_y, 0.0))?;
                avatar_vis.SetClip(&avatar_clip)?;
                avatar_vis.SetBrush(&avatar_brush)?;
                layers.InsertAtTop(&avatar_vis)?;

                if let Some(icon) = app_icon
                    && let Ok(badge_brush) = self.gfx.icon_brush(&icon, px(14.0) as u32)
                {
                    let badge_side = px(16.0);
                    let badge_x = icon_x + icon_side - badge_side + px(2.0);
                    let badge_y = icon_y + icon_side - badge_side + px(2.0);
                    let badge_bg_geom = c.CreateRoundedRectangleGeometry()?;
                    badge_bg_geom.SetSize(Vector2::new(badge_side, badge_side))?;
                    badge_bg_geom.SetCornerRadius(Vector2::new(px(4.5), px(4.5)))?;
                    let badge_shape = c.CreateSpriteShapeWithGeometry(&badge_bg_geom)?;
                    let badge_fill = if self.light {
                        rgba(255, 255, 255, 235)
                    } else {
                        rgba(28, 30, 36, 235)
                    };
                    badge_shape.SetFillBrush(&c.CreateColorBrushWithColor(badge_fill)?)?;
                    badge_shape.SetStrokeBrush(&c.CreateColorBrushWithColor(border_color)?)?;
                    badge_shape.SetStrokeThickness(1.0)?;
                    let badge_bg = c.CreateShapeVisual()?;
                    badge_bg.SetSize(Vector2::new(badge_side, badge_side))?;
                    badge_bg.SetOffset(Vector3::new(badge_x, badge_y, 0.0))?;
                    badge_bg.Shapes()?.Append(&badge_shape)?;
                    layers.InsertAtTop(&badge_bg)?;

                    let inner = badge_side - px(2.0);
                    let badge_vis = c.CreateSpriteVisual()?;
                    badge_vis.SetSize(Vector2::new(inner, inner))?;
                    badge_vis.SetOffset(Vector3::new(badge_x + px(1.0), badge_y + px(1.0), 0.0))?;
                    badge_vis.SetBrush(&badge_brush)?;
                    layers.InsertAtTop(&badge_vis)?;
                }
            } else if let Some(icon) = app_icon
                && let Ok(brush) = self.gfx.icon_brush(&icon, icon_side as u32)
            {
                let vis = c.CreateSpriteVisual()?;
                vis.SetSize(Vector2::new(icon_side, icon_side))?;
                vis.SetOffset(Vector3::new(icon_x, icon_y, 0.0))?;
                vis.SetBrush(&brush)?;
                layers.InsertAtTop(&vis)?;
            }

            // Optional right thumbnail (36x36)
            let has_thumb = if let Some(path) = notif.image_path.as_deref()
                && let Some(thumb) = self.thumb(path)
                && let Ok(brush) = self.gfx.icon_brush(&thumb, icon_side as u32)
            {
                let thumb_clip_geom = c.CreateRoundedRectangleGeometry()?;
                thumb_clip_geom.SetSize(Vector2::new(icon_side, icon_side))?;
                thumb_clip_geom.SetCornerRadius(Vector2::new(px(8.0), px(8.0)))?;
                let thumb_clip = c.CreateGeometricClipWithGeometry(&thumb_clip_geom)?;
                let vis = c.CreateSpriteVisual()?;
                vis.SetSize(Vector2::new(icon_side, icon_side))?;
                vis.SetOffset(Vector3::new(width - px(14.0) - icon_side, icon_y, 0.0))?;
                vis.SetClip(&thumb_clip)?;
                vis.SetBrush(&brush)?;
                layers.InsertAtTop(&vis)?;
                true
            } else {
                false
            };

            let text_left = icon_x + icon_side + px(12.0);
            let text_right = if has_thumb {
                width - px(14.0) - icon_side - px(10.0)
            } else {
                width - px(14.0)
            };
            let text_w = (text_right - text_left).max(px(40.0));

            // Top meta row: app name (left) + relative time (right)
            let time_str = format_relative_time(notif.arrival_unix_secs, now_label);
            let time_label = self
                .gfx
                .text_brush_sized(&time_str, scale, 10.5, false, ink)?;
            let time_vis = c.CreateSpriteVisual()?;
            time_vis.SetSize(Vector2::new(time_label.width, time_label.height))?;
            time_vis.SetOffset(Vector3::new(
                text_right - time_label.width,
                y + px(9.0),
                0.0,
            ))?;
            time_vis.SetOpacity(0.62)?;
            time_vis.SetBrush(&time_label.brush)?;
            layers.InsertAtTop(&time_vis)?;

            let app_w = (text_w - time_label.width - px(8.0)).max(px(24.0));
            let app_label = self
                .gfx
                .text_brush_fitted(&app_name, scale, 10.5, true, ink, app_w)?;
            let app_vis = c.CreateSpriteVisual()?;
            app_vis.SetSize(Vector2::new(app_label.width, app_label.height))?;
            app_vis.SetOffset(Vector3::new(text_left, y + px(9.0), 0.0))?;
            app_vis.SetOpacity(0.72)?;
            app_vis.SetBrush(&app_label.brush)?;
            layers.InsertAtTop(&app_vis)?;

            // Title row
            let title_label =
                self.gfx
                    .text_brush_fitted(&notif.title, scale, 12.5, true, ink, text_w)?;
            let title_vis = c.CreateSpriteVisual()?;
            title_vis.SetSize(Vector2::new(title_label.width, title_label.height))?;
            title_vis.SetOffset(Vector3::new(text_left, y + px(25.0), 0.0))?;
            title_vis.SetBrush(&title_label.brush)?;
            layers.InsertAtTop(&title_vis)?;

            // Up to 2 lines of body
            let (line1, line2) = split_body_lines(&notif.body, 40);
            if !line1.is_empty() {
                let b1 = self
                    .gfx
                    .text_brush_fitted(&line1, scale, 11.5, false, ink, text_w)?;
                let b1_vis = c.CreateSpriteVisual()?;
                b1_vis.SetSize(Vector2::new(b1.width, b1.height))?;
                b1_vis.SetOffset(Vector3::new(text_left, y + px(42.0), 0.0))?;
                b1_vis.SetOpacity(0.86)?;
                b1_vis.SetBrush(&b1.brush)?;
                layers.InsertAtTop(&b1_vis)?;
            }
            if let Some(l2) = line2 {
                let b2 = self
                    .gfx
                    .text_brush_fitted(&l2, scale, 11.5, false, ink, text_w)?;
                let b2_vis = c.CreateSpriteVisual()?;
                b2_vis.SetSize(Vector2::new(b2.width, b2.height))?;
                b2_vis.SetOffset(Vector3::new(text_left, y + px(56.0), 0.0))?;
                b2_vis.SetOpacity(0.82)?;
                b2_vis.SetBrush(&b2.brush)?;
                layers.InsertAtTop(&b2_vis)?;
            }

            // Hover close button ("×")
            if self.hovered_id == Some(notif.id) {
                let close_bg_geom = c.CreateRoundedRectangleGeometry()?;
                close_bg_geom.SetSize(Vector2::new(close_size, close_size))?;
                close_bg_geom.SetCornerRadius(Vector2::new(close_size / 2.0, close_size / 2.0))?;
                let close_shape = c.CreateSpriteShapeWithGeometry(&close_bg_geom)?;
                let fill = if self.light {
                    rgba(255, 255, 255, 225)
                } else {
                    rgba(52, 58, 70, 235)
                };
                close_shape.SetFillBrush(&c.CreateColorBrushWithColor(fill)?)?;
                close_shape.SetStrokeBrush(&c.CreateColorBrushWithColor(border_color)?)?;
                close_shape.SetStrokeThickness(1.0)?;
                let close_vis = c.CreateShapeVisual()?;
                close_vis.SetSize(Vector2::new(close_size, close_size))?;
                close_vis.SetOffset(Vector3::new(close_left, close_top, 0.0))?;
                close_vis.Shapes()?.Append(&close_shape)?;
                layers.InsertAtTop(&close_vis)?;

                let x_label = self.gfx.text_brush_sized("×", scale, 11.5, true, ink)?;
                let x_vis = c.CreateSpriteVisual()?;
                x_vis.SetSize(Vector2::new(x_label.width, x_label.height))?;
                x_vis.SetOffset(Vector3::new(
                    close_left + (close_size - x_label.width) / 2.0,
                    close_top + (close_size - x_label.height) / 2.0 - px(0.5),
                    0.0,
                ))?;
                x_vis.SetBrush(&x_label.brush)?;
                layers.InsertAtTop(&x_vis)?;
            }
        }

        // SAFETY: Repositions without activating and ensures timer runs.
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
            SetTimer(Some(self.hwnd), TICK_TIMER_ID, TICK_INTERVAL_MS, None);
        }
        Ok(())
    }

    fn card_at(&self, x: f32, y: f32) -> Option<CardRect> {
        self.cards
            .iter()
            .copied()
            .find(|c| x >= c.left && x <= c.right && y >= c.top && y <= c.bottom)
    }
}

/// Manages the floating Liquid Glass notification banner stack window.
pub struct NotificationBanners {
    _target: DesktopWindowTarget,
    inner: Rc<RefCell<BannerInner>>,
}

impl NotificationBanners {
    pub fn new(
        gfx: &Gfx,
        owner: HWND,
        click_msg: u32,
        monitor: system::Monitor,
        light: bool,
    ) -> Result<Self> {
        REGISTER_BANNER_CLASS.call_once(|| {
            // SAFETY: Standard Win32 class registration.
            unsafe {
                let instance = GetModuleHandleW(None).unwrap_or_default();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(banner_wnd_proc),
                    hInstance: instance.into(),
                    lpszClassName: BANNER_CLASS,
                    ..Default::default()
                };
                RegisterClassW(&wc);
            }
        });

        // SAFETY: Topmost non-activating tool window with DirectComposition redirection disabled.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).unwrap_or_default();
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                BANNER_CLASS,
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

        // SAFETY: `hwnd` is alive on this thread.
        let target = unsafe {
            gfx.compositor
                .cast::<ICompositorDesktopInterop>()?
                .CreateDesktopWindowTarget(hwnd, true)?
        };
        let root = gfx.compositor.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        // Keep DesktopWindowTarget alive inside a child container? Wait: we store target in box?
        // Actually we can store `_target` in `BannerInner`! Let's leak/store `_target` inside `NotificationBanners`!
        let inner = Rc::new(RefCell::new(BannerInner {
            hwnd,
            owner,
            click_msg,
            gfx: gfx.clone(),
            root,
            active: VecDeque::new(),
            cards: Vec::new(),
            hovered_id: None,
            monitor,
            position: NotificationPosition::TopRight,
            light,
            meta_cache: HashMap::new(),
            thumb_cache: HashMap::new(),
            clicked_apps: HashMap::new(),
        }));
        let raw = Rc::into_raw(Rc::clone(&inner));
        // SAFETY: Stores raw Rc pointer for `banner_wnd_proc`; freed in `WM_NCDESTROY`.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        }

        Ok(Self {
            _target: target,
            inner,
        })
    }

    pub fn push(
        &mut self,
        notif: ToastNotification,
        monitor: system::Monitor,
        position: NotificationPosition,
        light: bool,
    ) -> Result<()> {
        let mut inner = self.inner.borrow_mut();
        inner.monitor = monitor;
        inner.position = position;
        inner.light = light;
        inner.clicked_apps.insert(notif.id, notif.app_id.clone());
        inner.active.retain(|b| {
            b.notif.id != notif.id
                && !(b.notif.app_id == notif.app_id
                    && b.notif.title == notif.title
                    && b.notif.body == notif.body)
        });
        inner.active.push_front(ActiveBanner {
            notif,
            elapsed: Duration::ZERO,
            last_tick: Instant::now(),
        });
        while inner.active.len() > MAX_VISIBLE_BANNERS {
            inner.active.pop_back();
        }
        inner.relayout_and_render()
    }

    pub fn update_style(&mut self, position: NotificationPosition, light: bool) {
        let mut inner = self.inner.borrow_mut();
        if inner.position != position || inner.light != light {
            inner.position = position;
            inner.light = light;
            let _ = inner.relayout_and_render();
        }
    }

    pub fn clear(&mut self) {
        let mut inner = self.inner.borrow_mut();
        inner.active.clear();
        inner.hovered_id = None;
        let _ = inner.relayout_and_render();
    }

    #[must_use]
    pub fn take_clicked_app(&mut self, id: i64) -> Option<String> {
        self.inner.borrow_mut().clicked_apps.remove(&id)
    }
}

impl Drop for NotificationBanners {
    fn drop(&mut self) {
        let hwnd = self.inner.borrow().hwnd;
        // SAFETY: `hwnd` is owned by this UI thread.
        unsafe {
            let _ = KillTimer(Some(hwnd), TICK_TIMER_ID);
            let _ = DestroyWindow(hwnd);
        }
    }
}

unsafe extern "system" fn banner_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: GWLP_USERDATA stores an Rc<RefCell<BannerInner>> until WM_NCDESTROY.
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<BannerInner>;
        if msg == WM_NCDESTROY {
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(ptr));
            }
            return LRESULT(0);
        }
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let state = &*ptr;

        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_NCHITTEST => {
                let mut pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: (lparam.0 >> 16) as i16 as i32,
                };
                if ScreenToClient(hwnd, &mut pt).as_bool()
                    && state.borrow().card_at(pt.x as f32, pt.y as f32).is_some()
                {
                    return LRESULT(HTCLIENT as isize);
                }
                LRESULT(HTTRANSPARENT as isize)
            }
            WM_TIMER if wparam.0 == TICK_TIMER_ID => {
                state.borrow_mut().tick();
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = (lparam.0 >> 16) as i16 as f32;
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                let mut inner = state.borrow_mut();
                let next = inner.card_at(x, y).map(|c| c.id);
                if inner.hovered_id != next {
                    inner.hovered_id = next;
                    let _ = inner.relayout_and_render();
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                let mut inner = state.borrow_mut();
                if inner.hovered_id.is_some() {
                    inner.hovered_id = None;
                    let _ = inner.relayout_and_render();
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = (lparam.0 >> 16) as i16 as f32;
                let mut inner = state.borrow_mut();
                if let Some(card) = inner.card_at(x, y) {
                    let on_close = x >= card.close_left
                        && x <= card.close_right
                        && y >= card.close_top
                        && y <= card.close_bottom;
                    let owner = inner.owner;
                    let click_msg = inner.click_msg;
                    inner.dismiss(card.id);
                    if !on_close {
                        let _ = PostMessageW(
                            Some(owner),
                            click_msg,
                            WPARAM(card.id as usize),
                            LPARAM(0),
                        );
                    }
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = (lparam.0 >> 16) as i16 as f32;
                let mut inner = state.borrow_mut();
                if let Some(card) = inner.card_at(x, y) {
                    inner.dismiss(card.id);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_stack_rect_places_all_four_corners() {
        let mon = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let tr = banner_stack_rect(mon, 1.0, NotificationPosition::TopRight, 2);
        let tl = banner_stack_rect(mon, 1.0, NotificationPosition::TopLeft, 2);
        let br = banner_stack_rect(mon, 1.0, NotificationPosition::BottomRight, 2);
        let bl = banner_stack_rect(mon, 1.0, NotificationPosition::BottomLeft, 2);

        assert!(tr.right < mon.right && tr.left > mon.right / 2);
        assert!(tr.top >= mon.top && tr.bottom < mon.bottom / 2);
        assert!(tl.left > mon.left && tl.right < mon.right / 2);
        assert_eq!(tl.top, tr.top);
        assert!(br.bottom < mon.bottom && br.top > mon.bottom / 2);
        assert_eq!(br.right, tr.right);
        assert_eq!(bl.left, tl.left);
        assert_eq!(bl.bottom, br.bottom);
    }

    #[test]
    fn splits_body_into_at_most_two_lines() {
        let (l1, l2) = split_body_lines("Short message", 40);
        assert_eq!(l1, "Short message");
        assert_eq!(l2, None);

        let (a1, a2) = split_body_lines(
            "Hello world this is a longer notification message that wraps cleanly",
            30,
        );
        assert!(!a1.is_empty());
        assert!(a2.is_some());
    }
}
