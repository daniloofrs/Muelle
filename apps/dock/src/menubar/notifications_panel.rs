//! Notification Center popover under the menu bar bell icon:
//! Do Not Disturb toggle, Clear All button, and scrollable notifications grouped by app.

use std::collections::HashMap;

use anyhow::Result;
use muelle_shell::notifications::ToastNotification;
use windows::{
    UI::Composition::{CompositionRoundedRectangleGeometry, VisualCollection},
    core::Interface,
};
use windows_numerics::{Vector2, Vector3};

use crate::{
    gfx::Gfx,
    notification_banners::{
        format_relative_time, load_toast_thumbnail, resolve_app_meta, split_body_lines,
    },
    strings,
};

use super::{
    IslandAction, Look, MenuBar, Span,
    island::IslandGeometry,
    paint::{add_panel_text, add_rounded_box, add_visual, rgba},
};

pub(super) const NOTIFICATIONS_PANEL_WIDTH: f32 = 340.0;
const PANEL_MARGIN: f32 = 8.0;
const HEADER_HEIGHT: f32 = 44.0;
const EMPTY_BODY_HEIGHT: f32 = 72.0;
const MAX_PANEL_HEIGHT: f32 = 460.0;
const GROUP_HEADER_HEIGHT: f32 = 24.0;
const CARD_HEIGHT: f32 = 64.0;
const CARD_GAP: f32 = 6.0;
const GROUP_GAP: f32 = 10.0;
const BOTTOM_PAD: f32 = 12.0;

pub(super) fn notifications_span_under(center: f32, width: f32, scale: f32) -> Span {
    let px = |value: f32| (value * scale).round();
    let margin = px(PANEL_MARGIN).min(width / 4.0);
    let panel_width = px(NOTIFICATIONS_PANEL_WIDTH).min((width - margin * 2.0).max(0.0));
    let left = (center - panel_width / 2.0)
        .round()
        .clamp(margin, (width - margin - panel_width).max(margin));
    Span {
        left,
        right: left + panel_width,
    }
}

/// Groups notifications by `app_id`, preserving newest-first group order.
pub(super) fn group_notifications_by_app(
    notifications: &[ToastNotification],
) -> Vec<(&str, Vec<&ToastNotification>)> {
    let mut groups: Vec<(&str, Vec<&ToastNotification>)> = Vec::new();
    let mut index_by_app: HashMap<&str, usize> = HashMap::new();
    for item in notifications {
        if let Some(&idx) = index_by_app.get(item.app_id.as_str()) {
            groups[idx].1.push(item);
        } else {
            index_by_app.insert(item.app_id.as_str(), groups.len());
            groups.push((item.app_id.as_str(), vec![item]));
        }
    }
    groups
}

fn content_body_height(notifications: &[ToastNotification]) -> f32 {
    if notifications.is_empty() {
        return EMPTY_BODY_HEIGHT;
    }
    let groups = group_notifications_by_app(notifications);
    let mut h = 0.0;
    for (gi, (_, items)) in groups.iter().enumerate() {
        if gi > 0 {
            h += GROUP_GAP;
        }
        h += GROUP_HEADER_HEIGHT;
        h += items.len() as f32 * CARD_HEIGHT;
        if items.len() > 1 {
            h += (items.len() - 1) as f32 * CARD_GAP;
        }
    }
    h + BOTTOM_PAD
}

pub(super) fn notifications_panel_height(notifications: &[ToastNotification]) -> f32 {
    (HEADER_HEIGHT + content_body_height(notifications)).min(MAX_PANEL_HEIGHT)
}

impl MenuBar {
    pub(super) fn draw_notifications_panel(
        &mut self,
        gfx: &Gfx,
        content: &VisualCollection,
        geometry: IslandGeometry,
        _look: &Look,
    ) -> Result<()> {
        let c = &gfx.compositor;
        let px = |v: f32| geometry.px(v);
        let scale = geometry.scale;
        let width = geometry.width;
        let ink = geometry.ink();
        let text = strings::text();
        let pad = px(14.0);
        let inner_w = (width - pad * 2.0).max(0.0);

        // 1. Header: title + DND pill + Clear All pill
        add_panel_text(
            gfx,
            content,
            text.notifications_title,
            pad,
            px(14.0),
            scale,
            13.0,
            true,
            ink,
            0.94,
        )?;

        let mut right_edge = width - pad;
        if !self.notifications.is_empty() {
            let clear_lbl =
                gfx.text_brush_sized(text.notifications_clear_all, scale, 10.5, true, ink)?;
            let clear_w = clear_lbl.width + px(16.0);
            let clear_h = px(22.0);
            let clear_x = right_edge - clear_w;
            let clear_y = px(11.0);
            add_rounded_box(
                c,
                content,
                clear_x,
                clear_y,
                clear_w,
                clear_h,
                clear_h / 2.0,
                geometry.control_fill(),
                Some(geometry.border()),
            )?;
            let clear_vis = add_visual(
                c,
                content,
                &clear_lbl.brush.cast()?,
                clear_x + px(8.0),
                clear_y + (clear_h - clear_lbl.height) / 2.0,
                clear_lbl.width,
                clear_lbl.height,
            )?;
            clear_vis.SetOpacity(0.9)?;
            self.island_hits.push(geometry.hit(
                clear_x,
                clear_y,
                clear_w,
                clear_h,
                IslandAction::ClearAllNotifications,
            ));
            right_edge = clear_x - px(6.0);
        }

        let dnd_lbl = gfx.text_brush_sized(text.notifications_dnd, scale, 10.5, true, ink)?;
        let dnd_w = dnd_lbl.width + px(16.0);
        let dnd_h = px(22.0);
        let dnd_x = right_edge - dnd_w;
        let dnd_y = px(11.0);
        let dnd_fill = if self.dnd {
            rgba(104, 92, 230, 175)
        } else {
            geometry.control_fill()
        };
        add_rounded_box(
            c,
            content,
            dnd_x,
            dnd_y,
            dnd_w,
            dnd_h,
            dnd_h / 2.0,
            dnd_fill,
            Some(geometry.border()),
        )?;
        let dnd_vis = add_visual(
            c,
            content,
            &dnd_lbl.brush.cast()?,
            dnd_x + px(8.0),
            dnd_y + (dnd_h - dnd_lbl.height) / 2.0,
            dnd_lbl.width,
            dnd_lbl.height,
        )?;
        dnd_vis.SetOpacity(if self.dnd { 1.0 } else { 0.85 })?;
        self.island_hits
            .push(geometry.hit(dnd_x, dnd_y, dnd_w, dnd_h, IslandAction::ToggleDnd));

        // 2. Empty state
        if self.notifications.is_empty() {
            self.notifications_scroll = 0.0;
            self.notifications_max_scroll = 0.0;
            let empty_lbl =
                gfx.text_brush_sized(text.notifications_empty, scale, 12.0, false, ink)?;
            let empty_vis = add_visual(
                c,
                content,
                &empty_lbl.brush.cast()?,
                ((width - empty_lbl.width) / 2.0).round(),
                px(HEADER_HEIGHT + 18.0),
                empty_lbl.width,
                empty_lbl.height,
            )?;
            empty_vis.SetOpacity(0.58)?;
            return Ok(());
        }

        // 3. Scrollable clipped container
        let total_logical = content_body_height(&self.notifications);
        let panel_logical = notifications_panel_height(&self.notifications);
        let viewport_logical = (panel_logical - HEADER_HEIGHT).max(0.0);
        let max_scroll = (total_logical - viewport_logical).max(0.0);
        self.notifications_max_scroll = max_scroll;
        self.notifications_scroll = self.notifications_scroll.clamp(0.0, max_scroll);

        let viewport_y = px(HEADER_HEIGHT);
        let viewport_h = px(viewport_logical);
        let clip_geom: CompositionRoundedRectangleGeometry = c.CreateRoundedRectangleGeometry()?;
        clip_geom.SetSize(Vector2::new(width, viewport_h))?;
        clip_geom.SetCornerRadius(Vector2::new(0.0, 0.0))?;
        let clip = c.CreateGeometricClipWithGeometry(&clip_geom)?;

        let viewport_vis = c.CreateContainerVisual()?;
        viewport_vis.SetSize(Vector2::new(width, viewport_h))?;
        viewport_vis.SetOffset(Vector3::new(0.0, viewport_y, 0.0))?;
        viewport_vis.SetClip(&clip)?;

        let scroll_vis = c.CreateContainerVisual()?;
        scroll_vis.SetSize(Vector2::new(width, px(total_logical)))?;
        scroll_vis.SetOffset(Vector3::new(0.0, -px(self.notifications_scroll), 0.0))?;
        let scroll_children = scroll_vis.Children()?;

        let groups = group_notifications_by_app(&self.notifications);
        let scroll_off = self.notifications_scroll;
        let mut cursor_y = 0.0f32;

        for (gi, (app_id, items)) in groups.into_iter().enumerate() {
            if gi > 0 {
                cursor_y += GROUP_GAP;
            }
            let (app_name, app_icon) = resolve_app_meta(app_id, 32);

            // Group header
            let gh_y = px(cursor_y);
            let small_icon = px(16.0);
            if let Some(icon) = &app_icon
                && let Ok(brush) = gfx.icon_brush(icon, small_icon as u32)
            {
                add_visual(
                    c,
                    &scroll_children,
                    &brush.cast()?,
                    pad,
                    gh_y + px(4.0),
                    small_icon,
                    small_icon,
                )?;
            }
            let header_text = if items.len() > 1 {
                format!("{app_name} ({})", items.len())
            } else {
                app_name.clone()
            };
            let gh_x = if app_icon.is_some() {
                pad + small_icon + px(6.0)
            } else {
                pad
            };
            let gh_lbl = gfx.text_brush_fitted(
                &header_text,
                scale,
                11.0,
                true,
                ink,
                (width - pad - gh_x).max(px(40.0)),
            )?;
            let gh_vis = add_visual(
                c,
                &scroll_children,
                &gh_lbl.brush.cast()?,
                gh_x,
                gh_y + px(4.0),
                gh_lbl.width,
                gh_lbl.height,
            )?;
            gh_vis.SetOpacity(0.76)?;
            cursor_y += GROUP_HEADER_HEIGHT;

            // Notification cards in group
            let item_count = items.len();
            for (ii, notif) in items.into_iter().enumerate() {
                let card_logical_y = cursor_y;
                let cy = px(card_logical_y);
                let ch = px(CARD_HEIGHT);
                let card_fill = if geometry.light {
                    rgba(255, 255, 255, 92)
                } else {
                    rgba(255, 255, 255, 22)
                };
                add_rounded_box(
                    c,
                    &scroll_children,
                    pad,
                    cy,
                    inner_w,
                    ch,
                    px(12.0),
                    card_fill,
                    Some(geometry.border()),
                )?;

                let thumb_side = px(32.0);
                let has_thumb = if let Some(path) = notif.image_path.as_deref()
                    && let Some(thumb) = load_toast_thumbnail(path, thumb_side as u32)
                    && let Ok(brush) = gfx.icon_brush(&thumb, thumb_side as u32)
                {
                    add_visual(
                        c,
                        &scroll_children,
                        &brush.cast()?,
                        pad + inner_w - px(10.0) - thumb_side,
                        cy + ((ch - thumb_side) / 2.0).round(),
                        thumb_side,
                        thumb_side,
                    )?;
                    true
                } else {
                    false
                };

                let avatar_side = px(32.0);
                let has_avatar = if let Some(avatar_path) = notif.avatar_path.as_deref()
                    && let Some(avatar) = load_toast_thumbnail(avatar_path, avatar_side as u32)
                    && let Ok(avatar_brush) = gfx.icon_brush(&avatar, avatar_side as u32)
                {
                    let avatar_x = pad + px(10.0);
                    let avatar_y = cy + ((ch - avatar_side) / 2.0).round();
                    let avatar_radius = if notif.avatar_circle {
                        avatar_side / 2.0
                    } else {
                        px(8.0)
                    };
                    let clip_geom: CompositionRoundedRectangleGeometry =
                        c.CreateRoundedRectangleGeometry()?;
                    clip_geom.SetSize(Vector2::new(avatar_side, avatar_side))?;
                    clip_geom.SetCornerRadius(Vector2::new(avatar_radius, avatar_radius))?;
                    let clip = c.CreateGeometricClipWithGeometry(&clip_geom)?;
                    let avatar_vis = add_visual(
                        c,
                        &scroll_children,
                        &avatar_brush.cast()?,
                        avatar_x,
                        avatar_y,
                        avatar_side,
                        avatar_side,
                    )?;
                    avatar_vis.SetClip(&clip)?;

                    if let Some(icon) = &app_icon
                        && let Ok(badge_brush) = gfx.icon_brush(icon, px(12.0) as u32)
                    {
                        let badge_side = px(14.0);
                        let badge_x = avatar_x + avatar_side - badge_side + px(2.0);
                        let badge_y = avatar_y + avatar_side - badge_side + px(2.0);
                        let badge_fill = if geometry.light {
                            rgba(255, 255, 255, 235)
                        } else {
                            rgba(28, 30, 36, 235)
                        };
                        add_rounded_box(
                            c,
                            &scroll_children,
                            badge_x,
                            badge_y,
                            badge_side,
                            badge_side,
                            px(4.0),
                            badge_fill,
                            Some(geometry.border()),
                        )?;
                        add_visual(
                            c,
                            &scroll_children,
                            &badge_brush.cast()?,
                            badge_x + px(1.0),
                            badge_y + px(1.0),
                            badge_side - px(2.0),
                            badge_side - px(2.0),
                        )?;
                    }
                    true
                } else {
                    false
                };

                let text_x = if has_avatar {
                    pad + px(10.0) + avatar_side + px(10.0)
                } else {
                    pad + px(10.0)
                };
                let close_size = px(18.0);
                let close_x = pad + inner_w - px(8.0) - close_size;
                let close_y = cy + px(6.0);

                let time_str =
                    format_relative_time(notif.arrival_unix_secs, text.notifications_now);
                let time_lbl = gfx.text_brush_sized(&time_str, scale, 10.0, false, ink)?;
                let time_x = close_x - px(6.0) - time_lbl.width;
                let time_vis = add_visual(
                    c,
                    &scroll_children,
                    &time_lbl.brush.cast()?,
                    time_x,
                    cy + px(8.0),
                    time_lbl.width,
                    time_lbl.height,
                )?;
                time_vis.SetOpacity(0.56)?;

                let title_max_w = (time_x - text_x - px(6.0)).max(px(40.0));
                let title_lbl =
                    gfx.text_brush_fitted(&notif.title, scale, 11.5, true, ink, title_max_w)?;
                let title_vis = add_visual(
                    c,
                    &scroll_children,
                    &title_lbl.brush.cast()?,
                    text_x,
                    cy + px(7.0),
                    title_lbl.width,
                    title_lbl.height,
                )?;
                title_vis.SetOpacity(0.96)?;

                let body_max_w = if has_thumb {
                    (pad + inner_w - px(18.0) - thumb_side - text_x).max(px(40.0))
                } else {
                    (pad + inner_w - px(10.0) - text_x).max(px(40.0))
                };
                let (line1, line2) = split_body_lines(&notif.body, 36);
                if !line1.is_empty() {
                    let b1 = gfx.text_brush_fitted(&line1, scale, 11.0, false, ink, body_max_w)?;
                    let b1_vis = add_visual(
                        c,
                        &scroll_children,
                        &b1.brush.cast()?,
                        text_x,
                        cy + px(24.0),
                        b1.width,
                        b1.height,
                    )?;
                    b1_vis.SetOpacity(0.82)?;
                }
                if let Some(l2) = line2 {
                    let b2 = gfx.text_brush_fitted(&l2, scale, 11.0, false, ink, body_max_w)?;
                    let b2_vis = add_visual(
                        c,
                        &scroll_children,
                        &b2.brush.cast()?,
                        text_x,
                        cy + px(38.0),
                        b2.width,
                        b2.height,
                    )?;
                    b2_vis.SetOpacity(0.78)?;
                }

                // Dismiss "×" button
                add_rounded_box(
                    c,
                    &scroll_children,
                    close_x,
                    close_y,
                    close_size,
                    close_size,
                    close_size / 2.0,
                    geometry.control_fill(),
                    None,
                )?;
                let x_lbl = gfx.text_brush_sized("×", scale, 10.5, true, ink)?;
                let x_vis = add_visual(
                    c,
                    &scroll_children,
                    &x_lbl.brush.cast()?,
                    close_x + (close_size - x_lbl.width) / 2.0,
                    close_y + (close_size - x_lbl.height) / 2.0 - px(0.5),
                    x_lbl.width,
                    x_lbl.height,
                )?;
                x_vis.SetOpacity(0.8)?;

                // Register hit boxes only if card falls within the visible viewport.
                let vis_top = HEADER_HEIGHT + card_logical_y - scroll_off;
                let vis_bottom = vis_top + CARD_HEIGHT;
                if vis_bottom > HEADER_HEIGHT && vis_top < panel_logical {
                    let hit_y = px(vis_top);
                    let close_hit_y = hit_y + px(6.0);
                    self.island_hits.push(geometry.hit(
                        close_x,
                        close_hit_y,
                        close_size,
                        close_size,
                        IslandAction::DismissNotification(notif.id),
                    ));
                    self.island_hits.push(geometry.hit(
                        pad,
                        hit_y,
                        inner_w,
                        ch,
                        IslandAction::OpenNotification(notif.id),
                    ));
                }

                cursor_y += CARD_HEIGHT;
                if ii + 1 < item_count {
                    cursor_y += CARD_GAP;
                }
            }
        }

        viewport_vis.Children()?.InsertAtTop(&scroll_vis)?;
        content.InsertAtTop(&viewport_vis)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: i64, app: &str) -> ToastNotification {
        ToastNotification {
            id,
            app_id: app.to_owned(),
            title: "Title".to_owned(),
            body: "Body".to_owned(),
            avatar_path: None,
            avatar_circle: false,
            image_path: None,
            arrival_unix_secs: 0,
        }
    }

    #[test]
    fn groups_notifications_by_app_preserving_newest_order() {
        let items = vec![sample(1, "Slack"), sample(2, "Teams"), sample(3, "Slack")];
        let grouped = group_notifications_by_app(&items);
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[0].0, "Slack");
        assert_eq!(grouped[0].1.len(), 2);
        assert_eq!(grouped[1].0, "Teams");
        assert_eq!(grouped[1].1.len(), 1);
    }

    #[test]
    fn panel_height_clamps_to_max_and_handles_empty() {
        assert_eq!(
            notifications_panel_height(&[]),
            HEADER_HEIGHT + EMPTY_BODY_HEIGHT
        );
        let many: Vec<ToastNotification> = (0..15).map(|i| sample(i, "App")).collect();
        assert_eq!(notifications_panel_height(&many), MAX_PANEL_HEIGHT);
    }
}
