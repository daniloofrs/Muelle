//! Installed keyboard layouts and a nonblocking change request to the window
//! the user was typing in before opening Muelle's menu.

use std::{collections::HashMap, sync::Mutex};

use windows::{
    Win32::{
        Foundation::{ERROR_INVALID_PARAMETER, ERROR_INVALID_WINDOW_HANDLE, LPARAM, WPARAM},
        Globalization::{GetLocaleInfoW, LCIDToLocaleName, LOCALE_SLOCALIZEDDISPLAYNAME},
        System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
        UI::{
            Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList, HKL},
            WindowsAndMessaging::{
                GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
                IsWindow, PostMessageW, WM_INPUTLANGCHANGEREQUEST,
            },
        },
    },
    core::{HSTRING, Result, w},
};

#[derive(Clone, Copy)]
pub struct Context {
    window: isize,
    target: isize,
    thread: u32,
    pub layout: isize,
}

pub struct Layout {
    pub handle: isize,
    pub name: String,
}

impl Context {
    #[must_use]
    pub fn current() -> Option<Self> {
        // SAFETY: Read-only queries. A missing focus window falls back to the
        // foreground window; the request validates it again before posting.
        unsafe {
            let window = GetForegroundWindow();
            if window.is_invalid() {
                return None;
            }
            let thread = GetWindowThreadProcessId(window, None);
            if thread == 0 {
                return None;
            }
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let target =
                if GetGUIThreadInfo(thread, &mut info).is_ok() && !info.hwndFocus.is_invalid() {
                    info.hwndFocus
                } else {
                    window
                };
            let thread = GetWindowThreadProcessId(target, None);
            if thread == 0 {
                return None;
            }
            Some(Self {
                window: window.0 as isize,
                target: target.0 as isize,
                thread,
                layout: GetKeyboardLayout(thread).0 as isize,
            })
        }
    }

    /// Does not activate a layout in Muelle's thread or synthesize keyboard
    /// shortcuts. The receiving application remains in control of its input.
    pub fn request(self, layout: isize) -> Result<()> {
        use windows::Win32::Foundation::HWND;
        let window = HWND(self.window as *mut _);
        let target = HWND(self.target as *mut _);
        // SAFETY: Scalar handles are revalidated because the menu can outlive
        // its original application. UIPI refusals are returned to the caller.
        unsafe {
            if !IsWindow(Some(window)).as_bool()
                || !IsWindow(Some(target)).as_bool()
                || GetWindowThreadProcessId(target, None) != self.thread
            {
                return Err(ERROR_INVALID_WINDOW_HANDLE.into());
            }
            if !handles().contains(&layout) {
                return Err(ERROR_INVALID_PARAMETER.into());
            }
            PostMessageW(
                Some(target),
                WM_INPUTLANGCHANGEREQUEST,
                WPARAM(0),
                LPARAM(layout),
            )
        }
    }
}

fn handles() -> Vec<isize> {
    // SAFETY: Windows writes at most the allocated number of layout handles.
    unsafe {
        let count = GetKeyboardLayoutList(None).max(0) as usize;
        let mut layouts = vec![HKL::default(); count];
        let read = GetKeyboardLayoutList(Some(&mut layouts)).max(0) as usize;
        layouts.truncate(read);
        layouts
            .into_iter()
            .map(|layout| layout.0 as isize)
            .collect()
    }
}

#[must_use]
pub fn layouts(fallback: &str) -> Vec<Layout> {
    handles()
        .into_iter()
        .enumerate()
        .map(|(index, handle)| {
            let name = layout_name(handle)
                .or_else(|| locale_name(handle))
                .unwrap_or_else(|| format!("{fallback} {}", index + 1));
            Layout { handle, name }
        })
        .collect()
}

fn registry_text(key: &str, value: &str) -> Option<String> {
    let path = HSTRING::from(format!(
        r"SYSTEM\CurrentControlSet\Control\Keyboard Layouts\{key}"
    ));
    let value = HSTRING::from(value);
    let mut buffer = [0u16; 512];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: Read-only registry query into a bounded UTF-16 buffer.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &path,
            &value,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..end]);
    (!text.is_empty()).then_some(text)
}

fn direct_key(handle: isize) -> Option<String> {
    let raw = handle as u32;
    let device = raw >> 16;
    if device & 0xF000 == 0xF000 {
        return None;
    }
    Some(format!(
        "{:08X}",
        if device == raw & 0xFFFF {
            raw & 0xFFFF
        } else {
            raw
        }
    ))
}

fn pick_klid_for_variant<'a>(
    candidates: &[(u32, u32, &'a str)],
    target_lang: u32,
    target_variant: u32,
) -> Option<&'a str> {
    let mut cross_lang = None;
    for &(id, variant, name) in candidates {
        if variant == target_variant {
            if id & 0xFFFF == target_lang {
                return Some(name);
            }
            if cross_lang.is_none() {
                cross_lang = Some(name);
            }
        }
    }
    cross_lang
}

fn klid_for_handle(handle: isize) -> Option<String> {
    if let Some(key) = direct_key(handle) {
        return Some(key);
    }
    use windows::{
        Win32::System::Registry::{HKEY, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW},
        core::PWSTR,
    };
    let mut key = HKEY::default();
    let target_variant = (handle as u32 >> 16) & 0xFFF;
    let target_lang = handle as u32 & 0xFFFF;
    // Device identifiers Fxxx refer to a registry "Layout Id", not a KLID.
    // Prefer a KLID under the same language, but allow cross-language layouts
    // (such as US International installed under pt-BR: 0416:00020409).
    unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!(r"SYSTEM\CurrentControlSet\Control\Keyboard Layouts"),
            None,
            KEY_READ,
            &mut key,
        )
        .ok()
        .ok()?;
        let result = {
            let mut entries = Vec::new();
            for index in 0..1024 {
                let mut name = [0u16; 32];
                let mut len = name.len() as u32;
                if RegEnumKeyExW(
                    key,
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
                .is_err()
                {
                    break;
                }
                let name = String::from_utf16_lossy(&name[..len as usize]);
                let Some(id) = u32::from_str_radix(&name, 16).ok() else {
                    continue;
                };
                if let Some(variant) = registry_text(&name, "Layout Id")
                    .and_then(|id| u32::from_str_radix(&id, 16).ok())
                {
                    entries.push((id, variant, name));
                }
            }
            let refs: Vec<(u32, u32, &str)> = entries
                .iter()
                .map(|(id, variant, name)| (*id, *variant, name.as_str()))
                .collect();
            pick_klid_for_variant(&refs, target_lang, target_variant).map(str::to_owned)
        };
        let _ = RegCloseKey(key);
        result
    }
}

fn layout_name(handle: isize) -> Option<String> {
    klid_for_handle(handle).and_then(|key| display_name(&key))
}

#[must_use]
pub(crate) fn short_layout_tag(klid: &str) -> Option<&'static str> {
    match klid.to_ascii_uppercase().as_str() {
        "00000416" => Some("ABNT"),
        "00010416" => Some("ABNT2"),
        "00020409" => Some("INTL"),
        "00000409" => Some("US"),
        "00000809" => Some("UK"),
        "00000816" => Some("PT"),
        "0000040A" => Some("ES"),
        "0000080A" => Some("LA"),
        "0000040C" => Some("FR"),
        "00000407" => Some("DE"),
        _ => None,
    }
}

fn abbreviate_layout_name(name: &str) -> Option<String> {
    let tag: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(4)
        .collect::<String>()
        .to_uppercase();
    (!tag.is_empty()).then_some(tag)
}

fn language_code(handle: isize) -> Option<String> {
    let language = (handle as usize & 0xFFFF) as u32;
    let mut name = [0u16; 85];
    // SAFETY: Read-only locale query into a fixed UTF-16 buffer.
    let len = unsafe { usize::try_from(LCIDToLocaleName(language, Some(&mut name), 0)).ok()? };
    let tag = String::from_utf16_lossy(name.get(..len.checked_sub(1)?)?);
    let code = tag.split('-').next()?.to_uppercase();
    (!code.is_empty()).then_some(code)
}

fn indicator_for_handle(
    handle: isize,
    installed: &[isize],
    resolve_klid: impl Fn(isize) -> Option<String>,
    resolve_name: impl Fn(isize) -> Option<String>,
    resolve_lang: impl Fn(isize) -> Option<String>,
) -> Option<String> {
    if installed.len() < 2 {
        return None;
    }
    let lang = handle & 0xFFFF;
    let same_lang_count = installed.iter().filter(|&&h| h & 0xFFFF == lang).count();
    if same_lang_count > 1
        && let Some(tag) = resolve_klid(handle)
            .as_deref()
            .and_then(short_layout_tag)
            .map(str::to_owned)
            .or_else(|| resolve_name(handle).and_then(|n| abbreviate_layout_name(&n)))
    {
        return Some(tag);
    }
    resolve_lang(handle)
}

type IndicatorCache = Option<(Vec<isize>, HashMap<isize, String>)>;
static INDICATOR_CACHE: Mutex<IndicatorCache> = Mutex::new(None);

#[must_use]
pub fn current_indicator() -> Option<String> {
    let installed = handles();
    if installed.len() < 2 {
        return None;
    }
    let handle = Context::current()?.layout;
    if let Ok(mut guard) = INDICATOR_CACHE.lock() {
        let map = match guard.as_mut() {
            Some((cached_list, map)) if *cached_list == installed => map,
            _ => {
                *guard = Some((installed.clone(), HashMap::new()));
                &mut guard.as_mut()?.1
            }
        };
        if let Some(cached) = map.get(&handle) {
            return Some(cached.clone());
        }
        let indicator = indicator_for_handle(
            handle,
            &installed,
            klid_for_handle,
            layout_name,
            language_code,
        )?;
        map.insert(handle, indicator.clone());
        return Some(indicator);
    }
    indicator_for_handle(
        handle,
        &installed,
        klid_for_handle,
        layout_name,
        language_code,
    )
}

fn display_name(key: &str) -> Option<String> {
    if let Some(resource) = registry_text(key, "Layout Display Name") {
        let mut name = [0u16; 512];
        // SAFETY: Resolves a Windows MUI resource into a bounded buffer.
        if unsafe {
            windows::Win32::UI::Shell::SHLoadIndirectString(
                &HSTRING::from(resource),
                &mut name,
                None,
            )
        }
        .is_ok()
        {
            let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            if end > 0 {
                return Some(String::from_utf16_lossy(&name[..end]));
            }
        }
    }
    registry_text(key, "Layout Text")
}

fn locale_name(handle: isize) -> Option<String> {
    let mut name = [0u16; 256];
    // SAFETY: Read-only locale query into a live UTF-16 buffer.
    let len = unsafe {
        GetLocaleInfoW(
            handle as u32 & 0xFFFF,
            LOCALE_SLOCALIZEDDISPLAYNAME,
            Some(&mut name),
        )
    };
    (len > 1).then(|| String::from_utf16_lossy(&name[..len as usize - 1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_handles_are_not_registry_identifiers() {
        assert_eq!(direct_key(0x04090409), Some("00000409".into()));
        assert_eq!(direct_key(0x080A080A), Some("0000080A".into()));
        assert_eq!(direct_key(0xE0010411), Some("E0010411".into()));
        assert_eq!(direct_key(0xF0020409), None);
    }

    #[test]
    fn installed_layouts_have_names_and_preserve_all_handles() {
        let expected = handles();
        assert!(!expected.is_empty());
        let layouts = layouts("Keyboard");
        assert_eq!(
            layouts
                .iter()
                .map(|layout| layout.handle)
                .collect::<Vec<_>>(),
            expected
        );
        assert!(layouts.iter().all(|layout| !layout.name.is_empty()));
    }

    #[test]
    fn a_closed_input_target_cannot_receive_a_layout_request() {
        let context = Context {
            window: 0,
            target: 0,
            thread: 0,
            layout: 0,
        };
        assert!(context.request(0).is_err());
    }

    #[test]
    fn layout_change_is_posted_to_the_captured_target_only() -> Result<()> {
        use windows::Win32::{
            System::Threading::GetCurrentThreadId,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, MSG, PM_REMOVE, PeekMessageW, WS_POPUP,
            },
        };
        // A hidden test-owned window: no foreground or keyboard is changed.
        unsafe {
            let window = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("Muelle keyboard test"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )?;
            let layout = GetKeyboardLayout(0).0 as isize;
            let context = Context {
                window: window.0 as isize,
                target: window.0 as isize,
                thread: GetCurrentThreadId(),
                layout,
            };
            let result = context.request(layout);
            let mut msg = MSG::default();
            let received = PeekMessageW(
                &mut msg,
                Some(window),
                WM_INPUTLANGCHANGEREQUEST,
                WM_INPUTLANGCHANGEREQUEST,
                PM_REMOVE,
            )
            .as_bool();
            let _ = DestroyWindow(window);
            result?;
            assert!(received);
            assert_eq!(msg.lParam.0, layout);
            assert_eq!(GetKeyboardLayout(0).0 as isize, layout);
            Ok(())
        }
    }

    #[test]
    fn short_layout_tag_maps_abnt_abnt2_intl_us_uk() {
        assert_eq!(short_layout_tag("00000416"), Some("ABNT"));
        assert_eq!(short_layout_tag("00010416"), Some("ABNT2"));
        assert_eq!(short_layout_tag("00020409"), Some("INTL"));
        assert_eq!(short_layout_tag("00000409"), Some("US"));
        assert_eq!(short_layout_tag("00000809"), Some("UK"));
    }

    #[test]
    fn indicator_uses_two_letter_code_when_languages_are_distinct() {
        let installed = [0x0416_0416_isize, 0x0409_0409_isize];
        let pt = indicator_for_handle(
            0x0416_0416,
            &installed,
            |_| Some("00000416".into()),
            |_| None,
            |_| Some("PT".into()),
        );
        let en = indicator_for_handle(
            0x0409_0409,
            &installed,
            |_| Some("00000409".into()),
            |_| None,
            |_| Some("EN".into()),
        );
        assert_eq!(pt.as_deref(), Some("PT"));
        assert_eq!(en.as_deref(), Some("EN"));
    }

    #[test]
    fn indicator_uses_ultra_compact_tag_when_same_language_has_multiple_layouts() {
        let abnt = 0x0416_0416_isize;
        let intl = 0xF001_0416_u32 as isize;
        let installed = [abnt, intl];
        let abnt_ind = indicator_for_handle(
            abnt,
            &installed,
            |_| Some("00000416".into()),
            |_| Some("Português (Brasil ABNT)".into()),
            |_| Some("PT".into()),
        );
        let intl_ind = indicator_for_handle(
            intl,
            &installed,
            |_| Some("00020409".into()),
            |_| Some("Estados Unidos (Internacional)".into()),
            |_| Some("PT".into()),
        );
        assert_eq!(abnt_ind.as_deref(), Some("ABNT"));
        assert_eq!(intl_ind.as_deref(), Some("INTL"));
    }

    #[test]
    fn pick_klid_prefers_same_language_and_falls_back_cross_language() {
        let candidates = [
            (0x0002_0409, 0x0001, "00020409"),
            (0x0001_0416, 0x0002, "00010416"),
        ];
        assert_eq!(
            pick_klid_for_variant(&candidates, 0x0416, 0x0002),
            Some("00010416")
        );
        assert_eq!(
            pick_klid_for_variant(&candidates, 0x0416, 0x0001),
            Some("00020409")
        );
        assert_eq!(pick_klid_for_variant(&candidates, 0x0416, 0x0099), None);
    }
}
