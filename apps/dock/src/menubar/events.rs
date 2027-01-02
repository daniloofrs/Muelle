//! System notifications (registry, audio, Bluetooth, tray, network, media,
//! performance monitor), clicks, and the look they produce.

use anyhow::Result;
use muelle_config::Language;
use muelle_shell::{
    app_badges::{ToastSummary, has_unread_toasts},
    launcher,
    status::{self, AudioWatch, Network, Volume},
    system,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, POINT, RECT, SYSTEMTIME},
    System::SystemInformation::GetLocalTime,
    UI::{
        Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
        WindowsAndMessaging::{KillTimer, SetTimer},
    },
};

use crate::{
    appearance, bluetooth,
    gfx::Gfx,
    mascot,
    media::{self, Control as MediaControl, Track},
    strings,
    usage::{ActiveProviders, Monitor as UsageMonitor, Snapshot},
};

use super::{
    Action, BATTERY_EVERY_MS, BATTERY_TIMER, BLUETOOTH_DEVICES_CHANGED, CLOCK_TIMER, HEIGHT,
    INPUT_EVERY_MS, INPUT_TIMER, Island, IslandAction, IslandSection, Look, MONITOR_EVERY_MS,
    MONITOR_FIRST_MS, MONITOR_TIMER, MenuBar, NETWORK_TIMER, OFFLINE_GRACE, SECONDS_TIMER, Status,
    TRACK_GAP, TRACK_GAP_TIMER, accessory_readings,
    controls::same_volume_indicator,
    island::{available_panel, toggle_panel, usage_moment},
    status_tip,
};

impl MenuBar {
    /// Privacy activity or the user's taskbar preferences changed.
    pub fn registry_changed(&mut self, gfx: &Gfx) -> Result<()> {
        if let Some(watch) = &mut self.privacy_watch {
            watch.arm();
        }
        if let Some(watch) = &mut self.settings_watch {
            watch.arm();
        }
        if let Some(watch) = &mut self.search_watch {
            watch.arm();
        }
        // Only reread registry-backed indicators. This event must not trigger
        // network/audio queries, provider scans or accessory discovery.
        self.status.buttons = status::taskbar_buttons();
        self.status.battery_percentage = status::battery_percentage_enabled();
        self.status.privacy = status::privacy();
        self.status.clock_seconds = status::clock_seconds_enabled();
        self.schedule_next_second();
        let Some(mut look) = self.look.clone() else {
            return self.refresh(gfx);
        };
        look.status = self.status;
        self.apply_look(gfx, look)
    }

    pub fn tick(&mut self, gfx: &Gfx) -> Result<()> {
        if let Some(watch) = &mut self.airplane_watch {
            watch.arm();
        }
        self.update_status();
        self.watch_network();
        let audio_changed = self
            .audio
            .as_ref()
            .is_some_and(AudioWatch::take_default_changed);
        let retry_due = Instant::now() >= self.accessory_retry_at
            && self.accessories.as_ref().is_none_or(|monitor| {
                monitor.snapshot().state == muelle_shell::accessories::State::Unavailable
            });
        if self.accessories_enabled
            && audio_changed
            && let Some(monitor) = &self.accessories
        {
            monitor.audio_changed();
        }
        if self.accessories_enabled && retry_due {
            self.restart_accessories(gfx)?;
        }
        self.schedule_next_minute();
        self.refresh(gfx)
    }

    /// Ordinary audio notifications do not requery network, registry, providers
    /// or clock. Route changes rebind the optional peak meter and notify the
    /// accessory worker, preserving USB readings and discovery rate limits.
    /// Current endpoint volume reading shown on the bar.
    pub fn current_volume(&self) -> Option<Volume> {
        self.status.volume
    }

    /// Whether an open popover already displays live volume controls.
    pub fn shows_volume_controls(&self) -> bool {
        matches!(
            self.panel,
            Some(Island::Volume | Island::ControlCenter | Island::Music)
        )
    }

    pub fn audio_changed(&mut self, gfx: &Gfx) -> Result<()> {
        let volume = self.audio.as_mut().and_then(AudioWatch::volume);
        let route_changed = self
            .audio
            .as_ref()
            .is_some_and(AudioWatch::take_default_changed);
        if route_changed && let Some(meter) = &self.music_meter {
            meter.rebind();
        }
        if route_changed
            && self.accessories_enabled
            && let Some(monitor) = &self.accessories
        {
            monitor.audio_changed();
        }
        if route_changed && self.panel == Some(Island::Volume) {
            self.audio_outputs =
                muelle_shell::audio_devices::devices(muelle_shell::audio_devices::Flow::Output);
            self.audio_sessions = muelle_shell::audio_sessions::active_sessions();
            self.request_app_sessions_refresh();
        }
        self.apply_volume_reading(gfx, volume)
    }

    /// Applies a hardware volume key press (`Up`/`Down`/`Mute`), updates the
    /// menu bar indicator, and returns the resulting [`Volume`] for the OSD.
    pub fn handle_volume_key(
        &mut self,
        gfx: &Gfx,
        key: muelle_shell::volume_keys::VolumeKey,
    ) -> Result<Option<Volume>> {
        let Some(audio) = &mut self.audio else {
            return Ok(None);
        };
        let Some(current) = audio.volume().or(self.status.volume) else {
            return Ok(None);
        };
        let (next_percent, next_muted) =
            muelle_shell::volume_keys::step_volume(current.percent, current.muted, key, 2);
        if next_percent != current.percent {
            audio.set_percent(next_percent)?;
        }
        if next_muted != current.muted {
            audio.set_muted(next_muted)?;
        }
        let updated = audio.volume().or(Some(Volume {
            muted: next_muted,
            level: if next_muted || next_percent == 0 {
                0
            } else if next_percent <= 33 {
                1
            } else if next_percent <= 66 {
                2
            } else {
                3
            },
            percent: next_percent,
        }));
        self.apply_volume_reading(gfx, updated)?;
        Ok(updated)
    }

    pub fn app_sessions_loaded(&mut self, gfx: &Gfx) -> Result<()> {
        let Some(sessions) = self.app_volume_worker.take_ready() else {
            return Ok(());
        };
        if self.panel != Some(Island::Volume) || self.app_volume_drag.is_some() {
            return Ok(());
        }
        self.app_sessions = sessions;
        if self.app_sessions.is_empty() {
            self.volume_mixer_expanded = false;
        }
        self.refresh(gfx)
    }

    pub(super) fn apply_volume_reading(&mut self, gfx: &Gfx, volume: Option<Volume>) -> Result<()> {
        self.status.volume = volume;
        if let Some(volume) = volume {
            self.retell_status_tip(status_tip::Tip::Volume, || format!("{}%", volume.percent));
        }
        // Control Center shows the numeric percentage, so it redraws with each change.
        if self.panel != Some(Island::ControlCenter)
            && let Some(look) = &self.look
            && same_volume_indicator(look.status.volume, volume)
        {
            if let Some(volume) = volume
                && let Some(controls) = &mut self.volume_controls
            {
                controls.paint(gfx, self.volume_target.unwrap_or(volume.percent))?;
            }
            if let Some(look) = &mut self.look {
                look.status.volume = volume;
            }
            // Zero/nonzero can change within the same speaker-glyph step.
            // Copies must not keep the meter alive with an older precise level.
            for mirror in &mut self.mirrors {
                mirror.status.volume = volume;
                if let Some(look) = &mut mirror.look {
                    look.status.volume = volume;
                }
            }
            self.sync_music_meter();
            return Ok(());
        }
        // Availability, mute and speaker-glyph changes affect layout, but do
        // not justify a new provider/process or system-status scan either.
        let Some(mut look) = self.look.clone() else {
            return self.refresh(gfx);
        };
        look.status.volume = volume;
        self.apply_look(gfx, look)
    }

    pub fn bluetooth_changed(&mut self, gfx: &Gfx) -> Result<()> {
        let on = self
            .bluetooth
            .as_ref()
            .is_some_and(bluetooth::Monitor::is_on);
        self.status.bluetooth_on = on;
        if self.panel == Some(Island::Bluetooth) {
            if on {
                bluetooth::query_paired_async(
                    self.hwnd.0 as isize,
                    BLUETOOTH_DEVICES_CHANGED,
                    self.bluetooth_devices_shared.clone(),
                );
            } else {
                self.bluetooth_devices.clear();
            }
        }
        let Some(mut look) = self.look.clone() else {
            return self.refresh(gfx);
        };
        if look.status.bluetooth_on == on && self.panel != Some(Island::Bluetooth) {
            return Ok(());
        }
        look.status.bluetooth_on = on;
        look.bluetooth_devices = if self.panel == Some(Island::Bluetooth) {
            self.bluetooth_devices.clone()
        } else {
            Vec::new()
        };
        self.apply_look(gfx, look)
    }

    pub fn bluetooth_devices_changed(&mut self, gfx: &Gfx) -> Result<()> {
        if let Ok(guard) = self.bluetooth_devices_shared.lock() {
            self.bluetooth_devices = guard.clone();
        }
        if self.panel == Some(Island::Bluetooth) {
            return self.refresh(gfx);
        }
        Ok(())
    }

    pub(super) fn update_status(&mut self) {
        self.status = Status {
            bluetooth_on: self
                .bluetooth
                .as_ref()
                .is_some_and(bluetooth::Monitor::is_on),
            network: status::network(),
            volume: self.audio.as_mut().and_then(AudioWatch::volume),
            buttons: status::taskbar_buttons(),
            privacy: status::privacy(),
            battery_percentage: status::battery_percentage_enabled(),
            clock_seconds: status::clock_seconds_enabled(),
        };
    }

    /// One wake-up per minute, aligned to the minute, instead of polling.
    pub(super) fn schedule_next_minute(&self) {
        // SAFETY: Read-only query, then a timer on our own window (setting an
        // existing timer id replaces it).
        unsafe {
            let now: SYSTEMTIME = GetLocalTime();
            let elapsed = u32::from(now.wSecond) * 1000 + u32::from(now.wMilliseconds);
            SetTimer(
                Some(self.hwnd),
                CLOCK_TIMER,
                60_000 - elapsed.min(59_900) + 50,
                None,
            );
        }
        self.schedule_next_second();
    }

    /// While the clock shows seconds, one wake-up per second, aligned to the
    /// second. It only redraws the clock: the minute tick reads the rest.
    pub(super) fn schedule_next_second(&self) {
        // SAFETY: Read-only query, then a timer on our own window (setting an
        // existing timer id replaces it; killing a missing one is harmless).
        unsafe {
            if self.status.clock_seconds {
                let now: SYSTEMTIME = GetLocalTime();
                SetTimer(
                    Some(self.hwnd),
                    SECONDS_TIMER,
                    1_000 - u32::from(now.wMilliseconds).min(990) + 10,
                    None,
                );
            } else {
                let _ = KillTimer(Some(self.hwnd), SECONDS_TIMER);
            }
        }
    }

    /// Redraws the clock with the new second.
    pub fn seconds_tick(&mut self, gfx: &Gfx) -> Result<()> {
        self.schedule_next_second();
        if !self.status.clock_seconds {
            return Ok(());
        }
        let Some(mut look) = self.look.clone() else {
            return self.refresh(gfx);
        };
        look.clock = super::clock::text(look.widgets.clock_format, true);
        self.apply_look(gfx, look)
    }

    pub fn tray_changed(&mut self, gfx: &Gfx, registry: bool) -> Result<()> {
        if registry {
            if let Some(watch) = &mut self.tray_registry {
                watch.arm();
            }
            if let Some(tray) = &self.tray {
                tray.refresh();
            }
            return Ok(());
        }
        if let Some(mut look) = self.look.clone() {
            let snapshot = self.tray_snapshot();
            if let Some(tip) = &mut self.status_tip
                && let Some(status_tip::Tip::Tray(id)) = tip.showing()
            {
                let previous = look.tray.icons().iter().find(|icon| icon.id == id);
                if let Some(icon) = snapshot.icons().iter().find(|icon| icon.id == id) {
                    if previous.is_none_or(|old| old.name != icon.name) {
                        tip.retell(self.bounds.bottom - self.bounds.top, icon.name.clone());
                    }
                } else {
                    tip.cover_rect(None, String::new);
                }
            }
            look.tray = snapshot;
            self.apply_look(gfx, look)?;
        }
        Ok(())
    }

    pub fn tray_context(&mut self, gfx: &Gfx, x: f32, y: f32) -> Result<()> {
        match self.tray_action_at(x, y) {
            Some(Action::TrayIcon(id)) => {
                if let Some(tray) = &self.tray {
                    tray.invoke(id, true);
                }
            }
            // Keep the fork's custom notifications toggle + upstream hidden icons.
            Some(Action::Notifications) if self.widgets.custom_notifications => {
                self.dnd = !self.dnd;
                self.pending_dnd_change = Some(self.dnd);
                self.refresh(gfx)?;
            }
            // Where Windows chooses which icons stay out of the hidden ones.
            Some(Action::HiddenIcons) => {
                let _ = launcher::open_from(
                    "ms-settings:taskbar",
                    launcher::Origin {
                        hwnd: self.hwnd.0 as isize,
                        x: self.bounds.left + x as i32,
                        y: self.bounds.bottom,
                    },
                );
            }
            _ => {}
        }
        Ok(())
    }

    pub fn click(&mut self, gfx: &Gfx, x: f32, y: f32) -> Result<()> {
        self.cancel_island_hover();
        self.cancel_panel_close();
        self.shelf_press = None;
        if let Some(action) = self
            .island_hits
            .iter()
            .find(|hit| hit.at(x, y))
            .map(|hit| hit.action)
        {
            match action {
                IslandAction::Notice(button) => {
                    self.press_notice(button);
                    return Ok(());
                }
                // The shelf tells the primary bar of the change, which
                // redraws itself and its copies.
                IslandAction::ShelfRemove(id) => {
                    crate::shelf::remove(id);
                    return Ok(());
                }
                IslandAction::ShelfClear => {
                    crate::shelf::clear();
                    return self.dismiss_island(gfx);
                }
                IslandAction::ShelfItem(id) => {
                    if let Some(path) = crate::shelf::path(id) {
                        let origin = launcher::Origin {
                            hwnd: self.hwnd.0 as isize,
                            x: self.bounds.left + x as i32,
                            y: self.bounds.top + y as i32,
                        };
                        if let Err(error) = launcher::open_from(&path.to_string_lossy(), origin) {
                            muelle_shell::log::line(&format!(
                                "estantería: abrir `{}`: {error}",
                                path.display()
                            ));
                        }
                        self.dismiss_island(gfx)?;
                    }
                    return Ok(());
                }
                IslandAction::Toggle(island) => {
                    self.yield_notice();
                    self.panel = toggle_panel(self.panel, island);
                    if self.panel == Some(Island::Music)
                        && self.local_music_enabled
                        && self
                            .look
                            .as_ref()
                            .and_then(|look| look.track.as_ref())
                            .is_some_and(|track| {
                                track.player == media::LOCAL_PLAYER_ID
                                    && !track.playing
                                    && track.timeline.is_none()
                            })
                    {
                        self.library_open = true;
                        self.library_scroll = 0.0;
                    }
                    if self.panel.is_some() {
                        let mut track = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: self.hwnd,
                            dwHoverTime: 0,
                        };
                        // SAFETY: `track` describes our live window.
                        unsafe { TrackMouseEvent(&mut track)? };
                    }
                }
                IslandAction::Refresh => {
                    if let Some(usage) = &self.usage {
                        usage.refresh(true);
                    }
                }
                IslandAction::Media(control) => {
                    self.library_search_focused = false;
                    if matches!(control, MediaControl::Previous | MediaControl::Next) {
                        self.cancel_progress();
                    }
                    if let Some(media) = &self.media
                        && let Some(track) = self.look.as_ref().and_then(|look| look.track.as_ref())
                    {
                        media.send(track, control);
                    }
                    return self.progress_tick(gfx);
                }
                IslandAction::Player(id) => {
                    self.cancel_progress();
                    self.library_search_focused = false;
                    if let Some(media) = &self.media {
                        media.select(id);
                    }
                    return Ok(());
                }
                IslandAction::Volume(_) | IslandAction::AppVolume(_, _) | IslandAction::Seek(_) => {
                    return Ok(());
                } // Handled on press/drag.
                IslandAction::ToggleVerticalMixer => {
                    if !self.volume_mixer_expanded {
                        self.volume_mixer_expanded = !self.app_sessions.is_empty();
                        if self.volume_mixer_expanded {
                            self.request_app_sessions_refresh();
                        }
                    } else {
                        self.volume_mixer_expanded = false;
                    }
                }
                IslandAction::ToggleAppMute(idx) => {
                    if let Some(entry) = self.app_sessions.get_mut(idx) {
                        if entry.session.percent == 0 {
                            entry.session.muted = false;
                            entry.session.percent = 50;
                            self.app_volume_worker
                                .set_volume(entry.session.pids.clone(), 50);
                        } else {
                            let next = !entry.session.muted;
                            self.app_volume_worker
                                .set_mute(entry.session.pids.clone(), next);
                            entry.session.muted = next;
                        }
                    }
                }
                IslandAction::Mute => {
                    if let Some(audio) = &mut self.audio {
                        audio.toggle_mute()?;
                    }
                    return self.audio_changed(gfx);
                }
                IslandAction::ScrollUsage(direction) => {
                    self.scroll_usage(f32::from(direction) * 72.0)?;
                    return Ok(());
                }
                IslandAction::ToggleLibrary => {
                    self.library_open = !self.library_open;
                    self.library_search_focused = false;
                    self.library_selected = None;
                    self.library_scroll = 0.0;
                    if self.library_open
                        && let Some(media) = &self.media
                    {
                        media.ensure_library();
                    }
                }
                IslandAction::FocusSearch => {
                    self.library_search_focused = true;
                }
                IslandAction::ClearSearch => {
                    self.library_search.clear();
                    self.library_selected = None;
                    self.library_scroll = 0.0;
                    self.library_search_focused = true;
                }
                IslandAction::RefreshLibrary => {
                    if let Some(media) = &self.media {
                        media.refresh_library();
                    }
                    return Ok(());
                }
                IslandAction::SetPowerMode(mode) => {
                    muelle_shell::power::set_power_mode(mode);
                    return self.refresh(gfx);
                }
                IslandAction::OpenBatterySettings => {
                    self.dismiss_island(gfx)?;
                    let origin = launcher::Origin {
                        hwnd: self.hwnd.0 as isize,
                        x: self.bounds.left + x as i32,
                        y: self.bounds.bottom,
                    };
                    let _ = launcher::open_from("ms-settings:powersleep", origin);
                    return Ok(());
                }
                IslandAction::SelectAudioOutput(idx) => {
                    if let Some(id) = self.audio_outputs.get(idx).map(|dev| dev.id.clone())
                        && muelle_shell::audio_devices::set_default(&id).is_ok()
                    {
                        self.audio_outputs = muelle_shell::audio_devices::devices(
                            muelle_shell::audio_devices::Flow::Output,
                        );
                        self.audio_sessions = muelle_shell::audio_sessions::active_sessions();
                        self.audio_changed(gfx)?;
                        return self.refresh(gfx);
                    }
                    return Ok(());
                }
                IslandAction::SetAppVolume { pid, left, width } => {
                    let frac = ((x - left) / width.max(1.0)).clamp(0.0, 1.0);
                    let percent = (frac * 100.0).round() as u8;
                    let _ = muelle_shell::audio_sessions::set_session_volume(pid, percent);
                    self.audio_sessions = muelle_shell::audio_sessions::active_sessions();
                    return self.refresh(gfx);
                }
                IslandAction::ToggleSessionMute(pid) => {
                    let _ = muelle_shell::audio_sessions::toggle_session_mute(pid);
                    self.audio_sessions = muelle_shell::audio_sessions::active_sessions();
                    return self.refresh(gfx);
                }
                IslandAction::OpenSoundSettings => {
                    self.dismiss_island(gfx)?;
                    let origin = launcher::Origin {
                        hwnd: self.hwnd.0 as isize,
                        x: self.bounds.left + x as i32,
                        y: self.bounds.bottom,
                    };
                    launcher::open_sound_from(origin);
                    return Ok(());
                }
                IslandAction::BluetoothPower => {
                    if let Some(bt) = &self.bluetooth {
                        bt.set_power(!self.status.bluetooth_on);
                    }
                    return Ok(());
                }
                IslandAction::BluetoothDevice(idx) => {
                    let matched_audio = self.bluetooth_devices.get(idx).and_then(|dev| {
                        (dev.kind == bluetooth::DeviceKind::Audio && dev.connected).then(|| {
                            let target = dev.name.to_lowercase();
                            muelle_shell::audio_devices::devices(
                                muelle_shell::audio_devices::Flow::Output,
                            )
                            .into_iter()
                            .find(|out| out.name.to_lowercase().contains(&target))
                        })?
                    });
                    if let Some(out) = matched_audio {
                        let _ = muelle_shell::audio_devices::set_default(&out.id);
                        self.audio_changed(gfx)?;
                        return self.refresh(gfx);
                    }
                    self.dismiss_island(gfx)?;
                    let origin = launcher::Origin {
                        hwnd: self.hwnd.0 as isize,
                        x: self.bounds.left + x as i32,
                        y: self.bounds.bottom,
                    };
                    let _ = launcher::open_from("ms-settings:bluetooth", origin);
                    return Ok(());
                }
                IslandAction::BluetoothSettings => {
                    self.dismiss_island(gfx)?;
                    let origin = launcher::Origin {
                        hwnd: self.hwnd.0 as isize,
                        x: self.bounds.left + x as i32,
                        y: self.bounds.bottom,
                    };
                    let _ = launcher::open_from("ms-settings:bluetooth", origin);
                    return Ok(());
                }
                IslandAction::CcWifiToggle => {
                    let turn_on = matches!(
                        self.status.network,
                        muelle_shell::status::Network::Offline
                            | muelle_shell::status::Network::Airplane
                    );
                    muelle_shell::wifi::set_power(turn_on);
                    return Ok(());
                }
                IslandAction::CcBluetoothToggle => {
                    if let Some(bt) = &self.bluetooth {
                        bt.set_power(!self.status.bluetooth_on);
                    }
                    return Ok(());
                }
                IslandAction::CcToggleTheme => {
                    let target_light = !muelle_shell::system::uses_light_theme();
                    let _ = std::thread::Builder::new()
                        .name("muelle-theme-toggle".into())
                        .spawn(move || {
                            let _ = muelle_shell::system::set_light_theme(target_light);
                        });
                    return Ok(());
                }
                IslandAction::CcCyclePowerMode => {
                    let next = match muelle_shell::power::active_power_mode() {
                        Some(muelle_shell::power::PowerMode::Efficiency) => {
                            muelle_shell::power::PowerMode::Balanced
                        }
                        Some(muelle_shell::power::PowerMode::Balanced) | None => {
                            muelle_shell::power::PowerMode::Performance
                        }
                        Some(muelle_shell::power::PowerMode::Performance) => {
                            muelle_shell::power::PowerMode::Efficiency
                        }
                    };
                    muelle_shell::power::set_power_mode(next);
                    return self.refresh(gfx);
                }
                IslandAction::CcSetBrightness { left, width } => {
                    let frac = ((x - left) / width.max(1.0)).clamp(0.0, 1.0);
                    let percent = (frac * 100.0).round() as u8;
                    let center = POINT {
                        x: (self.bounds.left + self.bounds.right) / 2,
                        y: (self.bounds.top + self.bounds.bottom) / 2,
                    };
                    if muelle_shell::brightness::set_brightness(center, percent) {
                        self.brightness = Some(percent);
                    }
                    return self.refresh(gfx);
                }
                IslandAction::CcOpenFocus => {
                    self.dismiss_island(gfx)?;
                    let origin = launcher::Origin {
                        hwnd: self.hwnd.0 as isize,
                        x: self.bounds.left + x as i32,
                        y: self.bounds.bottom,
                    };
                    let _ = launcher::open_from("ms-settings:quiethours", origin);
                    return Ok(());
                }
                IslandAction::CcOpenQuickSettings => {
                    self.dismiss_island(gfx)?;
                    let origin = launcher::Origin {
                        hwnd: self.hwnd.0 as isize,
                        x: self.bounds.left + x as i32,
                        y: self.bounds.bottom,
                    };
                    muelle_shell::notifications::pause_toast_suppression(
                        std::time::Duration::from_millis(1500),
                    );
                    launcher::open_quick_settings_from(origin);
                    return Ok(());
                }
                IslandAction::ToggleDnd => {
                    self.dnd = !self.dnd;
                    self.pending_dnd_change = Some(self.dnd);
                    return self.refresh(gfx);
                }
                IslandAction::ClearAllNotifications => {
                    for item in &self.notifications {
                        self.dismissed_ids.insert(item.id);
                    }
                    self.notifications.clear();
                    self.notifications_arc = Arc::from([]);
                    self.unread_notifications = 0;
                    self.notifications_scroll = 0.0;
                    return self.refresh(gfx);
                }
                IslandAction::DismissNotification(id) => {
                    self.dismissed_ids.insert(id);
                    self.notifications.retain(|n| n.id != id);
                    self.notifications_arc = Arc::from(self.notifications.as_slice());
                    return self.refresh(gfx);
                }
                IslandAction::OpenNotification(id) => {
                    if let Some(app_id) = self
                        .notifications
                        .iter()
                        .find(|n| n.id == id)
                        .map(|n| n.app_id.clone())
                    {
                        self.pending_open_notification = Some(app_id);
                    }
                    self.dismissed_ids.insert(id);
                    self.notifications.retain(|n| n.id != id);
                    self.notifications_arc = Arc::from(self.notifications.as_slice());
                    self.dismiss_island(gfx)?;
                    return Ok(());
                }
            }
            self.refresh(gfx)?;
            if matches!(
                action,
                IslandAction::Toggle(Island::Music)
                    | IslandAction::ToggleLibrary
                    | IslandAction::FocusSearch
                    | IslandAction::ClearSearch
            ) {
                self.focus_music();
            }
            return Ok(());
        }
        if let Some(list) = &self.library_list_hit {
            let (left, top, right, bottom) = list.bounds;
            if x >= left && x < right && y >= top && y < bottom {
                let scale = self.look.as_ref().map_or(1.0, |look| look.scale);
                let index = ((y - top + self.library_scroll * scale) / list.row_stride) as usize;
                if let Some(&id) = list.song_ids.get(index) {
                    self.cancel_progress();
                    self.library_search_focused = false;
                    if let Some(media) = &self.media {
                        media.play_local(id);
                    }
                    return Ok(());
                }
            }
        }
        if y >= (self.bounds.bottom - self.bounds.top) as f32 {
            return Ok(());
        }
        // A second click on the speaker closes its panel, as macOS does.
        let icon_panel_was_open = self.panel.filter(|panel| panel.hangs_from_icon());
        self.dismiss_island(gfx)?;
        let hit = self
            .zones
            .iter()
            .find(|(left, right, _)| x >= *left && x < *right);
        // Where a flyout opened from this item should hang: under its centre.
        let anchor = hit.map_or((0, 0), |(left, right, _)| {
            (
                self.bounds.left + ((left + right) / 2.0) as i32,
                self.bounds.bottom,
            )
        });
        let origin = launcher::Origin {
            hwnd: self.hwnd.0 as isize,
            x: anchor.0,
            y: anchor.1,
        };
        match hit.map(|(_, _, action)| *action) {
            Some(Action::TrayIcon(id)) => {
                if let Some(tray) = &self.tray {
                    tray.invoke(id, false);
                }
            }
            Some(Action::AccessoryIndicator) => {}
            // The dock opens it: it knows the apps that are running.
            Some(Action::SystemMenu) | Some(Action::ActiveApp) => {}
            Some(Action::QuickSettings) => {
                if icon_panel_was_open != Some(Island::ControlCenter) {
                    self.open_control_center_panel(gfx)?;
                }
            }
            Some(Action::Notifications) => {
                if self.widgets.custom_notifications {
                    if icon_panel_was_open != Some(Island::Notifications) {
                        self.open_notifications_panel(gfx)?;
                    }
                } else {
                    muelle_shell::notifications::pause_toast_suppression(
                        std::time::Duration::from_millis(1500),
                    );
                    launcher::open_notifications_from(origin);
                }
            }
            Some(Action::Clock) => match &self.clock_target {
                // A target that no longer opens (an uninstalled app) falls
                // back to what the clock always opened.
                Some(target) if launcher::open_from(target, origin).is_ok() => {}
                _ => launcher::open_calendar_from(origin),
            },
            Some(Action::Power) => {
                if icon_panel_was_open != Some(Island::Battery) {
                    self.open_battery_panel(gfx)?;
                }
            }
            // Windows' own list of networks, anchored under the clicked icon.
            Some(Action::Network) => launcher::open_network_list_from(origin),
            // Without an output device there is nothing to slide: Windows'
            // own sound page says why.
            Some(Action::Sound) if self.status.volume.is_none() => {
                launcher::open_sound_from(origin)
            }
            Some(Action::Sound) => {
                if icon_panel_was_open != Some(Island::Volume) {
                    self.open_volume_panel(gfx)?;
                }
            }
            Some(Action::Search) => crate::search_worker::open(),
            Some(Action::TaskView) => launcher::open_task_view(),
            Some(Action::Widgets) => launcher::open_widgets(),
            Some(Action::Bluetooth) => {
                if icon_panel_was_open != Some(Island::Bluetooth) {
                    self.open_bluetooth_panel(gfx)?;
                }
            }
            Some(Action::SystemMonitor) => {
                let _ = launcher::open_from("taskmgr.exe", origin);
            }
            Some(Action::HiddenIcons) => launcher::toggle_hidden_icons(anchor),
            // Opened outside the app borrow.
            Some(Action::InputLanguage | Action::Quote | Action::Weather) => {}
            // Windows' own pages list which apps use each device.
            Some(Action::Microphone) => {
                let _ = launcher::open_from("ms-settings:privacy-microphone", origin);
            }
            Some(Action::Camera) => {
                let _ = launcher::open_from("ms-settings:privacy-webcam", origin);
            }
            None => {}
        }
        Ok(())
    }

    /// The circle, on screen, if `x`, `y` (window pixels) are on it and it
    /// opens its menu.
    pub fn system_menu_button(&self, x: f32, y: f32) -> Option<RECT> {
        self.button_at(Action::SystemMenu, x, y)
    }

    /// The active app's name, on screen, if `x`, `y` (window pixels) are on it.
    pub fn active_app_button(&self, x: f32, y: f32) -> Option<RECT> {
        self.button_at(Action::ActiveApp, x, y)
    }

    /// The middle of the icon on screen, where its menu springs from.
    pub fn system_menu_origin(&self) -> Option<POINT> {
        self.icon_center.map(|(x, y)| POINT {
            x: self.bounds.left + x.round() as i32,
            y: self.bounds.top + y.round() as i32,
        })
    }

    /// Reads the user's picture for the icon; `None`, or a file that is no
    /// longer acceptable, leaves the ring.
    pub fn set_picture(&mut self, gfx: &Gfx, file: Option<&str>) -> Result<()> {
        for mirror in &mut self.mirrors {
            mirror.set_picture(gfx, file)?;
        }
        if self.picture.as_ref().map(|(file, _)| file.as_str()) == file {
            return Ok(());
        }
        self.picture = file.and_then(|file| {
            muelle_shell::menu_icon::load(std::path::Path::new(file), super::PICTURE_PIXELS)
                .inspect_err(|problem| {
                    muelle_shell::log::line(&format!("icono de la barra: {problem:?}"));
                })
                .ok()
                .map(|image| (file.to_owned(), image))
        });
        self.refresh(gfx)
    }

    /// Shows the circle pressed while its menu is open.
    pub fn set_system_menu(&mut self, gfx: &Gfx, open: bool) -> Result<()> {
        self.hold(gfx, Action::SystemMenu, open)
    }

    /// Shows the active app name pressed while its menu is open.
    pub fn set_active_app_held(&mut self, gfx: &Gfx, open: bool) -> Result<()> {
        self.hold(gfx, Action::ActiveApp, open)
    }

    /// The weather, on screen, if `x`, `y` (window pixels) are on it.
    pub fn weather_at(&self, x: f32, y: f32) -> Option<RECT> {
        self.button_at(Action::Weather, x, y)
    }

    /// Where the weather is on screen, while the bar shows it.
    pub fn weather_button(&self) -> Option<RECT> {
        let (left, ..) = self
            .zones
            .iter()
            .find(|(_, _, action)| *action == Action::Weather)?;
        self.weather_at(*left, 0.0)
    }

    /// Keeps the bar on screen while the forecast hangs from it.
    pub fn set_weather_open(&mut self, gfx: &Gfx, open: bool) -> Result<()> {
        self.hold(gfx, Action::Weather, open)
    }

    /// Whether `x`, `y` (window pixels) are on the notification bell button.
    pub fn notifications_at(&self, x: f32, y: f32) -> bool {
        self.button_at(Action::Notifications, x, y).is_some()
    }

    /// Updates active Windows toast notifications and whether Windows holds
    /// them back, and redraws only when the bell looks different.
    pub fn set_notification_summary(
        &mut self,
        gfx: &Gfx,
        summary: ToastSummary,
        silenced: bool,
    ) -> Result<()> {
        self.notifications_summary = summary;
        self.notifications_silenced = silenced;
        if summary.count == 0 {
            self.notifications_seen = 0;
        }
        let unread = usize::from(has_unread_toasts(
            self.notifications_summary,
            self.notifications_seen,
        ));
        self.unread_notifications = unread;
        let shown = self
            .look
            .as_ref()
            .map(|look| (look.unread_notifications, look.notifications_silenced));
        if self.widgets.notifications && shown != Some((unread, silenced)) {
            self.refresh(gfx)?;
        }
        Ok(())
    }

    /// Clears the bell's unread dot once the user opens Notification Center;
    /// any newer toast notification will light it up again.
    pub fn mark_notifications_seen(&mut self, gfx: &Gfx) -> Result<()> {
        self.notifications_seen = self
            .notifications_seen
            .max(self.notifications_summary.latest_id);
        self.unread_notifications = 0;
        if self.widgets.notifications
            && self
                .look
                .as_ref()
                .is_some_and(|look| look.unread_notifications > 0)
        {
            self.refresh(gfx)?;
        }
        Ok(())
    }

    /// Whether `x`, `y` (window pixels) are on the arrow of the hidden icons.
    pub fn hidden_icons_at(&self, x: f32, y: f32) -> bool {
        self.button_at(Action::HiddenIcons, x, y).is_some()
    }

    fn button_at(&self, wanted: Action, x: f32, y: f32) -> Option<RECT> {
        if y < 0.0 || y >= (self.bounds.bottom - self.bounds.top) as f32 {
            return None;
        }
        self.zones
            .iter()
            .find(|(left, right, action)| x >= *left && x < *right && *action == wanted)
            .map(|(left, right, _)| RECT {
                left: self.bounds.left + *left as i32,
                right: self.bounds.left + right.ceil() as i32,
                ..self.bounds
            })
    }

    fn hold(&mut self, gfx: &Gfx, button: Action, open: bool) -> Result<()> {
        let held = match self.held {
            _ if open => Some(button),
            Some(held) if held == button => None,
            other => other,
        };
        if self.held == held {
            return Ok(());
        }
        self.held = held;
        self.refresh(gfx)?;
        if !open && self.auto_hide && self.revealed {
            // The pointer may have left while the bar was being held.
            self.check_pointer(gfx)?;
        }
        Ok(())
    }

    pub fn input_switcher_anchor(&self, x: f32, y: f32) -> Option<POINT> {
        if y < 0.0 || y >= (self.bounds.bottom - self.bounds.top) as f32 {
            return None;
        }
        self.zones
            .iter()
            .find(|(left, right, action)| {
                x >= *left && x < *right && matches!(action, Action::InputLanguage)
            })
            .map(|(left, right, _)| POINT {
                x: self.bounds.left + ((left + right) * 0.5) as i32,
                y: self.bounds.bottom + (6.0 * self.scale).round() as i32,
            })
    }

    /// The part of the island under a right click at `x`, `y` on the bar, and
    /// where its menu hangs: centred under that part, below the bar.
    pub fn island_section_at(&self, x: f32, y: f32) -> Option<(IslandSection, POINT)> {
        if y < 0.0 || y >= HEIGHT * self.look.as_ref().map_or(1.0, |look| look.scale) {
            return None;
        }
        self.island_hits.iter().find_map(|hit| {
            let section = match hit.action {
                IslandAction::Toggle(Island::Music) => IslandSection::Player,
                IslandAction::Toggle(Island::Usage) => IslandSection::Usage,
                _ => return None,
            };
            let (left, _, right, _) = hit.bounds;
            hit.at(x, y).then(|| {
                (
                    section,
                    POINT {
                        x: self.bounds.left + ((left + right) * 0.5) as i32,
                        y: self.bounds.bottom + (6.0 * self.scale).round() as i32,
                    },
                )
            })
        })
    }

    /// Renew the host sample without rebuilding an open island or its controls.
    pub fn refresh_backdrops(&self, gfx: &Gfx) -> Result<()> {
        gfx.refresh_window_backdrops(self.hwnd, &self.surface)?;
        for mirror in &self.mirrors {
            mirror.refresh_backdrops(gfx)?;
        }
        Ok(())
    }

    /// Stronger recovery for theme/power/boot changes: toggles the DWM host
    /// backdrop flag on Windows 11 before rebinding host backdrop brushes.
    pub fn reset_backdrops(&self, gfx: &Gfx) -> Result<()> {
        gfx.reset_window_backdrops(self.hwnd, &self.surface)?;
        for mirror in &self.mirrors {
            mirror.reset_backdrops(gfx)?;
        }
        Ok(())
    }

    /// Redraws the bar if anything it shows has changed.
    pub fn refresh(&mut self, gfx: &Gfx) -> Result<()> {
        if let Some(mirror) = &self.mirror {
            return match mirror.source.clone() {
                Some(mut look) => {
                    self.keep_own(&mut look);
                    look.battery_hover = self.battery_hover;
                    look.power_mode =
                        (matches!(self.panel, Some(Island::Battery | Island::ControlCenter)))
                            .then(muelle_shell::power::active_power_mode)
                            .flatten();
                    look.energy_apps = (self.panel == Some(Island::Battery))
                        .then(|| self.energy_apps.clone())
                        .flatten();
                    look.audio_outputs = if self.panel == Some(Island::Volume) {
                        self.audio_outputs.clone()
                    } else {
                        Vec::new()
                    };
                    look.audio_sessions = if self.panel == Some(Island::Volume) {
                        self.audio_sessions.clone()
                    } else {
                        Vec::new()
                    };
                    look.bluetooth_devices = if self.panel == Some(Island::Bluetooth) {
                        self.bluetooth_devices.clone()
                    } else {
                        Vec::new()
                    };
                    look.brightness = (self.panel == Some(Island::ControlCenter))
                        .then_some(self.brightness)
                        .flatten();
                    look.system_light = muelle_shell::system::uses_light_theme();
                    self.apply_look(gfx, look)
                }
                None => Ok(()),
            };
        }
        let Some(monitor) = system::primary_monitor() else {
            return Ok(());
        };
        // From the last scan of the running clients: scanning walks every
        // process and runs on a worker (see `UsageMonitor::active`).
        let active_providers = self
            .usage
            .as_deref()
            .map_or_else(ActiveProviders::default, UsageMonitor::active_providers);
        let track = self.current_track();
        let battery = system::battery();
        self.panel = available_panel(
            self.panel,
            track.is_some(),
            active_providers.any(),
            self.status.volume.is_some(),
            battery.is_some(),
        );
        if !active_providers.any() {
            if let Some(usage) = &self.usage {
                usage.mark_inactive();
            }
        } else if self.visible
            && (!self.auto_hide || self.revealed)
            && let Some(usage) = &self.usage
        {
            usage.refresh(false);
        }
        let appearance = appearance::menu_bar();
        // Off in Settings (#501): no indicator, and no polling for it either.
        let input = self
            .widgets
            .input_language
            .then(system::input_language)
            .flatten();
        let (music_tint, tint, light) = self.resolve_tints(appearance, track.as_ref());
        let shown = self.visible && (!self.auto_hide || self.revealed);
        self.sync_input_timer(
            shown,
            input.is_some() || muelle_shell::keyboard::has_multiple_layouts(),
        );
        let look = Look {
            tray: self.tray_snapshot(),
            accessories: self
                .accessories
                .as_ref()
                .map_or([None, None, None], |monitor| {
                    accessory_readings(&monitor.snapshot())
                }),
            monitor: self.monitor_lines(),
            weather: self.weather.as_ref().map(|(_, weather)| weather.clone()),
            language: strings::language(),
            screen: monitor.screen,
            scale: monitor.scale,
            material: appearance.material,
            light,
            glass: appearance.glass,
            tint,
            music_tint,
            app_name: self.app_name.clone(),
            dim_app: !self.mirrors.is_empty()
                && self
                    .active_display
                    .is_some_and(|display| display != monitor.screen),
            clock: super::clock::text(self.widgets.clock_format, self.status.clock_seconds),
            quote: self
                .focus
                .clone()
                .or_else(|| self.quotes.text().map(str::to_owned)),
            input,
            battery,
            status: self.status,
            widgets: self.widgets,
            usage: self
                .usage
                .as_deref()
                .map_or_else(Snapshot::default, UsageMonitor::snapshot),
            usage_enabled: self.usage.is_some() && active_providers.any(),
            active_providers,
            panel: self.panel,
            notice: self.notice.clone(),
            usage_refreshing: self
                .usage
                .as_deref()
                .is_some_and(UsageMonitor::is_refreshing),
            track,
            library: self
                .media
                .as_deref()
                .map_or_else(media::LibrarySnapshot::default, media::Watch::library),
            library_open: self.library_open,
            library_search: self.library_search.clone(),
            library_search_focused: self.library_search_focused,
            library_selected: self.library_selected,
            held: self.held,
            picture: self.picture.as_ref().map(|(file, _)| file.clone()),
            battery_hover: self.battery_hover,
            power_mode: (matches!(self.panel, Some(Island::Battery | Island::ControlCenter)))
                .then(muelle_shell::power::active_power_mode)
                .flatten(),
            energy_apps: (self.panel == Some(Island::Battery))
                .then(|| self.energy_apps.clone())
                .flatten(),
            audio_outputs: if self.panel == Some(Island::Volume) {
                self.audio_outputs.clone()
            } else {
                Vec::new()
            },
            audio_sessions: if self.panel == Some(Island::Volume) {
                self.audio_sessions.clone()
            } else {
                Vec::new()
            },
            bluetooth_devices: if self.panel == Some(Island::Bluetooth) {
                self.bluetooth_devices.clone()
            } else {
                Vec::new()
            },
            brightness: (self.panel == Some(Island::ControlCenter))
                .then_some(self.brightness)
                .flatten(),
            system_light: muelle_shell::system::uses_light_theme(),
            notifications: if self.panel == Some(Island::Notifications) {
                Arc::clone(&self.notifications_arc)
            } else {
                Arc::from([])
            },
            dnd: self.dnd,
            unread_notifications: usize::from(has_unread_toasts(
                self.notifications_summary,
                self.notifications_seen,
            ))
            .max(self.unread_notifications),
            notifications_silenced: self.notifications_silenced,
            shelf: if self.widgets.shelf {
                crate::shelf::snapshot()
            } else {
                crate::shelf::Snapshot::default()
            },
            shelf_dropping: self.shelf_dropping,
            volume_mixer_expanded: self.volume_mixer_expanded && !self.app_sessions.is_empty(),
            app_sessions: self
                .app_sessions
                .iter()
                .map(super::volume_mixer::AppSessionView::from)
                .collect(),
        };
        self.apply_look(gfx, look)
    }

    pub fn battery_tick(&mut self, gfx: &Gfx) -> Result<()> {
        if self.panel != Some(Island::Battery) {
            self.stop_battery_sampler();
            return Ok(());
        }
        let Some(sampler) = &mut self.energy_sampler else {
            self.stop_battery_sampler();
            return Ok(());
        };
        let apps = sampler.sample();
        // SAFETY: Re-arming the timer on our live window.
        unsafe {
            SetTimer(Some(self.hwnd), BATTERY_TIMER, BATTERY_EVERY_MS, None);
        }
        self.energy_apps = apps.clone();
        let Some(mut look) = self.look.clone() else {
            return self.refresh(gfx);
        };
        look.power_mode = muelle_shell::power::active_power_mode();
        look.energy_apps = apps;
        self.apply_look(gfx, look)
    }

    /// Samples only while the monitor is on and at least one bar (primary or
    /// mirror) shows; when all bars are hidden it costs nothing (issue #64).
    pub fn sync_monitor_state(&mut self) {
        if self.mirror.is_some() {
            return;
        }
        let primary_shown = self.shown();
        let any_mirror_shown = self.mirrors.iter().any(MenuBar::shown);
        self.sync_monitor(primary_shown, any_mirror_shown);
        let has_input = self.look.as_ref().is_some_and(|look| look.input.is_some())
            || muelle_shell::keyboard::has_multiple_layouts();
        self.sync_input_timer(primary_shown || any_mirror_shown, has_input);
    }

    pub(super) fn sync_monitor(&mut self, primary_shown: bool, any_mirror_shown: bool) {
        // A copy shows the primary bar's readings.
        let wanted = should_sample_monitor(
            self.widgets.system_monitor,
            self.mirror.is_some(),
            primary_shown,
            any_mirror_shown,
        );
        if wanted == self.monitor.is_some() {
            return;
        }
        if wanted {
            let temps_wanted = self.widgets.system_monitor_temps;
            if temps_wanted && self.thermals.is_none() {
                self.thermals = Some(muelle_shell::thermals::Thermals::start());
            } else if !temps_wanted {
                self.thermals = None;
            }
            let mut sampler = muelle_shell::monitor::Sampler::default();
            // Memory reads at once; CPU and network keep their last values
            // until the first sample, half a second later.
            let initial = sampler.sample_with_temps(self.thermals.as_ref());
            self.monitor_reading.memory = initial.memory;
            self.monitor_reading.cpu_temp = initial.cpu_temp;
            self.monitor_reading.gpu_temp = initial.gpu_temp;
            self.monitor = Some(sampler);
            // SAFETY: A timer on our own window.
            unsafe {
                SetTimer(Some(self.hwnd), MONITOR_TIMER, MONITOR_FIRST_MS, None);
            }
        } else {
            self.monitor = None;
            self.thermals = None;
            // SAFETY: A timer on our own window.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), MONITOR_TIMER);
            }
        }
    }

    /// Polls the foreground input layout/IME mode only on the primary visible
    /// bar when a language indicator is shown (2+ layouts or an IME).
    pub(super) fn sync_input_timer(&mut self, shown: bool, has_indicator: bool) {
        let wanted = should_poll_input(
            shown,
            self.mirror.is_some(),
            has_indicator,
            self.widgets.input_language,
        );
        if wanted == self.input_timer_active {
            return;
        }
        self.input_timer_active = wanted;
        // SAFETY: A timer on our own window; toggling only on state change avoids
        // resetting the timer phase during unrelated refreshes.
        unsafe {
            if wanted {
                SetTimer(Some(self.hwnd), INPUT_TIMER, INPUT_EVERY_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), INPUT_TIMER);
            }
        }
    }

    /// Redraws when the foreground keyboard layout or IME mode changed.
    pub fn input_tick(&mut self, gfx: &Gfx) -> Result<()> {
        let Some(look) = &self.look else {
            return self.refresh(gfx);
        };
        let input = self
            .widgets
            .input_language
            .then(system::input_language)
            .flatten();
        if input == look.input {
            return Ok(());
        }
        let mut look = look.clone();
        let shown = self.visible && (!self.auto_hide || self.revealed);
        self.sync_input_timer(shown, input.is_some());
        look.input = input;
        self.apply_look(gfx, look)
    }

    /// A new sample of the system monitor; redraws if what it shows changed.
    pub fn monitor_tick(&mut self, gfx: &Gfx) -> Result<()> {
        let Some(sampler) = &mut self.monitor else {
            return Ok(());
        };
        let temps_wanted = self.widgets.system_monitor_temps;
        if temps_wanted && self.thermals.is_none() {
            self.thermals = Some(muelle_shell::thermals::Thermals::start());
        } else if !temps_wanted && self.thermals.is_some() {
            self.thermals = None;
        }
        self.monitor_reading = sampler.sample_with_temps(self.thermals.as_ref());
        // SAFETY: A timer on our own window; after the first sample, the
        // regular interval.
        unsafe {
            SetTimer(Some(self.hwnd), MONITOR_TIMER, MONITOR_EVERY_MS, None);
        }
        let lines = self.monitor_lines();
        if let Some(columns) = &lines
            && self.try_update_monitor_in_place(gfx, columns)?
        {
            return Ok(());
        }
        let Some(mut look) = self.look.clone() else {
            return self.refresh(gfx);
        };
        look.monitor = lines;
        self.apply_look(gfx, look)
    }

    /// CPU and memory, upload and download, and optionally CPU/GPU temps.
    pub(super) fn monitor_lines(&self) -> Option<Vec<[String; 2]>> {
        if !self.widgets.system_monitor {
            return None;
        }
        let reading = self.monitor_reading;
        let comma = matches!(
            strings::language(),
            Language::Es
                | Language::Fr
                | Language::De
                | Language::Pt
                | Language::Ru
                | Language::Tr
                | Language::It
                | Language::Id
        );
        let share = |label: &str, value: Option<u8>| {
            value.map_or_else(|| format!("{label} —"), |value| format!("{label} {value}%"))
        };
        let speed = |arrow: char, value: Option<u64>| {
            value.map_or_else(
                || format!("{arrow} —"),
                |value| {
                    format!(
                        "{arrow} {}",
                        muelle_shell::monitor::format_rate(value, comma)
                    )
                },
            )
        };
        let mut columns = vec![
            [share("CPU", reading.cpu), share("RAM", reading.memory)],
            [speed('↑', reading.up), speed('↓', reading.down)],
        ];
        if self.widgets.system_monitor_temps {
            let temp = |label: &str, value: u8| format!("{label} {value}°");
            match (reading.cpu_temp, reading.gpu_temp) {
                (Some(cpu), Some(gpu)) => {
                    columns.push([temp("CPU", cpu), temp("GPU", gpu)]);
                }
                (Some(cpu), None) => {
                    columns.push([temp("CPU", cpu), String::new()]);
                }
                (None, Some(gpu)) => {
                    columns.push([temp("GPU", gpu), String::new()]);
                }
                (None, None) => {}
            }
        }
        Some(columns)
    }

    fn resolve_tints(
        &self,
        appearance: appearance::Look,
        track: Option<&Track>,
    ) -> (
        Option<super::merged::MusicTintColors>,
        Option<[u8; 3]>,
        bool,
    ) {
        let music_tint = self
            .widgets
            .music_tint
            .then(|| {
                track
                    .filter(|t| t.playing)
                    .and_then(|t| t.artwork.as_deref())
                    .and_then(|art| {
                        super::merged::music_bar_palette(
                            art,
                            appearance.light,
                            appearance.glass.is_translucent(),
                        )
                    })
            })
            .flatten();
        let tint = if music_tint.is_some() {
            None
        } else {
            self.window_color.filter(|_| self.widgets.window_tint)
        };
        let light = tint.map_or(appearance.light, |[r, g, b]| {
            u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114 > 128_000
        });
        (music_tint, tint, light)
    }

    /// Track changes only need to update the contents of the island.
    pub fn media_changed(&mut self, gfx: &Gfx) -> Result<()> {
        let Some(mut look) = self.look.clone() else {
            return self.refresh(gfx);
        };
        let track = self.current_track();
        let library = self
            .media
            .as_deref()
            .map_or_else(media::LibrarySnapshot::default, media::Watch::library);
        let timeline_only = look.library == library
            && look
                .track
                .as_ref()
                .zip(track.as_ref())
                .is_some_and(|(old, new)| {
                    old.same_content(new) && old.timeline.is_some() == new.timeline.is_some()
                });
        look.track = track;
        look.library = library;
        if timeline_only {
            self.look = Some(look);
            return self.progress_tick(gfx);
        }
        let appearance = appearance::menu_bar();
        let (music_tint, tint, light) = self.resolve_tints(appearance, look.track.as_ref());
        look.music_tint = music_tint;
        look.tint = tint;
        look.light = light;
        self.panel = available_panel(
            self.panel,
            look.track.is_some(),
            look.usage_enabled,
            look.status.volume.is_some(),
            look.battery.is_some(),
        );
        look.panel = self.panel;
        self.apply_look(gfx, look)
    }

    /// The player's track, or the bar's last one while the player is between
    /// tracks for at most `TRACK_GAP`.
    fn current_track(&mut self) -> Option<Track> {
        let track = self.media.as_deref().and_then(media::Watch::snapshot);
        let last = self.look.as_ref().and_then(|look| look.track.clone());
        if track.is_none()
            && self.media.is_some()
            && let Some(last) = last
        {
            let since = *self.track_gone_since.get_or_insert_with(Instant::now);
            if let Some(left) = track_gap_left(since.elapsed()) {
                // Reads the player again when the gap would end.
                // SAFETY: A timer on our own window; replaces a pending one.
                unsafe {
                    SetTimer(
                        Some(self.hwnd),
                        TRACK_GAP_TIMER,
                        left.as_millis() as u32 + 1,
                        None,
                    );
                }
                return Some(last);
            }
        }
        if self.track_gone_since.take().is_some() {
            // SAFETY: A timer on our own window.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TRACK_GAP_TIMER);
            }
        }
        track
    }

    pub(super) fn apply_look(&mut self, gfx: &Gfx, mut look: Look) -> Result<()> {
        look.glass = super::effective_bar_glass(look.material, look.glass, self.backdrop_armed);
        look.active_providers = look.usage.visible_providers(look.active_providers);
        look.usage_enabled &= look.active_providers.any();
        self.panel = available_panel(
            look.panel,
            look.track.is_some(),
            look.usage_enabled,
            look.status.volume.is_some(),
            look.battery.is_some(),
        );
        // The notice takes the popup's place while it is up.
        if self.notice.is_some() {
            self.panel = Some(Island::Notice);
        }
        look.notice = self.notice.clone();
        look.panel = self.panel;
        if look.panel != Some(Island::Usage) {
            self.usage_scroll = 0.0;
        }
        if look.panel != Some(Island::Music) {
            self.release_library_scroll(gfx, None)?;
            self.release_library_search(gfx, None)?;
            self.library_open = false;
            self.library_search.clear();
            self.library_search_focused = false;
            self.library_selected = None;
            self.library_scroll = 0.0;
            self.library_covers = (0, std::array::from_fn(|_| None));
            look.library_open = false;
            look.library_search.clear();
            look.library_search_focused = false;
            look.library_selected = None;
        }
        let moved = self
            .look
            .as_ref()
            .is_some_and(|old| old.screen != look.screen || old.scale != look.scale);
        if !matches!(
            look.panel,
            Some(Island::Music | Island::Volume | Island::ControlCenter)
        ) || moved
        {
            self.release_volume(None)?;
            self.release_library_scroll(gfx, None)?;
            self.release_library_search(gfx, None)?;
        }
        if look.panel != Some(Island::Music)
            || moved
            || self.seek_gesture.as_ref().is_some_and(|gesture| {
                look.track
                    .as_ref()
                    .is_none_or(|track| !track.same_seek_target(&gesture.track))
            })
        {
            self.cancel_progress();
        }
        if self.look.as_ref() == Some(&look) {
            self.sync_mirrors(gfx);
            self.sync_music_meter();
            return Ok(());
        }
        let moment = self
            .look
            .as_ref()
            .and_then(|old| usage_moment(&old.usage, &look.usage, &look.active_providers));
        self.build(gfx, &look)?;
        // A crowded bar can have no room even for a compact trigger. Do not
        // keep a ghost popup that reappears by itself when space returns.
        if look.panel.is_some() && self.panel_span.width() <= 0.0 {
            self.panel = None;
            look.panel = None;
            self.build(gfx, &look)?;
        }
        let closed = look.panel.is_none()
            && (self.look.as_ref())
                .and_then(|old| old.panel)
                .is_some_and(|panel| panel != Island::Notice);
        self.look = Some(look);
        if closed && self.widgets.claude_notices {
            // One may have waited for the popup to close.
            crate::claude::recheck();
        }
        self.sync_mirrors(gfx);
        self.sync_music_meter();
        self.progress_tick(gfx)?;
        if let Some((provider, act)) = moment
            && let Some(&(_, x)) = self.usage_anchors.iter().find(|(p, _)| *p == provider)
        {
            self.cue = Some((act, x));
        }
        Ok(())
    }

    /// A moment worth the crab, found by the last update: the act and the
    /// screen x of the provider in the island. Taken once.
    /// The moment waiting for the mascot, with the point under the bar
    /// where it happens, or `None` when the bar does not show now.
    pub fn take_cue(&mut self) -> Option<(mascot::Act, Option<POINT>)> {
        let (act, x) = self.cue.take()?;
        Some((
            act,
            self.shown().then_some(POINT {
                x,
                y: self.bounds.bottom,
            }),
        ))
    }

    /// Whether the bar is on screen now.
    /// Where the mascot can walk in the bar now, with the bar's scale: the
    /// primary bar's free stretch while it shows, with no popup open.
    pub fn walkway(&self) -> Option<(RECT, f32)> {
        let look = self.look.as_ref()?;
        (self.mirror.is_none()
            && self.shown()
            && self.hide_until.is_none()
            && self.panel.is_none()
            && self.walk_span.width() > 0.0)
            .then(|| {
                (
                    RECT {
                        left: self.bounds.left + self.walk_span.left as i32,
                        top: self.bounds.top,
                        right: self.bounds.left + self.walk_span.right as i32,
                        bottom: self.bounds.bottom,
                    },
                    look.scale,
                )
            })
    }

    /// The bar's window: what keeps the mascot above it while it walks there.
    pub fn window(&self) -> HWND {
        self.hwnd
    }

    pub(super) fn shown(&self) -> bool {
        self.visible && (!self.auto_hide || self.revealed)
    }

    /// The point under a status icon, while the bar shows: its centre and
    /// the bar's bottom edge, in screen pixels.
    pub(super) fn anchor(&self, item: Action) -> Option<POINT> {
        if !self.shown() {
            return None;
        }
        let (left, right, _) = self.zones.iter().find(|(_, _, action)| *action == item)?;
        Some(POINT {
            x: self.bounds.left + ((left + right) / 2.0) as i32,
            y: self.bounds.bottom,
        })
    }

    /// Under the battery icon, for the battery's moments.
    pub fn battery_anchor(&self) -> Option<POINT> {
        self.anchor(Action::Power)
    }

    /// The network lost for a few seconds, or back after that: a moment
    /// under the network icon (see `take_cue`). Brief drops say nothing;
    /// the first reading is only the starting point.
    pub(super) fn watch_network(&mut self) {
        let online = !matches!(self.status.network, Network::Offline | Network::Airplane);
        let before = self.online.replace(online);
        if online {
            if self.offline_told {
                self.network_cue(mascot::Act::Online);
            }
            self.offline_since = None;
            self.offline_told = false;
            // SAFETY: A timer on our own window.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), NETWORK_TIMER);
            }
            return;
        }
        if before == Some(true) {
            self.offline_since = Some(Instant::now());
            // Fires a tick, which reads the network again.
            // SAFETY: A timer on our own window.
            unsafe {
                SetTimer(
                    Some(self.hwnd),
                    NETWORK_TIMER,
                    OFFLINE_GRACE.as_millis() as u32,
                    None,
                );
            }
        } else if !self.offline_told
            && self
                .offline_since
                .is_some_and(|since| since.elapsed() + Duration::from_millis(250) >= OFFLINE_GRACE)
        {
            self.offline_told = true;
            // SAFETY: A timer on our own window.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), NETWORK_TIMER);
            }
            self.network_cue(mascot::Act::Offline);
        }
    }

    pub(super) fn network_cue(&mut self, act: mascot::Act) {
        let x = self
            .zones
            .iter()
            .find(|(_, _, action)| *action == Action::Network)
            .map_or(
                self.bounds.left + (self.bounds.right - self.bounds.left) / 2,
                |(left, right, _)| self.bounds.left + ((left + right) / 2.0) as i32,
            );
        self.cue = Some((act, x));
    }

    pub fn widget_media(&self) -> Option<crate::desktop_widgets::render::WidgetMedia> {
        let track = self
            .media
            .as_deref()
            .and_then(media::Watch::snapshot)
            .or_else(|| self.look.as_ref().and_then(|l| l.track.clone()))?;
        Some(crate::desktop_widgets::render::WidgetMedia {
            title: track.title,
            artist: track.artist,
            playing: track.playing,
            cover: track.artwork.as_deref().cloned(),
        })
    }

    pub fn widget_accessories(&self) -> Vec<crate::desktop_widgets::render::WidgetAccessory> {
        let Some(monitor) = &self.accessories else {
            return Vec::new();
        };
        monitor
            .snapshot()
            .devices
            .iter()
            .map(|dev| crate::desktop_widgets::render::WidgetAccessory {
                name: dev.name.clone(),
                percent: dev.percent,
                kind: match dev.kind {
                    muelle_shell::accessories::Kind::Mouse => "🖱",
                    muelle_shell::accessories::Kind::Headset => "🎧",
                    muelle_shell::accessories::Kind::Keyboard => "⌨",
                },
            })
            .collect()
    }

    pub fn widget_monitor_reading(&self) -> Option<muelle_shell::monitor::Reading> {
        self.monitor.as_ref().map(|_| self.monitor_reading)
    }

    pub fn media_control(&self, control: MediaControl) -> bool {
        let Some(media) = &self.media else {
            return false;
        };
        let Some(track) = media.snapshot() else {
            return false;
        };
        media.send(&track, control);
        true
    }
}

/// How much longer a track its player no longer reports stays shown, after
/// `gone_for` without one; `None` once the gap has lasted `TRACK_GAP`.
pub(super) fn track_gap_left(gone_for: Duration) -> Option<Duration> {
    TRACK_GAP
        .checked_sub(gone_for)
        .filter(|left| !left.is_zero())
}

fn should_sample_monitor(
    system_monitor: bool,
    is_mirror: bool,
    primary_shown: bool,
    any_mirror_shown: bool,
) -> bool {
    system_monitor && !is_mirror && (primary_shown || any_mirror_shown)
}

fn should_poll_input(shown: bool, is_mirror: bool, has_indicator: bool, enabled: bool) -> bool {
    shown && !is_mirror && has_indicator && enabled
}

#[cfg(test)]
mod input_timer_tests {
    use super::{should_poll_input, should_sample_monitor};

    #[test]
    fn polls_only_on_visible_primary_bar_when_language_indicator_is_shown() {
        // Multi-layout non-IME ("EN", "RU") and IME ("JA:あ") both have an indicator (issue #191).
        assert!(should_poll_input(true, false, true, true));
        // Single non-IME layout has no indicator: zero idle wakeups.
        assert!(!should_poll_input(true, false, false, true));
        // Hidden / auto-hidden / fullscreen bar and secondary-display mirrors do not poll.
        assert!(!should_poll_input(false, false, true, true));
        assert!(!should_poll_input(true, true, true, true));
        // Turned off in Settings (#501): no polling even with an indicator.
        assert!(!should_poll_input(true, false, true, false));
    }

    #[test]
    fn samples_monitor_when_primary_or_any_mirror_is_shown() {
        assert!(should_sample_monitor(true, false, true, false));
        assert!(should_sample_monitor(true, false, false, true));
        assert!(!should_sample_monitor(true, false, false, false));
        assert!(!should_sample_monitor(false, false, true, true));
        assert!(!should_sample_monitor(true, true, true, true));
    }
}
