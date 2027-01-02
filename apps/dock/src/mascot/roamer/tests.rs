//! The roaming mascot on the real desktop, beside a running Muelle: it reads
//! where the windows are and never moves or changes one.
use super::*;
use windows::System::DispatcherQueueController;
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
};
use windows::Win32::UI::{
    Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
    WindowsAndMessaging::{
        DispatchMessageW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE,
        EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZESTART, FindWindowW, GetWindowRect, MSG,
        MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
        WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    },
};

/// The compositor needs this thread's queue, kept until the end.
fn queue() -> windows::core::Result<DispatcherQueueController> {
    // SAFETY: The options are complete; the queue belongs to this thread.
    unsafe {
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_STA,
        })
    }
}

/// The dock of the Muelle that runs meanwhile, if any.
fn dock_window() -> Option<HWND> {
    // SAFETY: A lookup by class.
    unsafe { FindWindowW(w!("MuelleWindow"), None) }.ok()
}

/// Where it shows: hidden, only a sliver stays at the edge.
fn dock() -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid output.
    unsafe { GetWindowRect(dock_window()?, &mut rect) }.ok()?;
    (rect.bottom - rect.top > 20).then_some(rect)
}

unsafe extern "system" fn on_event(
    _: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if object == 0 && child == 0 {
        if Some(window) == dock_window() {
            let dock = dock();
            return with(|roamer| roamer.dock_changed(dock));
        }
        if event == EVENT_SYSTEM_FOREGROUND {
            windows_reordered();
        } else {
            window_changed(window);
        }
    }
}

/// Up onto the dock when it shows under it, down when it hides.
#[test]
#[ignore = "shows the mascot on the real desktop for a moment"]
fn native_it_gets_on_the_dock_and_off_it() -> Result<()> {
    let _queue = queue()?;
    let gfx = Gfx::new()?;
    let monitor = muelle_shell::system::primary_monitor().context("no display")?;
    let floor = monitor.screen.bottom;
    let dock = RECT {
        left: monitor.screen.left,
        top: floor - 80,
        right: monitor.screen.right,
        bottom: floor,
    };
    let mut roamer = Roamer::new(&gfx, Character::Cat, &monitor, None)?;
    roamer.awake = true;
    let stand = |roamer: &mut Roamer, y: i32| {
        roamer.at.1 = y as f32;
        roamer.land()
    };
    stand(&mut roamer, floor)?;
    roamer.dock_changed(Some(dock))?;
    assert_eq!(
        (&roamer.doing, roamer.at.1),
        (&Doing::Fall, dock.top as f32)
    );
    stand(&mut roamer, dock.top)?;
    assert_eq!((&roamer.doing, roamer.on), (&Doing::Still, DOCK));
    // Nothing starts over while it stays the same.
    roamer.dock_changed(Some(dock))?;
    assert_eq!(roamer.doing, Doing::Still);
    roamer.dock_changed(None)?;
    assert_eq!((&roamer.doing, roamer.at.1), (&Doing::Fall, floor as f32));
    Ok(())
}

/// What opens over it, such as a menu, keeps its own clicks.
#[test]
#[ignore = "shows the mascot on the real desktop for a moment"]
fn native_it_stays_under_what_opens_over_it() -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;
    let _queue = queue()?;
    let gfx = Gfx::new()?;
    let monitor = muelle_shell::system::primary_monitor().context("no display")?;
    let mut roamer = Roamer::new(&gfx, Character::Cat, &monitor, None)?;
    roamer.at = (400.0, 500.0);
    roamer.place_hit(roamer.at);
    let center = POINT {
        x: (roamer.at.0 + roamer.size.0 / 2.0) as i32,
        y: (roamer.at.1 - roamer.size.1 / 2.0) as i32,
    };
    // SAFETY: A read-only query.
    let under = || unsafe { WindowFromPoint(center) };
    assert_eq!(under(), roamer.hit);
    let over = Roamer::new(&gfx, Character::Fox, &monitor, None)?;
    over.place_hit(roamer.at);
    assert_eq!(under(), over.hit);
    roamer.place_hit(roamer.at);
    assert_eq!(under(), over.hit);
    Ok(())
}

/// Hidden while it is held, say by Alt+Tab, it lets go of the mouse.
#[test]
#[ignore = "shows the mascot on the real desktop for a moment"]
fn native_hidden_while_held_it_lets_go_of_the_mouse() -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
    let _queue = queue()?;
    let gfx = Gfx::new()?;
    let monitor = muelle_shell::system::primary_monitor().context("no display")?;
    let mut roamer = Roamer::new(&gfx, Character::Cat, &monitor, None)?;
    roamer.wake()?;
    roamer.press(POINT { x: 400, y: 400 })?;
    // SAFETY: A read-only query of this thread.
    assert_eq!(unsafe { GetCapture() }, roamer.hit);
    roamer.sleep();
    // SAFETY: As above.
    assert!(unsafe { GetCapture() }.is_invalid());
    Ok(())
}

/// Let go of near the top or a side it holds on, then slips; and the pointer
/// reaches it wherever it is.
#[test]
#[ignore = "shows the mascot on the real desktop for a moment"]
fn native_it_holds_on_where_it_is_put_until_it_tires() -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;
    let _queue = queue()?;
    let gfx = Gfx::new()?;
    let monitor = muelle_shell::system::primary_monitor().context("no display")?;
    let mut roamer = Roamer::new(&gfx, Character::Fox, &monitor, None)?;
    roamer.awake = true;
    let (left, right) = roamer.sides();
    let top = roamer.hanging();
    let middle = (left + right) / 2.0;
    for (from, hold, at) in [
        ((middle, top - 10.0), Hold::Above, (middle, top)),
        ((left - 5.0, 600.0), Hold::Left, (left, 600.0)),
        ((right + 5.0, 600.0), Hold::Right, (right, 600.0)),
    ] {
        roamer.at = from;
        roamer.let_go((0.0, 0.0))?;
        roamer.land()?;
        assert_eq!((&roamer.doing, roamer.at), (&Doing::Hang(hold), at));
        let center = POINT {
            x: (at.0 + roamer.size.0 / 2.0) as i32,
            y: (at.1 - roamer.size.1 / 2.0) as i32,
        };
        // SAFETY: A read-only query.
        assert_eq!(unsafe { WindowFromPoint(center) }, roamer.hit, "{hold:?}");
        roamer.strength = 0;
        roamer.hang(hold)?;
        assert_eq!(roamer.doing, Doing::Fall);
        assert_eq!(roamer.grab, None);
        assert!(roamer.at.1 > at.1);
    }
    // Thrown up, it catches the menu bar; thrown down there, it does not.
    roamer.at = (middle, 600.0);
    roamer.let_go((0.0, -3000.0))?;
    assert_eq!((roamer.grab, roamer.at.1), (Some(Hold::Above), top));
    roamer.at = (middle, top);
    roamer.let_go((900.0, 900.0))?;
    assert_eq!(roamer.grab, None);
    Ok(())
}

/// Pulled off the menu bar its hands stay: it bounces back, and slips only
/// when it is pulled for too long, however far.
#[test]
#[ignore = "shows the mascot on the real desktop for a moment"]
fn native_its_arms_stretch_until_they_give_way() -> Result<()> {
    let _queue = queue()?;
    let gfx = Gfx::new()?;
    let monitor = muelle_shell::system::primary_monitor().context("no display")?;
    let mut roamer = Roamer::new(&gfx, Character::Santa, &monitor, None)?;
    roamer.awake = true;
    let rest = (900.0, roamer.hanging());
    let at = |down: i32| POINT {
        x: 910,
        y: rest.1 as i32 - 20 + down,
    };
    let hang = |roamer: &mut Roamer| {
        roamer.at = rest;
        roamer.strength = 3;
        roamer.dangle(Hold::Above, Face::Happy, Duration::from_secs(1))?;
        roamer.press(at(0))
    };
    hang(&mut roamer)?;
    roamer.drag(at(150))?;
    assert_eq!(roamer.at, (rest.0, rest.1 + 150.0));
    roamer.release()?;
    assert_eq!((roamer.grab, roamer.at), (Some(Hold::Above), rest));
    roamer.land()?;
    assert_eq!(roamer.doing, Doing::Hang(Hold::Above));
    // As far as its arms go it still holds on; then it tires, and slips.
    hang(&mut roamer)?;
    let limit = STRETCH * monitor.scale;
    roamer.drag(at(limit as i32 + 200))?;
    assert!(matches!(roamer.doing, Doing::Held { lifted: true, .. }));
    assert!((roamer.at.1 - rest.1 - limit).abs() < 1.0);
    roamer.tick()?;
    assert!(roamer.pull.is_some_and(|pull| pull.tired));
    roamer.tick()?;
    assert_eq!((&roamer.doing, roamer.pull), (&Doing::Fall, None));
    // Shown long enough to look at, if asked.
    if let Some(folder) = std::env::var_os("MUELLE_HOLD_SHOW") {
        for (index, down) in [60, 160, 300].into_iter().enumerate() {
            hang(&mut roamer)?;
            // SAFETY: Our own window, shown without the focus.
            unsafe {
                let _ = ShowWindow(roamer.window, SW_SHOWNOACTIVATE);
            }
            roamer.drag(POINT {
                x: 910 + index as i32 * 40,
                y: at(down).y,
            })?;
            let end = Instant::now() + Duration::from_millis(1500);
            std::fs::write(
                std::path::Path::new(&folder).join("shown"),
                index.to_string(),
            )?;
            while Instant::now() < end {
                // SAFETY: This thread's own queue, without its timers.
                unsafe {
                    let mut message = MSG::default();
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&message);
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            roamer.release()?;
        }
    }
    Ok(())
}

/// It hands its postcard over when it is clicked, not when it is dragged.
#[test]
#[ignore = "own windows only, hidden"]
fn native_a_click_hands_the_postcard_over() -> Result<()> {
    let _queue = queue()?;
    let gfx = Gfx::new()?;
    let monitor = muelle_shell::system::primary_monitor().context("no display")?;
    let mut roamer = Roamer::new(&gfx, Character::Santa, &monitor, None)?;
    roamer.at = (900.0, roamer.area.bottom as f32);
    let at = |by: i32| POINT {
        x: 910 + by,
        y: monitor.screen.bottom - 10,
    };
    for (mail, by, given) in [(false, 0, false), (true, 0, true), (true, 60, false)] {
        roamer.carry(mail)?;
        roamer.doing = Doing::Still;
        roamer.way.clear();
        roamer.press(at(0))?;
        roamer.drag(at(by))?;
        assert_eq!(roamer.hands_over(), given, "mail {mail}, moved {by}");
        roamer.release()?;
    }
    Ok(())
}

/// Watch it, pick it up, move windows from under it:
/// `ROAM_SECONDS=300 ROAM_CHARACTER=cat cargo test -p muelle roams_the_real_desktop -- --ignored`
#[test]
#[ignore = "shows the mascot on the real desktop for ROAM_SECONDS"]
fn roams_the_real_desktop() -> Result<()> {
    let _queue = queue()?;
    let seconds = std::env::var("ROAM_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(20);
    let character = std::env::var("ROAM_CHARACTER")
        .ok()
        .and_then(|name| serde_json::from_value(name.into()).ok())
        .unwrap_or_default();
    let gfx = Gfx::new()?;
    let monitor = muelle_shell::system::primary_monitor().context("no display")?;
    show(&gfx, character, &monitor, dock(), false)?;
    let hooks: Vec<_> = [
        EVENT_SYSTEM_FOREGROUND,
        EVENT_SYSTEM_MINIMIZESTART,
        EVENT_OBJECT_LOCATIONCHANGE,
        EVENT_OBJECT_HIDE,
        EVENT_OBJECT_DESTROY,
    ]
    .into_iter()
    // SAFETY: Out-of-context hooks on this thread, removed below.
    .map(|event| unsafe {
        SetWinEventHook(
            event,
            event,
            None,
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    })
    .collect();
    let end = Instant::now() + Duration::from_secs(seconds);
    let mut last = String::new();
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        // SAFETY: This thread's own message queue.
        unsafe {
            MsgWaitForMultipleObjectsEx(
                None,
                left.as_millis().min(250) as u32,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
        let state = LIVE.with(|live| {
            live.borrow()
                .as_ref()
                .map(|r| format!("{:?} on: {} {:?}", r.doing, r.on, r.now()))
        });
        let state = state.context("it stopped after an error, see the log")?;
        if state != last {
            println!("{state}");
            last = state;
        }
    }
    for hook in hooks {
        // SAFETY: Our own hooks.
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
    }
    stop();
    Ok(())
}

/// Every mascot holding on, as a BMP to look at.
#[test]
#[ignore = "writes MUELLE_HOLD_SHEET, without windows"]
fn draws_every_mascot_holding_on() -> Result<()> {
    let (cell, tile) = (4usize, 170usize);
    let holds = [
        (Hold::Above, false, Face::Happy),
        (Hold::Above, true, Face::Neutral),
        (Hold::Above, false, Face::Sad),
        (Hold::Left, false, Face::Neutral),
        (Hold::Left, true, Face::Neutral),
        (Hold::Right, false, Face::Neutral),
    ];
    let characters = [
        Character::Santa,
        Character::Crab,
        Character::Cat,
        Character::Fox,
        Character::Capybara,
        Character::Mochi,
        Character::Girl,
    ];
    let (width, height) = (tile * holds.len(), tile * characters.len());
    let mut pixels = vec![150u8; width * height * 4];
    for (row, character) in characters.into_iter().enumerate() {
        for (column, (hold, step, face)) in holds.into_iter().enumerate() {
            let image = hold_image(character, face, hold, step, cell as u32);
            for y in 0..image.height as usize {
                for x in 0..image.width as usize {
                    let from = (y * image.width as usize + x) * 4;
                    if image.bgra[from + 3] > 0 && y < tile && x < tile {
                        let to = ((row * tile + y) * width + column * tile + x) * 4;
                        pixels[to..to + 4].copy_from_slice(&image.bgra[from..from + 4]);
                    }
                }
            }
        }
    }
    let mut file = b"BM".to_vec();
    file.extend((54 + pixels.len() as u32).to_le_bytes());
    file.extend([0; 4]);
    file.extend(54u32.to_le_bytes());
    file.extend(40u32.to_le_bytes());
    file.extend((width as i32).to_le_bytes());
    file.extend((-(height as i32)).to_le_bytes());
    file.extend(1u16.to_le_bytes());
    file.extend(32u16.to_le_bytes());
    file.extend([0; 24]);
    file.extend(pixels);
    std::fs::write(std::env::var("MUELLE_HOLD_SHEET")?, file)?;
    Ok(())
}
