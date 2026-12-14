//! Per-application WASAPI audio session enumeration and volume control.
//!
//! Queries the default render (`eRender` / `eMultimedia`) endpoint's
//! `IAudioSessionManager2` for active/inactive non-expired sessions, groups
//! multiple streams from the same process, and adjusts `ISimpleAudioVolume`.

use std::{collections::HashMap, path::Path};

use windows::{
    Win32::{
        Foundation::CloseHandle,
        Media::Audio::{
            AudioSessionStateExpired, IAudioSessionControl2, IAudioSessionManager2,
            IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eMultimedia, eRender,
        },
        System::{
            Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
    },
    core::{Interface, PWSTR},
};

/// One application (or System Sounds) with an audio session on the default output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppSession {
    pub pid: u32,
    pub name: String,
    pub percent: u8,
    pub muted: bool,
}

/// Converts a WASAPI scalar gain (`0.0..=1.0`) to an integer percentage (`0..=100`).
#[must_use]
pub fn gain_to_percent(gain: f32) -> u8 {
    (gain.clamp(0.0, 1.0) * 100.0).round() as u8
}

/// Converts a percentage (`0..=100`) to a WASAPI scalar gain (`0.0..=1.0`).
#[must_use]
pub fn percent_to_gain(percent: u8) -> f32 {
    f32::from(percent.min(100)) / 100.0
}

/// Groups multiple audio sessions sharing a PID, maps PID 0 to `"System Sounds"`,
/// and sorts alphabetically (case-insensitive) with `"System Sounds"` last.
#[must_use]
pub fn merge_sessions(raw: Vec<AppSession>) -> Vec<AppSession> {
    let mut by_pid: HashMap<u32, AppSession> = HashMap::new();
    for mut session in raw {
        if session.pid == 0 && session.name.trim().is_empty() {
            session.name = "System Sounds".to_owned();
        } else if session.name.trim().is_empty() {
            session.name = format!("App {}", session.pid);
        }
        by_pid
            .entry(session.pid)
            .and_modify(|existing| {
                if session.percent > existing.percent {
                    existing.percent = session.percent;
                }
                existing.muted &= session.muted;
                if existing.name.starts_with("App ") && !session.name.starts_with("App ") {
                    existing.name.clone_from(&session.name);
                }
            })
            .or_insert(session);
    }

    let mut merged: Vec<AppSession> = by_pid.into_values().collect();
    merged.sort_by(|a, b| {
        (a.pid == 0)
            .cmp(&(b.pid == 0))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    merged
}

/// Returns active/inactive audio sessions on the default render endpoint.
#[must_use]
pub fn active_sessions() -> Vec<AppSession> {
    // SAFETY: Read-only Core Audio enumeration on a COM-initialized UI thread.
    unsafe { read_sessions() }.unwrap_or_default()
}

/// Sets the master volume (`0..=100`) for all sessions belonging to `pid`,
/// unmuting them when `percent > 0`.
pub fn set_session_volume(pid: u32, percent: u8) -> windows::core::Result<()> {
    let gain = percent_to_gain(percent);
    // SAFETY: Mutates ISimpleAudioVolume on matching sessions on the default endpoint.
    unsafe {
        for_each_pid_session(pid, |simple| {
            simple.SetMasterVolume(gain, std::ptr::null())?;
            if percent > 0 {
                let _ = simple.SetMute(false, std::ptr::null());
            }
            Ok(())
        })
    }
}

/// Toggles mute for all sessions belonging to `pid`.
pub fn toggle_session_mute(pid: u32) -> windows::core::Result<()> {
    // SAFETY: Toggles ISimpleAudioVolume mute state on matching sessions.
    unsafe {
        let mut target_mute: Option<bool> = None;
        for_each_pid_session(pid, |simple| {
            let mute = match target_mute {
                Some(val) => val,
                None => {
                    let current = simple.GetMute()?.as_bool();
                    let next = !current;
                    target_mute = Some(next);
                    next
                }
            };
            simple.SetMute(mute, std::ptr::null())
        })
    }
}

unsafe fn default_session_manager() -> windows::core::Result<IAudioSessionManager2> {
    // SAFETY: Caller ensures COM is initialized.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        device.Activate(CLSCTX_ALL, None)
    }
}

unsafe fn read_sessions() -> windows::core::Result<Vec<AppSession>> {
    // SAFETY: Caller ensures COM is initialized.
    unsafe {
        let manager = default_session_manager()?;
        let enumerator = manager.GetSessionEnumerator()?;
        let count = enumerator.GetCount()?;
        let mut raw = Vec::new();
        for index in 0..count {
            let Ok(control) = enumerator.GetSession(index) else {
                continue;
            };
            if control.GetState().ok() == Some(AudioSessionStateExpired) {
                continue;
            }
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Ok(pid) = control2.GetProcessId() else {
                continue;
            };
            let Ok(simple) = control.cast::<ISimpleAudioVolume>() else {
                continue;
            };
            let Ok(gain) = simple.GetMasterVolume() else {
                continue;
            };
            let muted = simple.GetMute().is_ok_and(|m| m.as_bool());

            let name = resolve_session_name(&control2, pid);
            raw.push(AppSession {
                pid,
                name,
                percent: gain_to_percent(gain),
                muted,
            });
        }
        Ok(merge_sessions(raw))
    }
}

unsafe fn for_each_pid_session(
    target_pid: u32,
    mut f: impl FnMut(&ISimpleAudioVolume) -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    // SAFETY: Caller ensures COM is initialized.
    unsafe {
        let manager = default_session_manager()?;
        let enumerator = manager.GetSessionEnumerator()?;
        let count = enumerator.GetCount()?;
        for index in 0..count {
            let Ok(control) = enumerator.GetSession(index) else {
                continue;
            };
            if control.GetState().ok() == Some(AudioSessionStateExpired) {
                continue;
            }
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                continue;
            };
            if control2.GetProcessId().ok() != Some(target_pid) {
                continue;
            }
            if let Ok(simple) = control.cast::<ISimpleAudioVolume>() {
                f(&simple)?;
            }
        }
        Ok(())
    }
}

unsafe fn resolve_session_name(control2: &IAudioSessionControl2, pid: u32) -> String {
    if pid == 0 {
        return "System Sounds".to_owned();
    }
    if let Some(exe) = process_stem(pid) {
        return exe;
    }
    // SAFETY: GetDisplayName allocates via CoTaskMemAlloc and must be freed with CoTaskMemFree.
    unsafe {
        if let Ok(ptr) = control2.GetDisplayName() {
            let text = ptr.to_string().unwrap_or_default();
            CoTaskMemFree(Some(ptr.0.cast()));
            let trimmed = text.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('@') {
                return trimmed.to_owned();
            }
        }
    }
    format!("App {pid}")
}

fn process_stem(pid: u32) -> Option<String> {
    // SAFETY: OpenProcess/QueryFullProcessImageNameW with limited query rights and CloseHandle.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_percent_roundtrip() {
        assert_eq!(gain_to_percent(-0.2), 0);
        assert_eq!(gain_to_percent(0.0), 0);
        assert_eq!(gain_to_percent(0.5), 50);
        assert_eq!(gain_to_percent(1.4), 100);
        assert!((percent_to_gain(50) - 0.5).abs() < 1e-6);
        assert!((percent_to_gain(150) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn merges_duplicate_pids_and_sorts_system_sounds_last() {
        let merged = merge_sessions(vec![
            AppSession {
                pid: 0,
                name: String::new(),
                percent: 80,
                muted: false,
            },
            AppSession {
                pid: 200,
                name: "Spotify".into(),
                percent: 40,
                muted: true,
            },
            AppSession {
                pid: 200,
                name: "Spotify".into(),
                percent: 75,
                muted: false,
            },
            AppSession {
                pid: 100,
                name: "brave".into(),
                percent: 60,
                muted: false,
            },
        ]);

        assert_eq!(
            merged,
            vec![
                AppSession {
                    pid: 100,
                    name: "brave".into(),
                    percent: 60,
                    muted: false,
                },
                AppSession {
                    pid: 200,
                    name: "Spotify".into(),
                    percent: 75,
                    muted: false,
                },
                AppSession {
                    pid: 0,
                    name: "System Sounds".into(),
                    percent: 80,
                    muted: false,
                },
            ]
        );
    }
}
