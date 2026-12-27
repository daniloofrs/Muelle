//! Unified macOS-style Control Center popover in the menu bar:
//! 2-column grid for Wi-Fi, Bluetooth, Light/Dark Theme, and Power Mode,
//! plus Display Brightness slider, Sound slider, Focus, and Windows Quick Settings.

use anyhow::Result;
use muelle_shell::{power::PowerMode, status::Network};
use windows::{UI::Composition::VisualCollection, core::Interface};

use crate::{
    gfx::{Gfx, TransportGlyph},
    media::Control as MediaControl,
    strings,
};

use super::{
    IslandAction, Look, MenuBar, Span, VolumeControls, VolumeTrack, glyph,
    island::{IslandGeometry, track_title},
    paint::{add_glass_card, add_panel_text, add_rounded_box, add_visual, retained_rounded_box, rgba},
};

pub(super) const CC_PANEL_WIDTH: f32 = 304.0;
const PANEL_MARGIN: f32 = 8.0;
const TOP_GRID_HEIGHT: f32 = 132.0;
const MEDIA_CARD_HEIGHT: f32 = 72.0;
const SLIDER_CARD_HEIGHT: f32 = 62.0;
const AUDIO_OUTPUT_ROW_HEIGHT: f32 = 22.0;
const AUDIO_OUTPUT_SECTION_PAD: f32 = 8.0;
const MAX_CC_AUDIO_OUTPUTS: usize = 3;
const FOOTER_HEIGHT: f32 = 42.0;

const WIFI_GLYPH: char = '\u{E701}';
const SUN_GLYPH: char = '\u{E706}';
const MOON_GLYPH: char = '\u{E708}';
const POWER_GLYPH: char = '\u{E945}';
const FOCUS_GLYPH: char = '\u{E708}';

/// Positions the Control Center popover centered under `center`, clamped inside
/// the display width with an 8 DIP margin on each side.
pub(super) fn control_center_span_under(center: f32, width: f32, scale: f32) -> Span {
    let px = |value: f32| (value * scale).round();
    let margin = px(PANEL_MARGIN).min(width / 4.0);
    let panel_width = px(CC_PANEL_WIDTH).min((width - margin * 2.0).max(0.0));
    let left = (center - panel_width / 2.0)
        .round()
        .clamp(margin, (width - margin - panel_width).max(margin));
    Span {
        left,
        right: left + panel_width,
    }
}

/// Logical height of the Control Center popover based on available modules.
pub(super) fn control_center_panel_height(
    has_brightness: bool,
    has_volume: bool,
    has_media: bool,
    audio_output_count: usize,
) -> f32 {
    let extra_outputs = if has_volume && audio_output_count > 1 {
        let rows = audio_output_count.min(MAX_CC_AUDIO_OUTPUTS) as f32;
        AUDIO_OUTPUT_SECTION_PAD + rows * AUDIO_OUTPUT_ROW_HEIGHT
    } else {
        0.0
    };
    TOP_GRID_HEIGHT
        + if has_media { MEDIA_CARD_HEIGHT } else { 0.0 }
        + if has_brightness {
            SLIDER_CARD_HEIGHT
        } else {
            0.0
        }
        + if has_volume {
            SLIDER_CARD_HEIGHT + extra_outputs
        } else {
            0.0
        }
        + FOOTER_HEIGHT
}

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
    pub(super) fn draw_control_center_panel(
        &mut self,
        gfx: &Gfx,
        layers: &VisualCollection,
        geometry: IslandGeometry,
        look: &Look,
    ) -> Result<()> {
        let c = &gfx.compositor;
        let px = |v: f32| geometry.px(v);
        let scale = geometry.scale;
        let width = geometry.width;
        let ink = geometry.ink();
        let text = strings::text();
        let pad = px(14.0);
        let gap = px(8.0);
        let inner_w = (width - pad * 2.0).max(0.0);
        let col_w = ((inner_w - gap) / 2.0).floor();
        let card_fill = geometry.control_fill();
        let light = look.light;
        let blue_accent = rgba(37, 99, 235, 255);
        let accent_fill = if light {
            rgba(40, 48, 58, 220)
        } else {
            rgba(240, 244, 250, 235)
        };

        // 1. Top 2-column grid (112 logical px tall, starting at y=12)
        let grid_top = px(12.0);
        let left_h = px(112.0);
        let right_x = pad + col_w + gap;
        let small_h = ((left_h - gap) / 2.0).floor();

        // Left tall card: Wi-Fi + Bluetooth
        add_glass_card(c, layers, pad, grid_top, col_w, left_h, px(14.0), card_fill, light)?;

        let wifi_on = !matches!(look.status.network, Network::Airplane | Network::Offline);
        let wifi_sub = match look.status.network {
            Network::Wifi { .. } => self
                .network_name
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| truncate_name(s, 12))
                .unwrap_or_else(|| text.cc_on.to_owned()),
            Network::Ethernet => text.network_ethernet.to_owned(),
            Network::Airplane => text.network_airplane.to_owned(),
            Network::Offline => text.wifi_off.to_owned(),
        };
        self.draw_cc_toggle_row(
            gfx,
            layers,
            geometry,
            pad + px(10.0),
            grid_top + px(10.0),
            col_w - px(20.0),
            px(42.0),
            WIFI_GLYPH,
            wifi_on,
            blue_accent,
            text.network_wifi,
            &wifi_sub,
            IslandAction::CcWifiToggle,
        )?;

        let bt_on = look.status.bluetooth_on;
        let bt_sub = if bt_on {
            text.cc_on
        } else {
            text.bluetooth_off
        };
        self.draw_cc_toggle_row(
            gfx,
            layers,
            geometry,
            pad + px(10.0),
            grid_top + px(60.0),
            col_w - px(20.0),
            px(42.0),
            glyph::BLUETOOTH,
            bt_on,
            blue_accent,
            text.bluetooth_title,
            bt_sub,
            IslandAction::CcBluetoothToggle,
        )?;

        // Top-right card: Light / Dark Theme
        let sys_light = look.system_light;
        add_glass_card(c, layers, right_x, grid_top, col_w, small_h, px(14.0), card_fill, light)?;
        self.draw_cc_toggle_row(
            gfx,
            layers,
            geometry,
            right_x + px(10.0),
            grid_top + px(6.0),
            col_w - px(20.0),
            small_h - px(12.0),
            if sys_light { SUN_GLYPH } else { MOON_GLYPH },
            sys_light,
            rgba(234, 179, 8, 255),
            if sys_light {
                text.cc_theme_light
            } else {
                text.cc_theme_dark
            },
            "",
            IslandAction::CcToggleTheme,
        )?;

        // Bottom-right card: Power Mode cycler
        let pm_top = grid_top + small_h + gap;
        add_glass_card(c, layers, right_x, pm_top, col_w, small_h, px(14.0), card_fill, light)?;
        let pm_label = match look.power_mode {
            Some(PowerMode::Efficiency) => text.power_modes[0],
            Some(PowerMode::Balanced) => text.power_modes[1],
            Some(PowerMode::Performance) => text.power_modes[2],
            None => text.power_modes[1],
        };
        let pm_active = look.power_mode == Some(PowerMode::Performance);
        self.draw_cc_toggle_row(
            gfx,
            layers,
            geometry,
            right_x + px(10.0),
            pm_top + px(6.0),
            col_w - px(20.0),
            small_h - px(12.0),
            POWER_GLYPH,
            pm_active,
            rgba(249, 115, 22, 255),
            text.power_mode,
            &truncate_name(pm_label, 14),
            IslandAction::CcCyclePowerMode,
        )?;

        let mut y = 132.0;

        // 1b. Mini media player card (when a track is active)
        if let Some(track) = &look.track {
            let card_y = px(y);
            let card_h = px(64.0);
            add_glass_card(c, layers, pad, card_y, inner_w, card_h, px(14.0), card_fill, light)?;
            let cover_size = px(40.0);
            let cover_x = pad + px(12.0);
            let cover_y = card_y + (card_h - cover_size) / 2.0;
            if let Some((_, cover)) = &self.popup_cover {
                let _ = add_visual(c, layers, &cover.cast()?, cover_x, cover_y, cover_size, cover_size);
            } else {
                add_rounded_box(
                    c,
                    layers,
                    cover_x,
                    cover_y,
                    cover_size,
                    cover_size,
                    px(8.0),
                    geometry.control_fill(),
                    Some(geometry.border()),
                )?;
            }
            let controls_w = px(82.0);
            let text_x = cover_x + cover_size + px(10.0);
            let text_w = (width - pad - px(10.0) - controls_w - text_x).max(px(40.0));
            let title = gfx.text_brush_fitted(
                track_title(track),
                scale,
                11.5,
                true,
                ink,
                text_w,
            )?;
            let title_y = if track.artist.trim().is_empty() {
                card_y + (card_h - title.height) / 2.0
            } else {
                card_y + px(15.0)
            };
            add_visual(c, layers, &title.brush.cast()?, text_x, title_y, title.width, title.height)?;
            if !track.artist.trim().is_empty() {
                let artist = gfx.text_brush_fitted(&track.artist, scale, 10.0, false, ink, text_w)?;
                add_visual(c, layers, &artist.brush.cast()?, text_x, card_y + px(33.0), artist.width, artist.height)?
                    .SetOpacity(0.68)?;
            }
            let btn_size = px(24.0);
            let btn_y = card_y + (card_h - btn_size) / 2.0;
            let right_edge = width - pad - px(10.0);
            let buttons = [
                (
                    MediaControl::Previous,
                    TransportGlyph::Previous,
                    track.previous,
                    right_edge - btn_size * 3.0 - px(8.0),
                    false,
                ),
                (
                    MediaControl::PlayPause,
                    if track.playing {
                        TransportGlyph::Pause
                    } else {
                        TransportGlyph::Play
                    },
                    track.toggle,
                    right_edge - btn_size * 2.0 - px(4.0),
                    true,
                ),
                (
                    MediaControl::Next,
                    TransportGlyph::Next,
                    track.next,
                    right_edge - btn_size,
                    false,
                ),
            ];
            for (control, glyph_kind, enabled, bx, primary) in buttons {
                if primary {
                    add_rounded_box(
                        c,
                        layers,
                        bx,
                        btn_y,
                        btn_size,
                        btn_size,
                        btn_size / 2.0,
                        geometry.control_fill(),
                        Some(geometry.border()),
                    )?;
                }
                let sym = gfx.transport_brush(glyph_kind, scale * 0.72, ink)?;
                let vis = add_visual(
                    c,
                    layers,
                    &sym.brush.cast()?,
                    bx + (btn_size - sym.width) / 2.0,
                    btn_y + (btn_size - sym.height) / 2.0,
                    sym.width,
                    sym.height,
                )?;
                if !enabled {
                    vis.SetOpacity(0.32)?;
                }
                if enabled {
                    self.island_hits.push(geometry.hit(
                        bx,
                        btn_y,
                        btn_size,
                        btn_size,
                        IslandAction::Media(control),
                    ));
                }
            }
            y += MEDIA_CARD_HEIGHT;
        }

        // 2. Display Brightness card (when supported by monitor/laptop panel)
        if let Some(bright) = look.brightness {
            let card_y = px(y);
            let card_h = px(54.0);
            add_glass_card(c, layers, pad, card_y, inner_w, card_h, px(14.0), card_fill, light)?;
            add_panel_text(
                gfx,
                layers,
                text.cc_display,
                pad + px(12.0),
                card_y + px(8.0),
                scale,
                11.0,
                true,
                ink,
                0.90,
            )?;
            let pct_label = gfx.text_brush_sized(&format!("{bright}%"), scale, 10.5, false, ink)?;
            let pct_vis = add_visual(
                c,
                layers,
                &pct_label.brush.cast()?,
                width - pad - px(12.0) - pct_label.width,
                card_y + px(8.0),
                pct_label.width,
                pct_label.height,
            )?;
            pct_vis.SetOpacity(0.72)?;

            let bar_y = card_y + px(30.0);
            let sun = gfx.glyph_brush(&[(SUN_GLYPH, 1.0)], scale * 0.80, ink)?;
            add_visual(
                c,
                layers,
                &sun.brush.cast()?,
                pad + px(12.0),
                bar_y - px(2.0),
                sun.width,
                sun.height,
            )?;
            let track_left = pad + px(32.0);
            let track_len = (width - pad - px(12.0) - track_left).max(px(40.0));
            let track_h = px(5.0).max(4.0);
            add_rounded_box(
                c,
                layers,
                track_left,
                bar_y + px(3.0),
                track_len,
                track_h,
                track_h / 2.0,
                geometry.control_fill(),
                None,
            )?;
            let fill_w = (track_len * f32::from(bright.min(100)) / 100.0).round();
            if fill_w > 0.0 {
                add_rounded_box(
                    c,
                    layers,
                    track_left,
                    bar_y + px(3.0),
                    fill_w,
                    track_h,
                    track_h / 2.0,
                    accent_fill,
                    None,
                )?;
            }
            self.island_hits.push(geometry.hit(
                track_left,
                bar_y - px(4.0),
                track_len,
                px(20.0),
                IslandAction::CcSetBrightness {
                    left: geometry.left + track_left,
                    width: track_len,
                },
            ));
            y += SLIDER_CARD_HEIGHT;
        }

        // 3. Sound slider card (+ quick audio output switcher when >1 device)
        if let Some(volume) = look.status.volume {
            let output_rows = if look.audio_outputs.len() > 1 {
                look.audio_outputs.len().min(MAX_CC_AUDIO_OUTPUTS)
            } else {
                0
            };
            let extra_h = if output_rows > 0 {
                AUDIO_OUTPUT_SECTION_PAD + output_rows as f32 * AUDIO_OUTPUT_ROW_HEIGHT
            } else {
                0.0
            };
            let card_y = px(y);
            let card_h = px(54.0 + extra_h);
            let percent = self.volume_target.unwrap_or(volume.percent);
            add_glass_card(c, layers, pad, card_y, inner_w, card_h, px(14.0), card_fill, light)?;
            add_panel_text(
                gfx,
                layers,
                text.sound_title,
                pad + px(12.0),
                card_y + px(8.0),
                scale,
                11.0,
                true,
                ink,
                0.90,
            )?;
            let pct_label =
                gfx.text_brush_sized(&format!("{percent}%"), scale, 10.5, false, ink)?;
            let pct_vis = add_visual(
                c,
                layers,
                &pct_label.brush.cast()?,
                width - pad - px(12.0) - pct_label.width,
                card_y + px(8.0),
                pct_label.width,
                pct_label.height,
            )?;
            pct_vis.SetOpacity(0.72)?;

            let bar_y = card_y + px(30.0);
            let sym = if volume.muted {
                glyph::MUTE
            } else {
                glyph::VOLUME[volume.level.min(3) as usize]
            };
            let spk = gfx.glyph_brush(&[(sym, 1.0)], scale * 0.80, ink)?;
            let spk_vis = add_visual(
                c,
                layers,
                &spk.brush.cast()?,
                pad + px(12.0),
                bar_y - px(2.0),
                spk.width,
                spk.height,
            )?;
            if volume.muted {
                spk_vis.SetOpacity(0.58)?;
            }
            self.island_hits.push(geometry.hit(
                pad + px(8.0),
                bar_y - px(4.0),
                px(22.0),
                px(20.0),
                IslandAction::Mute,
            ));

            let track_left = pad + px(32.0);
            let track_len = (width - pad - px(12.0) - track_left).max(px(40.0));
            let track_h = px(5.0).max(4.0);
            add_rounded_box(
                c,
                layers,
                track_left,
                bar_y + px(3.0),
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
                bar_y + px(3.0),
                track_len,
                track_h,
                track_h / 2.0,
                accent_fill,
                None,
            )?;
            let mut controls = VolumeControls {
                fill,
                value: None,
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
                track_left,
                bar_y - px(4.0),
                track_len,
                px(20.0),
                IslandAction::Volume(VolumeTrack {
                    start: geometry.left + track_left,
                    end: geometry.left + track_left + track_len,
                    across: geometry.top + bar_y + px(5.0),
                    horizontal: true,
                }),
            ));
            if output_rows > 0 {
                let active_row_fill = if light {
                    rgba(0, 0, 0, 20)
                } else {
                    rgba(255, 255, 255, 34)
                };
                let mut row_y = card_y + px(54.0);
                for (idx, dev) in look.audio_outputs.iter().take(output_rows).enumerate() {
                    let row_h = px(AUDIO_OUTPUT_ROW_HEIGHT - 2.0);
                    let row_x = pad + px(8.0);
                    let row_w = inner_w - px(16.0);
                    if dev.default {
                        add_rounded_box(
                            c,
                            layers,
                            row_x,
                            row_y,
                            row_w,
                            row_h,
                            px(6.0),
                            active_row_fill,
                            None,
                        )?;
                    }
                    let prefix = if dev.default { "✓ " } else { "   " };
                    let label = format!("{prefix}{}", truncate_name(&dev.name, 28));
                    let row_text = gfx.text_brush_fitted(&label, scale, 10.5, dev.default, ink, row_w - px(12.0))?;
                    let vis = add_visual(
                        c,
                        layers,
                        &row_text.brush.cast()?,
                        row_x + px(6.0),
                        row_y + (row_h - row_text.height) / 2.0,
                        row_text.width,
                        row_text.height,
                    )?;
                    if !dev.default {
                        vis.SetOpacity(0.76)?;
                    }
                    self.island_hits.push(geometry.hit(
                        row_x,
                        row_y,
                        row_w,
                        row_h,
                        IslandAction::SelectAudioOutput(idx),
                    ));
                    row_y += px(AUDIO_OUTPUT_ROW_HEIGHT);
                }
            }
            y += SLIDER_CARD_HEIGHT + extra_h;
        }

        // 4. Footer pills: Focus + Windows Quick Settings
        let footer_y = px(y);
        let footer_h = px(30.0);
        add_glass_card(c, layers, pad, footer_y, col_w, footer_h, px(12.0), card_fill, light)?;
        let focus_icon = gfx.glyph_brush(&[(FOCUS_GLYPH, 1.0)], scale * 0.78, ink)?;
        add_visual(
            c,
            layers,
            &focus_icon.brush.cast()?,
            pad + px(12.0),
            footer_y + (footer_h - focus_icon.height) / 2.0,
            focus_icon.width,
            focus_icon.height,
        )?;
        add_panel_text(
            gfx,
            layers,
            text.cc_focus,
            pad + px(12.0) + focus_icon.width + px(6.0),
            footer_y + px(7.0),
            scale,
            11.0,
            false,
            ink,
            0.90,
        )?;
        self.island_hits.push(geometry.hit(
            pad,
            footer_y,
            col_w,
            footer_h,
            IslandAction::CcOpenFocus,
        ));

        add_glass_card(c, layers, right_x, footer_y, col_w, footer_h, px(12.0), card_fill, light)?;
        add_panel_text(
            gfx,
            layers,
            &truncate_name(text.cc_windows_quick, 16),
            right_x + px(12.0),
            footer_y + px(7.0),
            scale,
            11.0,
            false,
            ink,
            0.90,
        )?;
        self.island_hits.push(geometry.hit(
            right_x,
            footer_y,
            col_w,
            footer_h,
            IslandAction::CcOpenQuickSettings,
        ));

        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Control Center toggle row needs layout, glyph, active tint, two labels, and action"
    )]
    fn draw_cc_toggle_row(
        &mut self,
        gfx: &Gfx,
        layers: &VisualCollection,
        geometry: IslandGeometry,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        symbol: char,
        active: bool,
        active_color: windows::UI::Color,
        title: &str,
        subtitle: &str,
        action: IslandAction,
    ) -> Result<()> {
        let c = &gfx.compositor;
        let px = |v: f32| geometry.px(v);
        let scale = geometry.scale;
        let ink = geometry.ink();
        let badge = px(26.0);
        let badge_y = y + ((h - badge) / 2.0).max(0.0);
        let badge_fill = if active {
            active_color
        } else {
            geometry.control_fill()
        };
        add_rounded_box(
            c,
            layers,
            x,
            badge_y,
            badge,
            badge,
            badge / 2.0,
            badge_fill,
            None,
        )?;
        let glyph_ink = if active { crate::gfx::Ink::Light } else { ink };
        let icon = gfx.glyph_brush(&[(symbol, 1.0)], scale * 0.78, glyph_ink)?;
        add_visual(
            c,
            layers,
            &icon.brush.cast()?,
            x + (badge - icon.width) / 2.0,
            badge_y + (badge - icon.height) / 2.0,
            icon.width,
            icon.height,
        )?;

        let tx = x + badge + px(8.0);
        let max_w = (w - badge - px(8.0)).max(0.0);
        let title_label = gfx.text_brush_sized(title, scale, 11.0, true, ink)?;
        let title_y = if subtitle.is_empty() {
            y + ((h - title_label.height) / 2.0).max(0.0)
        } else {
            y + px(3.0)
        };
        let title_vis = add_visual(
            c,
            layers,
            &title_label.brush.cast()?,
            tx,
            title_y,
            title_label.width.min(max_w),
            title_label.height,
        )?;
        title_vis.SetOpacity(0.94)?;

        if !subtitle.is_empty() {
            let sub_label = gfx.text_brush_sized(subtitle, scale, 10.0, false, ink)?;
            let sub_vis = add_visual(
                c,
                layers,
                &sub_label.brush.cast()?,
                tx,
                title_y + px(15.0),
                sub_label.width.min(max_w),
                sub_label.height,
            )?;
            sub_vis.SetOpacity(0.68)?;
        }

        self.island_hits.push(geometry.hit(x, y, w, h, action));
        Ok(())
    }
}
