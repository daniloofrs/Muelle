//! Minimal Wi-Fi radio power toggle used by Control Center.

use std::thread;
use windows::{
    Devices::Radios::{Radio, RadioKind, RadioState},
    Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
};

/// Turns the Wi-Fi radio on or off on a background MTA thread.
pub fn set_power(on: bool) {
    let _ = thread::Builder::new()
        .name("wifi-power".into())
        .spawn(move || {
            // SAFETY: Paired with CoUninitialize below on this thread.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let _ = set_radio(on);
            if com {
                // SAFETY: Initialized above on this thread.
                unsafe { CoUninitialize() };
            }
        });
}

fn set_radio(on: bool) -> windows::core::Result<()> {
    let _ = Radio::RequestAccessAsync()?.join()?;
    let radios = Radio::GetRadiosAsync()?.join()?;
    for radio in radios {
        if radio.Kind()? == RadioKind::WiFi {
            let state = if on { RadioState::On } else { RadioState::Off };
            let _ = radio.SetStateAsync(state)?.join()?;
        }
    }
    Ok(())
}
