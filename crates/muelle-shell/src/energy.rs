//! On-demand per-app CPU/energy usage sampler for the menu bar's battery popover.
//!
//! Only samples while the popover is open; zero background threads or timers
//! run while the popover is closed.

use std::{collections::HashMap, mem::size_of, time::Instant};

use windows::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        SystemInformation::{GetSystemInfo, SYSTEM_INFO},
        Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

const MAX_CONSUMERS: usize = 3;
const MIN_CPU_PERCENT: f64 = 1.5;

/// An app using significant CPU while the battery popover is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEnergy {
    pub name: String,
    pub cpu_percent: u8,
}

/// Samples per-process CPU time deltas between consecutive calls.
#[derive(Debug, Default)]
pub struct EnergySampler {
    last: Option<(Instant, Vec<(u32, u64)>)>,
    logical_cpus: u32,
}

impl EnergySampler {
    /// Takes a snapshot and returns the top CPU-consuming apps since the
    /// previous call. Returns `None` on the first (baseline) call.
    pub fn sample(&mut self) -> Option<Vec<AppEnergy>> {
        if self.logical_cpus == 0 {
            self.logical_cpus = logical_cpu_count();
        }
        let now = Instant::now();
        let curr = snapshot_processes();
        let next_prev: Vec<(u32, u64)> = curr.iter().map(|&(pid, _, ticks)| (pid, ticks)).collect();
        let result = self.last.as_ref().map(|(prev_at, prev)| {
            let elapsed_100ns = (now.duration_since(*prev_at).as_nanos() / 100) as u64;
            rank_consumers(
                prev,
                &curr,
                elapsed_100ns,
                self.logical_cpus,
                MAX_CONSUMERS,
                MIN_CPU_PERCENT,
            )
        });
        self.last = Some((now, next_prev));
        result
    }

    /// Clears the baseline snapshot.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Handle was opened by Win32 and is closed once on drop.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn logical_cpu_count() -> u32 {
    let mut info = SYSTEM_INFO::default();
    // SAFETY: `info` is a valid out-struct for `GetSystemInfo`.
    unsafe { GetSystemInfo(&mut info) };
    info.dwNumberOfProcessors.max(1)
}

const fn filetime_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn snapshot_processes() -> Vec<(u32, String, u64)> {
    // SAFETY: Toolhelp snapshot of all processes; closed by `HandleGuard`.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return Vec::new();
    };
    let _snap_guard = HandleGuard(snap);
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `snap` is a valid snapshot and `entry.dwSize` is initialized.
    if unsafe { Process32FirstW(snap, &mut entry) }.is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    loop {
        let pid = entry.th32ProcessID;
        if pid != 0 && pid != 4 {
            // SAFETY: Read-only limited query; closed by `HandleGuard`.
            if let Ok(proc_handle) =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            {
                let _proc_guard = HandleGuard(proc_handle);
                let (mut creation, mut exit, mut kernel, mut user) = (
                    FILETIME::default(),
                    FILETIME::default(),
                    FILETIME::default(),
                    FILETIME::default(),
                );
                // SAFETY: `proc_handle` is valid and all four `FILETIME` pointers are stack-local.
                if unsafe {
                    GetProcessTimes(
                        proc_handle,
                        &mut creation,
                        &mut exit,
                        &mut kernel,
                        &mut user,
                    )
                }
                .is_ok()
                {
                    let len = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    let ticks = filetime_u64(kernel).saturating_add(filetime_u64(user));
                    out.push((pid, exe, ticks));
                }
            }
        }
        // SAFETY: `snap` and `entry` remain valid for the enumeration loop.
        if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
            break;
        }
    }
    out
}

fn rank_consumers(
    prev: &[(u32, u64)],
    curr: &[(u32, String, u64)],
    elapsed_100ns: u64,
    logical_cpus: u32,
    max_items: usize,
    min_percent: f64,
) -> Vec<AppEnergy> {
    if elapsed_100ns == 0 || logical_cpus == 0 || max_items == 0 {
        return Vec::new();
    }
    let prev_map: HashMap<u32, u64> = prev.iter().copied().collect();
    let mut by_app: HashMap<String, u64> = HashMap::new();
    for (pid, exe, ticks) in curr {
        let Some(&prev_ticks) = prev_map.get(pid) else {
            continue;
        };
        let Some(delta) = ticks.checked_sub(prev_ticks) else {
            continue;
        };
        if delta == 0 {
            continue;
        }
        let app = friendly_app_name(exe);
        *by_app.entry(app).or_insert(0) += delta;
    }

    let denom = elapsed_100ns as f64 * f64::from(logical_cpus);
    let mut ranked: Vec<AppEnergy> = by_app
        .into_iter()
        .filter_map(|(name, ticks)| {
            let pct = (ticks as f64 / denom) * 100.0;
            (pct >= min_percent).then(|| AppEnergy {
                name,
                cpu_percent: (pct.round() as u32).clamp(1, 100) as u8,
            })
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.cpu_percent
            .cmp(&a.cpu_percent)
            .then_with(|| a.name.cmp(&b.name))
    });
    ranked.truncate(max_items);
    ranked
}

fn friendly_app_name(exe: &str) -> String {
    let file = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    let base = file
        .strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .unwrap_or(file);
    match base.to_ascii_lowercase().as_str() {
        "chrome" => return "Google Chrome".to_owned(),
        "msedge" => return "Microsoft Edge".to_owned(),
        "firefox" => return "Firefox".to_owned(),
        "brave" => return "Brave".to_owned(),
        "opera" => return "Opera".to_owned(),
        "code" => return "Visual Studio Code".to_owned(),
        "cursor" => return "Cursor".to_owned(),
        "spotify" => return "Spotify".to_owned(),
        "discord" => return "Discord".to_owned(),
        "slack" => return "Slack".to_owned(),
        "teams" | "ms-teams" => return "Microsoft Teams".to_owned(),
        "explorer" => return "File Explorer".to_owned(),
        "windowsterminal" => return "Terminal".to_owned(),
        "devenv" => return "Visual Studio".to_owned(),
        "rust-analyzer" => return "rust-analyzer".to_owned(),
        "muelle" => return "Muelle".to_owned(),
        _ => {}
    }
    base.split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rank_consumers_aggregates_by_app_filters_threshold_and_handles_edge_cases() {
        let prev = vec![(10, 100), (11, 200), (20, 500), (30, 900), (40, 100)];
        let curr = vec![
            (10, "chrome.exe".into(), 2_000_100),  // 5% on 4 cpus
            (11, "chrome.exe".into(), 2_000_200),  // +5% => Chrome = 10%
            (20, "Code.exe".into(), 800_500),      // 2% on 4 cpus
            (30, "reused.exe".into(), 100),        // PID reused (curr < prev) -> ignored
            (40, "idle_app.exe".into(), 100_100),  // 0.25% -> below 1.5% threshold
            (50, "new_app.exe".into(), 5_000_000), // not in prev -> ignored
        ];
        // elapsed = 1.0s = 10_000_000 100ns ticks, 4 logical CPUs => denom = 40_000_000
        let ranked = rank_consumers(&prev, &curr, 10_000_000, 4, 3, 1.5);
        assert_eq!(
            ranked,
            vec![
                AppEnergy {
                    name: "Google Chrome".into(),
                    cpu_percent: 10
                },
                AppEnergy {
                    name: "Visual Studio Code".into(),
                    cpu_percent: 2
                },
            ]
        );
        assert!(rank_consumers(&prev, &curr, 0, 4, 3, 1.5).is_empty());
        assert!(rank_consumers(&prev, &curr, 10_000_000, 0, 3, 1.5).is_empty());
    }

    #[test]
    fn friendly_app_name_normalizes_common_and_generic_executables() {
        assert_eq!(friendly_app_name("chrome.exe"), "Google Chrome");
        assert_eq!(friendly_app_name("msedge.exe"), "Microsoft Edge");
        assert_eq!(friendly_app_name("Code.exe"), "Visual Studio Code");
        assert_eq!(friendly_app_name("spotify.exe"), "Spotify");
        assert_eq!(friendly_app_name("my_tool.exe"), "My Tool");
    }
}
