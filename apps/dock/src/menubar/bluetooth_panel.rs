//! Native macOS-style Bluetooth popover in the menu bar: radio toggle switch,
//! paired/connected devices with category icon and battery %, and Settings link.

use anyhow::Result;
use windows::{UI::Composition::VisualCollection, core::Interface};

use crate::{
    bluetooth::{DeviceKind, PairedDevice},
    gfx::Gfx,
    strings,
};

use super::{
    IslandAction, Look, MenuBar, Span, glyph,
    island::IslandGeometry,
    paint::{add_panel_text, add_rounded_box, add_visual, rgba},
};

pub(super) const BLUETOOTH_PANEL_WIDTH: f32 = 276.0;
const PANEL_MARGIN: f32 = 8.0;
const MAX_DEVICES: usize = 6;
const HEADER_HEIGHT: f32 = 46.0;
const EMPTY_BODY_HEIGHT: f32 = 34.0;
const DEVICE_ROW_HEIGHT: f32 = 30.0;
const BODY_PADDING: f32 = 12.0;
const FOOTER_HEIGHT: f32 = 42.0;
const SWITCH_WIDTH: f32 = 36.0;
const SWITCH_HEIGHT: f32 = 20.0;
const SWITCH_KNOB: f32 = 14.0;
const KEYBOARD_GLYPH: char = '\u{E765}';

/// Positions the Bluetooth popover centered under `center`, clamped inside the
/// display width with an 8 DIP margin on each side.
pub(super) fn bluetooth_span_under(center: f32, width: f32, scale: f32) -> Span {
    let px = |value: f32| (value * scale).round();
    let margin = px(PANEL_MARGIN).min(width / 4.0);
    let panel_width = px(BLUETOOTH_PANEL_WIDTH).min((width - margin * 2.0).max(0.0));
    let left = (center - panel_width / 2.0)
        .round()
        .clamp(margin, (width - margin - panel_width).max(margin));
    Span {
        left,
        right: left + panel_width,
    }
}

/// Logical height of the Bluetooth popover.
pub(super) fn bluetooth_panel_height(on: bool, devices: usize) -> f32 {
    let body = if !on || devices == 0 {
        EMPTY_BODY_HEIGHT
    } else {
        devices.min(MAX_DEVICES) as f32 * DEVICE_ROW_HEIGHT + BODY_PADDING
    };
    HEADER_HEIGHT + body + FOOTER_HEIGHT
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

fn kind_glyph(kind: DeviceKind) -> char {
    match kind {
        DeviceKind::Audio => glyph::HEADSET,
        DeviceKind::Mouse => glyph::MOUSE,
        DeviceKind::Keyboard => KEYBOARD_GLYPH,
        DeviceKind::Other => glyph::BLUETOOTH,
    }
}

impl MenuBar {
    pub(super) fn draw_bluetooth_panel(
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
        let pad = px(16.0);
        let inner_w = (width - pad * 2.0).max(0.0);
        let on = look.status.bluetooth_on;

        // 1. Header: "Bluetooth" + macOS toggle switch
        add_panel_text(
            gfx,
            layers,
            text.bluetooth_title,
            pad,
            px(14.0),
            scale,
            13.0,
            true,
            ink,
            0.94,
        )?;

        let sw_w = px(SWITCH_WIDTH);
        let sw_h = px(SWITCH_HEIGHT);
        let sw_x = width - pad - sw_w;
        let sw_y = px(12.0);
        let sw_fill = if on {
            rgba(37, 99, 235, 255)
        } else {
            geometry.control_fill()
        };
        add_rounded_box(c, layers, sw_x, sw_y, sw_w, sw_h, sw_h / 2.0, sw_fill, None)?;
        let knob = px(SWITCH_KNOB);
        let knob_inset = (sw_h - knob) / 2.0;
        let knob_x = if on {
            sw_x + sw_w - knob_inset - knob
        } else {
            sw_x + knob_inset
        };
        add_rounded_box(
            c,
            layers,
            knob_x,
            sw_y + knob_inset,
            knob,
            knob,
            knob / 2.0,
            rgba(255, 255, 255, 245),
            None,
        )?;
        self.island_hits.push(geometry.hit(
            sw_x - px(4.0),
            sw_y - px(4.0),
            sw_w + px(8.0),
            sw_h + px(8.0),
            IslandAction::BluetoothPower,
        ));

        // Divider 1
        add_rounded_box(
            c,
            layers,
            pad,
            px(42.0),
            inner_w,
            1.0,
            0.0,
            geometry.border(),
            None,
        )?;

        // 2. Body
        let mut y = 50.0;
        let devices: &[PairedDevice] = &look.bluetooth_devices;
        if !on {
            add_panel_text(
                gfx,
                layers,
                text.bluetooth_off,
                pad,
                px(y + 4.0),
                scale,
                11.5,
                false,
                ink,
                0.60,
            )?;
            y += EMPTY_BODY_HEIGHT - 4.0;
        } else if devices.is_empty() {
            add_panel_text(
                gfx,
                layers,
                text.bluetooth_empty,
                pad,
                px(y + 4.0),
                scale,
                11.5,
                false,
                ink,
                0.60,
            )?;
            y += EMPTY_BODY_HEIGHT - 4.0;
        } else {
            let active_row_fill = if look.light {
                rgba(0, 0, 0, 20)
            } else {
                rgba(255, 255, 255, 36)
            };
            for (idx, dev) in devices.iter().take(MAX_DEVICES).enumerate() {
                let row_top = px(y);
                let row_h = px(DEVICE_ROW_HEIGHT - 4.0);
                if dev.connected {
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
                let icon = gfx.glyph_brush(&[(kind_glyph(dev.kind), 1.0)], scale * 0.85, ink)?;
                let icon_vis = add_visual(
                    c,
                    layers,
                    &icon.brush.cast()?,
                    pad,
                    row_top + (row_h - icon.height) / 2.0,
                    icon.width,
                    icon.height,
                )?;
                icon_vis.SetOpacity(if dev.connected { 0.96 } else { 0.56 })?;

                let status_str = if let Some(batt) = dev.battery {
                    Some(format!("{batt}%"))
                } else if dev.connected {
                    Some(text.bluetooth_connected.to_owned())
                } else {
                    None
                };
                let mut right_reserve = 0.0;
                if let Some(status) = &status_str {
                    let st_label = gfx.text_brush_sized(status, scale, 10.5, false, ink)?;
                    let st_vis = add_visual(
                        c,
                        layers,
                        &st_label.brush.cast()?,
                        width - pad - st_label.width,
                        row_top + (row_h - st_label.height) / 2.0,
                        st_label.width,
                        st_label.height,
                    )?;
                    st_vis.SetOpacity(if dev.connected { 0.82 } else { 0.52 })?;
                    right_reserve = st_label.width + px(8.0);
                }
                let name_x = pad + icon.width + px(8.0);
                let max_chars = if right_reserve > 0.0 { 19 } else { 26 };
                let name = truncate_name(&dev.name, max_chars);
                let name_label = gfx.text_brush_sized(&name, scale, 11.5, dev.connected, ink)?;
                let name_vis = add_visual(
                    c,
                    layers,
                    &name_label.brush.cast()?,
                    name_x,
                    row_top + (row_h - name_label.height) / 2.0,
                    name_label
                        .width
                        .min((width - pad - right_reserve - name_x).max(0.0)),
                    name_label.height,
                )?;
                name_vis.SetOpacity(if dev.connected { 0.96 } else { 0.72 })?;

                self.island_hits.push(geometry.hit(
                    pad - px(6.0),
                    row_top,
                    inner_w + px(12.0),
                    row_h,
                    IslandAction::BluetoothDevice(idx),
                ));
                y += DEVICE_ROW_HEIGHT;
            }
            y += 4.0;
        }

        // 3. Footer divider + "Bluetooth settings..."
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
            text.bluetooth_settings,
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
            IslandAction::BluetoothSettings,
        ));

        Ok(())
    }
}
