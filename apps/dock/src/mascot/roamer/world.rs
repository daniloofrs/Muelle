//! Where the roaming mascot can stand, and how it falls, leaps and floats
//! from one place to another. Plain geometry in screen pixels: no window is
//! read or moved here.
use windows::Win32::Foundation::RECT;

/// Gravity, in logical pixels a second squared, and the fastest fall.
const GRAVITY: f32 = 2200.0;
const FASTEST: f32 = 1800.0;
/// Speed kept after bouncing off a side of the screen.
const BOUNCE: f32 = 0.45;
const STEP: f32 = 1.0 / 60.0;
/// A balloon's speed, in logical pixels a second.
const FLOAT: f32 = 170.0;

/// The dock among the windows it stands on.
pub const DOCK: isize = -1;

/// The top of a window, or the bottom of the screen (`owner` 0).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    pub owner: isize,
    pub left: f32,
    pub right: f32,
    pub y: f32,
}

impl Surface {
    /// Where the left of a body `width` wide may be on it.
    pub fn range(&self, width: f32) -> (f32, f32) {
        (self.left, (self.right - width).max(self.left))
    }
}

/// A moment of a way through the screen: seconds, the body's left, its feet.
pub type Point = (f32, f32, f32);

pub struct World {
    pub area: RECT,
    pub surfaces: Vec<Surface>,
    /// The body's size and the display's scale.
    pub body: (f32, f32),
    pub scale: f32,
}

impl World {
    /// `windows` topmost first. The floor is what the dock leaves of it.
    pub fn new(windows: &[(isize, RECT)], area: RECT, body: (f32, f32), scale: f32) -> Self {
        let dock = windows.iter().find(|(owner, _)| *owner == DOCK);
        let floor = match dock {
            Some((_, dock)) => vec![(area.left, dock.left), (dock.right, area.right)],
            None => vec![(area.left, area.right)],
        };
        let mut surfaces: Vec<_> = (floor.into_iter())
            .filter(|(left, right)| left < right)
            .map(|(left, right)| Surface {
                owner: 0,
                left: left as f32,
                right: right as f32,
                y: area.bottom as f32,
            })
            .collect();
        for (index, &(owner, rect)) in windows.iter().enumerate() {
            // Room for the whole body above it, and over the floor.
            if (rect.top - area.top) as f32 <= body.1 || rect.top >= area.bottom {
                continue;
            }
            let mut pieces = vec![(rect.left.max(area.left), rect.right.min(area.right))];
            for (_, over) in &windows[..index] {
                if over.top <= rect.top && over.bottom > rect.top {
                    pieces = pieces
                        .into_iter()
                        .flat_map(|(left, right)| {
                            [(left, right.min(over.left)), (left.max(over.right), right)]
                        })
                        .filter(|(left, right)| left < right)
                        .collect();
                }
            }
            surfaces.extend(
                pieces
                    .into_iter()
                    .filter(|(left, right)| (right - left) as f32 >= body.0 * 1.5)
                    .map(|(left, right)| Surface {
                        owner,
                        left: left as f32,
                        right: right as f32,
                        y: rect.top as f32,
                    }),
            );
        }
        Self {
            area,
            surfaces,
            body,
            scale,
        }
    }

    /// The window top a body let go of at (`x`, `y`) can pull itself up to:
    /// a little over its feet.
    pub fn ledge(&self, x: f32, y: f32) -> Option<Surface> {
        let center = self.center(x);
        (self.surfaces.iter().copied())
            .filter(|s| s.left <= center && center <= s.right)
            .filter(|s| (0.0..self.body.1).contains(&(y - s.y)))
            .min_by(|a, b| b.y.total_cmp(&a.y))
    }

    fn center(&self, x: f32) -> f32 {
        x + self.body.0 / 2.0
    }

    /// What holds a body at `x` with its feet at `y`.
    pub fn under(&self, x: f32, y: f32) -> Option<Surface> {
        let center = self.center(x);
        self.surfaces
            .iter()
            .copied()
            .find(|s| (s.y - y).abs() < 1.0 && s.left <= center && center <= s.right)
    }

    fn clamp(&self, x: f32) -> f32 {
        let left = self.area.left as f32;
        x.clamp(left, (self.area.right as f32 - self.body.0).max(left))
    }

    /// The feet of a body that hangs from the top, `arms` over its head.
    pub fn hanging(&self, arms: f32) -> f32 {
        self.area.top as f32 + arms + self.body.1
    }

    /// Thrown or dropped from (`x`, `y`) at `speed`, until something stops
    /// it. `skip` is what it leaves, which does not catch it again.
    /// Thrown up to the top, it stops there, hanging by its `arms`.
    pub fn fall(
        &self,
        (x, y): (f32, f32),
        speed: (f32, f32),
        skip: Option<Surface>,
        arms: f32,
    ) -> Vec<Point> {
        let floor = self.area.bottom as f32;
        let (left, right) = (self.clamp(f32::MIN), self.clamp(f32::MAX));
        let ceiling = self.area.top as f32 + self.body.1;
        let hanging = self.hanging(arms);
        let (mut x, mut y) = (self.clamp(x), y.min(floor));
        let (mut vx, mut vy) = speed;
        let mut way = vec![(0.0, x, y)];
        // Ten seconds at most: a throw off a tall display takes about two.
        for step in 1..=600 {
            vy = (vy + GRAVITY * self.scale * STEP).min(FASTEST * self.scale);
            x += vx * STEP;
            if x < left || x > right {
                x = x.clamp(left, right);
                vx *= -BOUNCE;
            }
            let from = y;
            y += vy * STEP;
            if from > hanging && y <= hanging && vy < 0.0 {
                way.push((step as f32 * STEP, x, hanging));
                return way;
            }
            if y < ceiling && vy < 0.0 {
                y = ceiling.min(floor);
                vy = 0.0;
            }
            let center = self.center(x);
            let landing = (vy > 0.0)
                .then(|| {
                    self.surfaces
                        .iter()
                        .filter(|s| skip != Some(**s) || s.owner == 0)
                        .filter(|s| s.y >= from - 0.5 && s.y <= y)
                        .filter(|s| s.left <= center && center <= s.right)
                        .map(|s| s.y)
                        .min_by(f32::total_cmp)
                        // Nothing is under the floor, not even behind the dock.
                        .or((y >= floor).then_some(floor))
                })
                .flatten();
            let t = step as f32 * STEP;
            if let Some(ground) = landing {
                way.push((t, x, ground));
                return way;
            }
            if step % 2 == 0 {
                way.push((t, x, y));
            }
        }
        way.push((601.0 * STEP, x, floor));
        way
    }

    /// The speed that takes it from one point to another in one leap.
    pub fn leap(&self, from: (f32, f32), to: (f32, f32)) -> (f32, f32) {
        let gravity = GRAVITY * self.scale;
        let rise = (from.1 - to.1).max(0.0) + self.body.1 * 0.8;
        let up = (2.0 * gravity * rise).sqrt();
        let down = (2.0 * (rise + to.1 - from.1).max(0.0) / gravity).sqrt();
        ((to.0 - from.0) / (up / gravity + down), -up)
    }

    /// Up on a balloon to a little above `to`, swaying.
    pub fn float(&self, from: (f32, f32), to: (f32, f32)) -> Vec<Point> {
        let top = to.1 - self.body.1 * 0.35;
        let (dx, dy) = (to.0 - from.0, top - from.1);
        let seconds = (dx.hypot(dy) / (FLOAT * self.scale)).clamp(1.5, 9.0);
        let sway = 9.0 * self.scale;
        let count = (seconds * 20.0) as usize;
        (0..=count)
            .map(|index| {
                let part = index as f32 / count as f32;
                let eased = part * part * (3.0 - 2.0 * part);
                // Up first, then across: it clears the edge it goes to.
                let across = eased * eased;
                let swing =
                    (part * seconds * 2.4).sin() * sway * (1.0 - part) * part.min(0.2) * 5.0;
                (
                    part * seconds,
                    self.clamp(from.0 + dx * across + swing),
                    from.1 + dy * eased,
                )
            })
            .collect()
    }
}

/// Where a body on its `way` is after `seconds`.
pub fn along(way: &[Point], seconds: f32) -> (f32, f32) {
    let next = way.partition_point(|&(t, ..)| t <= seconds);
    match (next.checked_sub(1).map(|i| way[i]), way.get(next)) {
        (Some((t0, x0, y0)), Some(&(t1, x1, y1))) => {
            let part = (seconds - t0) / (t1 - t0);
            (x0 + (x1 - x0) * part, y0 + (y1 - y0) * part)
        }
        (Some((_, x, y)), None) | (None, Some(&(_, x, y))) => (x, y),
        (None, None) => (0.0, 0.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARMS: f32 = 10.0;
    const AREA: RECT = RECT {
        left: 0,
        top: 30,
        right: 1920,
        bottom: 1000,
    };

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn world(windows: &[(isize, RECT)]) -> World {
        World::new(windows, AREA, (52.0, 50.0), 1.0)
    }

    fn end(way: &[Point]) -> (f32, f32) {
        way.last().map(|&(_, x, y)| (x, y)).unwrap_or_default()
    }

    #[test]
    fn it_stands_only_where_a_window_top_shows() {
        // A small window in front hides the middle of the one behind.
        let world = world(&[(1, rect(400, 200, 600, 700)), (2, rect(100, 300, 900, 800))]);
        let of = |owner| -> Vec<(f32, f32)> {
            (world.surfaces.iter().filter(|s| s.owner == owner))
                .map(|s| (s.left, s.right))
                .collect()
        };
        assert_eq!(of(1), [(400.0, 600.0)]);
        assert_eq!(of(2), [(100.0, 400.0), (600.0, 900.0)]);
        assert_eq!(of(0), [(0.0, 1920.0)]);
    }

    #[test]
    fn a_maximized_window_and_one_off_screen_hold_nothing() {
        let maximized = (1, rect(0, 30, 1920, 1000));
        let behind = (2, rect(100, 300, 900, 800));
        let below = (3, rect(100, 1000, 900, 1400));
        assert_eq!(world(&[maximized, behind, below]).surfaces.len(), 1);
        // A strip too narrow for its feet.
        let narrow = (4, rect(1890, 300, 2600, 800));
        assert_eq!(world(&[narrow]).surfaces.len(), 1);
    }

    #[test]
    fn it_falls_on_the_first_window_below_or_on_the_floor() {
        let world = world(&[(1, rect(100, 600, 500, 900)), (2, rect(100, 400, 500, 900))]);
        assert_eq!(
            end(&world.fall((200.0, 100.0), (0.0, 0.0), None, ARMS)).1,
            400.0
        );
        assert_eq!(
            end(&world.fall((200.0, 400.0), (0.0, 0.0), world.under(200.0, 400.0), ARMS)).1,
            600.0
        );
        assert_eq!(
            end(&world.fall((800.0, 100.0), (0.0, 0.0), None, ARMS)).1,
            1000.0
        );
    }

    #[test]
    fn a_throw_never_leaves_the_screen_and_always_ends() {
        let world = world(&[]);
        for speed in [(9000.0, -9000.0), (-9000.0, 0.0), (0.0, -9000.0)] {
            let way = world.fall((900.0, 500.0), speed, None, ARMS);
            // Up there it holds on; elsewhere it comes down.
            let up = speed.1 < 0.0;
            assert_eq!(end(&way).1, if up { 90.0 } else { 1000.0 });
            for &(_, x, y) in &way {
                assert!((0.0..=1868.0).contains(&x) && (80.0..=1000.0).contains(&y));
            }
            assert!(way.windows(2).all(|pair| pair[0].0 < pair[1].0));
        }
    }

    #[test]
    fn a_leap_and_a_balloon_reach_the_window_they_aim_at() {
        let world = world(&[
            (1, rect(600, 860, 1200, 990)),
            (2, rect(600, 200, 1200, 700)),
        ]);
        let from = (500.0, 1000.0);
        let speed = world.leap(from, (700.0, 860.0));
        let (x, y) = end(&world.fall((from.0, from.1), speed, world.under(from.0, from.1), ARMS));
        assert!((x - 700.0).abs() < 20.0, "{x}");
        assert_eq!(y, 860.0);

        let (x, y) = end(&world.float(from, (700.0, 200.0)));
        assert_eq!(
            end(&world.fall((x, y), (0.0, 0.0), None, ARMS)),
            (700.0, 200.0)
        );
    }

    #[test]
    fn a_leap_reaches_the_other_half_of_its_own_window() {
        let world = world(&[(1, rect(400, 280, 500, 700)), (2, rect(100, 300, 900, 800))]);
        let from = (340.0, 300.0);
        let ground = world.under(from.0, from.1);
        let speed = world.leap(from, (560.0, 300.0));
        let (x, y) = end(&world.fall(from, speed, ground, ARMS));
        assert!((x - 560.0).abs() < 20.0, "{x}");
        assert_eq!(y, 300.0);
    }

    #[test]
    fn the_floor_stops_at_the_dock() {
        let world = world(&[(DOCK, rect(600, 920, 1300, 1000))]);
        let floor: Vec<_> = (world.surfaces.iter().filter(|s| s.owner == 0))
            .map(|s| (s.left, s.right))
            .collect();
        assert_eq!(floor, [(0.0, 600.0), (1300.0, 1920.0)]);
        assert!(world.under(900.0, 1000.0).is_none());
        // Thrown at its side from below its top, it still ends somewhere.
        let way = world.fall((500.0, 990.0), (3000.0, 0.0), None, ARMS);
        assert_eq!(end(&way).1, 1000.0);
        assert!(way.last().is_some_and(|end| end.0 < 1.0));
    }

    #[test]
    fn letting_go_at_the_top_brings_it_down() {
        let world = world(&[]);
        let way = world.fall((900.0, world.hanging(ARMS)), (0.0, 0.0), None, ARMS);
        assert_eq!(end(&way), (900.0, 1000.0));
    }

    #[test]
    fn it_pulls_itself_up_to_a_window_top_within_its_height() {
        let world = world(&[(1, rect(100, 600, 500, 900))]);
        let owner = |x, y| world.ledge(x, y).map(|s| s.owner);
        assert_eq!(owner(200.0, 630.0), Some(1));
        assert_eq!(owner(200.0, 660.0), None);
        assert_eq!(owner(200.0, 590.0), None);
        assert_eq!(owner(700.0, 630.0), None);
    }

    #[test]
    fn it_is_found_between_two_points_of_its_way() {
        let way = [(0.0, 0.0, 100.0), (1.0, 10.0, 200.0)];
        assert_eq!(along(&way, 0.5), (5.0, 150.0));
        assert_eq!(along(&way, 9.0), (10.0, 200.0));
    }
}
