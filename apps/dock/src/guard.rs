//! Watchdog process: a minimal second `muelle.exe` that waits for the dock to
//! exit (normally, after a failure, or via End Task) and then restores the
//! Windows taskbar. Explicit recovery requests also replace that instance,
//! after a bounded graceful close and restoration of the desktop.

use std::{env, os::windows::process::CommandExt, process::Command, time::Duration};

use anyhow::{Context, Result};
use muelle_shell::{
    dock_link::DOCK_WINDOW_CLASS, power, system::set_window_transitions, taskbar,
    tracker::WindowTracker,
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM},
        System::Threading::{
            CreateEventW, EVENT_MODIFY_STATE, GetExitCodeProcess, NORMAL_PRIORITY_CLASS,
            OpenEventW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, TerminateProcess,
            WaitForMultipleObjects, WaitForSingleObject,
        },
        UI::WindowsAndMessaging::{
            FindWindowW, GetSystemMetrics, GetWindowThreadProcessId, PostMessageW, SM_SHUTTINGDOWN,
            SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT, SendMessageTimeoutW, WM_CLOSE,
        },
    },
    core::{HSTRING, Owned},
};

pub const FLAG: &str = "--guard";

/// Starts without a console in its own process group so Ctrl+C in the dock's
/// terminal does not also terminate the watchdog.
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const HEALTH_INTERVAL_MS: u32 = 5_000;
const PING_TIMEOUT_MS: u32 = 1_000;
const MISSES_BEFORE_RESTORE: u8 = 4;
const CLOSE_TIMEOUT_MS: u32 = 8_000;

fn recovery_event(pid: u32) -> HSTRING {
    HSTRING::from(format!("Local\\Muelle.Recover.{pid}"))
}

fn ready_event(pid: u32) -> HSTRING {
    HSTRING::from(format!("Local\\Muelle.GuardReady.{pid}"))
}

pub struct Channels {
    _restart: Owned<HANDLE>,
    _ready: Owned<HANDLE>,
}

/// Signal the existing guard, even if the UI thread can no longer pump messages.
/// A per-process channel keeps an old guard from restarting a newer instance.
pub fn request_restart(pid: u32) -> Result<()> {
    // SAFETY: The event name is local to this session and contains only a PID.
    unsafe {
        let ready = Owned::new(OpenEventW(
            SYNCHRONIZATION_SYNCHRONIZE,
            false,
            &ready_event(pid),
        )?);
        // Only recovery waits for readiness, never ordinary startup. This also
        // covers device creation failing before the child guard has started.
        anyhow::ensure!(
            WaitForSingleObject(*ready, 2_000) == WAIT_OBJECT_0,
            "el guardián de Muelle no confirmó que esté preparado"
        );
        let event = Owned::new(OpenEventW(EVENT_MODIFY_STATE, false, &recovery_event(pid))?);
        SetEvent(*event)?;
    }
    Ok(())
}

pub fn recover_existing() -> Result<()> {
    // A second launch may arrive before the first has created its HWND. Wait
    // briefly in this disposable process, never in the running dock's UI.
    for _ in 0..10 {
        // SAFETY: Read-only lookup; no messages or pointers cross process boundaries.
        if let Ok(window) = unsafe { FindWindowW(DOCK_WINDOW_CLASS, None) } {
            let mut pid = 0;
            unsafe {
                GetWindowThreadProcessId(window, Some(&mut pid));
            }
            request_restart(pid).context("no se pudo recuperar la instancia de Muelle")?;
            muelle_shell::log::line(
                "segunda apertura: se solicita recuperar la instancia existente",
            );
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    anyhow::bail!("Muelle aún está iniciándose o cerrándose; vuelve a abrirlo en unos segundos")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HealthTransition {
    None,
    Hung,
    Recovered,
}

#[derive(Default)]
struct Health {
    missed: u8,
    restored: bool,
}

impl Health {
    fn observe(&mut self, responsive: bool) -> HealthTransition {
        if responsive {
            self.missed = 0;
            if std::mem::replace(&mut self.restored, false) {
                return HealthTransition::Recovered;
            }
            return HealthTransition::None;
        }
        self.missed = self.missed.saturating_add(1);
        if self.missed >= MISSES_BEFORE_RESTORE && !self.restored {
            self.restored = true;
            return HealthTransition::Hung;
        }
        HealthTransition::None
    }
}

pub fn spawn() -> Result<Channels> {
    // SAFETY: This process owns the event until run_dock finishes; the guard
    // opens its own handle, so it survives UI cleanup and forced termination.
    let event = unsafe {
        Owned::new(CreateEventW(
            None,
            true,
            false,
            &recovery_event(std::process::id()),
        )?)
    };
    let ready = unsafe {
        Owned::new(CreateEventW(
            None,
            true,
            false,
            &ready_event(std::process::id()),
        )?)
    };
    let exe = env::current_exe().context("no se pudo localizar muelle.exe")?;
    // Creating a process maps and scans its image synchronously; just after
    // sign-in, while antivirus is still starting, that took 1.6 s on the UI's
    // critical path. The dock does not need the guard to draw: it only hides
    // the Windows taskbar once the guard confirms it is watching (`wait_ready`).
    std::thread::Builder::new()
        .name("muelle-guard-launch".into())
        .spawn(move || {
            let launched = Command::new(exe)
                .args([FLAG, &std::process::id().to_string()])
                .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
                .spawn();
            if let Err(error) = launched {
                muelle_shell::log::line(&format!("no se pudo lanzar el proceso guardián: {error}"));
            }
        })
        .context("no se pudo lanzar el proceso guardián")?;
    Ok(Channels {
        _restart: event,
        _ready: ready,
    })
}

/// Whether this dock's guard is running and watching it, waiting at most
/// `timeout`. Blocks, so call it off the UI thread. Without a guard, nothing
/// would give the taskbar back if the dock crashed, so it must not be hidden.
pub fn wait_ready(timeout: Duration) -> bool {
    wait_ready_for(std::process::id(), timeout)
}

fn wait_ready_for(pid: u32, timeout: Duration) -> bool {
    // SAFETY: The event name is local to this session and contains only a
    // PID; `run_dock` keeps the dock's event alive for the whole process.
    unsafe {
        let Ok(ready) = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &ready_event(pid)) else {
            return false;
        };
        let ready = Owned::new(ready);
        WaitForSingleObject(
            *ready,
            u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX),
        ) == WAIT_OBJECT_0
    }
}

/// Watchdog body: restores the taskbar after exit or a sustained UI hang.
pub fn run(pid: u32) -> Result<()> {
    // The watchdog may wait for weeks, so it should not compete for CPU or memory.
    power::run_as_background_process();
    // A fast startup failure can end the dock before this child opens it.
    // The taskbar still needs to be restored in that case.
    let process = match unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    } {
        Ok(process) => unsafe { Owned::new(process) },
        Err(error) => {
            muelle_shell::log::line(&format!(
                "el guardián no pudo abrir el dock (pid {pid}): {error}"
            ));
            restore_desktop();
            muelle_shell::log::flush();
            return Ok(());
        }
    };
    // SAFETY: The parent creates this event before launching its guard.
    let channels = (|| -> Result<_> {
        unsafe {
            let recovery = Owned::new(OpenEventW(
                SYNCHRONIZATION_SYNCHRONIZE,
                false,
                &recovery_event(pid),
            )?);
            let ready = Owned::new(OpenEventW(EVENT_MODIFY_STATE, false, &ready_event(pid))?);
            SetEvent(*ready)?;
            Ok(recovery)
        }
    })();
    let recovery = match channels {
        Ok(event) => event,
        Err(error) => {
            restore_desktop();
            return Err(error.context("no se pudo abrir el canal de recuperación"));
        }
    };
    let restart = match watch(pid, *process, *recovery) {
        Ok(restart) => restart,
        Err(error) => {
            muelle_shell::log::line(&format!("no se pudo supervisar Muelle: {error:#}"));
            false
        }
    };
    restore_desktop();
    drop(recovery);
    drop(process);
    // Never race the previous instance's mutex or the old guard's restoration.
    // A logoff/shutdown must not start a replacement during session teardown.
    if restart && unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } == 0 {
        let exe = env::current_exe().context("no se pudo localizar muelle.exe")?;
        Command::new(exe)
            .arg(crate::recovery::RECOVERED_FLAG)
            // The guard runs at IDLE priority; the replacement UI must not
            // inherit it or its animations/startup would be starved under load.
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | NORMAL_PRIORITY_CLASS.0)
            .spawn()
            .context("no se pudo reiniciar Muelle tras recuperar el escritorio")?;
        muelle_shell::log::line("escritorio recuperado; se inicia una interfaz gráfica nueva");
    }
    muelle_shell::log::flush();
    Ok(())
}

fn watch(pid: u32, process: HANDLE, recovery: HANDLE) -> Result<bool> {
    let mut health = Health::default();
    loop {
        // Reuse the existing health wait. A recovery request wakes immediately;
        // no new polling thread, timer or periodic allocation is needed.
        let wait =
            unsafe { WaitForMultipleObjects(&[process, recovery], false, HEALTH_INTERVAL_MS) };
        if wait == WAIT_OBJECT_0 {
            let mut code = 0;
            // The handle is already signaled, so this is the final status,
            // not STILL_ACTIVE. Do not resume a corrupted process or add a
            // second automatic retry policy on top of Task Scheduler.
            match unsafe { GetExitCodeProcess(process, &mut code) } {
                Ok(()) if code != 0 => muelle_shell::log::line(&format!(
                    "el dock terminó de forma anormal (pid {pid}), código 0x{code:08X}"
                )),
                Err(error) => muelle_shell::log::line(&format!(
                    "no se pudo leer el estado final del dock: {error}"
                )),
                _ => {}
            }
            // The UI may exit immediately after signaling its device loss.
            return Ok(unsafe { WaitForSingleObject(recovery, 0) } == WAIT_OBJECT_0);
        }
        if wait.0 == WAIT_OBJECT_0.0 + 1 {
            muelle_shell::log::line("recuperación solicitada; se cierra la instancia anterior");
            return stop_dock(pid, process, CLOSE_TIMEOUT_MS);
        }
        if wait != WAIT_TIMEOUT {
            anyhow::bail!("el guardián no pudo esperar al dock: {wait:?}");
        }
        match health.observe(ui_responds(pid)) {
            HealthTransition::None => {}
            HealthTransition::Hung => {
                muelle_shell::log::line(
                    "la interfaz dejó de responder; se restaura la barra de Windows",
                );
                // Keep monitoring this process. An unrelated hung app must not
                // hold the guard in window enumeration while it repairs the shell.
                taskbar::give_back_on_exit();
                // Apps must not wait on a hung window for their overlay calls.
                muelle_shell::taskband::restore_after_exit();
            }
            HealthTransition::Recovered => {
                muelle_shell::log::line(
                    "la interfaz volvió a responder; se solicita ocultar la barra de Windows",
                );
                notify_recovered(pid);
            }
        }
    }
}

fn dock_window(pid: u32) -> Option<HWND> {
    // SAFETY: Read-only window lookup verifying PID ownership.
    unsafe {
        let window = FindWindowW(DOCK_WINDOW_CLASS, None).ok()?;
        let mut owner = 0u32;
        GetWindowThreadProcessId(window, Some(&mut owner));
        (owner == pid).then_some(window)
    }
}

fn notify_recovered(pid: u32) {
    if let Some(window) = dock_window(pid) {
        // SAFETY: Non-blocking scalar message posted to the verified dock UI window.
        unsafe {
            let _ = PostMessageW(
                Some(window),
                crate::app::RETAKE_TASKBAR,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Only the parent's process handle can be terminated. Try ordinary window
/// close first; a wedged renderer, destructor or Explorer worker has a deadline.
fn stop_dock(pid: u32, process: HANDLE, timeout: u32) -> Result<bool> {
    unsafe {
        if let Some(window) = dock_window(pid) {
            let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        match WaitForSingleObject(process, timeout) {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => {
                muelle_shell::log::line(
                    "cierre de recuperación agotó su plazo; se finaliza solo la instancia anterior de Muelle",
                );
                if let Err(error) = TerminateProcess(process, 1)
                    && WaitForSingleObject(process, 0) != WAIT_OBJECT_0
                {
                    return Err(error.into());
                }
                Ok(WaitForSingleObject(process, CLOSE_TIMEOUT_MS) == WAIT_OBJECT_0)
            }
            other => anyhow::bail!("no se pudo esperar el cierre del dock: {other:?}"),
        }
    }
}

fn ui_responds(pid: u32) -> bool {
    let Some(window) = dock_window(pid) else {
        return false;
    };
    // SAFETY: The scalar-only health message runs on the dock's UI thread.
    // The timeout bounds an unresponsive peer; no COM call crosses threads.
    unsafe {
        SendMessageTimeoutW(
            window,
            crate::app::HEALTH_CHECK,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            PING_TIMEOUT_MS,
            None,
        )
        .0 != 0
    }
}

fn restore_desktop() {
    // If the dock exited cleanly, repeating its restoration is harmless.
    taskbar::give_back_on_exit();
    // And the taskbar's overlay calls, if the dock still held them.
    muelle_shell::taskband::restore_after_exit();
    // The dock turns off window transitions while it runs (genie effect); if
    // it died without restoring them, do it here.
    // The opt-in workspace mode can also have calmed windows on other desktops.
    for window in WindowTracker::default().list_with_workspaces(true) {
        set_window_transitions(window.hwnd, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::windows::io::AsRawHandle, process::Child};

    struct TestChild(Child);

    impl TestChild {
        fn spawn(mode: &str) -> Result<Self> {
            Ok(Self(
                Command::new(env::current_exe()?)
                    .args(["--exact", "guard::tests::recovery_child", "--nocapture"])
                    .env("MUELLE_RECOVERY_TEST_CHILD", mode)
                    .spawn()?,
            ))
        }

        fn handle(&self) -> HANDLE {
            HANDLE(self.0.as_raw_handle())
        }
    }

    impl Drop for TestChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn recovery_child() -> Result<()> {
        // Runs only in a dedicated child created by these tests, never the
        // user's dock or Explorer. No windows or shell settings are changed.
        let mode = env::var("MUELLE_RECOVERY_TEST_CHILD").unwrap_or_default();
        if mode == "access-violation-status" {
            // Model Windows' reported exit code without corrupting memory or
            // generating a WER dump on the developer's machine.
            std::process::exit(0xC0000005u32 as i32);
        }
        if mode == "blocked" {
            std::thread::sleep(Duration::from_secs(30));
        }
        if mode == "graphics-first" || mode == "graphics-repeat" {
            use windows::Win32::{
                Foundation::{D2DERR_RECREATE_TARGET, E_ACCESSDENIED},
                UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PM_REMOVE, PeekMessageW, WM_QUIT},
            };
            let pid = std::process::id();
            let event =
                unsafe { Owned::new(CreateEventW(None, true, false, &recovery_event(pid))?) };
            let _ready = unsafe { Owned::new(CreateEventW(None, true, true, &ready_event(pid))?) };
            let mut message = MSG::default();
            unsafe {
                let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
            }
            crate::recovery::configure(mode == "graphics-repeat");
            crate::recovery::graphics_error(
                &windows::core::Error::from_hresult(E_ACCESSDENIED).into(),
            );
            assert!(!unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool());
            let error =
                anyhow::Error::from(windows::core::Error::from_hresult(D2DERR_RECREATE_TARGET))
                    .context("simulated drawing loss");
            crate::recovery::graphics_error(&error);
            let expected = if mode == "graphics-first" {
                WAIT_OBJECT_0
            } else {
                WAIT_TIMEOUT
            };
            assert_eq!(unsafe { WaitForSingleObject(*event, 0) }, expected);
            assert!(unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool());
            assert_eq!(message.message, WM_QUIT);
            // Errors bubbling up through several drawing/dispatch boundaries
            // must not enqueue another quit or request another recovery.
            crate::recovery::graphics_error(&error);
            assert!(!unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool());
        }
        Ok(())
    }

    #[test]
    fn device_loss_requests_recovery_but_a_repeated_loss_only_quits() -> Result<()> {
        for mode in ["graphics-first", "graphics-repeat"] {
            let mut child = TestChild::spawn(mode)?;
            assert_eq!(
                unsafe { WaitForSingleObject(child.handle(), 5_000) },
                WAIT_OBJECT_0
            );
            assert!(child.0.try_wait()?.is_some_and(|status| status.success()));
        }
        Ok(())
    }

    #[test]
    fn recovery_channel_wakes_without_a_responsive_ui() -> Result<()> {
        let pid = std::process::id();
        let restart = unsafe { Owned::new(CreateEventW(None, true, false, &recovery_event(pid))?) };
        let _ready = unsafe { Owned::new(CreateEventW(None, true, true, &ready_event(pid))?) };
        request_restart(pid)?;
        assert_eq!(unsafe { WaitForSingleObject(*restart, 0) }, WAIT_OBJECT_0);
        Ok(())
    }

    #[test]
    fn normal_exit_does_not_restart_but_a_simultaneous_recovery_request_does() -> Result<()> {
        let child = TestChild::spawn("exit")?;
        let request = unsafe { Owned::new(CreateEventW(None, true, false, None)?) };
        assert_eq!(
            unsafe { WaitForSingleObject(child.handle(), 5_000) },
            WAIT_OBJECT_0
        );
        assert!(!watch(child.0.id(), child.handle(), *request)?);
        unsafe { SetEvent(*request)? };
        assert!(watch(child.0.id(), child.handle(), *request)?);
        Ok(())
    }

    #[test]
    fn the_taskbar_waits_for_a_guard_that_has_confirmed_it_is_watching() -> Result<()> {
        // A PID no real process has here, so parallel tests cannot share the event.
        let pid = u32::MAX - 0x4D55;
        // No channel yet (the guard is still being launched): never ready.
        assert!(!wait_ready_for(pid, Duration::from_millis(20)));
        let ready = unsafe { Owned::new(CreateEventW(None, true, false, &ready_event(pid))?) };
        // The channel exists but the guard has not opened it: still not ready.
        assert!(!wait_ready_for(pid, Duration::from_millis(20)));
        // A guard waiting for its launch is woken as soon as it confirms.
        let waiter = std::thread::spawn(move || wait_ready_for(pid, Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(30));
        unsafe { SetEvent(*ready)? };
        let woken = waiter
            .join()
            .map_err(|_| anyhow::anyhow!("the waiting thread panicked"))?;
        assert!(woken);
        Ok(())
    }

    #[test]
    fn native_failure_status_does_not_create_an_unbounded_restart_loop() -> Result<()> {
        let child = TestChild::spawn("access-violation-status")?;
        let request = unsafe { Owned::new(CreateEventW(None, true, false, None)?) };
        assert_eq!(
            unsafe { WaitForSingleObject(child.handle(), 5_000) },
            WAIT_OBJECT_0
        );
        let mut code = 0;
        unsafe {
            GetExitCodeProcess(child.handle(), &mut code)?;
        }
        assert_eq!(code, 0xC0000005);
        assert!(!watch(child.0.id(), child.handle(), *request)?);
        Ok(())
    }

    #[test]
    fn blocked_process_is_stopped_with_a_deadline_before_replacement() -> Result<()> {
        let child = TestChild::spawn("blocked")?;
        assert!(stop_dock(child.0.id(), child.handle(), 100)?);
        assert_eq!(
            unsafe { WaitForSingleObject(child.handle(), 0) },
            WAIT_OBJECT_0
        );
        Ok(())
    }

    #[test]
    fn intermittent_delay_does_not_restore_the_taskbar() {
        let mut health = Health::default();
        for _ in 0..3 {
            assert_eq!(health.observe(false), HealthTransition::None);
        }
        assert_eq!(health.observe(true), HealthTransition::None);
        for _ in 0..3 {
            assert_eq!(health.observe(false), HealthTransition::None);
        }
    }

    #[test]
    fn sustained_hang_restores_once_until_recovery() {
        let mut health = Health::default();
        for _ in 0..3 {
            assert_eq!(health.observe(false), HealthTransition::None);
        }
        assert_eq!(health.observe(false), HealthTransition::Hung);
        assert_eq!(health.observe(false), HealthTransition::None);
        assert_eq!(health.observe(true), HealthTransition::Recovered);
        assert_eq!(health.observe(true), HealthTransition::None);
        for _ in 0..3 {
            assert_eq!(health.observe(false), HealthTransition::None);
        }
        assert_eq!(health.observe(false), HealthTransition::Hung);
    }

    #[test]
    fn ping_timeout_tolerates_modern_standby_wake() {
        const { assert!(PING_TIMEOUT_MS >= 1_000) };
    }

    #[test]
    fn repeated_sleep_hang_and_recovery_cycles_emit_exact_transitions() {
        let mut health = Health::default();
        for _ in 0..2 {
            for _ in 0..(MISSES_BEFORE_RESTORE - 1) {
                assert_eq!(health.observe(false), HealthTransition::None);
            }
            assert_eq!(health.observe(false), HealthTransition::Hung);
            assert_eq!(health.observe(false), HealthTransition::None);
            assert_eq!(health.observe(true), HealthTransition::Recovered);
            assert_eq!(health.observe(true), HealthTransition::None);
        }
    }
}
