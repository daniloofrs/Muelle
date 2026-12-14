//! Bluetooth radio watcher/toggle and paired device query. Uses Windows
//! WinRT `Radio` and `DeviceInformation` APIs.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering},
    },
};
use windows::{
    Devices::{
        Enumeration::{
            DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DeviceWatcher,
        },
        Radios::{Radio, RadioKind, RadioState},
    },
    Foundation::{IPropertyValue, TypedEventHandler},
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
        UI::WindowsAndMessaging::PostMessageW,
    },
    core::{Array, HSTRING, Interface, Ref, Result},
};
use windows_collections::IIterable;
use windows_future::{AsyncOperationCompletedHandler, IAsyncOperation};

const AEP_PAIRED_BT: &str = "(System.Devices.Aep.ProtocolId:=\"{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}\" OR System.Devices.Aep.ProtocolId:=\"{bb7bb05e-5972-42b5-94fc-76eaa7084d49}\") AND System.Devices.Aep.IsPaired:=System.StructuredQueryType.Boolean#True";
const PROP_CONNECTED: &str = "System.Devices.Aep.IsConnected";
const PROP_CATEGORY: &str = "System.Devices.Aep.Category";
const PROP_BATTERY: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Audio,
    Mouse,
    Keyboard,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub connected: bool,
    pub battery: Option<u8>,
}

/// Maps Windows `System.Devices.Aep.Category` values to a compact device icon kind.
#[must_use]
pub fn classify_category(categories: &[String]) -> DeviceKind {
    for raw in categories {
        let lower = raw.to_ascii_lowercase();
        if lower.contains("audio")
            || lower.contains("headset")
            || lower.contains("headphone")
            || lower.contains("speaker")
        {
            return DeviceKind::Audio;
        }
        if lower.contains("mouse") || lower.contains("pointing") {
            return DeviceKind::Mouse;
        }
        if lower.contains("keyboard") {
            return DeviceKind::Keyboard;
        }
    }
    DeviceKind::Other
}

/// Deduplicates paired devices by case-insensitive name (preferring connected
/// and battery-bearing entries) and sorts connected devices first, then A-Z.
pub fn sort_devices(devices: &mut Vec<PairedDevice>) {
    let mut best: HashMap<String, PairedDevice> = HashMap::new();
    for dev in devices.drain(..) {
        let key = dev.name.trim().to_lowercase();
        if key.is_empty() {
            continue;
        }
        best.entry(key)
            .and_modify(|existing| {
                let replace = (dev.connected && !existing.connected)
                    || (dev.connected == existing.connected
                        && dev.battery.is_some()
                        && existing.battery.is_none());
                if replace {
                    let preserved_battery = existing.battery;
                    *existing = dev.clone();
                    if existing.battery.is_none() {
                        existing.battery = preserved_battery;
                    }
                } else if existing.battery.is_none() && dev.battery.is_some() {
                    existing.battery = dev.battery;
                }
            })
            .or_insert(dev);
    }
    *devices = best.into_values().collect();
    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn read_prop(info: &DeviceInformation, key: &str) -> Option<IPropertyValue> {
    info.Properties()
        .ok()?
        .Lookup(&HSTRING::from(key))
        .ok()?
        .cast::<IPropertyValue>()
        .ok()
}

static QUERY_SEQ: AtomicU64 = AtomicU64::new(0);

/// Queries paired Bluetooth AEP devices on a background WinRT thread, stores
/// the sorted list in `result`, and posts `message` to `window`.
pub fn query_paired_async(window: isize, message: u32, result: Arc<Mutex<Vec<PairedDevice>>>) {
    let seq = QUERY_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
    let _ = std::thread::Builder::new()
        .name("muelle-bt-query".into())
        .spawn(move || {
            // SAFETY: Initializes WinRT MTA for this short-lived worker thread.
            let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
            let list = query_paired_sync().unwrap_or_default();
            if QUERY_SEQ.load(Ordering::Acquire) == seq {
                if let Ok(mut guard) = result.lock() {
                    *guard = list;
                }
                if window != 0 {
                    // SAFETY: Posts a scalar notification to our live UI window.
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(window as *mut _)),
                            message,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
            if initialized {
                // SAFETY: Matches successful RoInitialize on this thread.
                unsafe { RoUninitialize() };
            }
        });
}

fn query_paired_sync() -> Result<Vec<PairedDevice>> {
    let props = IIterable::<HSTRING>::from(vec![
        HSTRING::from(PROP_CONNECTED),
        HSTRING::from(PROP_CATEGORY),
        HSTRING::from(PROP_BATTERY),
    ]);
    let op = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
        &HSTRING::from(AEP_PAIRED_BT),
        &props,
        DeviceInformationKind::AssociationEndpoint,
    )?;
    let collection = op.join()?;
    let mut devices = Vec::new();
    for index in 0..collection.Size()? {
        let Ok(info) = collection.GetAt(index) else {
            continue;
        };
        let Ok(name) = info.Name() else {
            continue;
        };
        let name: String = name
            .to_string()
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect();
        if name.trim().is_empty() {
            continue;
        }
        let id = info.Id().map(|s| s.to_string()).unwrap_or_default();
        let connected = read_prop(&info, PROP_CONNECTED)
            .and_then(|v| v.GetBoolean().ok())
            .unwrap_or(false);
        let mut categories = Array::<HSTRING>::new();
        if let Some(val) = read_prop(&info, PROP_CATEGORY) {
            let _ = val.GetStringArray(&mut categories);
        }
        let cat_vec: Vec<String> = categories.iter().map(ToString::to_string).collect();
        let kind = classify_category(&cat_vec);
        let battery = read_prop(&info, PROP_BATTERY)
            .and_then(|v| {
                v.GetUInt8()
                    .ok()
                    .or_else(|| v.GetInt32().ok().and_then(|n| u8::try_from(n).ok()))
            })
            .filter(|&b| b <= 100);
        devices.push(PairedDevice {
            id,
            name,
            kind,
            connected,
            battery,
        });
    }
    sort_devices(&mut devices);
    Ok(devices)
}

struct Subscription {
    radio: Radio,
    token: i64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let _ = self.radio.RemoveStateChanged(self.token);
    }
}

struct Device {
    on: AtomicBool,
    pending: Mutex<Option<IAsyncOperation<Radio>>>,
    subscription: Mutex<Option<Subscription>>,
    owner: Weak<Shared>,
}

impl Device {
    fn refresh(&self, radio: &Radio) {
        // Serialize reads with the initial reading, so an earlier reading
        // cannot overwrite a newer state event. The UI reads only the atomic.
        if let Ok(_guard) = self.subscription.lock() {
            self.on.store(
                radio.State().is_ok_and(|state| state == RadioState::On),
                Ordering::Release,
            );
        }
        if let Some(owner) = self.owner.upgrade() {
            owner.publish();
        }
    }

    fn connect(self: &Arc<Self>, radio: Radio) -> Result<()> {
        if radio.Kind()? != RadioKind::Bluetooth {
            return Ok(());
        }
        let weak = Arc::downgrade(self);
        let token = radio.StateChanged(&TypedEventHandler::new(move |radio: Ref<Radio>, _| {
            if let (Some(device), Some(radio)) = (weak.upgrade(), radio.as_ref()) {
                device.refresh(radio);
            }
            Ok(())
        }))?;
        let subscription = Subscription {
            radio: radio.clone(),
            token,
        };
        let previous = self
            .subscription
            .lock()
            .ok()
            .and_then(|mut slot| slot.replace(subscription));
        drop(previous);
        self.refresh(&radio);
        Ok(())
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        if let Ok(pending) = self.pending.get_mut()
            && let Some(operation) = pending.take()
        {
            let _ = operation.Cancel();
        }
    }
}

struct Shared {
    window: AtomicIsize,
    message: u32,
    on: AtomicBool,
    devices: Mutex<HashMap<String, Arc<Device>>>,
}

impl Shared {
    fn publish(&self) {
        let Ok(devices) = self.devices.lock() else {
            return;
        };
        let on = devices
            .values()
            .any(|device| device.on.load(Ordering::Acquire));
        // Compare under the same lock as hotplug aggregation; two callbacks
        // cannot publish their snapshots in reverse order.
        if self.on.swap(on, Ordering::AcqRel) != on {
            let window = self.window.load(Ordering::Acquire);
            if window != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(window as *mut _)),
                        self.message,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }

    fn added(self: &Arc<Self>, info: &DeviceInformation) -> Result<()> {
        let id = info.Id()?;
        let device = Arc::new(Device {
            on: AtomicBool::new(false),
            pending: Mutex::new(None),
            subscription: Mutex::new(None),
            owner: Arc::downgrade(self),
        });
        let previous = match self.devices.lock() {
            Ok(mut devices) => {
                if self.window.load(Ordering::Acquire) == 0 {
                    return Ok(());
                }
                devices.insert(id.to_string_lossy(), device.clone())
            }
            Err(_) => return Ok(()),
        };
        drop(previous); // Unsubscribe outside the map lock.
        self.publish();
        let operation = Radio::FromIdAsync(&id)?;
        if let Ok(mut pending) = device.pending.lock() {
            *pending = Some(operation.clone());
        }
        let weak = Arc::downgrade(&device);
        let result =
            operation.SetCompleted(&AsyncOperationCompletedHandler::new(move |operation, _| {
                if let Some(device) = weak.upgrade() {
                    if let Some(operation) = operation.as_ref()
                        && let Ok(radio) = operation.GetResults()
                    {
                        let _ = device.connect(radio);
                    }
                    if let Ok(mut pending) = device.pending.lock() {
                        pending.take();
                    }
                }
                Ok(())
            }));
        if result.is_err()
            && let Ok(mut pending) = device.pending.lock()
            && let Some(operation) = pending.take()
        {
            let _ = operation.Cancel();
        }
        result
    }

    fn removed(&self, id: &str) {
        let removed = self
            .devices
            .lock()
            .ok()
            .and_then(|mut devices| devices.remove(id));
        drop(removed);
        self.publish();
    }
}

pub struct Monitor {
    shared: Arc<Shared>,
    watcher: DeviceWatcher,
    added: Option<i64>,
    removed: Option<i64>,
}

impl Monitor {
    pub fn new(window: isize, message: u32) -> Result<Self> {
        let mut monitor = Self {
            shared: Arc::new(Shared {
                window: AtomicIsize::new(window),
                message,
                on: AtomicBool::new(false),
                devices: Mutex::new(HashMap::new()),
            }),
            watcher: DeviceInformation::CreateWatcherAqsFilter(&Radio::GetDeviceSelector()?)?,
            added: None,
            removed: None,
        };
        let weak = Arc::downgrade(&monitor.shared);
        monitor.added = Some(monitor.watcher.Added(&TypedEventHandler::new(
            move |_, info: Ref<DeviceInformation>| {
                if let (Some(shared), Some(info)) = (weak.upgrade(), info.as_ref()) {
                    let _ = shared.added(info);
                }
                Ok(())
            },
        ))?);
        let weak = Arc::downgrade(&monitor.shared);
        monitor.removed = Some(monitor.watcher.Removed(&TypedEventHandler::new(
            move |_, info: Ref<DeviceInformationUpdate>| {
                if let (Some(shared), Some(info)) = (weak.upgrade(), info.as_ref())
                    && let Ok(id) = info.Id()
                {
                    shared.removed(&id.to_string_lossy());
                }
                Ok(())
            },
        ))?);
        monitor.watcher.Start()?;
        Ok(monitor)
    }

    pub fn is_on(&self) -> bool {
        self.shared.on.load(Ordering::Acquire)
    }

    /// Requests all tracked Bluetooth radios to turn `on` or off asynchronously.
    pub fn set_power(&self, on: bool) {
        let radios: Vec<Radio> = self
            .shared
            .devices
            .lock()
            .map(|devices| {
                devices
                    .values()
                    .filter_map(|device| {
                        device
                            .subscription
                            .lock()
                            .ok()
                            .and_then(|sub| sub.as_ref().map(|s| s.radio.clone()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if radios.is_empty() {
            return;
        }
        let target = if on { RadioState::On } else { RadioState::Off };
        let _ = std::thread::Builder::new()
            .name("muelle-bt-power".into())
            .spawn(move || {
                // SAFETY: Initializes WinRT MTA for RequestAccessAsync / SetStateAsync.
                let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
                if let Ok(op) = Radio::RequestAccessAsync() {
                    let _ = op.join();
                }
                for radio in radios {
                    if let Ok(op) = radio.SetStateAsync(target) {
                        let _ = op.join();
                    }
                }
                if initialized {
                    // SAFETY: Matches successful RoInitialize on this thread.
                    unsafe { RoUninitialize() };
                }
            });
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        // Serialize shutdown with publish(), so an in-flight callback cannot
        // post to this HWND after its owner goes away and Windows reuses it.
        let devices = self.shared.devices.lock().ok().map(|mut devices| {
            self.shared.window.store(0, Ordering::Release);
            self.shared.on.store(false, Ordering::Release);
            std::mem::take(&mut *devices)
        });
        self.shared.window.store(0, Ordering::Release);
        if let Some(token) = self.added.take() {
            let _ = self.watcher.RemoveAdded(token);
        }
        if let Some(token) = self.removed.take() {
            let _ = self.watcher.RemoveRemoved(token);
        }
        let _ = self.watcher.Stop();
        drop(devices);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn classify_category_maps_audio_mouse_keyboard_and_other() {
        assert_eq!(
            classify_category(&["Audio.Headphones".into()]),
            DeviceKind::Audio
        );
        assert_eq!(
            classify_category(&["Input.Mouse".into()]),
            DeviceKind::Mouse
        );
        assert_eq!(
            classify_category(&["Input.Keyboard".into()]),
            DeviceKind::Keyboard
        );
        assert_eq!(
            classify_category(&["Imaging.Printer".into()]),
            DeviceKind::Other
        );
    }

    #[test]
    fn sort_devices_deduplicates_and_puts_connected_first() {
        let mut devices = vec![
            PairedDevice {
                id: "2".into(),
                name: "Keychron K2".into(),
                kind: DeviceKind::Keyboard,
                connected: false,
                battery: None,
            },
            PairedDevice {
                id: "1".into(),
                name: "AirPods Pro".into(),
                kind: DeviceKind::Audio,
                connected: false,
                battery: None,
            },
            PairedDevice {
                id: "3".into(),
                name: "airpods pro".into(),
                kind: DeviceKind::Audio,
                connected: true,
                battery: Some(85),
            },
            PairedDevice {
                id: "4".into(),
                name: "MX Master 3".into(),
                kind: DeviceKind::Mouse,
                connected: true,
                battery: Some(60),
            },
        ];
        sort_devices(&mut devices);
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].name, "airpods pro");
        assert!(devices[0].connected);
        assert_eq!(devices[0].battery, Some(85));
        assert_eq!(devices[1].name, "MX Master 3");
        assert_eq!(devices[2].name, "Keychron K2");
    }

    fn shared() -> Arc<Shared> {
        Arc::new(Shared {
            window: AtomicIsize::new(0),
            message: 0,
            on: AtomicBool::new(false),
            devices: Mutex::new(HashMap::new()),
        })
    }

    fn device(owner: &Arc<Shared>, on: bool) -> Arc<Device> {
        Arc::new(Device {
            on: AtomicBool::new(on),
            pending: Mutex::new(None),
            subscription: Mutex::new(None),
            owner: Arc::downgrade(owner),
        })
    }

    #[test]
    fn enabled_adapters_are_aggregated_and_removing_the_last_one_hides_bluetooth()
    -> anyhow::Result<()> {
        let shared = shared();
        assert!(!shared.on.load(Ordering::Acquire));
        let first = device(&shared, true);
        let second = device(&shared, true);
        shared
            .devices
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned device map"))?
            .extend([("internal".into(), first.clone()), ("usb".into(), second)]);
        shared.publish();
        assert!(shared.on.load(Ordering::Acquire));
        first.on.store(false, Ordering::Release);
        shared.publish();
        assert!(shared.on.load(Ordering::Acquire));
        shared.removed("usb");
        assert!(!shared.on.load(Ordering::Acquire));
        Ok(())
    }

    #[test]
    fn an_old_removed_adapter_cannot_override_its_replacement() -> anyhow::Result<()> {
        let shared = shared();
        let old = device(&shared, true);
        let replacement = device(&shared, false);
        shared
            .devices
            .lock()
            .map_err(|_| anyhow::anyhow!("poisoned device map"))?
            .insert("usb".into(), replacement);
        old.on.store(true, Ordering::Release); // A callback already in flight.
        old.owner.upgrade().context("live monitor")?.publish();
        assert!(!shared.on.load(Ordering::Acquire));
        let weak = Arc::downgrade(&old);
        drop(old);
        assert!(
            weak.upgrade().is_none(),
            "callbacks must not retain removed devices"
        );
        Ok(())
    }

    #[test]
    #[ignore = "Read-only Windows radio watcher; does not toggle hardware or request access"]
    fn native_radio_watcher_reads_state_and_releases_subscriptions() -> anyhow::Result<()> {
        use std::time::{Duration, Instant};
        use windows::Devices::Enumeration::DeviceWatcherStatus;
        use windows::Win32::{
            System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
            UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WM_APP, WS_POPUP},
        };
        use windows::core::w;
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        let result = (|| -> anyhow::Result<()> {
            let window = unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!("Muelle radio test"),
                    WS_POPUP,
                    -32000,
                    -32000,
                    1,
                    1,
                    None,
                    None,
                    None,
                    None,
                )?
            };
            struct Window(HWND);
            impl Drop for Window {
                fn drop(&mut self) {
                    unsafe {
                        let _ = DestroyWindow(self.0);
                    }
                }
            }
            let _window = Window(window);
            let monitor = Monitor::new(window.0 as isize, WM_APP + 300)?;
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let complete =
                    monitor.watcher.Status()? == DeviceWatcherStatus::EnumerationCompleted;
                let pending = monitor
                    .shared
                    .devices
                    .lock()
                    .map_err(|_| anyhow::anyhow!("poisoned device map"))?
                    .values()
                    .any(|device| {
                        device
                            .pending
                            .lock()
                            .map_or(true, |pending| pending.is_some())
                    });
                if complete && !pending {
                    break;
                }
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "radio discovery exceeded its test deadline"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            let shared = monitor.shared.clone();
            let devices = shared
                .devices
                .lock()
                .map_err(|_| anyhow::anyhow!("poisoned device map"))?;
            let mut expected = false;
            let mut tracked = 0;
            for device in devices.values() {
                let subscription = device
                    .subscription
                    .lock()
                    .map_err(|_| anyhow::anyhow!("poisoned radio slot"))?;
                if let Some(subscription) = subscription.as_ref() {
                    assert!(subscription.radio.Kind()? == RadioKind::Bluetooth);
                    expected |= subscription.radio.State()? == RadioState::On;
                    tracked += 1;
                }
            }
            drop(devices);
            assert_eq!(monitor.is_on(), expected);
            eprintln!("Bluetooth radios watched: {tracked}; enabled: {expected}");
            drop(monitor);
            assert_eq!(shared.window.load(Ordering::Acquire), 0);
            assert!(
                shared
                    .devices
                    .lock()
                    .map_err(|_| anyhow::anyhow!("poisoned device map"))?
                    .is_empty()
            );
            Ok(())
        })();
        unsafe {
            RoUninitialize();
        }
        result
    }
}
