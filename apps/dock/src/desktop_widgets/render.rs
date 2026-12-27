//! Direct2D + DirectComposition Liquid Glass rendering for all 6 macOS-style
//! Desktop Widgets in `Small` (1×1) and `Medium` (2×1) sizes.

use std::f32::consts::PI;

use anyhow::Result;
use muelle_config::{DesktopWidgetKind, DesktopWidgetSize};
use muelle_shell::icons::IconImage;
use windows::{
    UI::{
        Color,
        Composition::{CompositionSurfaceBrush, ContainerVisual, SpriteVisual},
    },
    Win32::{
        Foundation::RECT,
        Graphics::{
            Direct2D::{
                Common::{
                    D2D_RECT_F, D2D_SIZE_F, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW,
                    D2D1_FIGURE_END_OPEN,
                },
                D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_CAP_STYLE_ROUND,
                D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
                D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
                D2D1_SWEEP_DIRECTION_CLOCKWISE, ID2D1DeviceContext, ID2D1StrokeStyle,
            },
            DirectWrite::{
                DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING,
                DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
            },
        },
    },
    core::{Interface, w},
};
use windows_numerics::{Vector2, Vector3};

use super::grid::{CORNER_RADIUS_DP, month_grid};
use crate::{
    gfx::{Gfx, Ink, WeatherGlyph, battery_fill_color},
    strings::Strings,
    weather as dock_weather,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaHit {
    Prev,
    PlayPause,
    Next,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WidgetWeatherSlot {
    pub label: String,
    pub temp: String,
    pub glyph: WeatherGlyph,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WidgetWeather {
    pub city: String,
    pub degrees: String,
    pub condition: String,
    pub high_low: String,
    pub glyph: WeatherGlyph,
    pub is_day: bool,
    pub slots: Vec<WidgetWeatherSlot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WidgetAccessory {
    pub name: String,
    pub percent: Option<u8>,
    pub kind: &'static str,
}

#[derive(Clone, Debug)]
pub struct WidgetMedia {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub cover: Option<IconImage>,
}

#[derive(Clone, Debug)]
pub struct WidgetDataSnapshot {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub time_str: String,
    pub weekday_str: String,
    pub weekday_month_str: String,
    pub month_upper_str: String,
    pub full_date_str: String,
    pub weather: Option<WidgetWeather>,
    pub battery_percent: Option<u8>,
    pub battery_charging: bool,
    pub battery_saver: bool,
    pub battery_remaining: Option<String>,
    pub accessories: Vec<WidgetAccessory>,
    pub cpu_percent: u8,
    pub ram_percent: u8,
    pub net_up: u64,
    pub net_down: u64,
    pub media: Option<WidgetMedia>,
    pub dark: bool,
    pub dimmed: bool,
}

impl Default for WidgetDataSnapshot {
    fn default() -> Self {
        Self {
            year: 2026,
            month: 1,
            day: 1,
            hour: 12,
            minute: 0,
            time_str: "12:00".to_owned(),
            weekday_str: "Mon".to_owned(),
            weekday_month_str: "Mon Jan".to_owned(),
            month_upper_str: "JAN".to_owned(),
            full_date_str: "Mon, Jan 1".to_owned(),
            weather: None,
            battery_percent: None,
            battery_charging: false,
            battery_saver: false,
            battery_remaining: None,
            accessories: Vec::new(),
            cpu_percent: 0,
            ram_percent: 0,
            net_up: 0,
            net_down: 0,
            media: None,
            dark: true,
            dimmed: false,
        }
    }
}

fn c(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color {
        A: a,
        R: r,
        G: g,
        B: b,
    }
}

fn ink_rgb(dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if dark {
        c(0.97, 0.98, 1.0, alpha)
    } else {
        c(0.08, 0.10, 0.14, alpha)
    }
}

fn muted_rgb(dark: bool, alpha: f32) -> D2D1_COLOR_F {
    if dark {
        c(0.76, 0.80, 0.88, alpha)
    } else {
        c(0.24, 0.28, 0.36, alpha)
    }
}

fn round_stroke(dc: &ID2D1DeviceContext) -> Result<ID2D1StrokeStyle> {
    let factory = unsafe { dc.GetFactory()? };
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_ROUND,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0,
        dashStyle: D2D1_DASH_STYLE_SOLID,
        dashOffset: 0.0,
    };
    Ok(unsafe { factory.CreateStrokeStyle(&props, None)? })
}

#[derive(Clone, Copy)]
enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy)]
enum Weight {
    Normal,
    SemiBold,
    Bold,
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    gfx: &Gfx,
    dc: &ID2D1DeviceContext,
    text: &str,
    rect: D2D_RECT_F,
    size_px: f32,
    weight: Weight,
    align: Align,
    color: D2D1_COLOR_F,
) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let dw = gfx.dwrite();
    let dwrite_weight = match weight {
        Weight::Normal => DWRITE_FONT_WEIGHT_NORMAL,
        Weight::SemiBold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        Weight::Bold => DWRITE_FONT_WEIGHT_BOLD,
    };
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let w = (rect.right - rect.left).max(1.0);
    let h = (rect.bottom - rect.top).max(1.0);
    unsafe {
        let format = dw.CreateTextFormat(
            gfx.text_font_family(),
            None,
            dwrite_weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size_px.max(6.0),
            w!(""),
        )?;
        format.SetTextAlignment(match align {
            Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
        })?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let layout = dw.CreateTextLayout(&utf16, &format, w, h)?;
        layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let ellipsis = dw.CreateEllipsisTrimmingSign(&format)?;
        layout.SetTrimming(
            &DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                ..Default::default()
            },
            &ellipsis,
        )?;
        let brush = dc.CreateSolidColorBrush(&color, None)?;
        dc.DrawTextLayout(
            Vector2::new(rect.left, rect.top),
            &layout,
            &brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_ring(
    dc: &ID2D1DeviceContext,
    cx: f32,
    cy: f32,
    radius: f32,
    stroke: f32,
    fraction: f32,
    track_color: D2D1_COLOR_F,
    fill_color: D2D1_COLOR_F,
) -> Result<()> {
    unsafe {
        let track_brush = dc.CreateSolidColorBrush(&track_color, None)?;
        dc.DrawEllipse(
            &D2D1_ELLIPSE {
                point: Vector2::new(cx, cy),
                radiusX: radius,
                radiusY: radius,
            },
            &track_brush,
            stroke,
            None,
        );
    }

    let clamped = fraction.clamp(0.0, 1.0);
    if clamped <= 0.005 {
        return Ok(());
    }
    if clamped >= 0.999 {
        unsafe {
            let fill_brush = dc.CreateSolidColorBrush(&fill_color, None)?;
            dc.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: Vector2::new(cx, cy),
                    radiusX: radius,
                    radiusY: radius,
                },
                &fill_brush,
                stroke,
                None,
            );
        }
        return Ok(());
    }

    let start_angle = -PI / 2.0;
    let end_angle = start_angle + clamped * 2.0 * PI;
    let start_pt = Vector2::new(
        cx + radius * start_angle.cos(),
        cy + radius * start_angle.sin(),
    );
    let end_pt = Vector2::new(cx + radius * end_angle.cos(), cy + radius * end_angle.sin());

    let style = round_stroke(dc)?;
    unsafe {
        let factory = dc.GetFactory()?;
        let geom = factory.CreatePathGeometry()?;
        let sink = geom.Open()?;
        sink.BeginFigure(start_pt, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: end_pt,
            size: D2D_SIZE_F {
                width: radius,
                height: radius,
            },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if clamped > 0.5 {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        let fill_brush = dc.CreateSolidColorBrush(&fill_color, None)?;
        dc.DrawGeometry(&geom, &fill_brush, stroke, &style);
    }
    Ok(())
}

/// Computes clickable Media transport button rects in physical widget-local pixels.
#[must_use]
pub fn media_hit_rects(
    size: DesktopWidgetSize,
    width: f32,
    height: f32,
    scale: f32,
) -> Vec<(MediaHit, RECT)> {
    let s = scale.max(0.5);
    match size {
        DesktopWidgetSize::Small => {
            let btn = 34.0 * s;
            let right = width - 14.0 * s;
            let bottom = height - 14.0 * s;
            vec![(
                MediaHit::PlayPause,
                RECT {
                    left: (right - btn).round() as i32,
                    top: (bottom - btn).round() as i32,
                    right: right.round() as i32,
                    bottom: bottom.round() as i32,
                },
            )]
        }
        DesktopWidgetSize::Medium => {
            let btn = 30.0 * s;
            let gap = 12.0 * s;
            let left_area = height - 8.0 * s;
            let start_x = left_area + 10.0 * s;
            let cy = height - 30.0 * s;
            let top = (cy - btn / 2.0).round() as i32;
            let bottom = (cy + btn / 2.0).round() as i32;
            [MediaHit::Prev, MediaHit::PlayPause, MediaHit::Next]
                .into_iter()
                .enumerate()
                .map(|(i, hit)| {
                    let x = start_x + i as f32 * (btn + gap);
                    (
                        hit,
                        RECT {
                            left: x.round() as i32,
                            top,
                            right: (x + btn).round() as i32,
                            bottom,
                        },
                    )
                })
                .collect()
        }
    }
}

pub fn format_net_rate(bytes_per_sec: u64) -> String {
    if bytes_per_sec >= 1_048_576 {
        format!("{:.1} MB/s", bytes_per_sec as f64 / 1_048_576.0)
    } else if bytes_per_sec >= 1024 {
        format!("{} KB/s", bytes_per_sec / 1024)
    } else {
        format!("{bytes_per_sec} B/s")
    }
}

impl WidgetDataSnapshot {
    /// Returns `true` when the fields rendered by `kind` match between `self`
    /// and `other`, allowing callers to skip redundant Direct2D redraws.
    #[must_use]
    pub fn same_for_kind(&self, other: &Self, kind: DesktopWidgetKind) -> bool {
        if self.dark != other.dark || self.dimmed != other.dimmed {
            return false;
        }
        match kind {
            DesktopWidgetKind::Clock => {
                self.hour == other.hour
                    && self.minute == other.minute
                    && self.time_str == other.time_str
                    && self.full_date_str == other.full_date_str
            }
            DesktopWidgetKind::Calendar => {
                self.year == other.year
                    && self.month == other.month
                    && self.day == other.day
                    && self.weekday_str == other.weekday_str
                    && self.weekday_month_str == other.weekday_month_str
                    && self.month_upper_str == other.month_upper_str
            }
            DesktopWidgetKind::Weather => self.weather == other.weather,
            DesktopWidgetKind::Battery => {
                self.battery_percent == other.battery_percent
                    && self.battery_charging == other.battery_charging
                    && self.battery_saver == other.battery_saver
                    && self.battery_remaining == other.battery_remaining
                    && self.accessories == other.accessories
            }
            DesktopWidgetKind::System => {
                self.cpu_percent == other.cpu_percent
                    && self.ram_percent == other.ram_percent
                    && format_net_rate(self.net_up) == format_net_rate(other.net_up)
                    && format_net_rate(self.net_down) == format_net_rate(other.net_down)
            }
            DesktopWidgetKind::Media => match (&self.media, &other.media) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    a.title == b.title
                        && a.artist == b.artist
                        && a.playing == b.playing
                        && match (&a.cover, &b.cover) {
                            (None, None) => true,
                            (Some(ca), Some(cb)) => {
                                ca.width == cb.width
                                    && ca.height == cb.height
                                    && ca.bgra == cb.bgra
                            }
                            _ => false,
                        }
                }
                _ => false,
            },
        }
    }
}

/// Retained composition layers for a live desktop widget so data updates
/// swap only the Direct2D foreground brush without recreating the DWM
/// `HostBackdropBrush` pipeline.
pub struct WidgetLayers {
    pub backdrop: SpriteVisual,
    fg: SpriteVisual,
    overlay: ContainerVisual,
    backdrop_key: Option<(u32, u32, u32, bool, bool)>,
}

impl WidgetLayers {
    pub fn new(gfx: &Gfx, root: &ContainerVisual) -> Result<Self> {
        let backdrop = gfx.compositor.CreateSpriteVisual()?;
        let fg = gfx.compositor.CreateSpriteVisual()?;
        let overlay = gfx.compositor.CreateContainerVisual()?;
        let children = root.Children()?;
        children.InsertAtTop(&backdrop)?;
        children.InsertAtTop(&fg)?;
        children.InsertAtTop(&overlay)?;
        Ok(Self {
            backdrop,
            fg,
            overlay,
            backdrop_key: None,
        })
    }
}

/// Repaints a desktop widget's retained layers, recreating the clip and Liquid
/// Glass backdrop brush only when size, DPI scale, theme, or dim state change.
#[allow(clippy::too_many_arguments)]
pub fn paint_widget(
    gfx: &Gfx,
    root: &ContainerVisual,
    layers: &mut WidgetLayers,
    kind: DesktopWidgetKind,
    size: DesktopWidgetSize,
    width_px: u32,
    height_px: u32,
    scale: f32,
    data: &WidgetDataSnapshot,
    strings: &Strings,
) -> Result<()> {
    let width_px = width_px.max(1);
    let height_px = height_px.max(1);
    let w = width_px as f32;
    let h = height_px as f32;
    let s = scale.max(0.5);
    let radius = CORNER_RADIUS_DP * s;

    let key = (width_px, height_px, s.to_bits(), data.dark, data.dimmed);
    if layers.backdrop_key != Some(key) {
        root.SetSize(Vector2::new(w, h))?;
        let round = gfx.compositor.CreateRoundedRectangleGeometry()?;
        round.SetSize(Vector2::new(w, h))?;
        round.SetCornerRadius(Vector2::new(radius, radius))?;
        let clip = gfx.compositor.CreateGeometricClipWithGeometry(&round)?;
        root.SetClip(&clip)?;

        let (blur, sat, tint) = if data.dimmed {
            if data.dark {
                (22.0 * s, 0.25, rgba(32, 36, 44, 108))
            } else {
                (22.0 * s, 0.25, rgba(242, 245, 250, 124))
            }
        } else if data.dark {
            (24.0 * s, 1.35, rgba(28, 32, 42, 118))
        } else {
            (24.0 * s, 1.35, rgba(246, 248, 252, 136))
        };

        layers.backdrop.SetSize(Vector2::new(w, h))?;
        if let Ok(glass) = gfx.liquid_glass_brush(blur, sat, tint) {
            layers.backdrop.SetBrush(&glass)?;
        } else {
            layers
                .backdrop
                .SetBrush(&gfx.compositor.CreateColorBrushWithColor(tint)?)?;
        }
        layers.fg.SetSize(Vector2::new(w, h))?;
        layers.overlay.SetSize(Vector2::new(w, h))?;
        layers.backdrop_key = Some(key);
    }

    // 2. Foreground Direct2D vector + text layer
    let fg_brush: CompositionSurfaceBrush = gfx.draw(width_px, height_px, |dc| {
        paint_card_chrome(dc, w, h, s, radius, kind, data)?;
        match kind {
            DesktopWidgetKind::Clock => paint_clock(gfx, dc, size, w, h, s, data),
            DesktopWidgetKind::Calendar => paint_calendar(gfx, dc, size, w, h, s, data),
            DesktopWidgetKind::Weather => paint_weather(gfx, dc, size, w, h, s, data, strings),
            DesktopWidgetKind::Battery => paint_battery(gfx, dc, size, w, h, s, data),
            DesktopWidgetKind::System => paint_system(gfx, dc, size, w, h, s, data),
            DesktopWidgetKind::Media => paint_media(gfx, dc, size, w, h, s, data, strings),
        }
    })?;
    layers.fg.SetBrush(&fg_brush)?;

    // 3. Optional Composition weather icon sprite(s) on top for Weather widget
    let overlay_children = layers.overlay.Children()?;
    overlay_children.RemoveAll()?;
    if kind == DesktopWidgetKind::Weather {
        paint_weather_glyphs(gfx, &overlay_children, size, w, h, s, data)?;
    }

    Ok(())
}

fn paint_card_chrome(
    dc: &ID2D1DeviceContext,
    w: f32,
    h: f32,
    s: f32,
    radius: f32,
    kind: DesktopWidgetKind,
    data: &WidgetDataSnapshot,
) -> Result<()> {
    // Subtle contextual wash when active (non-dimmed)
    if !data.dimmed && kind == DesktopWidgetKind::Weather {
        let is_day = data.weather.as_ref().is_none_or(|w| w.is_day);
        let wash = if is_day {
            c(0.24, 0.56, 0.94, if data.dark { 0.24 } else { 0.16 })
        } else {
            c(0.10, 0.16, 0.38, if data.dark { 0.34 } else { 0.20 })
        };
        unsafe {
            let brush = dc.CreateSolidColorBrush(&wash, None)?;
            dc.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: w,
                    bottom: h,
                },
                &brush,
            );
        }
    }

    // Hairline glass rim
    let rim_color = if data.dark {
        c(1.0, 1.0, 1.0, if data.dimmed { 0.14 } else { 0.22 })
    } else {
        c(1.0, 1.0, 1.0, if data.dimmed { 0.35 } else { 0.55 })
    };
    unsafe {
        let rim = dc.CreateSolidColorBrush(&rim_color, None)?;
        dc.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 0.75 * s,
                    top: 0.75 * s,
                    right: w - 0.75 * s,
                    bottom: h - 0.75 * s,
                },
                radiusX: radius - 0.75 * s,
                radiusY: radius - 0.75 * s,
            },
            &rim,
            1.2 * s,
            None,
        );
    }
    Ok(())
}

fn paint_analog_dial(
    dc: &ID2D1DeviceContext,
    cx: f32,
    cy: f32,
    radius: f32,
    s: f32,
    data: &WidgetDataSnapshot,
) -> Result<()> {
    let dial_bg = if data.dark {
        c(1.0, 1.0, 1.0, if data.dimmed { 0.08 } else { 0.12 })
    } else {
        c(1.0, 1.0, 1.0, if data.dimmed { 0.32 } else { 0.46 })
    };
    let tick_color = ink_rgb(data.dark, if data.dimmed { 0.45 } else { 0.65 });
    let hand_color = ink_rgb(data.dark, if data.dimmed { 0.85 } else { 0.96 });
    let accent = if data.dimmed {
        muted_rgb(data.dark, 0.75)
    } else {
        c(1.0, 0.58, 0.0, 0.95)
    };
    let style = round_stroke(dc)?;

    unsafe {
        let bg = dc.CreateSolidColorBrush(&dial_bg, None)?;
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: Vector2::new(cx, cy),
                radiusX: radius,
                radiusY: radius,
            },
            &bg,
        );

        let tick_brush = dc.CreateSolidColorBrush(&tick_color, None)?;
        for i in 0..12 {
            let angle = (i as f32) * (PI / 6.0) - PI / 2.0;
            let major = i % 3 == 0;
            let r_outer = radius - 5.0 * s;
            let r_inner = r_outer - if major { 8.0 * s } else { 4.5 * s };
            dc.DrawLine(
                Vector2::new(cx + r_inner * angle.cos(), cy + r_inner * angle.sin()),
                Vector2::new(cx + r_outer * angle.cos(), cy + r_outer * angle.sin()),
                &tick_brush,
                if major { 2.0 * s } else { 1.2 * s },
                &style,
            );
        }

        let hour_angle =
            (((data.hour % 12) as f32) + (data.minute as f32) / 60.0) * (PI / 6.0) - PI / 2.0;
        let min_angle = (data.minute as f32) * (PI / 30.0) - PI / 2.0;

        let hand_brush = dc.CreateSolidColorBrush(&hand_color, None)?;
        dc.DrawLine(
            Vector2::new(cx, cy),
            Vector2::new(
                cx + radius * 0.50 * hour_angle.cos(),
                cy + radius * 0.50 * hour_angle.sin(),
            ),
            &hand_brush,
            3.4 * s,
            &style,
        );
        dc.DrawLine(
            Vector2::new(cx, cy),
            Vector2::new(
                cx + radius * 0.72 * min_angle.cos(),
                cy + radius * 0.72 * min_angle.sin(),
            ),
            &hand_brush,
            2.4 * s,
            &style,
        );

        let pin_brush = dc.CreateSolidColorBrush(&accent, None)?;
        dc.FillEllipse(
            &D2D1_ELLIPSE {
                point: Vector2::new(cx, cy),
                radiusX: 3.4 * s,
                radiusY: 3.4 * s,
            },
            &pin_brush,
        );
    }
    Ok(())
}

fn paint_clock(
    gfx: &Gfx,
    dc: &ID2D1DeviceContext,
    size: DesktopWidgetSize,
    w: f32,
    h: f32,
    s: f32,
    data: &WidgetDataSnapshot,
) -> Result<()> {
    match size {
        DesktopWidgetSize::Small => {
            let r = (w.min(h) * 0.40).max(16.0);
            paint_analog_dial(dc, w / 2.0, h / 2.0, r, s, data)
        }
        DesktopWidgetSize::Medium => {
            let dial_r = (h * 0.37).max(16.0);
            let dial_cx = h * 0.48;
            paint_analog_dial(dc, dial_cx, h / 2.0, dial_r, s, data)?;

            let text_x = h * 0.96;
            let text_w = (w - text_x - 16.0 * s).max(20.0);
            let ink = ink_rgb(data.dark, if data.dimmed { 0.88 } else { 0.98 });
            let muted = muted_rgb(data.dark, if data.dimmed { 0.65 } else { 0.82 });

            draw_text(
                gfx,
                dc,
                &data.time_str,
                D2D_RECT_F {
                    left: text_x,
                    top: 32.0 * s,
                    right: text_x + text_w,
                    bottom: 84.0 * s,
                },
                38.0 * s,
                Weight::Bold,
                Align::Left,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                &data.full_date_str,
                D2D_RECT_F {
                    left: text_x,
                    top: 86.0 * s,
                    right: text_x + text_w,
                    bottom: 118.0 * s,
                },
                14.5 * s,
                Weight::SemiBold,
                Align::Left,
                muted,
            )?;
            Ok(())
        }
    }
}

fn paint_calendar(
    gfx: &Gfx,
    dc: &ID2D1DeviceContext,
    size: DesktopWidgetSize,
    w: f32,
    h: f32,
    s: f32,
    data: &WidgetDataSnapshot,
) -> Result<()> {
    let accent = if data.dimmed {
        muted_rgb(data.dark, 0.85)
    } else {
        c(0.98, 0.28, 0.25, 0.98)
    };
    let ink = ink_rgb(data.dark, if data.dimmed { 0.88 } else { 0.98 });
    let muted = muted_rgb(data.dark, if data.dimmed { 0.60 } else { 0.76 });
    let day_str = data.day.to_string();

    match size {
        DesktopWidgetSize::Small => {
            draw_text(
                gfx,
                dc,
                &data.weekday_month_str,
                D2D_RECT_F {
                    left: 16.0 * s,
                    top: 18.0 * s,
                    right: w - 16.0 * s,
                    bottom: 42.0 * s,
                },
                16.0 * s,
                Weight::Bold,
                Align::Center,
                accent,
            )?;
            draw_text(
                gfx,
                dc,
                &day_str,
                D2D_RECT_F {
                    left: 12.0 * s,
                    top: 42.0 * s,
                    right: w - 12.0 * s,
                    bottom: h - 18.0 * s,
                },
                68.0 * s,
                Weight::Bold,
                Align::Center,
                ink,
            )?;
            Ok(())
        }
        DesktopWidgetSize::Medium => {
            let left_w = w * 0.40;
            draw_text(
                gfx,
                dc,
                &data.weekday_str,
                D2D_RECT_F {
                    left: 18.0 * s,
                    top: 22.0 * s,
                    right: left_w,
                    bottom: 44.0 * s,
                },
                15.0 * s,
                Weight::Bold,
                Align::Left,
                accent,
            )?;
            draw_text(
                gfx,
                dc,
                &day_str,
                D2D_RECT_F {
                    left: 18.0 * s,
                    top: 42.0 * s,
                    right: left_w,
                    bottom: 112.0 * s,
                },
                52.0 * s,
                Weight::Bold,
                Align::Left,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                &data.month_upper_str,
                D2D_RECT_F {
                    left: 18.0 * s,
                    top: 114.0 * s,
                    right: left_w,
                    bottom: 138.0 * s,
                },
                12.0 * s,
                Weight::SemiBold,
                Align::Left,
                muted,
            )?;

            // Mini-month grid on right
            let gx = left_w + 6.0 * s;
            let gw = w - gx - 16.0 * s;
            let col_w = gw / 7.0;
            let row_h = 18.0 * s;
            let mut y = 20.0 * s;

            const HEADERS: [&str; 7] = ["D", "S", "T", "Q", "Q", "S", "S"];
            for (idx, lbl) in HEADERS.iter().enumerate() {
                draw_text(
                    gfx,
                    dc,
                    lbl,
                    D2D_RECT_F {
                        left: gx + idx as f32 * col_w,
                        top: y,
                        right: gx + (idx + 1) as f32 * col_w,
                        bottom: y + row_h,
                    },
                    10.0 * s,
                    Weight::Bold,
                    Align::Center,
                    if idx == 0 { accent } else { muted },
                )?;
            }
            y += row_h + 2.0 * s;

            let (first_dow, days) = month_grid(data.year, data.month);
            for d in 1..=days {
                let slot = first_dow + (d - 1);
                let col = slot % 7;
                let row = slot / 7;
                if row >= 6 {
                    break;
                }
                let cell_l = gx + col as f32 * col_w;
                let cell_t = y + row as f32 * row_h;
                let is_today = d == data.day;
                if is_today {
                    unsafe {
                        let badge = dc.CreateSolidColorBrush(&accent, None)?;
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2::new(cell_l + col_w / 2.0, cell_t + row_h / 2.0),
                                radiusX: 8.5 * s,
                                radiusY: 8.5 * s,
                            },
                            &badge,
                        );
                    }
                }
                let num_color = if is_today {
                    c(1.0, 1.0, 1.0, 0.98)
                } else {
                    ink
                };
                draw_text(
                    gfx,
                    dc,
                    &d.to_string(),
                    D2D_RECT_F {
                        left: cell_l,
                        top: cell_t,
                        right: cell_l + col_w,
                        bottom: cell_t + row_h,
                    },
                    10.5 * s,
                    if is_today {
                        Weight::Bold
                    } else {
                        Weight::Normal
                    },
                    Align::Center,
                    num_color,
                )?;
            }
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_weather(
    gfx: &Gfx,
    dc: &ID2D1DeviceContext,
    size: DesktopWidgetSize,
    w: f32,
    h: f32,
    s: f32,
    data: &WidgetDataSnapshot,
    strings: &Strings,
) -> Result<()> {
    let ink = ink_rgb(data.dark, if data.dimmed { 0.88 } else { 0.98 });
    let muted = muted_rgb(data.dark, if data.dimmed { 0.65 } else { 0.82 });

    let Some(weather) = data.weather.as_ref() else {
        draw_text(
            gfx,
            dc,
            strings.widget_loading,
            D2D_RECT_F {
                left: 16.0 * s,
                top: 16.0 * s,
                right: w - 16.0 * s,
                bottom: h - 16.0 * s,
            },
            14.0 * s,
            Weight::SemiBold,
            Align::Center,
            muted,
        )?;
        return Ok(());
    };

    match size {
        DesktopWidgetSize::Small => {
            draw_text(
                gfx,
                dc,
                &weather.city,
                D2D_RECT_F {
                    left: 16.0 * s,
                    top: 14.0 * s,
                    right: w - 48.0 * s,
                    bottom: 36.0 * s,
                },
                14.0 * s,
                Weight::SemiBold,
                Align::Left,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                &weather.degrees,
                D2D_RECT_F {
                    left: 16.0 * s,
                    top: 34.0 * s,
                    right: w - 16.0 * s,
                    bottom: 92.0 * s,
                },
                44.0 * s,
                Weight::Normal,
                Align::Left,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                &weather.condition,
                D2D_RECT_F {
                    left: 16.0 * s,
                    top: h - 48.0 * s,
                    right: w - 16.0 * s,
                    bottom: h - 28.0 * s,
                },
                12.5 * s,
                Weight::SemiBold,
                Align::Left,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                &weather.high_low,
                D2D_RECT_F {
                    left: 16.0 * s,
                    top: h - 30.0 * s,
                    right: w - 16.0 * s,
                    bottom: h - 12.0 * s,
                },
                11.5 * s,
                Weight::Normal,
                Align::Left,
                muted,
            )?;
        }
        DesktopWidgetSize::Medium => {
            draw_text(
                gfx,
                dc,
                &weather.city,
                D2D_RECT_F {
                    left: 18.0 * s,
                    top: 14.0 * s,
                    right: w * 0.55,
                    bottom: 34.0 * s,
                },
                14.5 * s,
                Weight::SemiBold,
                Align::Left,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                &weather.degrees,
                D2D_RECT_F {
                    left: 18.0 * s,
                    top: 32.0 * s,
                    right: w * 0.45,
                    bottom: 82.0 * s,
                },
                40.0 * s,
                Weight::Normal,
                Align::Left,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                &weather.condition,
                D2D_RECT_F {
                    left: w * 0.46,
                    top: 40.0 * s,
                    right: w - 18.0 * s,
                    bottom: 60.0 * s,
                },
                13.0 * s,
                Weight::SemiBold,
                Align::Right,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                &weather.high_low,
                D2D_RECT_F {
                    left: w * 0.46,
                    top: 60.0 * s,
                    right: w - 18.0 * s,
                    bottom: 80.0 * s,
                },
                12.0 * s,
                Weight::Normal,
                Align::Right,
                muted,
            )?;

            // Hairline divider
            let div_color = muted_rgb(data.dark, 0.25);
            unsafe {
                let brush = dc.CreateSolidColorBrush(&div_color, None)?;
                dc.DrawLine(
                    Vector2::new(18.0 * s, 88.0 * s),
                    Vector2::new(w - 18.0 * s, 88.0 * s),
                    &brush,
                    1.0 * s,
                    None,
                );
            }

            // Forecast strip
            let count = weather.slots.len().min(4);
            if count > 0 {
                let strip_w = (w - 32.0 * s) / count as f32;
                for (i, slot) in weather.slots.iter().take(count).enumerate() {
                    let sl = 16.0 * s + i as f32 * strip_w;
                    let sr = sl + strip_w;
                    draw_text(
                        gfx,
                        dc,
                        &slot.label,
                        D2D_RECT_F {
                            left: sl,
                            top: 94.0 * s,
                            right: sr,
                            bottom: 112.0 * s,
                        },
                        11.0 * s,
                        Weight::SemiBold,
                        Align::Center,
                        muted,
                    )?;
                    draw_text(
                        gfx,
                        dc,
                        &slot.temp,
                        D2D_RECT_F {
                            left: sl,
                            top: 134.0 * s,
                            right: sr,
                            bottom: 154.0 * s,
                        },
                        13.0 * s,
                        Weight::Bold,
                        Align::Center,
                        ink,
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn paint_weather_glyphs(
    gfx: &Gfx,
    children: &windows::UI::Composition::VisualCollection,
    size: DesktopWidgetSize,
    w: f32,
    _h: f32,
    s: f32,
    data: &WidgetDataSnapshot,
) -> Result<()> {
    let Some(weather) = data.weather.as_ref() else {
        return Ok(());
    };
    let opacity = if data.dimmed { 0.72 } else { 1.0 };

    match size {
        DesktopWidgetSize::Small => {
            if let Ok(brush) = gfx.weather_icon(weather.glyph, s * 0.78) {
                let side = 31.2 * s;
                let sprite = gfx.compositor.CreateSpriteVisual()?;
                sprite.SetSize(Vector2::new(side, side))?;
                sprite.SetOffset(Vector3::new(w - side - 14.0 * s, 12.0 * s, 0.0))?;
                sprite.SetOpacity(opacity)?;
                sprite.SetBrush(&brush)?;
                children.InsertAtTop(&sprite)?;
            }
        }
        DesktopWidgetSize::Medium => {
            if let Ok(brush) = gfx.weather_icon(weather.glyph, s * 0.72) {
                let side = 28.8 * s;
                let sprite = gfx.compositor.CreateSpriteVisual()?;
                sprite.SetSize(Vector2::new(side, side))?;
                sprite.SetOffset(Vector3::new(w - side - 16.0 * s, 10.0 * s, 0.0))?;
                sprite.SetOpacity(opacity)?;
                sprite.SetBrush(&brush)?;
                children.InsertAtTop(&sprite)?;
            }
            let count = weather.slots.len().min(4);
            if count > 0 {
                let strip_w = (w - 32.0 * s) / count as f32;
                let icon_side = 20.0 * s;
                for (i, slot) in weather.slots.iter().take(count).enumerate() {
                    if let Ok(brush) = gfx.weather_icon(slot.glyph, s * 0.5) {
                        let sl = 16.0 * s + i as f32 * strip_w;
                        let sprite = gfx.compositor.CreateSpriteVisual()?;
                        sprite.SetSize(Vector2::new(icon_side, icon_side))?;
                        sprite.SetOffset(Vector3::new(
                            sl + (strip_w - icon_side) / 2.0,
                            113.0 * s,
                            0.0,
                        ))?;
                        sprite.SetOpacity(opacity)?;
                        sprite.SetBrush(&brush)?;
                        children.InsertAtTop(&sprite)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn paint_battery(
    gfx: &Gfx,
    dc: &ID2D1DeviceContext,
    size: DesktopWidgetSize,
    w: f32,
    h: f32,
    s: f32,
    data: &WidgetDataSnapshot,
) -> Result<()> {
    let ink_mode = if data.dark { Ink::Dark } else { Ink::Light };
    let ink = ink_rgb(data.dark, if data.dimmed { 0.88 } else { 0.98 });
    let muted = muted_rgb(data.dark, if data.dimmed { 0.65 } else { 0.80 });
    let track = muted_rgb(data.dark, 0.22);

    let pc_pct = data.battery_percent;
    let pc_color = if data.dimmed {
        ink
    } else if let Some(pct) = pc_pct {
        battery_fill_color(pct, data.battery_charging, data.battery_saver, ink_mode)
    } else {
        c(0.20, 0.78, 0.35, 1.0)
    };

    match size {
        DesktopWidgetSize::Small => {
            let pct_text = pc_pct.map_or_else(|| "AC".to_owned(), |p| format!("{p}%"));
            let frac = pc_pct.map_or(1.0, |p| f32::from(p) / 100.0);
            draw_ring(
                dc,
                w / 2.0,
                56.0 * s,
                28.0 * s,
                6.0 * s,
                frac,
                track,
                pc_color,
            )?;
            draw_text(
                gfx,
                dc,
                if data.battery_charging { "⚡" } else { "🔋" },
                D2D_RECT_F {
                    left: w / 2.0 - 16.0 * s,
                    top: 40.0 * s,
                    right: w / 2.0 + 16.0 * s,
                    bottom: 72.0 * s,
                },
                16.0 * s,
                Weight::Bold,
                Align::Center,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                &pct_text,
                D2D_RECT_F {
                    left: 14.0 * s,
                    top: 94.0 * s,
                    right: w - 14.0 * s,
                    bottom: 132.0 * s,
                },
                30.0 * s,
                Weight::Bold,
                Align::Center,
                ink,
            )?;
            if let Some(rem) = &data.battery_remaining {
                draw_text(
                    gfx,
                    dc,
                    rem,
                    D2D_RECT_F {
                        left: 14.0 * s,
                        top: h - 32.0 * s,
                        right: w - 14.0 * s,
                        bottom: h - 12.0 * s,
                    },
                    11.5 * s,
                    Weight::Normal,
                    Align::Center,
                    muted,
                )?;
            }
        }
        DesktopWidgetSize::Medium => {
            let mut slots: Vec<(String, Option<u8>, D2D1_COLOR_F, &str)> = Vec::with_capacity(4);
            slots.push((
                "PC".to_owned(),
                pc_pct,
                pc_color,
                if data.battery_charging { "⚡" } else { "💻" },
            ));
            for acc in data.accessories.iter().take(3) {
                let col = if data.dimmed {
                    ink
                } else if acc.percent.is_some_and(|p| p <= 20) {
                    c(1.0, 0.27, 0.23, 1.0)
                } else {
                    c(0.20, 0.78, 0.35, 1.0)
                };
                slots.push((acc.name.clone(), acc.percent, col, acc.kind));
            }
            let slot_w = (w - 24.0 * s) / 4.0;
            for (i, (label, pct, ring_col, glyph)) in slots.into_iter().enumerate() {
                let sx = 12.0 * s + i as f32 * slot_w;
                let cx = sx + slot_w / 2.0;
                let frac = pct.map_or(0.0, |p| f32::from(p) / 100.0);
                draw_ring(dc, cx, 56.0 * s, 24.0 * s, 5.2 * s, frac, track, ring_col)?;
                draw_text(
                    gfx,
                    dc,
                    glyph,
                    D2D_RECT_F {
                        left: cx - 14.0 * s,
                        top: 42.0 * s,
                        right: cx + 14.0 * s,
                        bottom: 70.0 * s,
                    },
                    14.0 * s,
                    Weight::Normal,
                    Align::Center,
                    ink,
                )?;
                let pct_str = pct.map_or_else(|| "—".to_owned(), |p| format!("{p}%"));
                draw_text(
                    gfx,
                    dc,
                    &pct_str,
                    D2D_RECT_F {
                        left: sx + 2.0 * s,
                        top: 90.0 * s,
                        right: sx + slot_w - 2.0 * s,
                        bottom: 118.0 * s,
                    },
                    18.0 * s,
                    Weight::Bold,
                    Align::Center,
                    ink,
                )?;
                draw_text(
                    gfx,
                    dc,
                    &label,
                    D2D_RECT_F {
                        left: sx + 2.0 * s,
                        top: 122.0 * s,
                        right: sx + slot_w - 2.0 * s,
                        bottom: 144.0 * s,
                    },
                    11.0 * s,
                    Weight::Normal,
                    Align::Center,
                    muted,
                )?;
            }
        }
    }
    Ok(())
}

fn paint_system(
    gfx: &Gfx,
    dc: &ID2D1DeviceContext,
    size: DesktopWidgetSize,
    w: f32,
    h: f32,
    s: f32,
    data: &WidgetDataSnapshot,
) -> Result<()> {
    let ink = ink_rgb(data.dark, if data.dimmed { 0.88 } else { 0.98 });
    let muted = muted_rgb(data.dark, if data.dimmed { 0.65 } else { 0.80 });
    let track = muted_rgb(data.dark, 0.22);

    let cpu_color = if data.dimmed {
        ink
    } else if data.cpu_percent >= 85 {
        c(1.0, 0.27, 0.23, 1.0)
    } else {
        c(0.22, 0.58, 1.0, 1.0)
    };
    let ram_color = if data.dimmed {
        ink
    } else if data.ram_percent >= 85 {
        c(0.98, 0.60, 0.0, 1.0)
    } else {
        c(0.68, 0.38, 0.96, 1.0)
    };

    match size {
        DesktopWidgetSize::Small => {
            draw_ring(
                dc,
                w / 2.0,
                56.0 * s,
                28.0 * s,
                6.0 * s,
                f32::from(data.cpu_percent) / 100.0,
                track,
                cpu_color,
            )?;
            draw_text(
                gfx,
                dc,
                "CPU",
                D2D_RECT_F {
                    left: w / 2.0 - 20.0 * s,
                    top: 44.0 * s,
                    right: w / 2.0 + 20.0 * s,
                    bottom: 68.0 * s,
                },
                11.0 * s,
                Weight::Bold,
                Align::Center,
                muted,
            )?;
            draw_text(
                gfx,
                dc,
                &format!("{}%", data.cpu_percent),
                D2D_RECT_F {
                    left: 14.0 * s,
                    top: 94.0 * s,
                    right: w - 14.0 * s,
                    bottom: 132.0 * s,
                },
                30.0 * s,
                Weight::Bold,
                Align::Center,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                &format!("RAM {}%", data.ram_percent),
                D2D_RECT_F {
                    left: 14.0 * s,
                    top: h - 32.0 * s,
                    right: w - 14.0 * s,
                    bottom: h - 12.0 * s,
                },
                11.5 * s,
                Weight::SemiBold,
                Align::Center,
                muted,
            )?;
        }
        DesktopWidgetSize::Medium => {
            let left_cx = w * 0.27;
            let right_cx = w * 0.73;
            draw_ring(
                dc,
                left_cx,
                56.0 * s,
                26.0 * s,
                5.6 * s,
                f32::from(data.cpu_percent) / 100.0,
                track,
                cpu_color,
            )?;
            draw_text(
                gfx,
                dc,
                "CPU",
                D2D_RECT_F {
                    left: left_cx - 22.0 * s,
                    top: 46.0 * s,
                    right: left_cx + 22.0 * s,
                    bottom: 66.0 * s,
                },
                10.5 * s,
                Weight::Bold,
                Align::Center,
                muted,
            )?;
            draw_text(
                gfx,
                dc,
                &format!("{}%", data.cpu_percent),
                D2D_RECT_F {
                    left: 16.0 * s,
                    top: 88.0 * s,
                    right: w * 0.5,
                    bottom: 118.0 * s,
                },
                22.0 * s,
                Weight::Bold,
                Align::Center,
                ink,
            )?;

            draw_ring(
                dc,
                right_cx,
                56.0 * s,
                26.0 * s,
                5.6 * s,
                f32::from(data.ram_percent) / 100.0,
                track,
                ram_color,
            )?;
            draw_text(
                gfx,
                dc,
                "RAM",
                D2D_RECT_F {
                    left: right_cx - 22.0 * s,
                    top: 46.0 * s,
                    right: right_cx + 22.0 * s,
                    bottom: 66.0 * s,
                },
                10.5 * s,
                Weight::Bold,
                Align::Center,
                muted,
            )?;
            draw_text(
                gfx,
                dc,
                &format!("{}%", data.ram_percent),
                D2D_RECT_F {
                    left: w * 0.5,
                    top: 88.0 * s,
                    right: w - 16.0 * s,
                    bottom: 118.0 * s,
                },
                22.0 * s,
                Weight::Bold,
                Align::Center,
                ink,
            )?;

            let net_str = format!(
                "↑ {}   ↓ {}",
                format_net_rate(data.net_up),
                format_net_rate(data.net_down)
            );
            draw_text(
                gfx,
                dc,
                &net_str,
                D2D_RECT_F {
                    left: 16.0 * s,
                    top: h - 34.0 * s,
                    right: w - 16.0 * s,
                    bottom: h - 12.0 * s,
                },
                12.0 * s,
                Weight::SemiBold,
                Align::Center,
                muted,
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn paint_media(
    gfx: &Gfx,
    dc: &ID2D1DeviceContext,
    size: DesktopWidgetSize,
    w: f32,
    h: f32,
    s: f32,
    data: &WidgetDataSnapshot,
    strings: &Strings,
) -> Result<()> {
    let ink = ink_rgb(data.dark, if data.dimmed { 0.88 } else { 0.98 });
    let muted = muted_rgb(data.dark, if data.dimmed { 0.65 } else { 0.80 });
    let btn_bg = if data.dark {
        c(1.0, 1.0, 1.0, if data.dimmed { 0.12 } else { 0.20 })
    } else {
        c(0.0, 0.0, 0.0, if data.dimmed { 0.08 } else { 0.14 })
    };

    let (title, artist, playing, cover) = match data.media.as_ref() {
        Some(m) => (
            m.title.as_str(),
            m.artist.as_str(),
            m.playing,
            m.cover.as_ref(),
        ),
        None => (strings.widget_no_media, "", false, None),
    };

    let hits = media_hit_rects(size, w, h, s);

    match size {
        DesktopWidgetSize::Small => {
            let art_rect = D2D_RECT_F {
                left: 14.0 * s,
                top: 14.0 * s,
                right: 70.0 * s,
                bottom: 70.0 * s,
            };
            paint_cover_art(gfx, dc, art_rect, 12.0 * s, cover, ink, muted)?;
            draw_text(
                gfx,
                dc,
                title,
                D2D_RECT_F {
                    left: 14.0 * s,
                    top: 80.0 * s,
                    right: w - 54.0 * s,
                    bottom: 104.0 * s,
                },
                14.0 * s,
                Weight::Bold,
                Align::Left,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                artist,
                D2D_RECT_F {
                    left: 14.0 * s,
                    top: 104.0 * s,
                    right: w - 54.0 * s,
                    bottom: 126.0 * s,
                },
                12.0 * s,
                Weight::Normal,
                Align::Left,
                muted,
            )?;
            if let Some((_, rect)) = hits.first() {
                let cx = (rect.left + rect.right) as f32 / 2.0;
                let cy = (rect.top + rect.bottom) as f32 / 2.0;
                let r = (rect.right - rect.left) as f32 / 2.0;
                unsafe {
                    let bg = dc.CreateSolidColorBrush(&btn_bg, None)?;
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2::new(cx, cy),
                            radiusX: r,
                            radiusY: r,
                        },
                        &bg,
                    );
                }
                draw_text(
                    gfx,
                    dc,
                    if playing { "⏸" } else { "▶" },
                    D2D_RECT_F {
                        left: rect.left as f32,
                        top: rect.top as f32,
                        right: rect.right as f32,
                        bottom: rect.bottom as f32,
                    },
                    14.0 * s,
                    Weight::Bold,
                    Align::Center,
                    ink,
                )?;
            }
        }
        DesktopWidgetSize::Medium => {
            let art_side = h - 28.0 * s;
            let art_rect = D2D_RECT_F {
                left: 14.0 * s,
                top: 14.0 * s,
                right: 14.0 * s + art_side,
                bottom: 14.0 * s + art_side,
            };
            paint_cover_art(gfx, dc, art_rect, 14.0 * s, cover, ink, muted)?;

            let tx = 14.0 * s + art_side + 14.0 * s;
            draw_text(
                gfx,
                dc,
                title,
                D2D_RECT_F {
                    left: tx,
                    top: 22.0 * s,
                    right: w - 16.0 * s,
                    bottom: 50.0 * s,
                },
                16.0 * s,
                Weight::Bold,
                Align::Left,
                ink,
            )?;
            draw_text(
                gfx,
                dc,
                artist,
                D2D_RECT_F {
                    left: tx,
                    top: 50.0 * s,
                    right: w - 16.0 * s,
                    bottom: 74.0 * s,
                },
                13.0 * s,
                Weight::Normal,
                Align::Left,
                muted,
            )?;
            for (hit, rect) in hits {
                let cx = (rect.left + rect.right) as f32 / 2.0;
                let cy = (rect.top + rect.bottom) as f32 / 2.0;
                let r = (rect.right - rect.left) as f32 / 2.0;
                unsafe {
                    let bg = dc.CreateSolidColorBrush(&btn_bg, None)?;
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2::new(cx, cy),
                            radiusX: r,
                            radiusY: r,
                        },
                        &bg,
                    );
                }
                let glyph = match hit {
                    MediaHit::Prev => "⏮",
                    MediaHit::PlayPause => {
                        if playing {
                            "⏸"
                        } else {
                            "▶"
                        }
                    }
                    MediaHit::Next => "⏭",
                };
                draw_text(
                    gfx,
                    dc,
                    glyph,
                    D2D_RECT_F {
                        left: rect.left as f32,
                        top: rect.top as f32,
                        right: rect.right as f32,
                        bottom: rect.bottom as f32,
                    },
                    13.0 * s,
                    Weight::Bold,
                    Align::Center,
                    ink,
                )?;
            }
        }
    }
    Ok(())
}

fn paint_cover_art(
    gfx: &Gfx,
    dc: &ID2D1DeviceContext,
    rect: D2D_RECT_F,
    radius: f32,
    cover: Option<&IconImage>,
    ink: D2D1_COLOR_F,
    muted: D2D1_COLOR_F,
) -> Result<()> {
    if let Some(img) = cover {
        let factory = unsafe { dc.GetFactory()? };
        let rounded_geom = unsafe {
            factory.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            })?
        };
        unsafe {
            let layer = dc.CreateLayer(None)?;
            let mut params = windows::Win32::Graphics::Direct2D::D2D1_LAYER_PARAMETERS1 {
                contentBounds: rect,
                geometricMask: std::mem::ManuallyDrop::new(Some(rounded_geom.cast()?)),
                maskAntialiasMode:
                    windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: windows_numerics::Matrix3x2::identity(),
                opacity: 1.0,
                ..Default::default()
            };
            dc.PushLayer(&params, &layer);
            let res = Gfx::draw_bitmap_in(dc, img, rect);
            dc.PopLayer();
            std::mem::ManuallyDrop::drop(&mut params.geometricMask);
            res?;
        }
        return Ok(());
    }

    let bg_col = c(muted.r, muted.g, muted.b, 0.22);
    unsafe {
        let brush = dc.CreateSolidColorBrush(&bg_col, None)?;
        dc.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            },
            &brush,
        );
    }
    draw_text(
        gfx,
        dc,
        "♪",
        rect,
        (rect.bottom - rect.top) * 0.42,
        Weight::Bold,
        Align::Center,
        ink,
    )
}

/// Converts a `muelle_weather::Forecast` into a compact `WidgetWeather`.
pub fn build_widget_weather(
    city: &str,
    forecast: &muelle_weather::Forecast,
    unit: muelle_config::WeatherTemperatureUnit,
) -> WidgetWeather {
    let cur = &forecast.current;
    let degrees = dock_weather::degrees(cur.temperature_c, unit);
    let glyph = dock_weather::glyph(cur.condition, cur.is_day);
    let condition = condition_label(cur.condition).to_owned();
    let high_low = forecast.days.first().map_or_else(String::new, |d| {
        format!(
            "H:{} L:{}",
            dock_weather::degrees(d.high_c, unit),
            dock_weather::degrees(d.low_c, unit)
        )
    });

    let mut slots = Vec::new();
    for hour in forecast.hours.iter().filter(|h| h.time > cur.time).take(4) {
        let label = format_hour_offset(hour.time, forecast.utc_offset_seconds);
        slots.push(WidgetWeatherSlot {
            label,
            temp: dock_weather::degrees(hour.temperature_c, unit),
            glyph: dock_weather::glyph(hour.condition, hour.is_day),
        });
    }
    if slots.is_empty() {
        for (idx, day) in forecast.days.iter().skip(1).take(4).enumerate() {
            slots.push(WidgetWeatherSlot {
                label: format!("+{}d", idx + 1),
                temp: dock_weather::degrees(day.high_c, unit),
                glyph: dock_weather::glyph(day.condition, Some(true)),
            });
        }
    }

    WidgetWeather {
        city: city.to_owned(),
        degrees,
        condition,
        high_low,
        glyph,
        is_day: cur.is_day != Some(false),
        slots,
    }
}

fn format_hour_offset(unix_secs: i64, utc_offset_secs: i32) -> String {
    let local = unix_secs + i64::from(utc_offset_secs);
    let secs_in_day = local.rem_euclid(86_400);
    let hour = secs_in_day / 3_600;
    format!("{hour:02}h")
}

fn condition_label(cond: muelle_weather::Condition) -> &'static str {
    use muelle_weather::Condition;
    match cond {
        Condition::Clear => "Clear",
        Condition::PartlyCloudy => "Partly Cloudy",
        Condition::Overcast => "Overcast",
        Condition::Fog => "Fog",
        Condition::Drizzle => "Drizzle",
        Condition::Rain => "Rain",
        Condition::FreezingRain => "Freezing Rain",
        Condition::Snow => "Snow",
        Condition::Showers => "Showers",
        Condition::Thunderstorm => "Storm",
        Condition::Unknown => "Weather",
    }
}

#[cfg(test)]
mod perf_tests {
    use super::*;

    #[test]
    fn desktop_widget_layers_and_diff_skip_unchanged_and_preserve_backdrop() -> Result<()> {
        use windows::Win32::System::WinRT::{
            CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT,
            DispatcherQueueOptions,
        };
        let a = WidgetDataSnapshot {
            cpu_percent: 15,
            ram_percent: 60,
            net_up: 1_500,
            net_down: 2_048,
            ..WidgetDataSnapshot::default()
        };
        let mut b = a.clone();
        // Sub-KB jitter that formats to the same "1 KB/s" string should not trigger a System redraw.
        b.net_up = 1_600;
        b.minute = 42; // unrelated Clock field change
        assert!(a.same_for_kind(&b, DesktopWidgetKind::System));
        assert!(!a.same_for_kind(&b, DesktopWidgetKind::Clock));

        let _queue = unsafe {
            CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_STA,
            })?
        };
        let gfx = Gfx::new()?;
        let root = gfx.compositor.CreateContainerVisual()?;
        let mut layers = WidgetLayers::new(&gfx, &root)?;
        let text = crate::strings::text();

        paint_widget(
            &gfx,
            &root,
            &mut layers,
            DesktopWidgetKind::System,
            DesktopWidgetSize::Small,
            160,
            160,
            1.0,
            &a,
            text,
        )?;
        let brush_before = layers.backdrop.Brush()?;

        let mut c_snap = a.clone();
        c_snap.cpu_percent = 45;
        paint_widget(
            &gfx,
            &root,
            &mut layers,
            DesktopWidgetKind::System,
            DesktopWidgetSize::Small,
            160,
            160,
            1.0,
            &c_snap,
            text,
        )?;
        // Data changed, but backdrop parameters (size, scale, dark, dimmed) did not:
        // the exact same backdrop brush instance must remain bound.
        let brush_after = layers.backdrop.Brush()?;
        assert_eq!(brush_before, brush_after);
        Ok(())
    }
}
