//! Pure grid geometry, multi-monitor resolution, collision avoidance, and
//! calendar math for macOS-style Desktop Widgets.

use std::collections::HashSet;

use muelle_config::{DesktopWidgetKind, DesktopWidgetPlacement, DesktopWidgetSize};
use windows::Win32::Foundation::{POINT, RECT};

pub const CELL_DP: f32 = 164.0;
pub const GAP_DP: f32 = 16.0;
pub const CORNER_RADIUS_DP: f32 = 22.0;
pub const TOP_MARGIN_DP: f32 = 44.0;
pub const BOTTOM_MARGIN_DP: f32 = 88.0;
pub const SIDE_MARGIN_DP: f32 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorGrid {
    pub monitor: usize,
    pub bounds: RECT,
    pub cols: i32,
    pub rows: i32,
    pub cell_px: i32,
    pub gap_px: i32,
    pub stride_px: i32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub scale: f32_eq::Scale,
}

mod f32_eq {
    #[derive(Clone, Copy, Debug)]
    pub struct Scale(pub f32);
    impl PartialEq for Scale {
        fn eq(&self, other: &Self) -> bool {
            self.0.to_bits() == other.0.to_bits()
        }
    }
    impl Eq for Scale {}
}

impl MonitorGrid {
    #[must_use]
    pub fn from_rect(monitor: usize, rect: RECT, scale: f32) -> Self {
        let scale = scale.max(0.5);
        let cell_px = (CELL_DP * scale).round() as i32;
        let gap_px = (GAP_DP * scale).round() as i32;
        let stride_px = cell_px + gap_px;
        let side = (SIDE_MARGIN_DP * scale).round() as i32;
        let top = (TOP_MARGIN_DP * scale).round() as i32;
        let bottom = (BOTTOM_MARGIN_DP * scale).round() as i32;

        let usable_w = (rect.right - rect.left - side * 2).max(cell_px);
        let usable_h = (rect.bottom - rect.top - top - bottom).max(cell_px);

        let cols = ((usable_w + gap_px) / stride_px).max(1);
        let rows = ((usable_h + gap_px) / stride_px).max(1);

        let grid_w = cols * cell_px + (cols - 1) * gap_px;
        let origin_x = rect.left + ((rect.right - rect.left) - grid_w) / 2;
        let origin_y = rect.top + top;

        Self {
            monitor,
            bounds: rect,
            cols,
            rows,
            cell_px,
            gap_px,
            stride_px,
            origin_x,
            origin_y,
            scale: f32_eq::Scale(scale),
        }
    }

    #[must_use]
    pub fn span_cols(size: DesktopWidgetSize) -> i32 {
        match size {
            DesktopWidgetSize::Small => 1,
            DesktopWidgetSize::Medium => 2,
        }
    }

    #[must_use]
    pub fn clamp_coords(self, col: i32, row: i32, size: DesktopWidgetSize) -> (i32, i32) {
        let span = Self::span_cols(size).min(self.cols);
        let resolved_col = if col < 0 { self.cols + col } else { col };
        let max_col = (self.cols - span).max(0);
        let max_row = (self.rows - 1).max(0);
        (resolved_col.clamp(0, max_col), row.clamp(0, max_row))
    }

    #[must_use]
    pub fn cell_rect(self, col: i32, row: i32, size: DesktopWidgetSize) -> RECT {
        let span = Self::span_cols(size).min(self.cols);
        let left = self.origin_x + col * self.stride_px;
        let top = self.origin_y + row * self.stride_px;
        let width = span * self.cell_px + (span - 1) * self.gap_px;
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + self.cell_px,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedWidget {
    pub id: String,
    pub kind: DesktopWidgetKind,
    pub size: DesktopWidgetSize,
    pub monitor: usize,
    pub col: i32,
    pub row: i32,
    pub rect: RECT,
    pub scale: f32_eq::Scale,
}

fn mark_occupied(
    occupied: &mut HashSet<(usize, i32, i32)>,
    monitor: usize,
    col: i32,
    row: i32,
    size: DesktopWidgetSize,
    cols: i32,
) {
    let span = MonitorGrid::span_cols(size).min(cols);
    for c in col..col + span {
        occupied.insert((monitor, c, row));
    }
}

fn is_free(
    occupied: &HashSet<(usize, i32, i32)>,
    monitor: usize,
    col: i32,
    row: i32,
    size: DesktopWidgetSize,
    cols: i32,
    rows: i32,
) -> bool {
    let span = MonitorGrid::span_cols(size).min(cols);
    if col < 0 || row < 0 || col + span > cols || row >= rows {
        return false;
    }
    (col..col + span).all(|c| !occupied.contains(&(monitor, c, row)))
}

fn nearest_free_cell(
    occupied: &HashSet<(usize, i32, i32)>,
    grid: MonitorGrid,
    pref_col: i32,
    pref_row: i32,
    size: DesktopWidgetSize,
) -> Option<(i32, i32)> {
    let mut best: Option<(i32, i32, i32)> = None;
    let span = MonitorGrid::span_cols(size).min(grid.cols);
    for r in 0..grid.rows {
        for c in 0..=(grid.cols - span).max(0) {
            if is_free(occupied, grid.monitor, c, r, size, grid.cols, grid.rows) {
                let dist = (c - pref_col).abs() + (r - pref_row).abs();
                if best.is_none_or(|(_, _, bd)| dist < bd) {
                    best = Some((c, r, dist));
                }
            }
        }
    }
    best.map(|(c, r, _)| (c, r))
}

/// Resolves all saved widget placements onto the current monitor set,
/// clamping out-of-bounds coordinates, falling back to primary monitor `0`
/// if a monitor disconnected, and resolving overlapping cells.
#[must_use]
pub fn resolve_layout(
    items: &[DesktopWidgetPlacement],
    monitors: &[(RECT, f32)],
) -> Vec<ResolvedWidget> {
    if monitors.is_empty() || items.is_empty() {
        return Vec::new();
    }
    let grids: Vec<MonitorGrid> = monitors
        .iter()
        .enumerate()
        .map(|(idx, &(rect, scale))| MonitorGrid::from_rect(idx, rect, scale))
        .collect();

    let mut occupied: HashSet<(usize, i32, i32)> = HashSet::new();
    let mut resolved = Vec::with_capacity(items.len());

    for item in items {
        let mon_idx = if item.monitor < grids.len() {
            item.monitor
        } else {
            0
        };
        let grid = grids[mon_idx];
        let (pref_col, pref_row) = grid.clamp_coords(item.col, item.row, item.size);

        let (final_col, final_row) = if is_free(
            &occupied, mon_idx, pref_col, pref_row, item.size, grid.cols, grid.rows,
        ) {
            (pref_col, pref_row)
        } else if let Some(found) =
            nearest_free_cell(&occupied, grid, pref_col, pref_row, item.size)
        {
            found
        } else {
            (pref_col, pref_row)
        };

        mark_occupied(
            &mut occupied,
            mon_idx,
            final_col,
            final_row,
            item.size,
            grid.cols,
        );
        resolved.push(ResolvedWidget {
            id: item.id.clone(),
            kind: item.kind,
            size: item.size,
            monitor: mon_idx,
            col: final_col,
            row: final_row,
            rect: grid.cell_rect(final_col, final_row, item.size),
            scale: grid.scale,
        });
    }

    resolved
}

/// Snaps a dragged widget center point in screen pixels to the nearest valid
/// unoccupied grid cell on the target (or nearest) monitor.
#[must_use]
pub fn snap_to_grid(
    center_px: POINT,
    size: DesktopWidgetSize,
    monitors: &[(RECT, f32)],
    occupied_items: &[(usize, i32, i32, DesktopWidgetSize)],
) -> (usize, i32, i32) {
    if monitors.is_empty() {
        return (0, 0, 0);
    }
    let grids: Vec<MonitorGrid> = monitors
        .iter()
        .enumerate()
        .map(|(idx, &(rect, scale))| MonitorGrid::from_rect(idx, rect, scale))
        .collect();

    let target_idx = grids
        .iter()
        .position(|g| {
            center_px.x >= g.bounds.left
                && center_px.x < g.bounds.right
                && center_px.y >= g.bounds.top
                && center_px.y < g.bounds.bottom
        })
        .unwrap_or_else(|| {
            grids
                .iter()
                .enumerate()
                .min_by_key(|(_, g)| {
                    let cx = (g.bounds.left + g.bounds.right) / 2;
                    let cy = (g.bounds.top + g.bounds.bottom) / 2;
                    (center_px.x - cx).abs() + (center_px.y - cy).abs()
                })
                .map_or(0, |(idx, _)| idx)
        });

    let grid = grids[target_idx];
    let span = MonitorGrid::span_cols(size).min(grid.cols);
    let half_w = (span * grid.cell_px + (span - 1) * grid.gap_px) / 2;
    let approx_left = center_px.x - half_w;
    let approx_top = center_px.y - grid.cell_px / 2;

    let raw_col = ((approx_left - grid.origin_x) as f32 / grid.stride_px as f32).round() as i32;
    let raw_row = ((approx_top - grid.origin_y) as f32 / grid.stride_px as f32).round() as i32;
    let (pref_col, pref_row) = grid.clamp_coords(raw_col, raw_row, size);

    let mut occupied: HashSet<(usize, i32, i32)> = HashSet::new();
    for &(mon, c, r, s) in occupied_items {
        if let Some(g) = grids.get(mon) {
            mark_occupied(&mut occupied, mon, c, r, s, g.cols);
        }
    }

    if is_free(
        &occupied, target_idx, pref_col, pref_row, size, grid.cols, grid.rows,
    ) {
        return (target_idx, pref_col, pref_row);
    }

    let (col, row) = nearest_free_cell(&occupied, grid, pref_col, pref_row, size)
        .unwrap_or((pref_col, pref_row));
    (target_idx, col, row)
}

/// Returns `(first_weekday_sun0, days_in_month)` for a Gregorian `(year, month)`
/// where `month` is `1..=12` and `first_weekday_sun0` is `0` for Sunday .. `6` for Saturday.
#[must_use]
pub fn month_grid(year: i32, month: u32) -> (u32, u32) {
    let month = month.clamp(1, 12);
    let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap {
                29
            } else {
                28
            }
        }
        _ => 30,
    };

    // Sakamoto's algorithm: 0 = Sunday .. 6 = Saturday.
    const OFFSETS: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if month < 3 { year - 1 } else { year };
    let dow = (y + y / 4 - y / 100 + y / 400 + OFFSETS[(month - 1) as usize] + 1).rem_euclid(7);
    (dow as u32, days)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placement(
        id: &str,
        kind: DesktopWidgetKind,
        size: DesktopWidgetSize,
        monitor: usize,
        col: i32,
        row: i32,
    ) -> DesktopWidgetPlacement {
        DesktopWidgetPlacement {
            id: id.to_owned(),
            kind,
            size,
            monitor,
            col,
            row,
        }
    }

    #[test]
    fn negative_cols_anchor_to_right_side_and_avoid_collisions() {
        let monitors = [(
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            1.0,
        )];
        let items = vec![
            placement(
                "c",
                DesktopWidgetKind::Clock,
                DesktopWidgetSize::Small,
                0,
                -2,
                0,
            ),
            placement(
                "cal",
                DesktopWidgetKind::Calendar,
                DesktopWidgetSize::Small,
                0,
                -1,
                0,
            ),
            placement(
                "dup",
                DesktopWidgetKind::System,
                DesktopWidgetSize::Small,
                0,
                -1,
                0,
            ),
        ];
        let resolved = resolve_layout(&items, &monitors);
        assert_eq!(resolved.len(), 3);
        assert!(resolved[0].col > 0);
        assert_eq!(resolved[1].col, resolved[0].col + 1);
        assert_ne!(
            (resolved[1].col, resolved[1].row),
            (resolved[2].col, resolved[2].row)
        );
    }

    #[test]
    fn disconnected_monitor_falls_back_to_primary() {
        let monitors = [(
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            1.0,
        )];
        let items = vec![placement(
            "w",
            DesktopWidgetKind::Weather,
            DesktopWidgetSize::Medium,
            2,
            -2,
            1,
        )];
        let resolved = resolve_layout(&items, &monitors);
        assert_eq!(resolved[0].monitor, 0);
    }

    #[test]
    fn snap_picks_target_monitor_and_nearest_free_cell() {
        let monitors = [
            (
                RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                },
                1.0,
            ),
            (
                RECT {
                    left: 1920,
                    top: 0,
                    right: 3840,
                    bottom: 1080,
                },
                1.0,
            ),
        ];
        let occupied = [(1, 0, 0, DesktopWidgetSize::Small)];
        let (mon, col, row) = snap_to_grid(
            POINT { x: 2010, y: 120 },
            DesktopWidgetSize::Small,
            &monitors,
            &occupied,
        );
        assert_eq!(mon, 1);
        assert_ne!((col, row), (0, 0));
    }

    #[test]
    fn calendar_month_grid_handles_leap_years_and_known_dates() {
        // December 2026: Dec 1 is Tuesday (2), 31 days.
        assert_eq!(month_grid(2026, 12), (2, 31));
        // February 2024 (leap year): Feb 1 is Thursday (4), 29 days.
        assert_eq!(month_grid(2024, 2), (4, 29));
        // February 2025 (non-leap): 28 days.
        assert_eq!(month_grid(2025, 2), (6, 28));
    }
}
