//! Low-level keyboard hook that intercepts hardware volume keys (`VK_VOLUME_UP`,
//! `VK_VOLUME_DOWN`, `VK_VOLUME_MUTE`) before Explorer so Muelle can apply
//! volume changes and render its own Liquid Glass OSD instead of Windows' stock flyout.

use std::{
    sync::{
        atomic::{AtomicIsize, AtomicU32, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::Input::KeyboardAndMouse::{VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP},
    UI::WindowsAndMessaging::{
        CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE, PeekMessageW,
        PostMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
        WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
    },
};

static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static TARGET_MESSAGE: AtomicU32 = AtomicU32::new(0);

/// Hardware media volume keys intercepted by [`VolumeKeyHook`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKey {
    Up,
    Down,
    Mute,
}

impl VolumeKey {
    /// Encodes the key as a `WPARAM` payload for `PostMessageW`.
    #[must_use]
    pub const fn to_wparam(self) -> usize {
        match self {
            Self::Up => 1,
            Self::Down => 2,
            Self::Mute => 3,
        }
    }

    /// Decodes a `WPARAM` payload back into a [`VolumeKey`].
    #[must_use]
    pub const fn from_wparam(raw: usize) -> Option<Self> {
        match raw {
            1 => Some(Self::Up),
            2 => Some(Self::Down),
            3 => Some(Self::Mute),
            _ => None,
        }
    }

    const fn from_vk(vk: u32) -> Option<Self> {
        if vk == VK_VOLUME_UP.0 as u32 {
            Some(Self::Up)
        } else if vk == VK_VOLUME_DOWN.0 as u32 {
            Some(Self::Down)
        } else if vk == VK_VOLUME_MUTE.0 as u32 {
            Some(Self::Mute)
        } else {
            None
        }
    }
}

/// Computes the next `(percent, muted)` pair after pressing a volume key.
///
/// Pressing `Up` always unmutes; pressing `Down` unmutes whenever the resulting
/// volume is above 0% and clamps at `0..=100`.
#[must_use]
pub fn step_volume(current: u8, muted: bool, key: VolumeKey, step: u8) -> (u8, bool) {
    match key {
        VolumeKey::Up => (current.saturating_add(step).min(100), false),
        VolumeKey::Down => {
            let next = current.saturating_sub(step);
            let next_muted = if next == 0 { muted } else { false };
            (next, next_muted)
        }
        VolumeKey::Mute => (current, !muted),
    }
}

/// Owns the dedicated `WH_KEYBOARD_LL` thread that intercepts hardware volume keys.
pub struct VolumeKeyHook {
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

impl VolumeKeyHook {
    /// Installs the low-level keyboard hook on a dedicated message-loop thread
    /// and posts `message` with `VolumeKey::to_wparam()` to `target_hwnd`.
    pub fn new(target_hwnd: isize, message: u32) -> windows::core::Result<Self> {
        TARGET_HWND.store(target_hwnd, Ordering::Release);
        TARGET_MESSAGE.store(message, Ordering::Release);

        let (tx, rx) = mpsc::sync_channel::<windows::core::Result<u32>>(1);
        let handle = thread::Builder::new()
            .name("muelle-volume-keys".into())
            .spawn(move || {
                // SAFETY: Calling PeekMessageW forces Windows to create a message queue
                // for this thread before SetWindowsHookExW / PostThreadMessageW.
                unsafe {
                    let mut msg = MSG::default();
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                }

                // SAFETY: GetCurrentThreadId has no preconditions.
                let tid = unsafe { GetCurrentThreadId() };

                // SAFETY: hook_proc is a valid WH_KEYBOARD_LL callback for the lifetime
                // of this thread; UnhookWindowsHookEx runs before the thread exits.
                let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0) };
                let hook = match hook {
                    Ok(h) => {
                        let _ = tx.send(Ok(tid));
                        h
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        return;
                    }
                };

                // SAFETY: Standard Win32 GetMessageW loop until WM_QUIT.
                unsafe {
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
                    let _ = UnhookWindowsHookEx(hook);
                }
            })
            .map_err(|_| windows::core::Error::from_thread())?;

        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                thread_id,
                handle: Some(handle),
            }),
            Ok(Err(err)) => {
                TARGET_HWND.store(0, Ordering::Release);
                TARGET_MESSAGE.store(0, Ordering::Release);
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                TARGET_HWND.store(0, Ordering::Release);
                TARGET_MESSAGE.store(0, Ordering::Release);
                let _ = handle.join();
                Err(windows::core::Error::from_thread())
            }
        }
    }
}

impl Drop for VolumeKeyHook {
    fn drop(&mut self) {
        TARGET_HWND.store(0, Ordering::Release);
        TARGET_MESSAGE.store(0, Ordering::Release);
        // SAFETY: thread_id belongs to the dedicated hook thread; WM_QUIT ends its loop.
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: When code == HC_ACTION, lparam points to a valid KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        // Intercept both hardware and driver-injected volume keys (e.g. keyboard
        // scroll wheels); Muelle updates audio directly via WASAPI, never SendInput.
        if let Some(key) = VolumeKey::from_vk(info.vkCode) {
            let msg = wparam.0 as u32;
            if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) {
                let hwnd = TARGET_HWND.load(Ordering::Acquire);
                let target_msg = TARGET_MESSAGE.load(Ordering::Acquire);
                if hwnd != 0 && target_msg != 0 {
                    // SAFETY: Posting an asynchronous message to our own UI window;
                    // no COM or blocking work is done inside the hook callback.
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(hwnd as *mut _)),
                            target_msg,
                            WPARAM(key.to_wparam()),
                            LPARAM(0),
                        );
                    }
                    return LRESULT(1);
                }
            } else if matches!(msg, WM_KEYUP | WM_SYSKEYUP) {
                let hwnd = TARGET_HWND.load(Ordering::Acquire);
                let target_msg = TARGET_MESSAGE.load(Ordering::Acquire);
                if hwnd != 0 && target_msg != 0 {
                    return LRESULT(1);
                }
            }
        }
    }

    // SAFETY: Pass unhandled keys down the hook chain.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_up_unmutes_and_clamps_at_100() {
        assert_eq!(step_volume(98, false, VolumeKey::Up, 4), (100, false));
        assert_eq!(step_volume(40, true, VolumeKey::Up, 2), (42, false));
    }

    #[test]
    fn step_down_clamps_at_0() {
        assert_eq!(step_volume(1, false, VolumeKey::Down, 2), (0, false));
        assert_eq!(step_volume(10, true, VolumeKey::Down, 2), (8, false));
        assert_eq!(step_volume(0, true, VolumeKey::Down, 2), (0, true));
    }

    #[test]
    fn step_mute_toggles() {
        assert_eq!(step_volume(50, false, VolumeKey::Mute, 2), (50, true));
        assert_eq!(step_volume(50, true, VolumeKey::Mute, 2), (50, false));
    }

    #[test]
    fn wparam_roundtrip() {
        for key in [VolumeKey::Up, VolumeKey::Down, VolumeKey::Mute] {
            assert_eq!(VolumeKey::from_wparam(key.to_wparam()), Some(key));
        }
        assert_eq!(VolumeKey::from_wparam(0), None);
        assert_eq!(VolumeKey::from_wparam(99), None);
    }
}
