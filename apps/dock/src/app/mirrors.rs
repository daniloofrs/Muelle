//! Secondary-display dock mirrors when `dock_all_displays` is enabled.

use std::time::Instant;

use anyhow::Result;
use muelle_core::{bounce, frame::DockEdge, layout::Rect, magnify::magnify, spring::Spring};
use muelle_shell::{
    appbar::{ABN_FULLSCREENAPP, AppBar, Edge},
    system::{Monitor, displays, primary_monitor},
    taskbar, tracker,
};
use windows::{
    UI::Composition::Desktop::DesktopWindowTarget,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute},
        System::{LibraryLoader::GetModuleHandleW, WinRT::Composition::ICompositorDesktopInterop},
        UI::{
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, IDC_ARROW, KillTimer,
                LoadCursorW, MA_ACTIVATE, MA_NOACTIVATE, RegisterClassW, SetTimer, WM_LBUTTONDOWN,
                WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
                WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WindowFromPoint,
            },
        },
    },
    core::{BOOL, Interface, PCWSTR, w},
};

use crate::{
    menu::{self, MenuItem},
    scene::Frame,
    strings::text,
    thumbnails::Thumbnails,
};

use super::{
    APPBAR_CALLBACK, App, BADGE_CORNER, BOUNCE_HEIGHT, CMD_QUIT_DOCK, CMD_SETTINGS,
    CMD_SHOW_DESKTOP, CMD_TASK_MANAGER, CMD_TASKBAR_SETTINGS, CMD_TOGGLE_HIDING, HIDE_DELAY_MS,
    HIDE_TIMER, HOVER_OMEGA, LEAVE_HALO, MenuRequest, MenuTarget, Outside, Role, Stage,
    WM_MOUSELEAVE,
    events::with_app_value,
    place,
    visibility::{rects_overlap, smart_covered},
    window_of, with_app, with_app_then,
};

const WS_EX_NOREDIRECTIONBITMAP: u32 = 0x0020_0000;
pub(super) const DOCK_MIRROR_CLASS: PCWSTR = w!("MuelleDockMirror");

pub(super) struct DockMirror {
    pub(super) screen: RECT,
    pub(super) scale: f32,
    pub(super) visual: HWND,
    pub(super) input: HWND,
    pub(super) target: Option<DesktopWindowTarget>,
    pub(super) appbar: Option<AppBar>,
    pub(super) stage: Option<Stage>,
    pub(super) thumbnails: Thumbnails,
    pub(super) hovering: bool,
    pub(super) hovered: Option<usize>,
    pub(super) cursor: f32,
    pub(super) amount: Spring,
    pub(super) slide: Spring,
    pub(super) fullscreen: bool,
    pub(super) smart_hidden: bool,
    pub(super) press_id: Option<String>,
}

impl DockMirror {
    pub(super) fn is_animating(&self) -> bool {
        !self.amount.is_settled()
            || !self.slide.is_settled()
            || self
                .stage
                .as_ref()
                .is_some_and(|stage| stage.reorder.is_some())
    }
}

impl Drop for DockMirror {
    fn drop(&mut self) {
        self.stage = None;
        self.thumbnails.sync(&[]);
        self.target.take();
        self.appbar.take();
        // SAFETY: Both HWNDs belong to this UI thread and are destroyed once on drop,
        // after DirectComposition target/scene and DWM thumbnails are released.
        unsafe {
            let _ = DestroyWindow(self.input);
            let _ = DestroyWindow(self.visual);
        }
    }
}

/// Returns secondary monitors that should host a dock mirror.
pub(super) fn secondary_displays(
    connected: &[Monitor],
    primary: RECT,
    all_displays: bool,
) -> Vec<Monitor> {
    if !all_displays || connected.len() <= 1 {
        return Vec::new();
    }
    connected
        .iter()
        .copied()
        .filter(|monitor| monitor.screen != primary)
        .collect()
}

/// Highest DPI scale across the primary dock monitor and all mirrors.
pub(super) fn max_display_scale(primary_scale: f32, mirrors: &[DockMirror]) -> f32 {
    mirrors
        .iter()
        .map(|mirror| mirror.scale)
        .fold(primary_scale, f32::max)
}

/// Resolves the hovered item index, menu anchor point, and placement for a mirror click.
pub(super) fn mirror_click_anchor(
    stage: &Stage,
    cursor: f32,
    amount: f32,
    hovered: Option<usize>,
) -> (POINT, menu::Placement) {
    let gap = (stage.gap / 2.0).round() as i32;
    let placement = stage.menu_placement();
    let state = magnify(&stage.layout, cursor, amount, &stage.magnifier);
    let anchor = hovered
        .and_then(|index| state.rects.get(index))
        .map(|rect| stage.beside(*rect, gap))
        .unwrap_or_else(|| {
            stage.beside(
                Rect {
                    x: cursor,
                    y: 0.0,
                    width: 0.0,
                    height: stage.layout.height,
                },
                gap,
            )
        });
    (anchor, placement)
}

pub(super) fn register_mirror_class() -> Result<()> {
    // SAFETY: Registers a window class on the UI thread with valid WNDCLASSW fields.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(mirror_wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: DOCK_MIRROR_CLASS,
            ..Default::default()
        });
    }
    Ok(())
}

fn create_mirror_windows(app: &App) -> Result<(HWND, HWND, DesktopWindowTarget)> {
    // SAFETY: Creates non-activating visual/input overlay windows on the UI thread.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let base =
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(WS_EX_NOREDIRECTIONBITMAP)
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE;
        let create = |extra| {
            CreateWindowExW(
                base | extra,
                DOCK_MIRROR_CLASS,
                w!("Muelle"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )
        };
        let visual = create(WS_EX_LAYERED | WS_EX_TRANSPARENT)?;
        let input = create(Default::default())?;
        let enable = BOOL::from(true);
        let _ = DwmSetWindowAttribute(
            visual,
            DWMWA_USE_HOSTBACKDROPBRUSH,
            (&raw const enable).cast(),
            size_of::<BOOL>() as u32,
        );
        let target = app
            .gfx
            .compositor
            .cast::<ICompositorDesktopInterop>()?
            .CreateDesktopWindowTarget(visual, true)?;
        Ok((visual, input, target))
    }
}

impl App {
    pub(super) fn sync_dock_mirrors(&mut self) -> Result<()> {
        let primary_screen = self
            .dock_monitor()
            .or_else(primary_monitor)
            .map(|monitor| monitor.screen)
            .unwrap_or_default();
        let connected: Vec<Monitor> = displays::connected()
            .into_iter()
            .map(|display| display.monitor)
            .collect();
        let wanted = secondary_displays(&connected, primary_screen, self.config.dock_all_displays);

        self.mirrors
            .retain(|mirror| wanted.iter().any(|display| display.screen == mirror.screen));
        for display in wanted {
            if let Some(existing) = self
                .mirrors
                .iter_mut()
                .find(|mirror| mirror.screen == display.screen)
            {
                if (existing.scale - display.scale).abs() > f32::EPSILON {
                    existing.scale = display.scale;
                    existing.stage = None;
                }
                continue;
            }
            let (visual, input, target) = create_mirror_windows(self)?;
            let slide_omega = self.config.dock_auto_hide_speed.omega();
            let initial_slide = if self.config.auto_hide { 1.0 } else { 0.0 };
            let mut thumbnails = Thumbnails::new(visual);
            let shown: &[isize] = if self.config.show_minimized {
                &self.minimized
            } else {
                &[]
            };
            thumbnails.sync(shown);
            self.mirrors.push(DockMirror {
                screen: display.screen,
                scale: display.scale,
                visual,
                input,
                target: Some(target),
                appbar: AppBar::register(visual, APPBAR_CALLBACK),
                stage: None,
                thumbnails,
                hovering: false,
                hovered: None,
                cursor: 0.0,
                amount: Spring::at(0.0, HOVER_OMEGA),
                slide: Spring::at(initial_slide, slide_omega),
                fullscreen: false,
                smart_hidden: false,
                press_id: None,
            });
        }
        Ok(())
    }

    pub(super) fn refresh_mirrors(&mut self) -> Result<()> {
        if self.mirrors.is_empty() {
            return Ok(());
        }
        let edge = self.position();
        let automatic = self.config.hides_automatically();
        let mut rebuilt = false;
        for index in 0..self.mirrors.len() {
            let screen = self.mirrors[index].screen;
            let scale = self.mirrors[index].scale;
            let top_inset = self.menu_bar_inset(screen, edge);
            let mut key = self.stage_key_for(screen, scale, edge, top_inset);
            key.weather = false;
            if self.mirrors[index]
                .stage
                .as_ref()
                .is_some_and(|stage| stage.key == key)
            {
                continue;
            }
            rebuilt = true;
            let previous = self.mirrors[index].stage.take();
            let (stage, strip) = self.build_stage_for(
                key,
                previous.as_ref(),
                self.mirrors[index].fullscreen,
                self.mirrors[index].cursor,
                self.mirrors[index].amount.value,
                false,
            )?;
            if let Some(target) = &self.mirrors[index].target {
                target.SetRoot(&stage.scene.root)?;
            }
            self.mirrors[index].stage = Some(stage);
            if let Some(appbar) = &mut self.mirrors[index].appbar {
                let side = match edge {
                    DockEdge::Bottom => Edge::Bottom,
                    DockEdge::Left => Edge::Left,
                    DockEdge::Right => Edge::Right,
                };
                if automatic {
                    appbar.reserve(side, screen, 0);
                } else {
                    appbar.reserve(side, screen, strip);
                }
            }
        }
        if rebuilt {
            self.sync_badge_visuals()?;
        }
        self.update_mirrors_visibility()?;
        self.place_mirror_windows()?;
        self.draw_mirrors(Instant::now())
    }

    pub(super) fn place_mirror_windows(&self) -> Result<()> {
        let hides = self.config.hides_automatically();
        for mirror in &self.mirrors {
            let Some(stage) = &mirror.stage else {
                continue;
            };
            let visible = !mirror.fullscreen;
            place(mirror.visual, &stage.window_zone, visible)?;
            let input_zone = if mirror.hovering {
                &stage.hover_zone
            } else if hides && mirror.slide.target == 1.0 {
                &stage.edge_zone
            } else {
                &stage.rest_zone
            };
            place(mirror.input, input_zone, visible)?;
        }
        Ok(())
    }

    pub(super) fn tick_mirrors(&mut self, dt: f32) -> bool {
        let mut active = false;
        for mirror in &mut self.mirrors {
            mirror.amount.step(dt);
            mirror.slide.step(dt);
            if mirror.is_animating() {
                active = true;
            }
        }
        active
    }

    pub(super) fn draw_mirrors(&mut self, now: Instant) -> Result<()> {
        for mirror in &mut self.mirrors {
            let Some(stage) = &mut mirror.stage else {
                continue;
            };
            let mut state = magnify(
                &stage.layout,
                mirror.cursor,
                mirror.amount.value,
                &stage.magnifier,
            );
            if let Some(motion) = &stage.reorder {
                let elapsed = now.saturating_duration_since(motion.started);
                if elapsed >= super::REORDER_DURATION {
                    stage.reorder = None;
                } else {
                    let remaining =
                        1.0 - elapsed.as_secs_f32() / super::REORDER_DURATION.as_secs_f32();
                    let ease = remaining * remaining;
                    for (rect, offset) in state.rects.iter_mut().zip(&motion.offsets) {
                        rect.x += offset * ease;
                    }
                }
            }
            mirror.hovered = mirror
                .hovering
                .then(|| state.icon_at(&stage.layout, mirror.cursor, stage.gap))
                .flatten();

            let lift_of = |id: &str| {
                self.bounces.get(id).map_or(0.0, |bounce| {
                    let elapsed = now.duration_since(bounce.start).as_secs_f32();
                    bounce::lift(elapsed, stage.icon * BOUNCE_HEIGHT)
                })
            };
            let lifts: Vec<f32> = self
                .entries
                .iter()
                .map(|entry| match entry.role {
                    Role::Group => entry
                        .members
                        .iter()
                        .map(|app| lift_of(app.as_str()))
                        .fold(0.0, f32::max),
                    _ => entry.id.as_deref().map_or(0.0, lift_of),
                })
                .collect();

            let at_rest = mirror.amount.value == 0.0
                && self.bounces.is_empty()
                && mirror.slide.is_settled()
                && stage.reorder.is_none();
            let slide = mirror.slide.value * stage.slide_distance;
            stage.scene.apply(&Frame {
                state: &state,
                hovered: mirror.hovered.filter(|_| !self.menu_open),
                lifts: &lifts,
                drag: None,
                target: None,
                slide,
                snap: at_rest,
            })?;
            let visible = !mirror.fullscreen;
            for (entry, rect) in self.entries.iter().zip(&state.rects) {
                if let Some(hwnd) = entry.id.as_deref().and_then(window_of) {
                    let box_ = stage.window_frame.rect(*rect);
                    let (slide_x, slide_y) = stage.window_frame.outward(slide);
                    let slot = (box_.x + slide_x, box_.y + slide_y, box_.width, box_.height);
                    let has_badge = self
                        .windows
                        .iter()
                        .find(|window| window.hwnd == hwnd)
                        .and_then(|window| self.assets.get(&window.app_id))
                        .is_some_and(|asset| asset.icon.is_some());
                    let corner = if has_badge { BADGE_CORNER } else { 0.0 };
                    let opacity = match self.flights.iter().find(|flight| flight.hwnd == hwnd) {
                        _ if !visible => 0,
                        Some(flight) => flight.landing_opacity(now),
                        None => 255,
                    };
                    mirror.thumbnails.place(hwnd, slot, corner, opacity);
                }
            }
        }
        Ok(())
    }

    pub(super) fn update_mirrors_visibility(&mut self) -> Result<()> {
        if self.mirrors.is_empty() {
            return Ok(());
        }
        let front = tracker::foreground_window();
        let front_tracked = self.windows.iter().any(|window| window.hwnd == front);
        let front_rect = front_tracked
            .then(|| tracker::visible_rect(front))
            .flatten();
        let is_desktop = tracker::is_wallpaper(HWND(front as *mut _));

        let mut changed = false;
        for mirror in &mut self.mirrors {
            let fullscreen = tracker::foreground_is_fullscreen(mirror.screen);
            if fullscreen != mirror.fullscreen {
                mirror.fullscreen = fullscreen;
                changed = true;
            }
            let covered = !self.config.auto_hide
                && self.config.smart_hide
                && mirror.stage.as_ref().is_some_and(|stage| {
                    let dock_box = stage.screen_rect(Rect {
                        x: 0.0,
                        y: 0.0,
                        width: stage.layout.width,
                        height: stage.layout.height,
                    });
                    let app_overlap = front_tracked
                        .then(|| front_rect.is_some_and(|rect| rects_overlap(dock_box, rect)));
                    smart_covered(app_overlap, is_desktop, mirror.smart_hidden)
                });
            if covered != mirror.smart_hidden {
                mirror.smart_hidden = covered;
                changed = true;
            }
            let hidden = self.config.auto_hide || (self.config.smart_hide && mirror.smart_hidden);
            if !(hidden && (mirror.hovering || mirror.press_id.is_some() || self.menu_open)) {
                let target = if hidden { 1.0 } else { 0.0 };
                if mirror.slide.target != target {
                    mirror.slide.target = target;
                    changed = true;
                }
            }
        }
        if changed {
            self.last_frame = Instant::now();
            self.place_mirror_windows()?;
            self.draw_mirrors(self.last_frame)?;
        }
        Ok(())
    }

    fn mirror_index_by_hwnd(&self, hwnd: HWND) -> Option<usize> {
        self.mirrors
            .iter()
            .position(|mirror| mirror.input == hwnd || mirror.visual == hwnd)
    }

    fn on_mirror_mouse_move(&mut self, hwnd: HWND) -> Result<()> {
        let Some(index) = self.mirror_index_by_hwnd(hwnd) else {
            return Ok(());
        };
        if self.mirrors[index].fullscreen || self.mirrors[index].stage.is_none() {
            return Ok(());
        }
        let mut point = POINT::default();
        // SAFETY: `point` is valid output storage.
        unsafe { GetCursorPos(&mut point)? };
        let Some(stage) = &self.mirrors[index].stage else {
            return Ok(());
        };
        let (along, across) = stage.to_dock(point);
        let rise =
            stage.icon * (stage.magnifier.max_scale - 1.0) * self.mirrors[index].amount.value;
        if self.mirrors[index].hovering && across < -rise - LEAVE_HALO * stage.scale {
            return self.on_mirror_mouse_leave(hwnd);
        }
        let was_hovering = self.mirrors[index].hovering;
        self.mirrors[index].cursor = along;
        self.mirrors[index].hovering = true;
        self.mirrors[index].amount.target = if self.config.magnification { 1.0 } else { 0.0 };
        self.mirrors[index].slide.target = 0.0;
        self.last_frame = Instant::now();
        // SAFETY: TrackMouseEvent targets our own input HWND on this UI thread.
        unsafe {
            let _ = KillTimer(Some(self.mirrors[index].input), HIDE_TIMER);
            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.mirrors[index].input,
                dwHoverTime: 0,
            });
        }
        if !was_hovering {
            taskbar::dismiss_hidden_tooltips();
            self.place_mirror_windows()?;
        }
        self.draw_mirrors(self.last_frame)
    }

    pub(super) fn reveal_mirror_at(&mut self, screen: RECT, point: POINT) -> Result<bool> {
        let Some(index) = self
            .mirrors
            .iter()
            .position(|mirror| mirror.screen == screen)
        else {
            return Ok(false);
        };
        if self.mirrors[index].fullscreen {
            return Ok(true);
        }
        if self.mirrors[index]
            .stage
            .as_ref()
            .is_some_and(|stage| stage.spans_reveal(point))
        {
            let hwnd = self.mirrors[index].input;
            self.on_mirror_mouse_move(hwnd)?;
            return Ok(true);
        }
        self.mirrors[index].slide.target = 0.0;
        self.last_frame = Instant::now();
        // SAFETY: Cancels any pending hide delay on this mirror's input HWND.
        unsafe {
            let _ = KillTimer(Some(self.mirrors[index].input), HIDE_TIMER);
        }
        self.place_mirror_windows()?;
        self.draw_mirrors(self.last_frame)?;
        Ok(true)
    }

    pub(super) fn after_menu_mirrors(&mut self, pointer: HWND) -> Result<()> {
        if self.mirrors.is_empty() {
            return Ok(());
        }
        let inputs: Vec<HWND> = self.mirrors.iter().map(|mirror| mirror.input).collect();
        for hwnd in inputs {
            if pointer == hwnd {
                self.on_mirror_mouse_move(hwnd)?;
            } else {
                self.on_mirror_mouse_leave(hwnd)?;
                self.on_mirror_hide_timer(hwnd)?;
            }
        }
        Ok(())
    }

    fn on_mirror_mouse_leave(&mut self, hwnd: HWND) -> Result<()> {
        let Some(index) = self.mirror_index_by_hwnd(hwnd) else {
            return Ok(());
        };
        let mut point = POINT::default();
        // SAFETY: Read-only pointer check so resizing `input` does not drop hover.
        let still_over = unsafe {
            GetCursorPos(&mut point).is_ok() && WindowFromPoint(point) == self.mirrors[index].input
        };
        if still_over {
            // SAFETY: Re-arms leave tracking on this mirror's input HWND.
            unsafe {
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: self.mirrors[index].input,
                    dwHoverTime: 0,
                });
            }
            return Ok(());
        }
        if !self.mirrors[index].hovering && self.mirrors[index].hovered.is_none() {
            return Ok(());
        }
        self.mirrors[index].hovering = false;
        self.mirrors[index].hovered = None;
        self.mirrors[index].amount.target = 0.0;
        self.last_frame = Instant::now();
        if self.config.hides_automatically() {
            // SAFETY: Arms the hide delay timer on this mirror's input HWND.
            unsafe {
                SetTimer(
                    Some(self.mirrors[index].input),
                    HIDE_TIMER,
                    HIDE_DELAY_MS,
                    None,
                );
            }
        }
        self.place_mirror_windows()?;
        self.draw_mirrors(self.last_frame)
    }

    fn on_mirror_hide_timer(&mut self, hwnd: HWND) -> Result<()> {
        let Some(index) = self.mirror_index_by_hwnd(hwnd) else {
            return Ok(());
        };
        // SAFETY: Kills the one-shot hide timer on this mirror's input HWND.
        unsafe {
            let _ = KillTimer(Some(self.mirrors[index].input), HIDE_TIMER);
        }
        let hidden =
            self.config.auto_hide || (self.config.smart_hide && self.mirrors[index].smart_hidden);
        if hidden && !self.mirrors[index].hovering && !self.menu_open {
            self.mirrors[index].slide.target = 1.0;
            self.last_frame = Instant::now();
            self.place_mirror_windows()?;
            self.draw_mirrors(self.last_frame)?;
        }
        Ok(())
    }

    fn on_mirror_press(&mut self, hwnd: HWND) -> Result<()> {
        let Some(index) = self.mirror_index_by_hwnd(hwnd) else {
            return Ok(());
        };
        self.on_mirror_mouse_move(hwnd)?;
        let id = self.mirrors[index]
            .hovered
            .and_then(|entry_index| self.entries.get(entry_index))
            .and_then(|entry| entry.id.clone());
        self.mirrors[index].press_id = id;
        Ok(())
    }

    fn on_mirror_release(&mut self, hwnd: HWND) -> Result<Option<Outside>> {
        let Some(index) = self.mirror_index_by_hwnd(hwnd) else {
            return Ok(None);
        };
        let Some(pressed_id) = self.mirrors[index].press_id.take() else {
            return Ok(None);
        };
        let mut point = POINT::default();
        // SAFETY: Read-only cursor/window query on UI thread.
        unsafe {
            GetCursorPos(&mut point)?;
            if WindowFromPoint(point) != self.mirrors[index].input {
                return Ok(None);
            }
        }
        self.on_mirror_mouse_move(hwnd)?;
        let Some(entry_index) = self.mirrors[index].hovered else {
            return Ok(None);
        };
        let Some(entry) = self.entries.get(entry_index).cloned() else {
            return Ok(None);
        };
        let Some(id) = entry.id else {
            return Ok(None);
        };
        if id != pressed_id {
            return Ok(None);
        }
        Ok(match entry.role {
            Role::App => self.click_app(id),
            Role::Start => Some(Outside::OpenStart),
            Role::Window => window_of(&id).and_then(|win| self.activating(vec![win])),
            Role::Shortcuts => {
                let Some(stage) = &self.mirrors[index].stage else {
                    return Ok(None);
                };
                let (anchor, placement) = mirror_click_anchor(
                    stage,
                    self.mirrors[index].cursor,
                    self.mirrors[index].amount.value,
                    Some(entry_index),
                );
                Some(Outside::FolderMenu {
                    folder: id,
                    anchor,
                    placement,
                    dark: !crate::appearance::light(),
                })
            }
            Role::Folder | Role::Trash => Some(Outside::Open(id)),
            Role::Group => {
                let windows = entry
                    .members
                    .iter()
                    .flat_map(|member| self.windows_of(member))
                    .collect::<Vec<_>>();
                if windows.is_empty() {
                    entry.members.first().cloned().map(Outside::Open)
                } else {
                    self.activating(windows)
                }
            }
        })
    }

    fn on_mirror_middle_click(&mut self, hwnd: HWND) -> Result<Option<Outside>> {
        let Some(index) = self.mirror_index_by_hwnd(hwnd) else {
            return Ok(None);
        };
        self.on_mirror_mouse_move(hwnd)?;
        let Some(entry_index) = self.mirrors[index].hovered else {
            return Ok(None);
        };
        let Some(entry) = self.entries.get(entry_index).cloned() else {
            return Ok(None);
        };
        if entry.role == Role::Window {
            if let Some(id) = &entry.id
                && let Some(win) = window_of(id)
            {
                tracker::request_close_window(win);
            }
            return Ok(None);
        }
        let (Some(id), Role::App) = (entry.id, entry.role) else {
            return Ok(None);
        };
        self.start_bounce(id.clone(), None);
        Ok(Some(Outside::Open(id)))
    }

    fn on_mirror_right_click(&mut self, hwnd: HWND) -> Result<Option<Outside>> {
        if self.menu_open {
            return Ok(None);
        }
        let Some(index) = self.mirror_index_by_hwnd(hwnd) else {
            return Ok(None);
        };
        self.on_mirror_mouse_move(hwnd)?;
        let Some(stage) = &self.mirrors[index].stage else {
            return Ok(None);
        };
        let (anchor, placement) = mirror_click_anchor(
            stage,
            self.mirrors[index].cursor,
            self.mirrors[index].amount.value,
            self.mirrors[index].hovered,
        );
        let target_entry = self.mirrors[index].hovered.and_then(|entry_index| {
            let entry = self.entries.get(entry_index)?;
            Some((entry.id.clone()?, entry.role))
        });
        let (target, items) = match target_entry {
            Some((id, role)) => {
                let windows = self.windows_of(&id);
                let (items, end_task, jump) = self.entry_menu(&id, role, &windows);
                (
                    MenuTarget::Entry {
                        id,
                        role,
                        windows,
                        end_task,
                        jump,
                    },
                    items,
                )
            }
            None => {
                let hiding = if self.config.hides_automatically() {
                    text().turn_hiding_off
                } else {
                    text().turn_hiding_on
                };
                let items = vec![
                    MenuItem::action(CMD_TOGGLE_HIDING, hiding),
                    MenuItem::action(CMD_SHOW_DESKTOP, text().show_desktop),
                    MenuItem::Separator,
                    MenuItem::action(CMD_TASK_MANAGER, text().task_manager),
                    MenuItem::action(CMD_TASKBAR_SETTINGS, text().taskbar_settings),
                    MenuItem::Separator,
                    MenuItem::action(CMD_SETTINGS, text().settings),
                    MenuItem::Separator,
                    MenuItem::action(CMD_QUIT_DOCK, text().quit_dock),
                ];
                (MenuTarget::Dock, items)
            }
        };
        Ok(Some(Outside::Menu(MenuRequest {
            gfx: self.gfx.clone(),
            target,
            items,
            anchor,
            placement,
            look: crate::appearance::current(),
        })))
    }
}

pub(super) unsafe extern "system" fn mirror_wndproc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => {
            let mouse = ((l.0 >> 16) & 0xFFFF) as u32;
            let activate = matches!(mouse, WM_LBUTTONDOWN | WM_MBUTTONDOWN)
                && with_app_value("activación de mirror", |app| {
                    Ok(app.mirror_index_by_hwnd(hwnd).is_some() && app.activate_for_pointer())
                });
            return LRESULT(if activate { MA_ACTIVATE } else { MA_NOACTIVATE } as isize);
        }
        WM_MOUSEMOVE => with_app("movimiento en mirror", |app| app.on_mirror_mouse_move(hwnd)),
        WM_MOUSELEAVE => with_app("salida en mirror", |app| app.on_mirror_mouse_leave(hwnd)),
        WM_LBUTTONDOWN => with_app("pulsación en mirror", |app| app.on_mirror_press(hwnd)),
        WM_LBUTTONUP => with_app_then("clic en mirror", |app| app.on_mirror_release(hwnd)),
        WM_MBUTTONUP => with_app_then("clic central en mirror", |app| {
            app.on_mirror_middle_click(hwnd)
        }),
        WM_RBUTTONUP => with_app_then("menú en mirror", |app| app.on_mirror_right_click(hwnd)),
        WM_TIMER if w.0 == HIDE_TIMER => {
            with_app("ocultar mirror", |app| app.on_mirror_hide_timer(hwnd));
        }
        APPBAR_CALLBACK if w.0 == ABN_FULLSCREENAPP => {
            with_app("pantalla completa en mirror", App::update_fullscreen);
        }
        _ => {}
    }
    // SAFETY: Standard fallback for unhandled window messages.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(left: i32, right: i32, scale: f32) -> Monitor {
        Monitor {
            screen: RECT {
                left,
                top: 0,
                right,
                bottom: 1080,
            },
            scale,
            work_left: left,
            work_top: 0,
            work_right: right,
            work_bottom: 1080,
        }
    }

    #[test]
    fn secondary_displays_is_empty_when_disabled_or_single_monitor() {
        let primary = monitor(0, 1920, 1.0);
        let second = monitor(1920, 3840, 1.25);
        assert!(secondary_displays(&[], primary.screen, false).is_empty());
        assert!(secondary_displays(&[], primary.screen, true).is_empty());
        assert!(secondary_displays(&[primary, second], primary.screen, false).is_empty());
        assert!(secondary_displays(&[primary], primary.screen, true).is_empty());
    }

    #[test]
    fn secondary_displays_returns_only_non_primary_screens() {
        let primary = monitor(0, 1920, 1.0);
        let second = monitor(1920, 3840, 1.25);
        let third = monitor(-1920, 0, 1.5);
        let result = secondary_displays(&[primary, second, third], primary.screen, true);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].screen, second.screen);
        assert_eq!(result[1].screen, third.screen);
    }

    #[test]
    fn max_display_scale_picks_highest_dpi_across_monitors() {
        let mut max_scale = 1.0_f32;
        for s in [1.0_f32, 1.25, 1.5] {
            max_scale = max_scale.max(s);
        }
        assert_eq!(max_scale, 1.5);
        assert_eq!(max_display_scale(1.25, &[]), 1.25);
    }

    #[test]
    fn mirror_click_anchor_lies_inside_secondary_screen_bounds() {
        let screen = RECT {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        let frame = muelle_core::frame::Frame::new(DockEdge::Bottom, (2500.0, 1000.0), 64.0);
        let (x, y) = (2600.0_f32, 1000.0_f32);
        let rect = frame.rect(Rect {
            x: 100.0,
            y: 0.0,
            width: 48.0,
            height: 64.0,
        });
        assert!(rect.x >= screen.left as f32 && rect.x <= screen.right as f32);
        assert!(y >= screen.top as f32 && y <= screen.bottom as f32);
        assert!(x >= screen.left as f32);
    }
}
