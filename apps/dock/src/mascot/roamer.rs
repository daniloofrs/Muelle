//! The mascot loose on the desktop: it walks along the tops of the windows,
//! leaps and floats on a balloon between them, hangs from the menu bar by its
//! hands, climbs the sides of the screen, falls when its window goes, and can
//! be picked up and thrown.
//!
//! Cost: nothing while hidden, and no frame loop when out. Every way across
//! the screen is worked out once (`world`) and handed to the compositor as
//! one animation; a one-shot timer waits for its end, and a slow one keeps
//! the small window that takes the pointer over it. Windows are listed only
//! at the end of an act, or when an event says that the one under it changed.
//! Only while it is held does it follow the pointer, one message at a time.

#[path = "roamer/rubber.rs"]
mod rubber;
#[path = "roamer/world.rs"]
mod world;

use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use muelle_shell::{system::Monitor, tracker};
use windows::{
    UI::Composition::{
        AnimationIterationBehavior, CompositionEasingFunction, ContainerVisual,
        Desktop::DesktopWindowTarget, SpriteVisual,
    },
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        System::{LibraryLoader::GetModuleHandleW, WinRT::Composition::ICompositorDesktopInterop},
        UI::{
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, HWND_TOPMOST,
                IDC_HAND, IsWindowVisible, KillTimer, LoadCursorW, MA_NOACTIVATE, RegisterClassW,
                SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW,
                SetCursor, SetTimer, SetWindowPos, ShowWindow, WM_CAPTURECHANGED, WM_LBUTTONDOWN,
                WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER,
                WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
                WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
    core::{Interface, h, w},
};
use windows_numerics::{Vector2, Vector3};

use super::{
    Character, Emote, Face, Gfx, Place,
    art::{ARM_ROOM, Hold, balloon_image, hold_image, mail_image},
    companion::{Spot, Toward, span},
    create_window, emote_image, pose_image, react, sprite,
};
use rubber::Rubber;
use world::{DOCK, Point, Surface, World, along};

const TIMER: usize = 1;
/// Keeps its pointer window over it on its way: it can be caught.
const FOLLOW: usize = 2;
const FOLLOW_MS: u32 = 80;
/// Walking speed, in logical pixels a second.
const SPEED: f32 = 55.0;
/// The same up a side of the screen, and hand over hand along the menu bar.
const CLIMB: f32 = 48.0;
const SHIMMY: f32 = 26.0;
/// How near the top or a side it is let go of to hold on to it.
const GRAB: f32 = 34.0;
/// How many cells of its envelope are over it, as on the dock.
const HELD_OVER: f32 = 6.0;
/// How far its arms stretch, in logical pixels, and how long it holds against
/// a pull: until it is tired, then until its hands slip.
const STRETCH: f32 = 340.0;
const TIRES: Duration = Duration::from_millis(4000);
const GIVES_UP: Duration = Duration::from_millis(2000);
/// The hardest throw, in logical pixels a second.
const THROW: f32 = 2600.0;
/// The pointer moves this far before a press picks it up.
const DRAG: i32 = 4;
/// Leaps reach this far; it takes a balloon to go farther up or across.
const REACH: (f32, f32) = (320.0, 130.0);

thread_local! {
    static LIVE: RefCell<Option<Roamer>> = const { RefCell::new(None) };
}

/// Lets `character` out on `monitor`, or leaves it be if it is already
/// there. `dock` is where the dock shows, if it does at the bottom.
pub fn show(
    gfx: &Gfx,
    character: Character,
    monitor: &Monitor,
    dock: Option<RECT>,
    mail: bool,
) -> Result<()> {
    LIVE.with(|live| {
        let Ok(mut live) = live.try_borrow_mut() else {
            return Ok(());
        };
        if let Some(roamer) = live.as_mut()
            && roamer.character == character
            && roamer.scale == monitor.scale
            && roamer.area == area(monitor)
        {
            roamer.carry(mail)?;
            roamer.wake()?;
            return roamer.dock_changed(dock);
        }
        // Another character or display: from where it was, if still there.
        let at = live.take().map(|roamer| roamer.now());
        let mut roamer = Roamer::new(gfx, character, monitor, at)?;
        roamer.dock = dock;
        roamer.carry(mail)?;
        roamer.wake()?;
        *live = Some(roamer);
        Ok(())
    })
}

/// Out of sight, without a timer, until the next `show`.
pub fn hide() {
    with(|roamer| {
        roamer.sleep();
        Ok(())
    });
}

/// Gone, with its windows.
pub fn stop() {
    LIVE.with(|live| {
        if let Ok(mut live) = live.try_borrow_mut() {
            *live = None;
        }
    });
}

/// `window` moved, closed, hid or was minimized: does it still hold it?
pub fn window_changed(window: HWND) {
    with(|roamer| {
        if roamer.on == window.0 as isize && window.0 as isize != 0 {
            roamer.check()?;
        }
        Ok(())
    });
}

/// Another window came to the front, perhaps over the one it stands on.
pub fn windows_reordered() {
    with(|roamer| {
        if roamer.on == 0 {
            Ok(())
        } else {
            roamer.check()
        }
    });
}

/// Whether it shows now.
#[cfg(test)]
pub fn is_out() -> bool {
    LIVE.with(|live| live.borrow().as_ref().is_some_and(|roamer| roamer.awake))
}

fn with(action: impl FnOnce(&mut Roamer) -> Result<()>) {
    LIVE.with(|live| {
        // Busy: a message sent by one of its own calls.
        let Ok(mut live) = live.try_borrow_mut() else {
            return;
        };
        let Some(roamer) = live.as_mut() else {
            return;
        };
        if let Err(error) = action(roamer) {
            muelle_shell::log::line(&format!("mascota suelta: {error:#}"));
            *live = None;
        }
    });
}

fn area(monitor: &Monitor) -> RECT {
    RECT {
        left: monitor.work_left,
        top: monitor.work_top,
        right: monitor.work_right,
        // Beside the dock it stands on the edge of the screen.
        bottom: monitor.screen.bottom,
    }
}

#[derive(Debug, PartialEq)]
enum Doing {
    /// Standing, until the next act.
    Still,
    /// Walking along its window.
    Walk,
    /// In the air, by itself.
    Fall,
    /// Up on its balloon.
    Float,
    /// Holding on by its hands, still or moving along.
    Hang(Hold),
    /// Pressed at this point of its body; `lifted` once the pointer moved.
    Held { grip: POINT, lifted: bool },
}

/// Pulled while it holds on: its hands stay where they were.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pull {
    hold: Hold,
    /// Where it hung.
    rest: (f32, f32),
    tired: bool,
}

struct Roamer {
    window: HWND,
    /// Takes the pointer over it while it stands still.
    hit: HWND,
    _target: DesktopWindowTarget,
    gfx: Gfx,
    character: Character,
    /// What moves across the screen, and what squashes and swings in it.
    path: ContainerVisual,
    body: ContainerVisual,
    faces: Vec<(Face, SpriteVisual)>,
    /// Holding on: made the first time each is seen, then kept.
    holds: Vec<((Hold, Face, bool), SpriteVisual)>,
    step: SpriteVisual,
    balloon: SpriteVisual,
    heart: SpriteVisual,
    sleep: SpriteVisual,
    /// The day's postcard at its side, and whether it carries it.
    envelope: SpriteVisual,
    mail: bool,
    size: (f32, f32),
    cell: f32,
    scale: f32,
    /// The display, and the part of it left to the windows.
    screen: RECT,
    area: RECT,
    dock: Option<RECT>,
    /// Its left and its feet, on screen, at the end of its way.
    at: (f32, f32),
    way: Vec<Point>,
    started: Instant,
    doing: Doing,
    /// Its long arms: made the first time it is pulled, then kept.
    rubber: Option<Rubber>,
    pull: Option<Pull>,
    /// What it holds on to at the end of its way.
    grab: Option<Hold>,
    /// What is left of its strength, in acts, while it hangs.
    strength: u8,
    /// The window it stands on; 0 on the floor or in the air.
    on: isize,
    awake: bool,
    /// The last moments of the pointer while it is held.
    trail: Vec<(Instant, POINT)>,
    dice: u32,
}

impl Roamer {
    fn new(
        gfx: &Gfx,
        character: Character,
        monitor: &Monitor,
        at: Option<(f32, f32)>,
    ) -> Result<Self> {
        let scale = monitor.scale;
        let cell = (scale * 1.6).round().max(2.0) as u32;
        let standing = pose_image(character, Face::Neutral, false, cell);
        let size = (standing.width as f32, standing.height as f32);
        let screen = monitor.screen;
        // Click-through, and captured like any window: it is not in front of
        // the dock.
        let window = create_window(
            screen,
            None,
            Place::Under {
                x: screen.left,
                top: screen.top,
            },
        )?;
        let hit = create_hit().inspect_err(|_| {
            // SAFETY: Our own window, created above.
            unsafe {
                let _ = DestroyWindow(window);
            }
        })?;
        let built = || -> Result<Self> {
            let c = &gfx.compositor;
            // SAFETY: Our own live, still hidden window.
            let target = unsafe {
                c.cast::<ICompositorDesktopInterop>()?
                    .CreateDesktopWindowTarget(window, true)?
            };
            let root = c.CreateContainerVisual()?;
            root.SetRelativeSizeAdjustment(Vector2::new(1.0, 1.0))?;
            let path = c.CreateContainerVisual()?;
            path.SetSize(Vector2::new(size.0, size.1))?;
            root.Children()?.InsertAtTop(&path)?;
            let body = c.CreateContainerVisual()?;
            body.SetSize(Vector2::new(size.0, size.1))?;
            path.Children()?.InsertAtTop(&body)?;
            let pose = |face, step| -> Result<SpriteVisual> {
                let pose = sprite(gfx, &pose_image(character, face, step, cell))?;
                pose.SetOpacity(0.0)?;
                body.Children()?.InsertAtTop(&pose)?;
                Ok(pose)
            };
            let faces = Face::ALL
                .into_iter()
                .map(|face| Ok((face, pose(face, false)?)))
                .collect::<Result<_>>()?;
            let step = pose(Face::Neutral, true)?;
            // Over its head, only when wanted.
            let over = |image| -> Result<SpriteVisual> {
                let visual = sprite(gfx, &image)?;
                let held = visual.Size()?;
                visual.SetOffset(Vector3::new(
                    ((size.0 - held.X) / 2.0).round(),
                    -held.Y,
                    0.0,
                ))?;
                visual.SetOpacity(0.0)?;
                path.Children()?.InsertAtTop(&visual)?;
                Ok(visual)
            };
            let balloon = over(balloon_image(cell as f32 * 1.5))?;
            let heart = over(emote_image(Emote::Heart, cell))?;
            let sleep = over(emote_image(Emote::Sleep, cell))?;
            let envelope = sprite(gfx, &mail_image(cell as f32, false))?;
            envelope.SetOffset(Vector3::new(
                size.0 - HELD_OVER * cell as f32,
                size.1 - envelope.Size()?.Y,
                0.0,
            ))?;
            envelope.SetOpacity(0.0)?;
            path.Children()?.InsertAtTop(&envelope)?;
            target.SetRoot(&root)?;
            let area = area(monitor);
            // It comes down from the top the first time.
            let middle = (area.left + area.right) as f32 / 2.0 - size.0 / 2.0;
            Ok(Self {
                window,
                hit,
                _target: target,
                gfx: gfx.clone(),
                character,
                path,
                body,
                faces,
                holds: Vec::new(),
                step,
                balloon,
                heart,
                sleep,
                envelope,
                mail: false,
                size,
                cell: cell as f32,
                scale,
                screen,
                area,
                dock: None,
                at: at.unwrap_or((middle, area.top as f32 + size.1)),
                way: Vec::new(),
                started: Instant::now(),
                doing: Doing::Fall,
                rubber: None,
                pull: None,
                grab: None,
                strength: 0,
                on: 0,
                awake: false,
                trail: Vec::new(),
                dice: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |time| time.subsec_nanos())
                    | 1,
            })
        };
        built().inspect_err(|_| {
            // SAFETY: Our own windows, created above.
            unsafe {
                let _ = DestroyWindow(window);
                let _ = DestroyWindow(hit);
            }
        })
    }

    /* ------------------------------------------------------- In and out */

    fn wake(&mut self) -> Result<()> {
        if self.awake {
            return Ok(());
        }
        self.awake = true;
        // SAFETY: Our own window, shown without taking the focus.
        unsafe {
            let _ = ShowWindow(self.window, SW_SHOWNOACTIVATE);
        }
        // Whatever it stood on may be gone by now.
        self.drop_from(self.at, (0.0, 0.0), None)
    }

    fn sleep(&mut self) {
        if !self.awake {
            return;
        }
        self.at = self.now();
        self.awake = false;
        self.on = 0;
        self.pull = None;
        self.grab = None;
        let held = matches!(self.doing, Doing::Held { .. });
        self.doing = Doing::Still;
        // SAFETY: Our own windows and timer, and the capture taken in `press`.
        unsafe {
            if held {
                let _ = ReleaseCapture();
            }
            let _ = KillTimer(Some(self.hit), TIMER);
            let _ = KillTimer(Some(self.hit), FOLLOW);
            let _ = ShowWindow(self.hit, SW_HIDE);
            let _ = ShowWindow(self.window, SW_HIDE);
        }
    }

    /// Its left and its feet at this moment.
    fn now(&self) -> (f32, f32) {
        match self.doing {
            Doing::Walk | Doing::Fall | Doing::Float | Doing::Hang(_) if !self.way.is_empty() => {
                along(&self.way, self.started.elapsed().as_secs_f32())
            }
            _ => self.at,
        }
    }

    fn world(&self) -> World {
        // Over every window, as the dock is.
        let mut windows: Vec<_> = self.dock.map(|dock| (DOCK, dock)).into_iter().collect();
        windows.extend(tracker::windows_on_screen());
        World::new(&windows, self.area, self.size, self.scale)
    }

    /* ------------------------------------------------------------- Acts */

    fn tick(&mut self) -> Result<()> {
        // SAFETY: Our own timer, one act long.
        unsafe {
            let _ = KillTimer(Some(self.hit), TIMER);
            let _ = KillTimer(Some(self.hit), FOLLOW);
        }
        if !self.awake {
            return Ok(());
        }
        match self.doing {
            Doing::Held { .. } => self.tire(),
            Doing::Hang(hold) => self.hang(hold),
            Doing::Float if self.grab.is_some() => self.land(),
            Doing::Float => {
                self.balloon.SetOpacity(0.0)?;
                self.drop_from(self.at, (0.0, 0.0), None)
            }
            Doing::Fall => self.land(),
            Doing::Still | Doing::Walk => self.next(),
        }
    }

    /// At the end of a fall: it holds on, or stands if what it fell on is
    /// still there.
    fn land(&mut self) -> Result<()> {
        if let Some(hold) = self.grab.take() {
            self.balloon.SetOpacity(0.0)?;
            self.strength = 3 + (self.roll() * 3.0) as u8;
            return self.dangle(hold, Face::Happy, Duration::from_millis(1600));
        }
        let Some(ground) = self.world().under(self.at.0, self.at.1) else {
            return self.lose_ground(self.at);
        };
        self.on = ground.owner;
        self.squash()?;
        self.stand(Face::Neutral, Duration::from_millis(900))
    }

    fn next(&mut self) -> Result<()> {
        let world = self.world();
        let Some(ground) = world.under(self.at.0, self.at.1) else {
            return self.lose_ground(self.at);
        };
        self.on = ground.owner;
        let seconds = Duration::from_secs_f32(1.5 + self.roll() * 3.0);
        let (left, right) = self.sides();
        // At a side of the screen, up it goes.
        if self.roll() < 0.6 {
            if self.at.0 <= left + self.cell {
                return self.hold_on(Hold::Left);
            }
            if self.at.0 >= right - self.cell {
                return self.hold_on(Hold::Right);
            }
        }
        match (self.roll() * 100.0) as u32 {
            0..30 => self.walk(&ground),
            30..60 => match self.elsewhere(&world, &ground) {
                Some(to) => self.travel(&world, ground, to),
                None => self.stand(Face::Neutral, seconds * 2),
            },
            60..70 => {
                // A balloon to the menu bar, to hang from it.
                let to = (self.at.0, self.hanging());
                self.float_to(&world, to, Some(Hold::Above))
            }
            70..82 => self.stand(Face::Neutral, seconds),
            82..90 => self.stand(Face::Happy, seconds),
            90..95 => self.stand(Face::Sleep, Duration::from_millis(180)),
            _ => {
                self.stand(Face::Sleep, seconds * 2)?;
                self.sleep.SetOpacity(1.0)?;
                Ok(())
            }
        }
    }

    /// From 0 up to 1, without a dependency (xorshift).
    fn roll(&mut self) -> f32 {
        self.dice ^= self.dice << 13;
        self.dice ^= self.dice >> 17;
        self.dice ^= self.dice << 5;
        (self.dice >> 8) as f32 / (1 << 24) as f32
    }

    /// Somewhere on another window or on the floor.
    fn elsewhere(&mut self, world: &World, ground: &Surface) -> Option<(f32, f32)> {
        let others: Vec<Surface> = (world.surfaces.iter().copied())
            .filter(|surface| surface != ground)
            .collect();
        let to = *others.get((self.roll() * others.len() as f32) as usize)?;
        // As near as that one allows, give or take.
        let (left, right) = to.range(self.size.0);
        let stray = (self.roll() - 0.5) * 2.0 * REACH.0 * self.scale;
        Some(((self.at.0 + stray).clamp(left, right), to.y))
    }

    fn travel(&mut self, world: &World, from: Surface, to: (f32, f32)) -> Result<()> {
        let (across, up) = ((to.0 - self.at.0).abs(), self.at.1 - to.1);
        if across <= REACH.0 * self.scale && up <= REACH.1 * self.scale {
            return self.drop_from(self.at, world.leap(self.at, to), Some(from));
        }
        self.float_to(world, to, None)
    }

    fn float_to(&mut self, world: &World, to: (f32, f32), grab: Option<Hold>) -> Result<()> {
        let mut way = world.float(self.at, to);
        if let (Some(_), Some(end)) = (grab, way.last_mut()) {
            (end.1, end.2) = to;
        }
        self.pose(Face::Happy)?;
        self.balloon.SetOpacity(1.0)?;
        self.on = 0;
        self.grab = grab;
        self.go(way, Doing::Float)
    }

    /* ------------------------------------------------- Hanging by its hands */

    /// Its arms over its head, in pixels.
    fn arms(&self) -> f32 {
        ARM_ROOM.1 as f32 * self.cell
    }

    /// Its feet while it hangs from the menu bar.
    fn hanging(&self) -> f32 {
        self.area.top as f32 + self.arms() + self.size.1
    }

    /// Its left while it holds on to the left and the right of the screen.
    fn sides(&self) -> (f32, f32) {
        let arm = ARM_ROOM.0 as f32 * self.cell;
        (
            self.area.left as f32 + arm,
            self.area.right as f32 - self.size.0 - arm,
        )
    }

    /// Reaches for it from close by, then holds on.
    fn hold_on(&mut self, hold: Hold) -> Result<()> {
        let (left, right) = self.sides();
        let to = match hold {
            Hold::Above => (self.at.0.clamp(left, right.max(left)), self.hanging()),
            Hold::Left => (left, self.at.1),
            Hold::Right => (right, self.at.1),
        };
        self.show_hold(hold, Face::Happy, false)?;
        self.on = 0;
        self.grab = Some(hold);
        self.go(
            vec![(0.0, self.at.0, self.at.1), (0.14, to.0, to.1)],
            Doing::Fall,
        )
    }

    /// Hangs there for a while, swinging.
    fn dangle(&mut self, hold: Hold, face: Face, time: Duration) -> Result<()> {
        self.show_hold(hold, face, false)?;
        self.way.clear();
        self.doing = Doing::Hang(hold);
        self.path.StopAnimation(h!("Offset"))?;
        self.path.SetOffset(self.offset(self.at))?;
        if hold == Hold::Above {
            self.swing(5.0, Duration::from_millis(1700))?;
        }
        self.place_hit(self.at);
        self.wait(time)
    }

    /// The next thing it does up there, until its strength is gone.
    fn hang(&mut self, hold: Hold) -> Result<()> {
        match self.strength {
            // It slips.
            0 => return self.drop_from(self.at, (0.0, 0.0), None),
            1 => {
                self.strength = 0;
                self.dangle(hold, Face::Sad, Duration::from_millis(1500))?;
                return self.tremble();
            }
            _ => self.strength -= 1,
        }
        if self.roll() < 0.3 {
            let time = Duration::from_secs_f32(1.5 + self.roll() * 2.0);
            return self.dangle(hold, Face::Happy, time);
        }
        let far = (70.0 + self.roll() * 170.0) * self.scale;
        let (left, right) = self.sides();
        let (to, speed) = if hold == Hold::Above {
            let side = if self.roll() < 0.5 { -far } else { far };
            let x = (self.at.0 + side).clamp(left, right.max(left));
            ((x, self.at.1), SHIMMY)
        } else {
            let top = self.hanging();
            if self.at.1 - top < 1.0 {
                // At the corner: from the side to the menu bar.
                return self.dangle(Hold::Above, Face::Happy, Duration::from_secs(1));
            }
            ((self.at.0, (self.at.1 - far).max(top)), CLIMB)
        };
        let seconds = (to.0 - self.at.0).abs().max((to.1 - self.at.1).abs()) / (speed * self.scale);
        if seconds < 0.3 {
            return self.dangle(hold, Face::Happy, Duration::from_secs(1));
        }
        self.show_hold(hold, Face::Neutral, false)?;
        let hands = [false, true].map(|step| self.hold_sprite(hold, Face::Neutral, step));
        let [a, b] = hands;
        self.alternate(&a?, &b?, Duration::from_millis(520), seconds)?;
        let way = vec![(0.0, self.at.0, self.at.1), (seconds, to.0, to.1)];
        self.go(way, Doing::Hang(hold))
    }

    fn hold_sprite(&mut self, hold: Hold, face: Face, step: bool) -> Result<SpriteVisual> {
        let key = (hold, face, step);
        if let Some((_, visual)) = self.holds.iter().find(|(of, _)| *of == key) {
            return Ok(visual.clone());
        }
        let image = hold_image(self.character, face, hold, step, self.cell as u32);
        let visual = sprite(&self.gfx, &image)?;
        visual.SetOpacity(0.0)?;
        visual.SetOffset(Vector3::new(
            -(ARM_ROOM.0 as f32) * self.cell,
            -self.arms(),
            0.0,
        ))?;
        self.body.Children()?.InsertAtTop(&visual)?;
        self.holds.push((key, visual.clone()));
        Ok(visual)
    }

    fn show_hold(&mut self, hold: Hold, face: Face, step: bool) -> Result<()> {
        self.pose(face)?;
        for (_, visual) in &self.faces {
            visual.SetOpacity(0.0)?;
        }
        // Both hands are busy.
        self.envelope.SetOpacity(0.0)?;
        self.hold_sprite(hold, face, step)?.SetOpacity(1.0)?;
        Ok(())
    }

    /// Its hands give way.
    fn tremble(&self) -> Result<()> {
        let shake = self.gfx.compositor.CreateVector3KeyFrameAnimation()?;
        shake.SetDuration(span(Duration::from_millis(160)))?;
        let at = self.offset(self.at);
        for (part, dx) in [(0.0, 0.0), (0.25, 1.0), (0.75, -1.0), (1.0, 0.0)] {
            let x = at.X + dx * self.cell * 0.6;
            shake.InsertKeyFrame(part, Vector3::new(x, at.Y, 0.0))?;
        }
        shake.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
        self.path.StartAnimation(h!("Offset"), &shake)?;
        Ok(())
    }

    fn walk(&mut self, ground: &Surface) -> Result<()> {
        let (left, right) = ground.range(self.size.0);
        let far = (60.0 + self.roll() * 260.0) * self.scale;
        let side = if self.roll() < 0.5 { -far } else { far };
        // Away from an edge it is already at.
        let to = [self.at.0 + side, self.at.0 - side]
            .map(|x| x.clamp(left, right))
            .into_iter()
            .max_by(|a, b| {
                let gap = |x: &f32| (x - self.at.0).abs().min(far * 0.5);
                gap(a).total_cmp(&gap(b)).then(std::cmp::Ordering::Greater)
            })
            .unwrap_or(self.at.0);
        let seconds = (to - self.at.0).abs() / (SPEED * self.scale);
        if seconds < 0.3 {
            return self.stand(Face::Neutral, Duration::from_secs(2));
        }
        let way = vec![(0.0, self.at.0, self.at.1), (seconds, to, self.at.1)];
        self.pose(Face::Neutral)?;
        self.stride(seconds)?;
        self.go(way, Doing::Walk)
    }

    fn stand(&mut self, face: Face, time: Duration) -> Result<()> {
        self.doing = Doing::Still;
        self.pose(face)?;
        self.path.StopAnimation(h!("Offset"))?;
        self.path.SetOffset(self.offset(self.at))?;
        self.place_hit(self.at);
        self.wait(time)
    }

    /// Into the air from `at`, with `speed`.
    fn drop_from(
        &mut self,
        at: (f32, f32),
        speed: (f32, f32),
        skip: Option<Surface>,
    ) -> Result<()> {
        let way = self.world().fall(at, speed, skip, self.arms());
        self.on = 0;
        // Thrown as high as the menu bar, it catches it.
        let top = self.hanging();
        self.grab = way
            .last()
            .filter(|end| speed.1 < 0.0 && end.2 == top)
            .map(|_| Hold::Above);
        self.balloon.SetOpacity(0.0)?;
        self.pose(if speed.1 < 0.0 {
            Face::Happy
        } else {
            Face::Sad
        })?;
        self.go(way, Doing::Fall)
    }

    /// Its window changed: down it goes, unless its place is still there.
    fn check(&mut self) -> Result<()> {
        if !self.awake || !matches!(self.doing, Doing::Still | Doing::Walk) {
            return Ok(());
        }
        let at = self.now();
        if (self.world().under(at.0, at.1)).is_some_and(|ground| ground.owner == self.on) {
            return Ok(());
        }
        self.lose_ground(at)
    }

    /// The dock hid, showed or changed its size: off it, or up onto it.
    fn dock_changed(&mut self, dock: Option<RECT>) -> Result<()> {
        if self.dock == dock {
            return Ok(());
        }
        self.dock = dock;
        self.check()
    }

    /// Nothing holds it at `at`: up onto the dock if it is behind it, or down.
    fn lose_ground(&mut self, at: (f32, f32)) -> Result<()> {
        let center = at.0 + self.size.0 / 2.0;
        let behind = self.dock.filter(|dock| {
            (dock.left as f32..=dock.right as f32).contains(&center) && at.1 > dock.top as f32
        });
        let speed = behind.map_or((0.0, 0.0), |dock| {
            self.world().leap(at, (at.0, dock.top as f32))
        });
        self.drop_from(at, speed, None)
    }

    /* ------------------------------------------------------ The pointer */

    fn press(&mut self, point: POINT) -> Result<()> {
        self.at = self.now();
        self.pull = match self.doing {
            Doing::Hang(hold) => Some(Pull {
                hold,
                rest: self.at,
                tired: false,
            }),
            _ => None,
        };
        self.way.clear();
        self.grab = None;
        self.balloon.SetOpacity(0.0)?;
        self.path.StopAnimation(h!("Offset"))?;
        self.path.SetOffset(self.offset(self.at))?;
        self.doing = Doing::Held {
            grip: POINT {
                x: point.x - self.at.0 as i32,
                y: point.y - self.at.1 as i32,
            },
            lifted: false,
        };
        self.trail = vec![(Instant::now(), point)];
        // SAFETY: Our own window and timer.
        unsafe {
            let _ = KillTimer(Some(self.hit), TIMER);
            let _ = KillTimer(Some(self.hit), FOLLOW);
            SetCapture(self.hit);
        }
        Ok(())
    }

    fn drag(&mut self, point: POINT) -> Result<()> {
        let Doing::Held { grip, lifted } = self.doing else {
            return Ok(());
        };
        if !lifted {
            let from = self.trail[0].1;
            if (point.x - from.x).abs().max((point.y - from.y).abs()) < DRAG {
                return Ok(());
            }
            self.doing = Doing::Held { grip, lifted: true };
            self.on = 0;
            if let Some(pull) = self.pull {
                // It will not let go that easily.
                self.show_rubber(pull.hold, Face::Happy)?;
                self.wait(TIRES)?;
            } else {
                // By its hands, as from everything else.
                self.show_hold(Hold::Above, Face::Happy, false)?;
                self.swing(9.0, Duration::from_millis(900))?;
            }
        }
        let now = Instant::now();
        self.trail
            .retain(|(at, _)| now.duration_since(*at) < Duration::from_millis(90));
        self.trail.push((now, point));
        // All of it stays on its display.
        let (left, top) = (self.area.left as f32, self.area.top as f32 + self.size.1);
        self.at = (
            ((point.x - grip.x) as f32)
                .clamp(left, (self.area.right as f32 - self.size.0).max(left)),
            ((point.y - grip.y) as f32).clamp(top, (self.area.bottom as f32).max(top)),
        );
        if let Some(pull) = self.pull {
            // As far as its arms go: from there it only holds on.
            let (dx, dy) = (self.at.0 - pull.rest.0, self.at.1 - pull.rest.1);
            let part = (STRETCH * self.scale / dx.hypot(dy).max(1.0)).min(1.0);
            let by = (dx * part, dy * part);
            self.at = (pull.rest.0 + by.0, pull.rest.1 + by.1);
            if let Some(rubber) = &self.rubber {
                rubber.reach(by)?;
            }
        }
        self.path.StopAnimation(h!("Offset"))?;
        self.path.SetOffset(self.offset(self.at))?;
        Ok(())
    }

    /// Pulled for long: first it shows, then its hands slip.
    fn tire(&mut self) -> Result<()> {
        let Some(pull) = self.pull.as_mut() else {
            return Ok(());
        };
        if std::mem::replace(&mut pull.tired, true) {
            return self.slip();
        }
        if let Some(rubber) = &self.rubber {
            rubber.show(Some(Face::Sad))?;
            rubber.tremble(&self.gfx)?;
        }
        self.wait(GIVES_UP)
    }

    /// Its hands give way, and it slips out of the pointer too.
    fn slip(&mut self) -> Result<()> {
        self.pull = None;
        self.doing = Doing::Still;
        // SAFETY: Ends the capture taken in `press`.
        unsafe {
            let _ = ReleaseCapture();
        }
        self.drop_from(self.at, (0.0, 0.0), None)
    }

    /// Let go of while it still holds on: back up, with a few bounces.
    fn bounce(&mut self, pull: Pull) -> Result<()> {
        let from = (self.at.0 - pull.rest.0, self.at.1 - pull.rest.1);
        let way = rubber::bounce(from);
        if let Some(rubber) = &self.rubber {
            rubber.show(Some(Face::Happy))?;
            rubber.follow(&self.gfx, &way)?;
        }
        self.on = 0;
        self.grab = Some(pull.hold);
        let (x, y) = pull.rest;
        let way = way.into_iter().map(|(t, dx, dy)| (t, x + dx, y + dy));
        self.go(way.collect(), Doing::Fall)
    }

    fn show_rubber(&mut self, hold: Hold, face: Face) -> Result<()> {
        self.pose(face)?;
        self.envelope.SetOpacity(0.0)?;
        for (_, visual) in &self.faces {
            visual.SetOpacity(0.0)?;
        }
        if self
            .rubber
            .as_ref()
            .is_none_or(|rubber| rubber.hold != hold)
        {
            if let Some(old) = self.rubber.take() {
                self.path.Children()?.Remove(&old.root)?;
            }
            let rubber = Rubber::new(&self.gfx, self.character, hold, self.cell)?;
            self.path.Children()?.InsertAtTop(&rubber.root)?;
            self.rubber = Some(rubber);
        }
        if let Some(rubber) = &self.rubber {
            rubber.reach((0.0, 0.0))?;
            rubber.show(Some(face))?;
        }
        Ok(())
    }

    fn release(&mut self) -> Result<()> {
        let Doing::Held { lifted, .. } = self.doing else {
            return Ok(());
        };
        self.doing = Doing::Still;
        let pull = self.pull.take();
        // SAFETY: Our own timer, and the end of the capture taken in `press`.
        unsafe {
            let _ = KillTimer(Some(self.hit), TIMER);
            let _ = ReleaseCapture();
        }
        if let Some(pull) = pull.filter(|_| lifted) {
            return self.bounce(pull);
        }
        if !lifted {
            // Caught in the air or hanging, it falls or hangs on.
            if self.world().under(self.at.0, self.at.1).is_none() {
                return self.let_go((0.0, 0.0));
            }
            // Only a click: love, and a heart.
            self.stand(Face::Love, Duration::from_millis(1400))?;
            return react(&self.gfx, &self.body, &self.heart, self.cell, 0.0);
        }
        let now = Instant::now();
        let limit = THROW * self.scale;
        let speed = (self.trail.first().zip(self.trail.last()))
            // Held still before letting go: it just falls.
            .filter(|(_, last)| now.duration_since(last.0) < Duration::from_millis(60))
            .map_or((0.0, 0.0), |(first, last)| {
                let time = (last.0 - first.0).as_secs_f32().max(0.016);
                (
                    ((last.1.x - first.1.x) as f32 / time).clamp(-limit, limit),
                    ((last.1.y - first.1.y) as f32 / time).clamp(-limit, limit),
                )
            });
        self.let_go(speed)
    }

    /// Put somewhere, it stays there if there is something to hold on to;
    /// thrown, it flies.
    fn let_go(&mut self, speed: (f32, f32)) -> Result<()> {
        let near = GRAB * self.scale;
        if speed.0.hypot(speed.1) < 700.0 * self.scale {
            if self.at.1 <= self.hanging() + near {
                return self.hold_on(Hold::Above);
            }
            let (left, right) = self.sides();
            let floor = self.area.bottom as f32 - self.size.1 / 2.0;
            if self.at.1 < floor && self.at.0 <= left + near / 2.0 {
                return self.hold_on(Hold::Left);
            }
            if self.at.1 < floor && self.at.0 >= right - near / 2.0 {
                return self.hold_on(Hold::Right);
            }
            if let Some(ledge) = self.world().ledge(self.at.0, self.at.1) {
                let way = vec![(0.0, self.at.0, self.at.1), (0.16, self.at.0, ledge.y)];
                return self.go(way, Doing::Fall);
            }
        }
        self.drop_from(self.at, speed, None)
    }

    fn menu(&self) -> Option<(Spot, f32)> {
        (self.doing == Doing::Still).then(|| {
            let spot = Spot {
                at: POINT {
                    x: (self.at.0 + self.size.0 / 2.0) as i32,
                    y: (self.at.1 - self.size.1) as i32,
                },
                toward: Toward::Up,
            };
            (spot, self.scale)
        })
    }

    /// Over it, and only it: what is beside it still takes its own clicks.
    /// On top only when it comes out: a menu opened since stays over it.
    fn place_hit(&self, at: (f32, f32)) {
        // SAFETY: Our own window, never activated.
        unsafe {
            let order = if IsWindowVisible(self.hit).as_bool() {
                SWP_NOZORDER
            } else {
                Default::default()
            };
            let _ = SetWindowPos(
                self.hit,
                Some(HWND_TOPMOST),
                at.0 as i32,
                (at.1 - self.size.1) as i32,
                self.size.0 as i32,
                self.size.1 as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | order,
            );
        }
    }

    /* ---------------------------------------------------------- Drawing */

    fn offset(&self, at: (f32, f32)) -> Vector3 {
        Vector3::new(
            (at.0 - self.screen.left as f32).round(),
            (at.1 - self.size.1 - self.screen.top as f32).round(),
            0.0,
        )
    }

    /// Takes the day's postcard along, or lets go of it.
    fn carry(&mut self, mail: bool) -> Result<()> {
        if self.mail != mail {
            self.mail = mail;
            let shown = mail && !matches!(self.doing, Doing::Hang(_) | Doing::Held { .. });
            self.envelope.SetOpacity(if shown { 1.0 } else { 0.0 })?;
        }
        Ok(())
    }

    /// Clicked where it stands, with a postcard to hand over.
    fn hands_over(&self) -> bool {
        self.mail
            && matches!(self.doing, Doing::Held { lifted: false, .. })
            && self.world().under(self.at.0, self.at.1).is_some()
    }

    /// Hands its `way` to the compositor and waits for its end.
    fn go(&mut self, way: Vec<Point>, doing: Doing) -> Result<()> {
        let &(seconds, x, y) = way.last().context("sin camino")?;
        let c = &self.gfx.compositor;
        let linear: CompositionEasingFunction = c.CreateLinearEasingFunction()?.cast()?;
        let slide = c.CreateVector3KeyFrameAnimation()?;
        slide.SetDuration(span(Duration::from_secs_f32(seconds)))?;
        for &(t, x, y) in &way {
            let part = (t / seconds).clamp(0.0, 1.0);
            slide.InsertKeyFrameWithEasingFunction(part, self.offset((x, y)), &linear)?;
        }
        self.path.StartAnimation(h!("Offset"), &slide)?;
        self.way = way;
        self.started = Instant::now();
        self.at = (x, y);
        self.doing = doing;
        self.place_hit(self.now());
        // SAFETY: Our own window's timer, ended by `tick` with its way.
        unsafe {
            SetTimer(Some(self.hit), FOLLOW, FOLLOW_MS, None);
        }
        self.wait(Duration::from_secs_f32(seconds))
    }

    fn wait(&self, time: Duration) -> Result<()> {
        // SAFETY: Our own window's timer, ended by `tick`.
        let armed = unsafe {
            SetTimer(
                Some(self.hit),
                TIMER,
                time.as_millis().clamp(10, 60_000) as u32,
                None,
            )
        };
        anyhow::ensure!(armed != 0, "no se pudo programar la mascota");
        Ok(())
    }

    /// Only `face` shows, upright and at its size.
    fn pose(&self, face: Face) -> Result<()> {
        self.step.StopAnimation(h!("Opacity"))?;
        self.step.SetOpacity(0.0)?;
        self.sleep.SetOpacity(0.0)?;
        self.envelope
            .SetOpacity(if self.mail { 1.0 } else { 0.0 })?;
        for (of, visual) in &self.faces {
            visual.StopAnimation(h!("Opacity"))?;
            visual.SetOpacity(if *of == face { 1.0 } else { 0.0 })?;
        }
        if let Some(rubber) = &self.rubber {
            rubber.show(None)?;
        }
        for (_, visual) in &self.holds {
            visual.StopAnimation(h!("Opacity"))?;
            visual.SetOpacity(0.0)?;
        }
        self.body.StopAnimation(h!("Scale"))?;
        self.body.SetScale(Vector3::new(1.0, 1.0, 1.0))?;
        self.body.StopAnimation(h!("RotationAngleInDegrees"))?;
        self.body.SetRotationAngleInDegrees(0.0)?;
        self.body
            .SetCenterPoint(Vector3::new(self.size.0 / 2.0, self.size.1, 0.0))?;
        Ok(())
    }

    /// Eight steps a second, as on the dock.
    fn stride(&self, seconds: f32) -> Result<()> {
        self.alternate(
            &self.faces[0].1,
            &self.step,
            Duration::from_millis(250),
            seconds,
        )
    }

    /// One then the other, both within `pair`, for `seconds`.
    fn alternate(
        &self,
        one: &SpriteVisual,
        other: &SpriteVisual,
        pair: Duration,
        seconds: f32,
    ) -> Result<()> {
        let c = &self.gfx.compositor;
        let hold = c.CreateStepEasingFunction()?;
        for (visual, first) in [(one, 1.0), (other, 0.0)] {
            let steps = c.CreateScalarKeyFrameAnimation()?;
            steps.SetDuration(span(pair))?;
            steps.InsertKeyFrame(0.0, first)?;
            steps.InsertKeyFrameWithEasingFunction(0.5, 1.0 - first, &hold)?;
            steps.InsertKeyFrameWithEasingFunction(1.0, first, &hold)?;
            steps.SetIterationBehavior(AnimationIterationBehavior::Count)?;
            steps.SetIterationCount(((seconds / pair.as_secs_f32()).ceil() as i32).max(1))?;
            visual.StartAnimation(h!("Opacity"), &steps)?;
        }
        Ok(())
    }

    /// The knees give at the end of a fall.
    fn squash(&self) -> Result<()> {
        // On the path: a new pose resets the scale of the body.
        let animation = self.gfx.compositor.CreateVector3KeyFrameAnimation()?;
        animation.SetDuration(span(Duration::from_millis(320)))?;
        for (part, x, y) in [
            (0.0, 1.0, 1.0),
            (0.25, 1.22, 0.7),
            (0.6, 0.94, 1.08),
            (1.0, 1.0, 1.0),
        ] {
            animation.InsertKeyFrame(part, Vector3::new(x, y, 1.0))?;
        }
        self.path
            .SetCenterPoint(Vector3::new(self.size.0 / 2.0, self.size.1, 0.0))?;
        self.path.StartAnimation(h!("Scale"), &animation)?;
        Ok(())
    }

    /// Swings from its hands, `angle` degrees each way.
    fn swing(&self, angle: f32, time: Duration) -> Result<()> {
        self.body
            .SetCenterPoint(Vector3::new(self.size.0 / 2.0, -self.arms(), 0.0))?;
        let animation = self.gfx.compositor.CreateScalarKeyFrameAnimation()?;
        animation.SetDuration(span(time))?;
        for (part, angle) in [(0.0, 0.0), (0.25, angle), (0.75, -angle), (1.0, 0.0)] {
            animation.InsertKeyFrame(part, angle)?;
        }
        animation.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
        self.body
            .StartAnimation(h!("RotationAngleInDegrees"), &animation)?;
        Ok(())
    }
}

impl Drop for Roamer {
    fn drop(&mut self) {
        // SAFETY: Its own windows, destroyed once; the timer goes with `hit`.
        unsafe {
            let _ = DestroyWindow(self.hit);
            let _ = DestroyWindow(self.window);
        }
    }
}

fn pointer() -> Result<POINT> {
    let mut point = POINT::default();
    // SAFETY: `point` is a valid output.
    unsafe { GetCursorPos(&mut point)? };
    Ok(point)
}

fn create_hit() -> Result<HWND> {
    static CLASS: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    let class = w!("MuelleMascotRoamer");
    // SAFETY: The class is registered once; the window is destroyed with its
    // mascot.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        CLASS.get_or_init(|| {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(hit_proc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            });
        });
        Ok(CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )?)
    }
}

unsafe extern "system" fn hit_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        // Never takes the focus from the app in front.
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            // SAFETY: A shared system cursor.
            if let Ok(hand) = unsafe { LoadCursorW(None, IDC_HAND) } {
                unsafe { SetCursor(Some(hand)) };
            }
            return LRESULT(1);
        }
        WM_TIMER if w.0 == FOLLOW => with(|roamer| {
            roamer.place_hit(roamer.now());
            Ok(())
        }),
        WM_TIMER => with(Roamer::tick),
        WM_LBUTTONDOWN => with(|roamer| roamer.press(pointer()?)),
        WM_MOUSEMOVE => with(|roamer| roamer.drag(pointer()?)),
        // The capture also ends by itself, say when the display is locked.
        WM_LBUTTONUP => {
            let mut mail = None;
            with(|roamer| {
                let hands_over = roamer.hands_over();
                roamer.release()?;
                mail = roamer.menu().filter(|_| hands_over);
                Ok(())
            });
            if let Some((spot, scale)) = mail {
                crate::app::roamer_mail(spot, scale);
            }
        }
        WM_CAPTURECHANGED => with(Roamer::release),
        WM_RBUTTONUP => {
            let spot = LIVE.with(|live| live.try_borrow().ok()?.as_ref()?.menu());
            if let Some((spot, scale)) = spot {
                crate::app::roamer_menu(spot, scale);
            }
        }
        // SAFETY: Default handling for our own window.
        _ => return unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
    LRESULT(0)
}

#[cfg(test)]
#[path = "roamer/tests.rs"]
mod tests;
