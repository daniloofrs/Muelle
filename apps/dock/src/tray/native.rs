//! UI Automation stays on its owning MTA thread, including actions and teardown.
use std::{
    ffi::c_void,
    mem::ManuallyDrop,
    ptr,
    sync::atomic::{AtomicU32, Ordering, fence},
};

use super::Signal;
use windows::{
    Win32::{
        Foundation::{E_NOINTERFACE, HWND, LPARAM, RECT, S_OK},
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, SAFEARRAY},
            Variant::VARIANT,
        },
        UI::{
            Accessibility::*,
            WindowsAndMessaging::{EnumChildWindows, FindWindowW, GetClassNameW},
        },
    },
    core::{BOOL, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, Ref, implement, w},
};

#[implement(IUIAutomationStructureChangedEventHandler)]
struct Changed(Signal);
impl IUIAutomationStructureChangedEventHandler_Impl for Changed_Impl {
    fn HandleStructureChangedEvent(
        &self,
        _: Ref<IUIAutomationElement>,
        _: StructureChangeType,
        _: *const SAFEARRAY,
    ) -> windows::core::Result<()> {
        self.0.refresh();
        Ok(())
    }
}

/// Custom COM vtable for `IUIAutomationPropertyChangedEventHandler`.
///
/// `windows` 0.62's `#[implement]` wrapper takes the `[in] VARIANT` parameter
/// by value and drops (`VariantClear`s) it when the callback returns, causing a
/// double-free (`0xC0000374` `STATUS_HEAP_CORRUPTION`) when `UIAutomationCore`
/// frees its own `BSTR` `VARIANT`. Wrapping it in `ManuallyDrop` preserves the
/// Win32 ABI without taking ownership.
#[repr(C)]
struct PropertyChangedVtbl {
    base: IUnknown_Vtbl,
    handle_property_changed_event: unsafe extern "system" fn(
        this: *mut c_void,
        sender: *mut c_void,
        property_id: UIA_PROPERTY_ID,
        new_value: ManuallyDrop<VARIANT>,
    ) -> HRESULT,
}

#[repr(C)]
struct PropertyChangedCom {
    vtable: *const PropertyChangedVtbl,
    ref_count: AtomicU32,
    signal: Signal,
}

const PROPERTY_CHANGED_VTBL: PropertyChangedVtbl = PropertyChangedVtbl {
    base: IUnknown_Vtbl {
        QueryInterface: property_changed_query_interface,
        AddRef: property_changed_add_ref,
        Release: property_changed_release,
    },
    handle_property_changed_event: property_changed_handle,
};

unsafe extern "system" fn property_changed_query_interface(
    this: *mut c_void,
    iid: *const GUID,
    interface: *mut *mut c_void,
) -> HRESULT {
    if interface.is_null() {
        return E_NOINTERFACE;
    }
    // SAFETY: Caller provides a valid `iid` pointer and non-null `interface` out pointer.
    unsafe {
        if !iid.is_null()
            && (*iid == IUnknown::IID || *iid == IUIAutomationPropertyChangedEventHandler::IID)
        {
            property_changed_add_ref(this);
            *interface = this;
            return S_OK;
        }
        *interface = ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn property_changed_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: `this` points to a live `PropertyChangedCom` allocated via `Box`.
    unsafe {
        (*this.cast::<PropertyChangedCom>())
            .ref_count
            .fetch_add(1, Ordering::Relaxed)
            + 1
    }
}

unsafe extern "system" fn property_changed_release(this: *mut c_void) -> u32 {
    // SAFETY: `this` points to a live `PropertyChangedCom` allocated via `Box`.
    unsafe {
        let prev = (*this.cast::<PropertyChangedCom>())
            .ref_count
            .fetch_sub(1, Ordering::Release);
        if prev == 1 {
            fence(Ordering::Acquire);
            drop(Box::from_raw(this.cast::<PropertyChangedCom>()));
        }
        prev - 1
    }
}

unsafe extern "system" fn property_changed_handle(
    this: *mut c_void,
    sender: *mut c_void,
    _: UIA_PROPERTY_ID,
    _new_value: ManuallyDrop<VARIANT>,
) -> HRESULT {
    // SAFETY: `this` is a live `PropertyChangedCom`, `sender` is borrowed for
    // the call duration, and `_new_value` is caller-owned (`ManuallyDrop`).
    unsafe {
        let sender: Ref<IUIAutomationElement> = std::mem::transmute_copy(&sender);
        if sender.as_ref().is_some_and(|element| {
            element
                .CachedAutomationId()
                .is_ok_and(|id| id == "NotifyItemIcon")
        }) {
            (*this.cast::<PropertyChangedCom>()).signal.refresh();
        }
    }
    S_OK
}

fn property_changed_handler(signal: Signal) -> IUIAutomationPropertyChangedEventHandler {
    let com = Box::new(PropertyChangedCom {
        vtable: &PROPERTY_CHANGED_VTBL,
        ref_count: AtomicU32::new(1),
        signal,
    });
    // SAFETY: `PropertyChangedCom` begins with `*const PropertyChangedVtbl` matching
    // `IUIAutomationPropertyChangedEventHandler` and starts with `ref_count == 1`.
    unsafe { IUIAutomationPropertyChangedEventHandler::from_raw(Box::into_raw(com).cast()) }
}

pub(super) struct Client {
    automation: IUIAutomation2,
    root: Option<IUIAutomationElement>,
    event_root: Option<IUIAutomationElement>,
    handler: IUIAutomationStructureChangedEventHandler,
    property_handler: IUIAutomationPropertyChangedEventHandler,
}
pub(super) struct Button {
    pub element: IUIAutomationElement,
    pub rect: RECT,
    pub name: String,
}

impl Client {
    pub fn new(sender: Signal) -> windows::core::Result<Self> {
        // SAFETY: Caller owns an initialized MTA; all objects remain on it.
        unsafe {
            let automation: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            automation.SetConnectionTimeout(800)?;
            automation.SetTransactionTimeout(800)?;
            automation.SetAutoSetFocus(false)?;
            Ok(Self {
                automation,
                root: None,
                event_root: None,
                handler: Changed(sender.clone()).into(),
                property_handler: property_changed_handler(sender),
            })
        }
    }

    fn connect(&mut self) -> windows::core::Result<IUIAutomationElement> {
        if let Some(root) = &self.root {
            return Ok(root.clone());
        }
        unsafe extern "system" fn child(window: HWND, data: LPARAM) -> BOOL {
            let result = unsafe { &mut *(data.0 as *mut Vec<isize>) };
            let mut class = [0u16; 128];
            // SAFETY: Fixed capacity class-name buffer; EnumChildWindows supplies HWND.
            let len = unsafe { GetClassNameW(window, &mut class) } as usize;
            if matches!(
                String::from_utf16_lossy(&class[..len]).as_str(),
                "Windows.UI.Composition.DesktopWindowContentBridge"
                    | "Windows.UI.Input.InputSite.WindowClass"
            ) {
                result.push(window.0 as isize);
            }
            (result.len() < 8).into()
        }
        // SAFETY: Read-only traversal. The bridge exposes the real tray buttons even
        // when Shell_TrayWnd itself exposes only its legacy, empty accessibility tree.
        unsafe {
            let taskbar = FindWindowW(w!("Shell_TrayWnd"), None)?;
            let mut bridges = Vec::<isize>::new();
            let _ = EnumChildWindows(
                Some(taskbar),
                Some(child),
                LPARAM((&raw mut bridges) as isize),
            );
            if bridges.is_empty() {
                bridges.push(taskbar.0 as isize);
            }
            let condition = self.automation.CreateOrCondition(
                &self.automation.CreatePropertyCondition(
                    UIA_AutomationIdPropertyId,
                    &"SystemTrayIcon".into(),
                )?,
                &self.automation.CreatePropertyCondition(
                    UIA_AutomationIdPropertyId,
                    &"NotifyItemIcon".into(),
                )?,
            )?;
            // Shell builds can have several XAML bridges. Attach to the tray's
            // actual provider rather than keeping an empty search/task-list root.
            let root = bridges
                .into_iter()
                .find_map(|handle| {
                    let root = self.automation.ElementFromHandle(HWND(handle as _)).ok()?;
                    root.FindFirst(TreeScope_Descendants, &condition).ok()?;
                    Some(root)
                })
                .ok_or_else(|| {
                    windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL)
                })?;
            let cache = self.automation.CreateCacheRequest()?;
            cache.AddProperty(UIA_AutomationIdPropertyId)?;
            // The XAML bridge is a query fragment, not the event tree's owner.
            // Subscribe through Shell's HWND root so removal events are in scope.
            let event_root = self.automation.ElementFromHandle(taskbar)?;
            self.automation.AddStructureChangedEventHandler(
                &event_root,
                TreeScope_Subtree,
                None,
                &self.handler,
            )?;
            self.event_root = Some(event_root.clone());
            let _ = self.automation.AddPropertyChangedEventHandlerNativeArray(
                &event_root,
                TreeScope_Descendants,
                &cache,
                &self.property_handler,
                &[UIA_NamePropertyId, UIA_IsEnabledPropertyId],
            );
            self.root = Some(root.clone());
            Ok(root)
        }
    }

    pub fn buttons(&mut self) -> windows::core::Result<Vec<Button>> {
        let root = self.connect()?;
        // SAFETY: Batched property cache avoids one cross-process call per property.
        let result = (|| unsafe {
            let cache = self.automation.CreateCacheRequest()?;
            for property in [
                UIA_AutomationIdPropertyId,
                UIA_NamePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsEnabledPropertyId,
            ] {
                cache.AddProperty(property)?;
            }
            let condition = self
                .automation
                .CreatePropertyCondition(UIA_AutomationIdPropertyId, &"NotifyItemIcon".into())?;
            let nodes = root.FindAllBuildCache(TreeScope_Descendants, &condition, &cache)?;
            let mut buttons = Vec::new();
            for index in 0..nodes.Length()?.min(32) {
                let element = nodes.GetElement(index)?;
                if !element.CachedIsEnabled()?.as_bool() {
                    continue;
                }
                // An image alone is not an actionable notification icon.
                if element
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .is_err()
                {
                    continue;
                }
                buttons.push(Button {
                    rect: element.CachedBoundingRectangle()?,
                    name: element.CachedName()?.to_string(),
                    element,
                });
            }
            Ok(buttons)
        })();
        if result.is_err() {
            self.disconnect();
        }
        result
    }

    pub fn connected(&self) -> bool {
        self.root.is_some()
    }

    pub fn invoke(button: &Button, context: bool) -> windows::core::Result<()> {
        // SAFETY: Only the real, currently bound button is invoked. No fabricated
        // callback message, keyboard focus changes or Explorer memory access.
        unsafe {
            if context {
                button
                    .element
                    .cast::<IUIAutomationElement3>()?
                    .ShowContextMenu()
            } else {
                button
                    .element
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?
                    .Invoke()
            }
        }
    }

    fn disconnect(&mut self) {
        // SAFETY: Registrations and COM objects belong to this MTA.
        unsafe {
            if let Some(root) = self.event_root.take() {
                let _ = self
                    .automation
                    .RemoveStructureChangedEventHandler(&root, &self.handler);
                let _ = self
                    .automation
                    .RemovePropertyChangedEventHandler(&root, &self.property_handler);
            }
        }
        self.root = None;
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.disconnect();
    }
}

/// Native icon bounds must match exactly one current tray button, tolerating
/// small rounding/layout shifts (e.g., Windows 11 26H2 Build 26300 reports
/// `Shell_NotifyIconGetRect` shifted 1 px left of UIA's `NotifyItemIcon`).
pub(super) fn contains(button: RECT, icon: RECT) -> bool {
    const SLOP: i64 = 4;
    if icon.right <= icon.left
        || icon.bottom <= icon.top
        || button.right <= button.left
        || button.bottom <= button.top
    {
        return false;
    }
    let bl = i64::from(button.left);
    let bt = i64::from(button.top);
    let br = i64::from(button.right);
    let bb = i64::from(button.bottom);
    let il = i64::from(icon.left);
    let it = i64::from(icon.top);
    let ir = i64::from(icon.right);
    let ib = i64::from(icon.bottom);
    let cx = il + (ir - il) / 2;
    let cy = it + (ib - it) / 2;
    bl <= cx
        && cx < br
        && bt <= cy
        && cy < bb
        && il >= bl - SLOP
        && it >= bt - SLOP
        && ir <= br + SLOP
        && ib <= bb + SLOP
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_zero_bounds_never_match_a_live_button() {
        let button = RECT {
            left: -40,
            top: -20,
            right: 20,
            bottom: 20,
        };
        assert!(!contains(button, RECT::default()));
    }
    #[test]
    fn nearby_icon_cannot_activate_another_button() {
        let button = RECT {
            left: 100,
            top: 800,
            right: 140,
            bottom: 840,
        };
        let neighbor = RECT {
            left: 140,
            top: 800,
            right: 180,
            bottom: 840,
        };
        assert!(!contains(button, neighbor));
    }
    #[test]
    fn supports_negative_monitor_coordinates_and_scaled_bounds() {
        let button = RECT {
            left: -120,
            top: -60,
            right: -80,
            bottom: 0,
        };
        let icon = RECT {
            left: -110,
            top: -40,
            right: -90,
            bottom: -20,
        };
        assert!(contains(button, icon));
    }
    #[test]
    fn tolerates_one_pixel_offset_without_matching_neighbor() {
        let first_button = RECT {
            left: 2089,
            top: 1598,
            right: 2137,
            bottom: 1670,
        };
        let second_button = RECT {
            left: 2137,
            top: 1598,
            right: 2185,
            bottom: 1670,
        };
        let first_icon = RECT {
            left: 2088,
            top: 1598,
            right: 2136,
            bottom: 1670,
        };
        let second_icon = RECT {
            left: 2136,
            top: 1598,
            right: 2184,
            bottom: 1670,
        };
        let overflow_icon = RECT {
            left: 2040,
            top: 1598,
            right: 2088,
            bottom: 1670,
        };
        let oversized_icon = RECT {
            left: 0,
            top: 1598,
            right: 2560,
            bottom: 1670,
        };
        assert!(contains(first_button, first_icon));
        assert!(!contains(second_button, first_icon));
        assert!(contains(second_button, second_icon));
        assert!(!contains(first_button, second_icon));
        assert!(!contains(first_button, overflow_icon));
        assert!(!contains(first_button, oversized_icon));
    }

    #[test]
    fn property_changed_handler_does_not_drop_caller_owned_bstr_variant() {
        use std::sync::{Arc, atomic::AtomicBool, mpsc};

        let (tx, _rx) = mpsc::sync_channel(1);
        let signal = Signal {
            sender: tx,
            pending: Arc::new(AtomicBool::new(false)),
        };
        let handler = property_changed_handler(signal);
        let raw = handler.as_raw();

        // SAFETY: `raw` is a valid `PropertyChangedCom` pointer.
        unsafe {
            let vtbl = &*(*raw.cast::<*const PropertyChangedVtbl>());

            // QueryInterface checks.
            let mut unknown = ptr::null_mut();
            assert_eq!(
                (vtbl.base.QueryInterface)(raw, &IUnknown::IID, &mut unknown),
                S_OK
            );
            assert_eq!(unknown, raw);
            (vtbl.base.Release)(unknown);

            let mut iface = ptr::null_mut();
            assert_eq!(
                (vtbl.base.QueryInterface)(
                    raw,
                    &IUIAutomationPropertyChangedEventHandler::IID,
                    &mut iface,
                ),
                S_OK
            );
            assert_eq!(iface, raw);
            (vtbl.base.Release)(iface);

            let mut missing = raw;
            let bogus = GUID::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);
            assert_eq!(
                (vtbl.base.QueryInterface)(raw, &bogus, &mut missing),
                E_NOINTERFACE
            );
            assert!(missing.is_null());
            assert_eq!(
                (vtbl.base.QueryInterface)(raw, &IUnknown::IID, ptr::null_mut()),
                E_NOINTERFACE
            );

            // Simulate UIAutomationCore passing a caller-owned [in] BSTR VARIANT by value.
            let owner = VARIANT::from("Task Manager Tooltip");
            let borrowed = ManuallyDrop::new(ptr::read(&raw const owner));
            let hr = (vtbl.handle_property_changed_event)(
                raw,
                ptr::null_mut(),
                UIA_NamePropertyId,
                borrowed,
            );
            assert_eq!(hr, S_OK);
            // If the callback had called VariantClear, dropping `owner` here would double-free.
            drop(owner);
        }
    }
}
