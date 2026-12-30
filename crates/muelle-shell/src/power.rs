//! Power and memory usage (plan section 8).
//!
//! - **EcoQoS** (Windows 11 efficiency mode): the scheduler runs the thread on
//!   efficiency cores at a lower frequency. This suits background dock work
//!   (window tracking and recomposition), but not animations, so it is toggled
//!   as needed.
//! - **Memory trimming**: an idle dock rarely touches most of its pages, so
//!   returning them to the system frees RAM for other apps. If needed again,
//!   they can be restored from the standby list in microseconds.

use std::{
    ffi::c_void,
    mem::size_of,
    sync::atomic::{AtomicU8, Ordering},
};
use windows::Win32::System::{
    ProcessStatus::{EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
    SystemServices::GUID_POWER_SAVING_STATUS,
    Threading::{
        GetCurrentProcess, GetCurrentThread, IDLE_PRIORITY_CLASS, MEMORY_PRIORITY_INFORMATION,
        MEMORY_PRIORITY_LOW, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        ProcessMemoryPriority, ProcessPowerThrottling, SetPriorityClass, SetProcessInformation,
        SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
        ThreadPowerThrottling,
    },
};
use windows::core::GUID;

/// The newer notification distinguishes standard and high-savings modes.
const GUID_ENERGY_SAVER_STATUS: GUID = GUID::from_u128(0x550e8400_e29b_41d4_a716_446655440000);
const UNKNOWN: u8 = 0;
const BATTERY_OFF: u8 = 1;
const BATTERY_ON: u8 = 2;
const ENERGY_OFF: u8 = 3;
const ENERGY_ON: u8 = 4;
static SAVER: SaverState = SaverState(AtomicU8::new(UNKNOWN));

struct SaverState(AtomicU8);

impl SaverState {
    fn update(&self, setting: GUID, value: u32) {
        let next = match (setting, value) {
            (GUID_ENERGY_SAVER_STATUS, 0) => ENERGY_OFF,
            (GUID_ENERGY_SAVER_STATUS, 1 | 2) => ENERGY_ON,
            (GUID_POWER_SAVING_STATUS, 0) => BATTERY_OFF,
            (GUID_POWER_SAVING_STATUS, 1) => BATTERY_ON,
            _ => return,
        };
        // Once the modern source is available, a legacy notification cannot
        // overwrite it. Windows can deliver both to each registered window.
        let _ = self
            .0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                (next >= ENERGY_OFF || current < ENERGY_OFF).then_some(next)
            });
    }

    fn get(&self) -> Option<bool> {
        match self.0.load(Ordering::Relaxed) {
            BATTERY_OFF | ENERGY_OFF => Some(false),
            BATTERY_ON | ENERGY_ON => Some(true),
            _ => None,
        }
    }
}

/// The last state supplied by Windows, or None before the initial notification.
pub(crate) fn notified_saver_state() -> Option<bool> {
    SAVER.get()
}

/// Records the DWORD carried by a PBT_POWERSETTINGCHANGE notification before
/// any redraw is deferred. This preserves the modern energy-saver state
/// instead of replacing it with the legacy battery-saver snapshot.
///
/// # Safety
/// `data` must be the live LPARAM Windows supplied for PBT_POWERSETTINGCHANGE.
/// Its pointed-to POWERBROADCAST_SETTING must remain valid during this call.
pub unsafe fn power_setting_changed(data: windows::Win32::Foundation::LPARAM) {
    // SAFETY: This function's caller guarantees the notification's lifetime.
    if let Some((setting, value)) = unsafe { saver_notification(data) } {
        SAVER.update(setting, value);
    }
}

unsafe fn saver_notification(data: windows::Win32::Foundation::LPARAM) -> Option<(GUID, u32)> {
    use windows::Win32::System::Power::POWERBROADCAST_SETTING;
    if data.0 == 0 {
        return None;
    }
    let setting = data.0 as *const POWERBROADCAST_SETTING;
    // SAFETY: The caller supplies the live broadcast structure. DataLength
    // guards reading the DWORD; read_unaligned handles the packed layout.
    unsafe {
        let guid = std::ptr::addr_of!((*setting).PowerSetting).read_unaligned();
        let size = std::ptr::addr_of!((*setting).DataLength).read_unaligned();
        if size == size_of::<u32>() as u32 {
            let value = std::ptr::addr_of!((*setting).Data)
                .cast::<u32>()
                .read_unaligned();
            return Some((guid, value));
        }
    }
    None
}

pub fn set_thread_efficiency(enabled: bool) {
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enabled {
            THREAD_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    // SAFETY: The structure has its size initialized; if unsupported, the call
    // fails without effect.
    unsafe {
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&raw const state).cast::<c_void>(),
            size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

pub fn trim_memory() {
    // SAFETY: Trims this process's own working set.
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Configures a process that only waits (the watchdog) with EcoQoS, minimum
/// CPU priority, and low-priority memory that the system can reclaim first.
pub fn run_as_background_process() {
    let throttling = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    };
    let memory = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: MEMORY_PRIORITY_LOW,
    };
    // SAFETY: The structures have their sizes initialized and target this
    // process; a failure leaves the default settings unchanged.
    unsafe {
        let process = GetCurrentProcess();
        let _ = SetProcessInformation(
            process,
            ProcessPowerThrottling,
            (&raw const throttling).cast::<c_void>(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        let _ = SetProcessInformation(
            process,
            ProcessMemoryPriority,
            (&raw const memory).cast::<c_void>(),
            size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        );
        let _ = SetPriorityClass(process, IDLE_PRIORITY_CLASS);
    }
    trim_memory();
}

/// Tells a window, with `WM_POWERBROADCAST` / `PBT_APMPOWERSTATUSCHANGE`, when
/// energy saver (battery saver on Windows 10) turns on or off: Windows then
/// stops or resumes see-through effects, and glass must follow. Plugging the
/// charger in or out already arrives as `PBT_APMPOWERSTATUSCHANGE`, but
/// turning the saver on by hand does not always.
///
/// Direct callbacks update the shared state before requesting a redraw. They
/// also supply the current value at registration, independently of the window's
/// message queue. Older systems retain the window-notification fallback.
/// No polling, extra timer or application-owned worker thread.
pub struct SaverWatch(Vec<SaverRegistration>);

struct SaverRegistration {
    handle: windows::Win32::System::Power::HPOWERNOTIFY,
    callback: bool,
}

unsafe extern "system" fn saver_changed(
    context: *const c_void,
    kind: u32,
    data: *const c_void,
) -> u32 {
    use windows::Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::{
            PBT_APMPOWERSTATUSCHANGE, PBT_POWERSETTINGCHANGE, PostMessageW, WM_POWERBROADCAST,
        },
    };
    if kind == PBT_POWERSETTINGCHANGE {
        // SAFETY: Windows supplies the setting payload for this callback only.
        if let Some((setting, value)) = unsafe { saver_notification(LPARAM(data as isize)) } {
            SAVER.update(setting, value);
            if !context.is_null() {
                // Context is an HWND value, never a pointer into a window or
                // Rust object. No COM, UI borrow or synchronous send here.
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(context.cast_mut())),
                        WM_POWERBROADCAST,
                        WPARAM(PBT_APMPOWERSTATUSCHANGE as usize),
                        LPARAM(0),
                    );
                }
            }
        }
    }
    0
}

impl SaverWatch {
    #[must_use]
    pub fn new(hwnd: isize) -> Self {
        use windows::Win32::{
            Foundation::{ERROR_SUCCESS, HANDLE},
            System::Power::{
                DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, HPOWERNOTIFY, PowerSettingRegisterNotification,
                RegisterPowerSettingNotification,
            },
            UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, DEVICE_NOTIFY_WINDOW_HANDLE},
        };
        let handles = [GUID_ENERGY_SAVER_STATUS, GUID_POWER_SAVING_STATUS]
            .iter()
            .filter_map(|setting| {
                let subscription = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
                    Callback: Some(saver_changed),
                    Context: hwnd as *mut c_void,
                };
                let mut handle = std::ptr::null_mut();
                // SAFETY: Windows copies the callback and opaque HWND value.
                // Both remain valid without referencing this stack structure.
                if unsafe {
                    PowerSettingRegisterNotification(
                        setting,
                        DEVICE_NOTIFY_CALLBACK,
                        HANDLE((&raw const subscription).cast_mut().cast()),
                        &mut handle,
                    )
                } == ERROR_SUCCESS
                {
                    return Some(SaverRegistration {
                        handle: HPOWERNOTIFY(handle as isize),
                        callback: true,
                    });
                }
                // SAFETY: `hwnd` is the caller's live window; an unknown
                // setting on an older Windows just fails.
                unsafe {
                    RegisterPowerSettingNotification(
                        HANDLE(hwnd as *mut c_void),
                        setting,
                        DEVICE_NOTIFY_WINDOW_HANDLE,
                    )
                }
                .ok()
                .map(|handle| SaverRegistration {
                    handle,
                    callback: false,
                })
            })
            .collect();
        Self(handles)
    }
}

impl Drop for SaverWatch {
    fn drop(&mut self) {
        for registration in self.0.drain(..) {
            // SAFETY: Registered in `new` and released once.
            unsafe {
                if registration.callback {
                    let _ = windows::Win32::System::Power::PowerSettingUnregisterNotification(
                        registration.handle,
                    );
                } else {
                    let _ = windows::Win32::System::Power::UnregisterPowerSettingNotification(
                        registration.handle,
                    );
                }
            }
        }
    }
}

/// Windows power mode exposed in the menu bar's battery popover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerMode {
    Efficiency,
    Balanced,
    Performance,
}

const OVERLAY_EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const OVERLAY_BALANCED: GUID = GUID::zeroed();
const OVERLAY_PERFORMANCE: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);

const SCHEME_POWER_SAVER: GUID = GUID::from_u128(0xa1841308_3541_4fab_bc81_f71556f20b4a);
const SCHEME_BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
const SCHEME_HIGH_PERFORMANCE: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);

const fn overlay_guid(mode: PowerMode) -> GUID {
    match mode {
        PowerMode::Efficiency => OVERLAY_EFFICIENCY,
        PowerMode::Balanced => OVERLAY_BALANCED,
        PowerMode::Performance => OVERLAY_PERFORMANCE,
    }
}

const fn scheme_guid(mode: PowerMode) -> GUID {
    match mode {
        PowerMode::Efficiency => SCHEME_POWER_SAVER,
        PowerMode::Balanced => SCHEME_BALANCED,
        PowerMode::Performance => SCHEME_HIGH_PERFORMANCE,
    }
}

fn power_mode_from_guid(guid: GUID) -> Option<PowerMode> {
    if guid == OVERLAY_EFFICIENCY || guid == SCHEME_POWER_SAVER {
        Some(PowerMode::Efficiency)
    } else if guid == OVERLAY_BALANCED || guid == SCHEME_BALANCED {
        Some(PowerMode::Balanced)
    } else if guid == OVERLAY_PERFORMANCE || guid == SCHEME_HIGH_PERFORMANCE {
        Some(PowerMode::Performance)
    } else {
        None
    }
}

type GetOverlayFn = unsafe extern "system" fn(*mut GUID) -> u32;
type SetOverlayFn = unsafe extern "system" fn(*const GUID) -> u32;

struct OverlayProcs {
    get: Option<GetOverlayFn>,
    set: Option<SetOverlayFn>,
}

fn overlay_procs() -> &'static OverlayProcs {
    use std::sync::OnceLock;
    use windows::{
        Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW},
        core::{s, w},
    };
    static PROCS: OnceLock<OverlayProcs> = OnceLock::new();
    PROCS.get_or_init(|| {
        // SAFETY: `powrprof.dll` is a standard Windows system library; keeping
        // the module handle loaded for the process lifetime is intentional.
        let Ok(module) = (unsafe { LoadLibraryW(w!("powrprof.dll")) }) else {
            return OverlayProcs {
                get: None,
                set: None,
            };
        };
        // SAFETY: Signatures match Windows' undocumented `PowerGetEffectiveOverlayScheme`
        // and `PowerSetActiveOverlayScheme` exports (`DWORD WINAPI (*)(GUID*)`).
        unsafe {
            let get = GetProcAddress(module, s!("PowerGetEffectiveOverlayScheme")).map(|p| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, GetOverlayFn>(p)
            });
            let set = GetProcAddress(module, s!("PowerSetActiveOverlayScheme")).map(|p| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, SetOverlayFn>(p)
            });
            OverlayProcs { get, set }
        }
    })
}

fn active_scheme_guid() -> Option<GUID> {
    use windows::Win32::{
        Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree},
        System::Power::PowerGetActiveScheme,
    };
    let mut ptr: *mut GUID = std::ptr::null_mut();
    // SAFETY: `ptr` receives a `LocalAlloc`-allocated GUID that we free below.
    let ok = unsafe { PowerGetActiveScheme(None, &mut ptr) } == ERROR_SUCCESS;
    if !ok || ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is non-null and valid until `LocalFree`.
    let guid = unsafe { *ptr };
    // SAFETY: `ptr` was allocated by `PowerGetActiveScheme`.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(ptr.cast())));
    }
    Some(guid)
}

fn effective_overlay_guid() -> Option<GUID> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    let get = overlay_procs().get?;
    let mut guid = GUID::zeroed();
    // SAFETY: `guid` is a valid out-pointer for the overlay GUID.
    (unsafe { get(&mut guid) } == ERROR_SUCCESS.0).then_some(guid)
}

fn resolve_power_mode(active_scheme: Option<GUID>, overlay: Option<GUID>) -> Option<PowerMode> {
    match active_scheme {
        Some(scheme) if scheme == SCHEME_BALANCED => overlay
            .and_then(power_mode_from_guid)
            .or(Some(PowerMode::Balanced)),
        Some(scheme) => {
            power_mode_from_guid(scheme).or_else(|| overlay.and_then(power_mode_from_guid))
        }
        None => overlay.and_then(power_mode_from_guid),
    }
}

/// Reads the current Windows power mode (base scheme checked first so
/// non-Balanced schemes are not masked by a zeroed Balanced overlay).
#[must_use]
pub fn active_power_mode() -> Option<PowerMode> {
    let scheme = active_scheme_guid();
    if scheme.is_some_and(|s| s != SCHEME_BALANCED) {
        return resolve_power_mode(scheme, None);
    }
    resolve_power_mode(scheme, effective_overlay_guid())
}

/// Sets the Windows power mode (overlay scheme when on Balanced, or legacy scheme fallback).
pub fn set_power_mode(mode: PowerMode) -> bool {
    use windows::Win32::{Foundation::ERROR_SUCCESS, System::Power::PowerSetActiveScheme};
    if let Some(set) = overlay_procs().set {
        if active_scheme_guid() != Some(SCHEME_BALANCED) {
            // SAFETY: `SCHEME_BALANCED` is a valid `GUID` on the stack for the call.
            let _ = unsafe { PowerSetActiveScheme(None, Some(&SCHEME_BALANCED)) };
        }
        let guid = overlay_guid(mode);
        // SAFETY: `guid` points to a valid `GUID` on the stack for the call.
        if unsafe { set(&guid) } == ERROR_SUCCESS.0 {
            return true;
        }
    }
    let guid = scheme_guid(mode);
    // SAFETY: `guid` points to a valid `GUID` on the stack for the call.
    (unsafe { PowerSetActiveScheme(None, Some(&guid)) }) == ERROR_SUCCESS
}

/// The memory a process keeps for itself, in bytes.
#[must_use]
pub fn private_bytes(process: windows::Win32::Foundation::HANDLE) -> Option<usize> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: Read-only query into a structure of the stated size.
    unsafe { GetProcessMemoryInfo(process, (&raw mut counters).cast(), counters.cb) }
        .is_ok()
        .then_some(counters.PrivateUsage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Hidden test-owned window; synthetic notifications do not change Windows power settings"]
    fn callback_updates_state_before_posting_redraw_and_never_forwards_payload_pointer()
    -> windows::core::Result<()> {
        use windows::Win32::{
            Foundation::{HWND, WPARAM},
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, MSG, PBT_APMPOWERSTATUSCHANGE,
                PBT_POWERSETTINGCHANGE, PM_REMOVE, PeekMessageW, WINDOW_EX_STYLE,
                WM_POWERBROADCAST, WS_POPUP,
            },
        };
        use windows::core::w;
        struct Fixture(HWND, u8);
        impl Drop for Fixture {
            fn drop(&mut self) {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
                SAVER.0.store(self.1, Ordering::Relaxed);
            }
        }
        let fixture = Fixture(
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("Muelle power test"),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    None,
                    None,
                )?
            },
            SAVER.0.load(Ordering::Relaxed),
        );
        #[repr(C)]
        struct Payload {
            setting: GUID,
            length: u32,
            value: u32,
        }
        for (value, enabled) in [(1, true), (0, false)] {
            let payload = Payload {
                setting: GUID_ENERGY_SAVER_STATUS,
                length: 4,
                value,
            };
            unsafe {
                saver_changed(
                    fixture.0.0.cast_const(),
                    PBT_POWERSETTINGCHANGE,
                    (&raw const payload).cast(),
                );
            }
            assert_eq!(notified_saver_state(), Some(enabled));
            let mut message = MSG::default();
            assert!(
                unsafe {
                    PeekMessageW(
                        &mut message,
                        Some(fixture.0),
                        WM_POWERBROADCAST,
                        WM_POWERBROADCAST,
                        PM_REMOVE,
                    )
                }
                .as_bool()
            );
            assert_eq!(message.wParam, WPARAM(PBT_APMPOWERSTATUSCHANGE as usize));
            assert_eq!(message.lParam.0, 0);
        }
        Ok(())
    }

    #[test]
    #[ignore = "Read-only native power subscriptions; no settings changes or windows"]
    fn native_callbacks_supply_initial_state_without_a_window_message_loop() {
        use std::time::{Duration, Instant};
        for _ in 0..3 {
            SAVER.0.store(UNKNOWN, Ordering::Relaxed);
            let watch = SaverWatch::new(0);
            assert!(watch.0.iter().any(|registration| registration.callback));
            let end = Instant::now() + Duration::from_secs(2);
            while SAVER.get().is_none() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                SAVER.get().is_some(),
                "Windows did not supply its current saver state"
            );
            let current = SAVER.0.load(Ordering::Relaxed);
            drop(watch);
            if current >= ENERGY_OFF {
                // Simulate a stale startup cache, without changing Windows.
                SAVER.0.store(
                    if current == ENERGY_OFF {
                        ENERGY_ON
                    } else {
                        ENERGY_OFF
                    },
                    Ordering::Relaxed,
                );
                let _watch = SaverWatch::new(0);
                let end = Instant::now() + Duration::from_secs(2);
                while SAVER.0.load(Ordering::Relaxed) != current && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(SAVER.0.load(Ordering::Relaxed), current);
            }
        }
    }

    #[test]
    fn saver_notifications_follow_standard_high_savings_and_off() {
        let state = SaverState(AtomicU8::new(UNKNOWN));
        assert_eq!(state.get(), None);
        for (value, enabled) in [(0, false), (1, true), (2, true), (0, false)] {
            state.update(GUID_ENERGY_SAVER_STATUS, value);
            assert_eq!(state.get(), Some(enabled));
        }
    }

    #[test]
    fn legacy_notifications_cannot_override_the_modern_saver_status() {
        let state = SaverState(AtomicU8::new(UNKNOWN));
        state.update(GUID_POWER_SAVING_STATUS, 1);
        assert_eq!(state.get(), Some(true));
        state.update(GUID_POWER_SAVING_STATUS, 0);
        assert_eq!(state.get(), Some(false));
        state.update(GUID_ENERGY_SAVER_STATUS, 1);
        state.update(GUID_POWER_SAVING_STATUS, 0);
        assert_eq!(state.get(), Some(true));
        state.update(GUID_ENERGY_SAVER_STATUS, 0);
        state.update(GUID_POWER_SAVING_STATUS, 1);
        assert_eq!(state.get(), Some(false));
    }

    #[test]
    fn unknown_guids_and_values_preserve_the_last_known_status() {
        let state = SaverState(AtomicU8::new(UNKNOWN));
        state.update(GUID::zeroed(), 1);
        state.update(GUID_ENERGY_SAVER_STATUS, 99);
        assert_eq!(state.get(), None);
        state.update(GUID_ENERGY_SAVER_STATUS, 1);
        state.update(GUID_POWER_SAVING_STATUS, 99);
        assert_eq!(state.get(), Some(true));
    }

    #[test]
    fn notification_reader_checks_the_length_and_reads_the_dword() {
        use windows::Win32::{Foundation::LPARAM, System::Power::POWERBROADCAST_SETTING};
        #[repr(C)]
        struct Message {
            setting: GUID,
            length: u32,
            value: u32,
        }
        let message = Message {
            setting: GUID_ENERGY_SAVER_STATUS,
            length: 4,
            value: 2,
        };
        let data = LPARAM((&raw const message).cast::<POWERBROADCAST_SETTING>() as isize);
        // SAFETY: The fixture includes the complete header and DWORD payload.
        assert_eq!(
            unsafe { saver_notification(data) },
            Some((GUID_ENERGY_SAVER_STATUS, 2))
        );
        let short = Message {
            length: 1,
            ..message
        };
        let data = LPARAM((&raw const short).cast::<POWERBROADCAST_SETTING>() as isize);
        // SAFETY: The fixture remains live and contains the complete header.
        assert_eq!(unsafe { saver_notification(data) }, None);
        // SAFETY: Null is explicitly accepted as an absent notification.
        assert_eq!(unsafe { saver_notification(LPARAM(0)) }, None);
    }
}

#[cfg(test)]
mod power_mode_tests {
    use super::*;

    #[test]
    fn power_mode_round_trips_overlay_and_legacy_guids() {
        assert_eq!(
            power_mode_from_guid(OVERLAY_EFFICIENCY),
            Some(PowerMode::Efficiency)
        );
        assert_eq!(
            power_mode_from_guid(OVERLAY_BALANCED),
            Some(PowerMode::Balanced)
        );
        assert_eq!(
            power_mode_from_guid(OVERLAY_PERFORMANCE),
            Some(PowerMode::Performance)
        );
        assert_eq!(
            power_mode_from_guid(SCHEME_POWER_SAVER),
            Some(PowerMode::Efficiency)
        );
        assert_eq!(
            power_mode_from_guid(SCHEME_BALANCED),
            Some(PowerMode::Balanced)
        );
        assert_eq!(
            power_mode_from_guid(SCHEME_HIGH_PERFORMANCE),
            Some(PowerMode::Performance)
        );
        assert_eq!(power_mode_from_guid(GUID::from_u128(0x1234)), None);
        assert_eq!(overlay_guid(PowerMode::Efficiency), OVERLAY_EFFICIENCY);
        assert_eq!(overlay_guid(PowerMode::Balanced), OVERLAY_BALANCED);
        assert_eq!(overlay_guid(PowerMode::Performance), OVERLAY_PERFORMANCE);
    }

    #[test]
    fn resolve_power_mode_prefers_non_balanced_base_scheme_over_zeroed_overlay() {
        assert_eq!(
            resolve_power_mode(Some(SCHEME_HIGH_PERFORMANCE), Some(OVERLAY_BALANCED)),
            Some(PowerMode::Performance)
        );
        assert_eq!(
            resolve_power_mode(Some(SCHEME_POWER_SAVER), Some(OVERLAY_BALANCED)),
            Some(PowerMode::Efficiency)
        );
        assert_eq!(
            resolve_power_mode(Some(SCHEME_BALANCED), Some(OVERLAY_EFFICIENCY)),
            Some(PowerMode::Efficiency)
        );
        assert_eq!(
            resolve_power_mode(Some(SCHEME_BALANCED), Some(OVERLAY_BALANCED)),
            Some(PowerMode::Balanced)
        );
        assert_eq!(
            resolve_power_mode(None, Some(OVERLAY_PERFORMANCE)),
            Some(PowerMode::Performance)
        );
    }
}
