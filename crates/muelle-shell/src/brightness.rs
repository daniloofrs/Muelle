//! Display brightness reading and adjustment via DDC/CI (`dxva2`) for
//! external monitors with fallback to `\\.\LCD` (`IOCTL_VIDEO_*_DISPLAY_BRIGHTNESS`)
//! for internal laptop panels.

use windows::Win32::{
    Devices::Display::{
        DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
        GetPhysicalMonitorsFromHMONITOR, PHYSICAL_MONITOR, SetMonitorBrightness,
    },
    Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, POINT},
    Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint},
    Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    },
    System::IO::DeviceIoControl,
};
use windows::core::w;

const IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS: u32 = 0x0023_0498;
const IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS: u32 = 0x0023_049C;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DisplayBrightness {
    display_policy: u8,
    ac_brightness: u8,
    dc_brightness: u8,
}

/// Normalizes a raw DDC/CI brightness value (`min..=max`) to `0..=100`.
#[must_use]
pub fn normalize_ddc(current: u32, min: u32, max: u32) -> u8 {
    if max <= min {
        return 0;
    }
    let clamped = current.clamp(min, max);
    let span = max - min;
    (((u64::from(clamped - min) * 100) + u64::from(span / 2)) / u64::from(span)).min(100) as u8
}

/// Maps a `0..=100` percentage back into a DDC/CI `min..=max` range.
#[must_use]
pub fn denormalize_ddc(percent: u8, min: u32, max: u32) -> u32 {
    if max <= min {
        return min;
    }
    let p = u64::from(percent.min(100));
    let span = u64::from(max - min);
    min + ((p * span + 50) / 100) as u32
}

/// Reads the current brightness (`0..=100`) of the display at `monitor_point`.
#[must_use]
pub fn get_brightness(monitor_point: POINT) -> Option<u8> {
    ddc_get(monitor_point).or_else(lcd_get)
}

/// Sets the brightness (`0..=100`) of the display at `monitor_point`.
pub fn set_brightness(monitor_point: POINT, percent: u8) -> bool {
    let clamped = percent.min(100);
    ddc_set(monitor_point, clamped) || lcd_set(clamped)
}

fn physical_monitors_at(point: POINT) -> Option<Vec<PHYSICAL_MONITOR>> {
    // SAFETY: Standard Win32 monitor + dxva2 physical monitor enumeration.
    unsafe {
        let hmon = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        if hmon.is_invalid() {
            return None;
        }
        let mut count = 0u32;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count).is_err() || count == 0 {
            return None;
        }
        let mut monitors = vec![PHYSICAL_MONITOR::default(); count as usize];
        if GetPhysicalMonitorsFromHMONITOR(hmon, &mut monitors).is_err() {
            return None;
        }
        Some(monitors)
    }
}

fn ddc_get(point: POINT) -> Option<u8> {
    let monitors = physical_monitors_at(point)?;
    let mut result = None;
    for mon in &monitors {
        let mut min = 0u32;
        let mut cur = 0u32;
        let mut max = 0u32;
        // SAFETY: `mon.hPhysicalMonitor` is a valid handle returned by GetPhysicalMonitorsFromHMONITOR.
        if unsafe { GetMonitorBrightness(mon.hPhysicalMonitor, &mut min, &mut cur, &mut max) != 0 }
            && max > min
        {
            result = Some(normalize_ddc(cur, min, max));
            break;
        }
    }
    // SAFETY: Frees all handles returned by GetPhysicalMonitorsFromHMONITOR.
    unsafe {
        let _ = DestroyPhysicalMonitors(&monitors);
    }
    result
}

fn ddc_set(point: POINT, percent: u8) -> bool {
    let Some(monitors) = physical_monitors_at(point) else {
        return false;
    };
    let mut any_ok = false;
    for mon in &monitors {
        let mut min = 0u32;
        let mut cur = 0u32;
        let mut max = 0u32;
        // SAFETY: `mon.hPhysicalMonitor` is valid until DestroyPhysicalMonitors below.
        unsafe {
            if GetMonitorBrightness(mon.hPhysicalMonitor, &mut min, &mut cur, &mut max) != 0
                && max > min
            {
                let target = denormalize_ddc(percent, min, max);
                if SetMonitorBrightness(mon.hPhysicalMonitor, target) != 0 {
                    any_ok = true;
                }
            }
        }
    }
    // SAFETY: Frees all handles returned by GetPhysicalMonitorsFromHMONITOR.
    unsafe {
        let _ = DestroyPhysicalMonitors(&monitors);
    }
    any_ok
}

fn open_lcd(write: bool) -> Option<HANDLE> {
    let access = if write {
        GENERIC_READ.0 | GENERIC_WRITE.0
    } else {
        GENERIC_READ.0
    };
    // SAFETY: Opens the standard Windows LCD brightness device if present.
    unsafe {
        CreateFileW(
            w!("\\\\.\\LCD"),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()
    }
}

fn lcd_get() -> Option<u8> {
    let handle = open_lcd(false)?;
    let mut data = DisplayBrightness::default();
    let mut bytes = 0u32;
    // SAFETY: `handle` is open and `data` is a 3-byte POD output buffer.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            None,
            0,
            Some((&raw mut data).cast()),
            std::mem::size_of::<DisplayBrightness>() as u32,
            Some(&mut bytes),
            None,
        )
        .is_ok()
    };
    // SAFETY: Closes our opened handle.
    unsafe {
        let _ = CloseHandle(handle);
    }
    if !ok || bytes < 3 {
        return None;
    }
    let val = if data.display_policy == 2 {
        data.dc_brightness
    } else {
        data.ac_brightness
    };
    Some(val.min(100))
}

fn lcd_set(percent: u8) -> bool {
    let Some(handle) = open_lcd(true) else {
        return false;
    };
    let mut data = DisplayBrightness {
        display_policy: 3, // Apply to both AC & DC.
        ac_brightness: percent,
        dc_brightness: percent,
    };
    let mut bytes = 0u32;
    // SAFETY: `handle` is open and `data` is a 3-byte POD input buffer.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
            Some((&raw mut data).cast()),
            std::mem::size_of::<DisplayBrightness>() as u32,
            None,
            0,
            Some(&mut bytes),
            None,
        )
        .is_ok()
    };
    // SAFETY: Closes our opened handle.
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ddc_normalize_and_denormalize_roundtrip() {
        assert_eq!(normalize_ddc(50, 0, 100), 50);
        assert_eq!(normalize_ddc(128, 0, 255), 50);
        assert_eq!(denormalize_ddc(50, 0, 255), 128);
        assert_eq!(denormalize_ddc(150, 10, 90), 90);
    }

    #[test]
    fn ddc_handles_degenerate_range() {
        assert_eq!(normalize_ddc(10, 50, 50), 0);
        assert_eq!(denormalize_ddc(75, 50, 50), 50);
    }
}
