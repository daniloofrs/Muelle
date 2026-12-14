//! Battery popover in the menu bar: status & remaining time, 3-way Windows
//! power mode switcher, top CPU-consuming apps, and Battery Settings shortcut.

use anyhow::Result;
use muelle_shell::{energy::AppEnergy, power::PowerMode, system::Battery};
use windows::{UI::Composition::VisualCollection, core::Interface};

use crate::{
    gfx::Gfx,
    strings::{self, Strings},
};

use super::{
    IslandAction, Look, MenuBar, Span,
    island::IslandGeometry,
    paint::{add_panel_text, add_rounded_box, add_visual, rgba},
};

pub(super) const BATTERY_PANEL_WIDTH: f32 = 276.0;
const PANEL_MARGIN: f32 = 8.0;
const HEADER_AND_MODE_HEIGHT: f32 = 160.0;
const EMPTY_ENERGY_BODY_HEIGHT: f32 = 22.0;
const ENERGY_ROW_HEIGHT: f32 = 22.0;
const FOOTER_HEIGHT: f32 = 52.0;
const MAX_ENERGY_ROWS: usize = 3;

/// Positions the battery popover centered under `center`, clamped inside the
/// display width with an 8 DIP margin on each side.
pub(super) fn battery_span_under(center: f32, width: f32, scale: f32) -> Span {
    let px = |value: f32| (value * scale).round();
    let margin = px(PANEL_MARGIN).min(width / 4.0);
    let panel_width = px(BATTERY_PANEL_WIDTH).min((width - margin * 2.0).max(0.0));
    let left = (center - panel_width / 2.0)
        .round()
        .clamp(margin, (width - margin - panel_width).max(margin));
    Span {
        left,
        right: left + panel_width,
    }
}

/// Logical height of the battery popover for the current list of top consumers.
pub(super) fn battery_panel_height(energy_apps: Option<&[AppEnergy]>) -> f32 {
    let rows = energy_apps.map_or(0, |apps| apps.len().min(MAX_ENERGY_ROWS));
    let body = if rows == 0 {
        EMPTY_ENERGY_BODY_HEIGHT
    } else {
        rows as f32 * ENERGY_ROW_HEIGHT
    };
    HEADER_AND_MODE_HEIGHT + body + FOOTER_HEIGHT
}

pub(super) fn battery_status_subtitle(battery: Battery, text: &Strings) -> String {
    if battery.charging {
        return if battery.percent >= 100 {
            text.battery_fully_charged.to_owned()
        } else {
            text.battery_charging.to_owned()
        };
    }
    let state = if battery.saver {
        text.battery_saver
    } else {
        text.battery_on_battery
    };
    match battery.remaining_minutes {
        Some(0) => format!("{state} · <1m"),
        Some(m @ 1..=59) => format!("{state} · {m}m"),
        Some(m) if m.is_multiple_of(60) => format!("{state} · {}h", m / 60),
        Some(m) => format!("{state} · {}h {}m", m / 60, m % 60),
        None => state.to_owned(),
    }
}

fn truncate_app_name(name: &str, max_chars: usize) -> String {
    let mut chars = name.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

impl MenuBar {
    pub(super) fn draw_battery_panel(
        &mut self,
        gfx: &Gfx,
        content: &VisualCollection,
        geometry: IslandGeometry,
        look: &Look,
        battery: Battery,
    ) -> Result<()> {
        let c = &gfx.compositor;
        let px = |v: f32| geometry.px(v);
        let scale = geometry.scale;
        let width = geometry.width;
        let ink = geometry.ink();
        let text = strings::text();
        let pad = px(16.0);
        let inner_w = (width - pad * 2.0).max(0.0);

        // 1. Header row: "Battery" + "XX%"
        add_panel_text(
            gfx,
            content,
            text.battery_title,
            pad,
            px(14.0),
            scale,
            13.0,
            true,
            ink,
            0.94,
        )?;
        let pct_label =
            gfx.text_brush_sized(&format!("{}%", battery.percent), scale, 13.0, true, ink)?;
        let pct_visual = add_visual(
            c,
            content,
            &pct_label.brush.cast()?,
            width - pad - pct_label.width,
            px(14.0),
            pct_label.width,
            pct_label.height,
        )?;
        pct_visual.SetOpacity(0.94)?;

        // 2. Status subtitle
        let subtitle = battery_status_subtitle(battery, text);
        add_panel_text(
            gfx,
            content,
            &subtitle,
            pad,
            px(34.0),
            scale,
            11.0,
            false,
            ink,
            0.72,
        )?;

        // Divider 1
        add_rounded_box(
            c,
            content,
            pad,
            px(56.0),
            inner_w,
            1.0,
            0.0,
            geometry.border(),
            None,
        )?;

        // 3. Power Mode segmented control
        add_panel_text(
            gfx,
            content,
            text.battery_power_mode,
            pad,
            px(66.0),
            scale,
            11.0,
            false,
            ink,
            0.72,
        )?;
        let pill_top = px(86.0);
        let pill_h = px(28.0);
        add_rounded_box(
            c,
            content,
            pad,
            pill_top,
            inner_w,
            pill_h,
            px(9.0),
            geometry.control_fill(),
            Some(geometry.border()),
        )?;
        let modes = [
            (PowerMode::Efficiency, text.battery_mode_efficiency),
            (PowerMode::Balanced, text.battery_mode_balanced),
            (PowerMode::Performance, text.battery_mode_performance),
        ];
        let seg_w = inner_w / 3.0;
        let active_fill = if look.light {
            rgba(0, 0, 0, 26)
        } else {
            rgba(255, 255, 255, 62)
        };
        for (idx, (mode, label_text)) in modes.into_iter().enumerate() {
            let seg_x = pad + idx as f32 * seg_w;
            let active = look.power_mode == Some(mode);
            if active {
                let inset = px(2.5);
                add_rounded_box(
                    c,
                    content,
                    seg_x + inset,
                    pill_top + inset,
                    (seg_w - inset * 2.0).max(0.0),
                    (pill_h - inset * 2.0).max(0.0),
                    px(6.5),
                    active_fill,
                    None,
                )?;
            }
            let seg_label = gfx.text_brush_sized(label_text, scale, 11.0, active, ink)?;
            let label_visual = add_visual(
                c,
                content,
                &seg_label.brush.cast()?,
                seg_x + ((seg_w - seg_label.width) / 2.0).max(0.0),
                pill_top + ((pill_h - seg_label.height) / 2.0).max(0.0),
                seg_label.width.min(seg_w),
                seg_label.height,
            )?;
            label_visual.SetOpacity(if active { 0.96 } else { 0.78 })?;
            self.island_hits.push(geometry.hit(
                seg_x,
                pill_top,
                seg_w,
                pill_h,
                IslandAction::SetPowerMode(mode),
            ));
        }

        // Divider 2
        add_rounded_box(
            c,
            content,
            pad,
            px(126.0),
            inner_w,
            1.0,
            0.0,
            geometry.border(),
            None,
        )?;

        // 4. Significant Energy section
        add_panel_text(
            gfx,
            content,
            text.battery_significant_energy,
            pad,
            px(136.0),
            scale,
            11.0,
            false,
            ink,
            0.72,
        )?;
        let mut body_y = px(158.0);
        match look.energy_apps.as_deref() {
            None => {
                add_panel_text(
                    gfx,
                    content,
                    text.battery_measuring,
                    pad,
                    body_y,
                    scale,
                    11.5,
                    false,
                    ink,
                    0.58,
                )?;
                body_y += px(EMPTY_ENERGY_BODY_HEIGHT);
            }
            Some([]) => {
                add_panel_text(
                    gfx,
                    content,
                    text.battery_no_significant_energy,
                    pad,
                    body_y,
                    scale,
                    11.5,
                    false,
                    ink,
                    0.58,
                )?;
                body_y += px(EMPTY_ENERGY_BODY_HEIGHT);
            }
            Some(apps) => {
                for app in apps.iter().take(MAX_ENERGY_ROWS) {
                    let name = truncate_app_name(&app.name, 22);
                    add_panel_text(
                        gfx, content, &name, pad, body_y, scale, 11.5, false, ink, 0.90,
                    )?;
                    let cpu = gfx.text_brush_sized(
                        &format!("{}%", app.cpu_percent),
                        scale,
                        11.5,
                        false,
                        ink,
                    )?;
                    let cpu_visual = add_visual(
                        c,
                        content,
                        &cpu.brush.cast()?,
                        width - pad - cpu.width,
                        body_y,
                        cpu.width,
                        cpu.height,
                    )?;
                    cpu_visual.SetOpacity(0.70)?;
                    body_y += px(ENERGY_ROW_HEIGHT);
                }
            }
        }

        // Divider 3 + Footer button
        let div3_y = body_y + px(8.0);
        add_rounded_box(
            c,
            content,
            pad,
            div3_y,
            inner_w,
            1.0,
            0.0,
            geometry.border(),
            None,
        )?;
        let btn_top = div3_y + px(10.0);
        let btn_h = px(28.0);
        add_rounded_box(
            c,
            content,
            pad,
            btn_top,
            inner_w,
            btn_h,
            px(8.0),
            geometry.control_fill(),
            Some(geometry.border()),
        )?;
        let btn_label = gfx.text_brush_sized(text.battery_settings, scale, 11.5, false, ink)?;
        let btn_visual = add_visual(
            c,
            content,
            &btn_label.brush.cast()?,
            pad + ((inner_w - btn_label.width) / 2.0).max(0.0),
            btn_top + ((btn_h - btn_label.height) / 2.0).max(0.0),
            btn_label.width.min(inner_w),
            btn_label.height,
        )?;
        btn_visual.SetOpacity(0.92)?;
        self.island_hits.push(geometry.hit(
            pad,
            btn_top,
            inner_w,
            btn_h,
            IslandAction::OpenBatterySettings,
        ));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use muelle_shell::energy::AppEnergy;

    use super::*;

    #[test]
    fn battery_span_under_clamps_to_screen_edges() {
        let span = battery_span_under(1890.0, 1920.0, 1.0);
        assert_eq!(span.right, 1912.0);
        assert_eq!(span.width(), BATTERY_PANEL_WIDTH);

        let left_span = battery_span_under(20.0, 1920.0, 1.0);
        assert_eq!(left_span.left, 8.0);
        assert_eq!(left_span.width(), BATTERY_PANEL_WIDTH);

        let narrow = battery_span_under(100.0, 240.0, 1.0);
        assert!(narrow.left >= 8.0 && narrow.right <= 232.0);
    }

    #[test]
    fn battery_panel_height_grows_with_top_apps_up_to_three() {
        let empty = battery_panel_height(None);
        let zero = battery_panel_height(Some(&[]));
        assert_eq!(empty, zero);
        let two = battery_panel_height(Some(&[
            AppEnergy {
                name: "Chrome".into(),
                cpu_percent: 12,
            },
            AppEnergy {
                name: "Code".into(),
                cpu_percent: 5,
            },
        ]));
        assert!(two > empty);
        let four = battery_panel_height(Some(&[
            AppEnergy {
                name: "A".into(),
                cpu_percent: 10,
            },
            AppEnergy {
                name: "B".into(),
                cpu_percent: 9,
            },
            AppEnergy {
                name: "C".into(),
                cpu_percent: 8,
            },
            AppEnergy {
                name: "D".into(),
                cpu_percent: 7,
            },
        ]));
        let three = battery_panel_height(Some(&[
            AppEnergy {
                name: "A".into(),
                cpu_percent: 10,
            },
            AppEnergy {
                name: "B".into(),
                cpu_percent: 9,
            },
            AppEnergy {
                name: "C".into(),
                cpu_percent: 8,
            },
        ]));
        assert_eq!(four, three);
    }
}
