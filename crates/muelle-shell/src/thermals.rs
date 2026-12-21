//! GPU and CPU temperature readings for the menu bar's system monitor.
//!
//! - **GPU (NVIDIA):** Loaded dynamically from `nvml.dll` in System32. Reads
//!   in microseconds with no admin rights and degrades silently to `None` when
//!   no NVIDIA driver is present.
//! - **CPU:** Windows has no standard user-mode API for CPU die temperature
//!   (MSRs require Ring 0). A background thread (`muelle-thermals`) polls
//!   `root\LibreHardwareMonitor`, `root\OpenHardwareMonitor`, and finally
//!   `root\wmi` (`MSAcpi_ThermalZoneTemperature`) every 3 s — backing off to
//!   60 s when none of them exposes a sensor, and never blocking the UI thread.

use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
            },
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Variant::{VT_I4, VT_R4, VT_R8, VT_UI4, VariantClear},
            Wmi::{
                IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
                WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE, WbemLocator,
            },
        },
    },
    core::{BSTR, PCSTR, w},
};

/// Sentinel stored in the atomic CPU temperature slot when no reading exists.
const NO_TEMP: u8 = u8::MAX;

/// Polling cadence when a CPU sensor responds.
const POLL_ACTIVE: Duration = Duration::from_secs(3);

/// Retry cadence when no CPU sensor namespace/value is currently available.
const POLL_BACKOFF: Duration = Duration::from_secs(60);

/// `NVML_TEMPERATURE_GPU` from `nvml.h`.
const NVML_TEMPERATURE_GPU: u32 = 0;

/// `NVML_SUCCESS` from `nvml.h`.
const NVML_SUCCESS: i32 = 0;

type NvmlInitV2 = unsafe extern "C" fn() -> i32;
type NvmlShutdown = unsafe extern "C" fn() -> i32;
type NvmlDeviceGetHandleByIndexV2 = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type NvmlDeviceGetTemperature = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;

/// Dynamic handle to `nvml.dll` for fast, admin-free NVIDIA GPU temperature reads.
struct Nvml {
    module: HMODULE,
    shutdown: NvmlShutdown,
    get_temp: NvmlDeviceGetTemperature,
    device: *mut c_void,
}

impl Nvml {
    fn open() -> Option<Self> {
        // SAFETY: Loads the signed system copy of `nvml.dll` only from System32.
        let module =
            unsafe { LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()?;
        let load = || -> Option<Self> {
            // SAFETY: Symbols match the stable C ABI documented in `nvml.h`.
            unsafe {
                let init: NvmlInitV2 = std::mem::transmute(GetProcAddress(
                    module,
                    PCSTR(c"nvmlInit_v2".as_ptr().cast()),
                )?);
                let shutdown: NvmlShutdown = std::mem::transmute(GetProcAddress(
                    module,
                    PCSTR(c"nvmlShutdown".as_ptr().cast()),
                )?);
                let get_handle: NvmlDeviceGetHandleByIndexV2 = std::mem::transmute(GetProcAddress(
                    module,
                    PCSTR(c"nvmlDeviceGetHandleByIndex_v2".as_ptr().cast()),
                )?);
                let get_temp: NvmlDeviceGetTemperature = std::mem::transmute(GetProcAddress(
                    module,
                    PCSTR(c"nvmlDeviceGetTemperature".as_ptr().cast()),
                )?);
                if init() != NVML_SUCCESS {
                    return None;
                }
                let mut device: *mut c_void = std::ptr::null_mut();
                if get_handle(0, &mut device) != NVML_SUCCESS || device.is_null() {
                    let _ = shutdown();
                    return None;
                }
                Some(Self {
                    module,
                    shutdown,
                    get_temp,
                    device,
                })
            }
        };
        let loaded = load();
        if loaded.is_none() {
            // SAFETY: `module` was returned by `LoadLibraryExW` above and is not used again.
            unsafe {
                let _ = FreeLibrary(module);
            }
        }
        loaded
    }

    fn gpu_temp_c(&self) -> Option<u8> {
        let mut temp: u32 = 0;
        // SAFETY: `self.device` was returned by `nvmlInit_v2` / `nvmlDeviceGetHandleByIndex_v2`
        // and stays valid until `Drop` calls `nvmlShutdown`.
        let status = unsafe { (self.get_temp)(self.device, NVML_TEMPERATURE_GPU, &mut temp) };
        if status == NVML_SUCCESS && temp <= 130 {
            u8::try_from(temp).ok()
        } else {
            None
        }
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        // SAFETY: Balances `nvmlInit_v2` and `LoadLibraryExW` from `open`.
        unsafe {
            let _ = (self.shutdown)();
            let _ = FreeLibrary(self.module);
        }
    }
}

/// Live CPU and GPU temperature provider owned by the primary menu bar.
pub struct Thermals {
    nvml: Option<Nvml>,
    cpu_temp: Arc<AtomicU8>,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Thermals {
    /// Creates a provider without blocking the calling thread. GPU reads via
    /// NVML are ready immediately; CPU probes run on `muelle-thermals`.
    #[must_use]
    pub fn start() -> Self {
        let nvml = Nvml::open();
        let cpu_temp = Arc::new(AtomicU8::new(NO_TEMP));
        let shared = Arc::clone(&cpu_temp);
        let (stop, stopped) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("muelle-thermals".into())
            .spawn(move || cpu_worker(shared, stopped))
            .ok();
        Self {
            nvml,
            cpu_temp,
            stop: thread.is_some().then_some(stop),
            thread,
        }
    }

    /// Current NVIDIA GPU temperature in degrees Celsius, if available.
    #[must_use]
    pub fn gpu_temp_c(&self) -> Option<u8> {
        self.nvml.as_ref().and_then(Nvml::gpu_temp_c)
    }

    /// Latest CPU temperature in degrees Celsius from the background worker.
    #[must_use]
    pub fn cpu_temp_c(&self) -> Option<u8> {
        let value = self.cpu_temp.load(Ordering::Relaxed);
        (value != NO_TEMP).then_some(value)
    }
}

impl Drop for Thermals {
    fn drop(&mut self) {
        let _ = self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn cpu_worker(slot: Arc<AtomicU8>, stopped: mpsc::Receiver<()>) {
    // SAFETY: Balanced with `CoUninitialize` below on the same thread.
    let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let com_ok = com_hr.is_ok();
    crate::power::set_thread_efficiency(true);

    let mut preferred_ns: Option<CpuSource> = None;
    loop {
        let reading = if com_ok {
            let (value, source) = query_cpu_temp(preferred_ns);
            preferred_ns = source;
            value
        } else {
            None
        };
        slot.store(reading.unwrap_or(NO_TEMP), Ordering::Relaxed);
        let wait = if reading.is_some() {
            POLL_ACTIVE
        } else {
            POLL_BACKOFF
        };
        match stopped.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }

    if com_ok {
        // SAFETY: Balances `CoInitializeEx` on this thread.
        unsafe { CoUninitialize() };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CpuSource {
    LibreHardwareMonitor,
    OpenHardwareMonitor,
    AcpiThermalZone,
}

fn query_cpu_temp(preferred: Option<CpuSource>) -> (Option<u8>, Option<CpuSource>) {
    let order = match preferred {
        Some(first) => [
            first,
            CpuSource::LibreHardwareMonitor,
            CpuSource::OpenHardwareMonitor,
            CpuSource::AcpiThermalZone,
        ],
        None => [
            CpuSource::LibreHardwareMonitor,
            CpuSource::OpenHardwareMonitor,
            CpuSource::AcpiThermalZone,
            CpuSource::AcpiThermalZone,
        ],
    };
    let mut seen = [false; 3];
    for source in order {
        let idx = match source {
            CpuSource::LibreHardwareMonitor => 0,
            CpuSource::OpenHardwareMonitor => 1,
            CpuSource::AcpiThermalZone => 2,
        };
        if seen[idx] {
            continue;
        }
        seen[idx] = true;
        let temp = match source {
            CpuSource::LibreHardwareMonitor => query_hardware_monitor(r"root\LibreHardwareMonitor"),
            CpuSource::OpenHardwareMonitor => query_hardware_monitor(r"root\OpenHardwareMonitor"),
            CpuSource::AcpiThermalZone => query_acpi_thermal_zone(),
        };
        if temp.is_some() {
            return (temp, Some(source));
        }
    }
    (None, None)
}

fn connect_wmi(namespace: &str) -> Option<IWbemServices> {
    const RPC_C_AUTHN_WINNT: u32 = 10;
    const RPC_C_AUTHZ_NONE: u32 = 0;
    // SAFETY: Standard WMI locator connection on an initialized MTA thread.
    unsafe {
        let locator: IWbemLocator =
            CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let services = locator
            .ConnectServer(
                &BSTR::from(namespace),
                &BSTR::default(),
                &BSTR::default(),
                &BSTR::default(),
                0,
                &BSTR::default(),
                None,
            )
            .ok()?;
        let _ = CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        );
        Some(services)
    }
}

fn query_hardware_monitor(namespace: &str) -> Option<u8> {
    let services = connect_wmi(namespace)?;
    let query = BSTR::from("SELECT Name, Value FROM Sensor WHERE SensorType='Temperature'");
    let lang = BSTR::from("WQL");
    // SAFETY: Read-only forward-only WQL query.
    let enumerator = unsafe {
        services.ExecQuery(
            &lang,
            &query,
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )
    }
    .ok()?;

    let mut best: Option<(u8, u8)> = None; // (priority, celsius)
    loop {
        let mut objects: [Option<IWbemClassObject>; 1] = [None];
        let mut returned = 0u32;
        // SAFETY: Requests a single object from the active WMI enumerator.
        let hr = unsafe { enumerator.Next(WBEM_INFINITE, &mut objects, &mut returned) };
        if hr.is_err() || returned == 0 {
            break;
        }
        let Some(obj) = objects[0].take() else {
            break;
        };
        let Some(name) = get_string_prop(&obj, "Name") else {
            continue;
        };
        let Some(priority) = cpu_sensor_priority(&name) else {
            continue;
        };
        if let Some(celsius) = get_f64_prop(&obj, "Value").and_then(celsius_in_range) {
            match best {
                Some((best_prio, _)) if best_prio <= priority => {}
                _ => best = Some((priority, celsius)),
            }
        }
    }
    best.map(|(_, celsius)| celsius)
}

fn query_acpi_thermal_zone() -> Option<u8> {
    let services = connect_wmi(r"root\wmi")?;
    let query = BSTR::from("SELECT CurrentTemperature FROM MSAcpi_ThermalZoneTemperature");
    let lang = BSTR::from("WQL");
    // SAFETY: Read-only forward-only WQL query.
    let enumerator = unsafe {
        services.ExecQuery(
            &lang,
            &query,
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )
    }
    .ok()?;

    let mut hottest: Option<u8> = None;
    loop {
        let mut objects: [Option<IWbemClassObject>; 1] = [None];
        let mut returned = 0u32;
        // SAFETY: Requests a single object from the active WMI enumerator.
        let hr = unsafe { enumerator.Next(WBEM_INFINITE, &mut objects, &mut returned) };
        if hr.is_err() || returned == 0 {
            break;
        }
        let Some(obj) = objects[0].take() else {
            break;
        };
        if let Some(raw) = get_u32_prop(&obj, "CurrentTemperature")
            && let Some(celsius) = kelvin_tenths_to_celsius(raw)
        {
            hottest = Some(hottest.map_or(celsius, |prev| prev.max(celsius)));
        }
    }
    hottest
}

fn get_string_prop(obj: &IWbemClassObject, name: &str) -> Option<String> {
    let mut val = windows::Win32::System::Variant::VARIANT::default();
    let prop = windows::core::HSTRING::from(name);
    // SAFETY: `val` is initialized and cleared before returning.
    unsafe {
        if obj.Get(&prop, 0, &mut val, None, None).is_err() {
            return None;
        }
        let bstr = &val.Anonymous.Anonymous.Anonymous.bstrVal;
        let out = if val.Anonymous.Anonymous.vt == windows::Win32::System::Variant::VT_BSTR
            && !bstr.is_empty()
        {
            Some(bstr.to_string())
        } else {
            None
        };
        let _ = VariantClear(&mut val);
        out
    }
}

fn get_f64_prop(obj: &IWbemClassObject, name: &str) -> Option<f64> {
    let mut val = windows::Win32::System::Variant::VARIANT::default();
    let prop = windows::core::HSTRING::from(name);
    // SAFETY: `val` is initialized and cleared before returning.
    unsafe {
        if obj.Get(&prop, 0, &mut val, None, None).is_err() {
            return None;
        }
        let vt = val.Anonymous.Anonymous.vt;
        let out = if vt == VT_R4 {
            Some(f64::from(val.Anonymous.Anonymous.Anonymous.fltVal))
        } else if vt == VT_R8 {
            Some(val.Anonymous.Anonymous.Anonymous.dblVal)
        } else if vt == VT_I4 {
            Some(f64::from(val.Anonymous.Anonymous.Anonymous.lVal))
        } else {
            None
        };
        let _ = VariantClear(&mut val);
        out
    }
}

fn get_u32_prop(obj: &IWbemClassObject, name: &str) -> Option<u32> {
    let mut val = windows::Win32::System::Variant::VARIANT::default();
    let prop = windows::core::HSTRING::from(name);
    // SAFETY: `val` is initialized and cleared before returning.
    unsafe {
        if obj.Get(&prop, 0, &mut val, None, None).is_err() {
            return None;
        }
        let vt = val.Anonymous.Anonymous.vt;
        let out = if vt == VT_UI4 {
            Some(val.Anonymous.Anonymous.Anonymous.ulVal)
        } else if vt == VT_I4 {
            u32::try_from(val.Anonymous.Anonymous.Anonymous.lVal).ok()
        } else {
            None
        };
        let _ = VariantClear(&mut val);
        out
    }
}

/// Priority of a LibreHardwareMonitor / OpenHardwareMonitor temperature sensor
/// name for CPU reporting. Lower number = preferred.
#[must_use]
pub fn cpu_sensor_priority(name: &str) -> Option<u8> {
    let lower = name.to_ascii_lowercase();
    if lower.contains("cpu package") {
        Some(0)
    } else if lower.contains("tctl/tdie") || lower.contains("tdie") || lower.contains("tctl") {
        Some(1)
    } else if lower.contains("core (tctl") || lower.contains("core max") {
        Some(2)
    } else if lower.contains("cpu total") || lower == "cpu" {
        Some(3)
    } else {
        None
    }
}

/// Converts tenths of Kelvin (as reported by `MSAcpi_ThermalZoneTemperature`)
/// to degrees Celsius, rejecting impossible values outside `0..=130 °C`.
#[must_use]
pub fn kelvin_tenths_to_celsius(raw: u32) -> Option<u8> {
    let celsius = (f64::from(raw) / 10.0) - 273.15;
    celsius_in_range(celsius)
}

fn celsius_in_range(celsius: f64) -> Option<u8> {
    if !celsius.is_finite() || !(0.0..=130.0).contains(&celsius) {
        return None;
    }
    Some(celsius.round() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_acpi_kelvin_tenths_and_rejects_bogus_values() {
        // 333.15 K = 60.0 °C
        assert_eq!(kelvin_tenths_to_celsius(3332), Some(60));
        // 273.15 K = 0.0 °C
        assert_eq!(kelvin_tenths_to_celsius(2732), Some(0));
        // Below freezing / bogus zero
        assert_eq!(kelvin_tenths_to_celsius(0), None);
        // Above plausible die range
        assert_eq!(kelvin_tenths_to_celsius(5000), None);
    }

    #[test]
    fn prioritizes_cpu_package_over_generic_sensors() {
        assert_eq!(cpu_sensor_priority("CPU Package"), Some(0));
        assert_eq!(cpu_sensor_priority("Core (Tctl/Tdie)"), Some(1));
        assert_eq!(cpu_sensor_priority("Core Max"), Some(2));
        assert_eq!(cpu_sensor_priority("CPU Total"), Some(3));
        assert_eq!(cpu_sensor_priority("GPU Core"), None);
        assert_eq!(cpu_sensor_priority("NVMe Temperature"), None);
    }
}
