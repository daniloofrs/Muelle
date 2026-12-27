//! Volume popover in the menu bar: horizontal master slider, WASAPI output
//! device selector, per-application audio mixer, and Sound Settings shortcut.

use anyhow::Result;
use muelle_shell::{audio_devices::Device, audio_sessions::AppSession, status::Volume};
use windows::{UI::Composition::VisualCollection, core::Interface};

use crate::{gfx::Gfx, strings};

use super::{
    IslandAction, Look, MenuBar, Span, VolumeControls, VolumeTrack, glyph,
    island::IslandGeometry,
    paint::{add_panel_text, add_rounded_box, add_visual, retained_rounded_box, rgba},
};

pub(super) const VOLUME_PANEL_WIDTH: f32 = 276.0;
const PANEL_MARGIN: f32 = 8.0;
const MAX_OUTPUT_ROWS: usize = 5;
const MAX_SESSION_ROWS: usize = 4;
const HEADER_SLIDER_HEIGHT: f32 = 88.0;
const OUTPUT_HEADER_HEIGHT: f32 = 22.0;
const OUTPUT_ROW_HEIGHT: f32 = 26.0;
const APPS_SECTION_OVERHEAD: f32 = 34.0;
const APP_ROW_HEIGHT: f32 = 34.0;
const FOOTER_HEIGHT: f32 = 44.0;

/// Positions the volume popover centered under `center`, clamped inside the
/// display width with an 8 DIP margin on each side.
pub(super) fn volume_span_under(center: f32, width: f32, scale: f32) -> Span {
    let px = |value: f32| (value * scale).round();
    let margin = px(PANEL_MARGIN).min(width / 4.0);
    let panel_width = px(VOLUME_PANEL_WIDTH).min((width - margin * 2.0).max(0.0));
    let left = (center - panel_width / 2.0)
        .round()
        .clamp(margin, (width - margin - panel_width).max(margin));
    Span {
        left,
        right: left + panel_width,
    }
}

/// Logical height of the volume popover for the current outputs and app sessions.
pub(super) fn volume_panel_height(outputs: usize, sessions: usize) -> f32 {
    let output_rows = outputs.clamp(1, MAX_OUTPUT_ROWS) as f32;
    let outputs_height = OUTPUT_HEADER_HEIGHT + output_rows * OUTPUT_ROW_HEIGHT + 8.0;
    let session_rows = sessions.min(MAX_SESSION_ROWS);
    let sessions_height = if session_rows == 0 {
        0.0
    } else {
        APPS_SECTION_OVERHEAD + session_rows as f32 * APP_ROW_HEIGHT
    };
    HEADER_SLIDER_HEIGHT + outputs_height + sessions_height + FOOTER_HEIGHT
}

#[expect(dead_code, reason = "kept alongside upstream volume_mixer during v0.1.55 sync")]
fn truncate_name(name: &str, max_chars: usize) -> String {
    let mut chars = name.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

impl MenuBar {
    #[expect(dead_code, reason = "kept alongside upstream volume_mixer during v0.1.55 sync")]
    pub(super) fn draw_volume_panel(
        &mut self,
        gfx: &Gfx,
        layers: &VisualCollection,
        geometry: IslandGeometry,
        look: &Look,
        volume: Volume,
    ) -> Result<()> {
        let c = &gfx.compositor;
        let px = |v: f32| geometry.px(v);
        let scale = geometry.scale;
        let width = geometry.width;
        let ink = geometry.ink();
        let text = strings::text();
        let pad = px(16.0);
        let inner_w = (width - pad * 2.0).max(0.0);

        let percent = self.volume_target.unwrap_or(volume.percent);
        let accent_fill = if look.light {
            rgba(40, 48, 58, 220)
        } else {
            rgba(240, 244, 250, 235)
        };
        let active_row_fill = if look.light {
            rgba(0, 0, 0, 20)
        } else {
            rgba(255, 255, 255, 36)
        };

        // 1. Header: "Sound" + "XX%"
        add_panel_text(
            gfx,
            layers,
            text.sound_title,
            pad,
            px(14.0),
            scale,
            13.0,
            true,
            ink,
            0.94,
        )?;
        let pct_label = gfx.text_brush_sized(&format!("{percent}%"), scale, 12.5, true, ink)?;
        let pct_visual = add_visual(
            c,
            layers,
            &pct_label.brush.cast()?,
            width - pad - pct_label.width,
            px(14.0),
            pct_label.width,
            pct_label.height,
        )?;
        pct_visual.SetOpacity(0.92)?;

        // 2. Master horizontal slider + mute toggle icon
        let row_y = px(44.0);
        let btn_side = px(26.0);
        let symbol = if volume.muted {
            glyph::MUTE
        } else {
            glyph::VOLUME[volume.level.min(3) as usize]
        };
        let icon = gfx.glyph_brush(&[(symbol, 1.0)], scale * 0.95, ink)?;
        let icon_vis = add_visual(
            c,
            layers,
            &icon.brush.cast()?,
            pad,
            row_y + (btn_side - icon.height) / 2.0,
            icon.width,
            icon.height,
        )?;
        if volume.muted {
            icon_vis.SetOpacity(0.6)?;
        }
        self.island_hits.push(geometry.hit(
            pad - px(4.0),
            row_y,
            btn_side,
            btn_side,
            IslandAction::Mute,
        ));

        let track_left = pad + px(28.0);
        let track_len = (width - pad - track_left).max(px(40.0));
        let track_h = px(5.0).max(4.0);
        let track_center_y = row_y + btn_side / 2.0;
        let track_top = track_center_y - track_h / 2.0;
        add_rounded_box(
            c,
            layers,
            track_left,
            track_top,
            track_len,
            track_h,
            track_h / 2.0,
            geometry.control_fill(),
            None,
        )?;
        let (_, fill) = retained_rounded_box(
            c,
            layers,
            track_left,
            track_top,
            track_len,
            track_h,
            track_h / 2.0,
            accent_fill,
            None,
        )?;
        let mut controls = VolumeControls {
            fill,
            value: Some(pct_visual),
            geometry,
            center_x: None,
            length: track_len,
            horizontal: true,
            position_percent: None,
            label_percent: percent,
        };
        controls.move_to(percent)?;
        self.volume_controls = Some(controls);
        self.island_hits.push(geometry.hit(
            track_left - px(4.0),
            row_y,
            track_len + px(8.0),
            btn_side,
            IslandAction::Volume(VolumeTrack {
                start: geometry.left + track_left,
                end: geometry.left + track_left + track_len,
                across: geometry.top + track_center_y,
                horizontal: true,
            }),
        ));

        // Divider 1
        add_rounded_box(
            c,
            layers,
            pad,
            px(80.0),
            inner_w,
            1.0,
            0.0,
            geometry.border(),
            None,
        )?;

        // 3. Output devices list
        let mut y = 88.0;
        add_panel_text(
            gfx,
            layers,
            text.sound_output,
            pad,
            px(y),
            scale,
            11.0,
            false,
            ink,
            0.72,
        )?;
        y += OUTPUT_HEADER_HEIGHT;

        let outputs: &[Device] = &look.audio_outputs;
        let shown_outputs = outputs.len().min(MAX_OUTPUT_ROWS);
        if shown_outputs == 0 {
            add_panel_text(
                gfx,
                layers,
                text.media_no_output,
                pad,
                px(y + 3.0),
                scale,
                11.5,
                false,
                ink,
                0.55,
            )?;
            y += OUTPUT_ROW_HEIGHT;
        } else {
            for (idx, dev) in outputs.iter().take(MAX_OUTPUT_ROWS).enumerate() {
                let row_top = px(y);
                let row_h = px(OUTPUT_ROW_HEIGHT - 2.0);
                if dev.default {
                    add_rounded_box(
                        c,
                        layers,
                        pad - px(6.0),
                        row_top,
                        inner_w + px(12.0),
                        row_h,
                        px(7.0),
                        active_row_fill,
                        None,
                    )?;
                }
                let check = if dev.default { "✓ " } else { "   " };
                let label_text = format!("{check}{}", truncate_name(&dev.name, 28));
                add_panel_text(
                    gfx,
                    layers,
                    &label_text,
                    pad,
                    row_top + px(4.0),
                    scale,
                    11.5,
                    dev.default,
                    ink,
                    if dev.default { 0.96 } else { 0.80 },
                )?;
                self.island_hits.push(geometry.hit(
                    pad - px(6.0),
                    row_top,
                    inner_w + px(12.0),
                    row_h,
                    IslandAction::SelectAudioOutput(idx),
                ));
                y += OUTPUT_ROW_HEIGHT;
            }
        }
        y += 8.0;

        // 4. Per-app mixer (shown only when >= 1 session exists)
        let sessions: &[AppSession] = &look.audio_sessions;
        if !sessions.is_empty() {
            add_rounded_box(
                c,
                layers,
                pad,
                px(y),
                inner_w,
                1.0,
                0.0,
                geometry.border(),
                None,
            )?;
            y += 10.0;
            add_panel_text(
                gfx,
                layers,
                text.sound_apps,
                pad,
                px(y),
                scale,
                11.0,
                false,
                ink,
                0.72,
            )?;
            y += 24.0;

            for app in sessions.iter().take(MAX_SESSION_ROWS) {
                let row_top = px(y);
                let name = truncate_name(&app.name, 22);
                add_panel_text(
                    gfx,
                    layers,
                    &name,
                    pad,
                    row_top,
                    scale,
                    11.0,
                    false,
                    ink,
                    if app.muted { 0.55 } else { 0.90 },
                )?;
                let app_pct = gfx.text_brush_sized(
                    &format!("{}%", if app.muted { 0 } else { app.percent }),
                    scale,
                    10.5,
                    false,
                    ink,
                )?;
                let app_pct_vis = add_visual(
                    c,
                    layers,
                    &app_pct.brush.cast()?,
                    width - pad - app_pct.width,
                    row_top,
                    app_pct.width,
                    app_pct.height,
                )?;
                app_pct_vis.SetOpacity(0.72)?;

                let app_bar_y = row_top + px(16.0);
                let mute_glyph = if app.muted {
                    glyph::MUTE
                } else {
                    glyph::VOLUME[1]
                };
                let app_icon = gfx.glyph_brush(&[(mute_glyph, 1.0)], scale * 0.72, ink)?;
                let app_icon_vis = add_visual(
                    c,
                    layers,
                    &app_icon.brush.cast()?,
                    pad,
                    app_bar_y - px(2.0),
                    app_icon.width,
                    app_icon.height,
                )?;
                if app.muted {
                    app_icon_vis.SetOpacity(0.55)?;
                }
                self.island_hits.push(geometry.hit(
                    pad - px(4.0),
                    app_bar_y - px(4.0),
                    px(22.0),
                    px(18.0),
                    IslandAction::ToggleSessionMute(app.pid),
                ));

                let app_track_left = pad + px(22.0);
                let app_track_len = (width - pad - app_track_left).max(px(40.0));
                let app_track_h = px(4.0).max(3.0);
                add_rounded_box(
                    c,
                    layers,
                    app_track_left,
                    app_bar_y + px(3.0),
                    app_track_len,
                    app_track_h,
                    app_track_h / 2.0,
                    geometry.control_fill(),
                    None,
                )?;
                let fill_frac = if app.muted {
                    0.0
                } else {
                    f32::from(app.percent.min(100)) / 100.0
                };
                let fill_w = (app_track_len * fill_frac).round();
                if fill_w > 0.0 {
                    add_rounded_box(
                        c,
                        layers,
                        app_track_left,
                        app_bar_y + px(3.0),
                        fill_w,
                        app_track_h,
                        app_track_h / 2.0,
                        accent_fill,
                        None,
                    )?;
                }
                self.island_hits.push(geometry.hit(
                    app_track_left,
                    app_bar_y - px(4.0),
                    app_track_len,
                    px(18.0),
                    IslandAction::SetAppVolume {
                        pid: app.pid,
                        left: geometry.left + app_track_left,
                        width: app_track_len,
                    },
                ));
                y += APP_ROW_HEIGHT;
            }
        }

        // 5. Footer divider + "Sound settings..."
        add_rounded_box(
            c,
            layers,
            pad,
            px(y),
            inner_w,
            1.0,
            0.0,
            geometry.border(),
            None,
        )?;
        let footer_top = px(y + 6.0);
        let footer_h = px(28.0);
        add_panel_text(
            gfx,
            layers,
            text.sound_settings,
            pad,
            footer_top + px(6.0),
            scale,
            11.5,
            false,
            ink,
            0.86,
        )?;
        self.island_hits.push(geometry.hit(
            pad - px(4.0),
            footer_top,
            inner_w + px(8.0),
            footer_h,
            IslandAction::OpenSoundSettings,
        ));

        Ok(())
    }
}
