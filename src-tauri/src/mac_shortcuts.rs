//! AppKit handles menu shortcuts and full-screen Escape before the webview.
use block2::RcBlock;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags as Modifiers, NSWindow};
use objc2_core_graphics::{CGEventFlags, CGEventSource, CGEventSourceStateID};
use std::cell::Cell;
use std::ptr::NonNull;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use std::time::{Duration, Instant};
use tauri::{
    menu::{Menu, MenuItem, SubmenuBuilder, HELP_SUBMENU_ID, WINDOW_SUBMENU_ID},
    AppHandle, Builder, Manager, RunEvent, State, WebviewWindow, WindowEvent, Wry,
};

const DOUBLE_PRESS: Duration = Duration::from_millis(1500);
const HOLD: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct Shortcuts {
    intercept_escape: AtomicBool,
    quit: Mutex<Quit>,
}

#[derive(Default, PartialEq, Debug)]
enum Quit {
    #[default]
    Idle,
    Armed(Instant),
    Confirming,
}

impl Quit {
    fn press(&mut self, now: Instant, repeat: bool) -> bool {
        if repeat || *self == Self::Confirming {
            return false;
        }
        *self = match *self {
            Self::Armed(start) if now.duration_since(start) <= DOUBLE_PRESS => Self::Confirming,
            _ => Self::Armed(now),
        };
        true
    }

    fn held(&mut self, start: Instant, now: Instant) -> bool {
        if *self != Self::Armed(start) || now.duration_since(start) < HOLD {
            return false;
        }
        *self = Self::Confirming;
        true
    }

    fn blur(&mut self) {
        if matches!(self, Self::Armed(_)) {
            *self = Self::Idle;
        }
    }
}

#[tauri::command]
pub fn set_escape_target(state: State<Shortcuts>, active: bool) {
    state.intercept_escape.store(active, Ordering::Relaxed);
}

#[tauri::command]
pub fn finish_quit(app: AppHandle, state: State<Shortcuts>, accepted: bool) {
    if std::mem::take(&mut *state.quit.lock().unwrap()) == Quit::Confirming && accepted {
        app.exit(0);
    }
}

fn confirm_quit(window: &WebviewWindow) {
    if window
        .eval("window.dispatchEvent(new Event('dbgate:confirm-quit'))")
        .is_err()
    {
        *window.state::<Shortcuts>().quit.lock().unwrap() = Quit::Idle;
    }
}

fn press_quit(window: &WebviewWindow, event: &NSEvent) {
    let state = window.state::<Shortcuts>();
    let mut quit = state.quit.lock().unwrap();
    let start = Instant::now();
    if !quit.press(start, event.isARepeat()) {
        return;
    }
    let key = event.keyCode();
    let double = *quit == Quit::Confirming;
    drop(quit);
    if double {
        confirm_quit(window);
        return;
    }
    let _ = window.eval("window.dispatchEvent(new Event('dbgate:quit-hint'))");
    let window = window.clone();
    // Command-key releases can bypass local NSEvent monitors. Check the chord
    // only while armed, independently of the user's keyboard repeat settings.
    tauri::async_runtime::spawn(async move {
        let source = CGEventSourceStateID::CombinedSessionState;
        loop {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let state = window.state::<Shortcuts>();
            let mut quit = state.quit.lock().unwrap();
            if *quit != Quit::Armed(start)
                || !CGEventSource::key_state(source, key)
                || !CGEventSource::flags_state(source).contains(CGEventFlags::MaskCommand)
            {
                return;
            }
            if quit.held(start, Instant::now()) {
                drop(quit);
                confirm_quit(&window);
                return;
            }
        }
    });
}

fn install_monitor(window: WebviewWindow) -> tauri::Result<()> {
    // SAFETY: setup runs on the main thread. Only copy the main window number,
    // never retain a raw NSWindow pointer in the block.
    let number = unsafe { &*window.ns_window()?.cast::<NSWindow>() }.windowNumber();
    let consumed_escape = Cell::new(false);
    let monitor = RcBlock::new(move |ptr: NonNull<NSEvent>| {
        // SAFETY: AppKit supplies a live key-down event for this callback.
        let event = unsafe { ptr.as_ref() };
        if event.windowNumber() != number {
            return ptr.as_ptr();
        }
        let flags = event.modifierFlags()
            & (Modifiers::Command | Modifiers::Control | Modifiers::Option | Modifiers::Shift);
        if flags.is_empty() && event.keyCode() == 0x35 {
            // Repeats from the same press must not leave full screen after dismissal.
            if !event.isARepeat() {
                consumed_escape.set(
                    window
                        .state::<Shortcuts>()
                        .intercept_escape
                        .load(Ordering::Relaxed),
                );
                if consumed_escape.get() {
                    let _ = window.eval("window.dispatchEvent(new Event('dbgate:escape'))");
                }
            }
            if consumed_escape.get() {
                return std::ptr::null_mut();
            }
        }
        if flags == Modifiers::Command {
            let key = event
                .charactersIgnoringModifiers()
                .map(|s| s.to_string())
                .unwrap_or_default();
            if key.eq_ignore_ascii_case("q") || (!key.is_ascii() && event.keyCode() == 0x0c) {
                press_quit(&window, event);
                return std::ptr::null_mut();
            }
            if event.isARepeat() && (key.eq_ignore_ascii_case("w") || key.eq_ignore_ascii_case("r"))
            {
                return std::ptr::null_mut();
            }
        }
        ptr.as_ptr()
    });
    // SAFETY: AppKit copies this local block and runs it on the main thread
    // for the lifetime of this single-window application.
    unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &monitor)
    };
    Ok(())
}

fn menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    // Neither File nor Window should bind the default performClose: to Cmd+W.
    let check_updates = MenuItem::with_id(
        app,
        "check-updates",
        "Check for Updates…",
        true,
        None::<&str>,
    )?;
    let close = MenuItem::with_id(app, "close-tab", "Close Tab", true, Some("Cmd+W"))?;
    let refresh = MenuItem::with_id(app, "refresh", "Refresh Data", true, Some("Cmd+R"))?;
    Menu::with_items(
        app,
        &[
            &SubmenuBuilder::new(app, &app.package_info().name)
                .about(None)
                .item(&check_updates)
                .separator()
                .services()
                .separator()
                .hide()
                .hide_others()
                .show_all()
                .build()?,
            &SubmenuBuilder::new(app, "File").item(&close).build()?,
            &SubmenuBuilder::new(app, "Edit")
                .undo()
                .redo()
                .separator()
                .cut()
                .copy()
                .paste()
                .select_all()
                .build()?,
            &SubmenuBuilder::new(app, "View")
                .item(&refresh)
                .separator()
                .fullscreen()
                .build()?,
            &SubmenuBuilder::with_id(app, WINDOW_SUBMENU_ID, "Window")
                .minimize()
                .maximize()
                .build()?,
            &SubmenuBuilder::with_id(app, HELP_SUBMENU_ID, "Help").build()?,
        ],
    )
}

pub fn configure(builder: Builder<Wry>) -> Builder<Wry> {
    builder
        .manage(Shortcuts::default())
        .menu(menu)
        .setup(|app| {
            install_monitor(app.get_webview_window("main").unwrap())?;
            Ok(())
        })
        .on_menu_event(|app, event| {
            let script = match event.id().as_ref() {
                "check-updates" => "window.dispatchEvent(new Event('dbgate:check-updates'))",
                "close-tab" => "window.dispatchEvent(new Event('dbgate:close-tab'))",
                "refresh" => "window.dispatchEvent(new Event('dbgate:refresh'))",
                _ => return,
            };
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.eval(script);
            }
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = window.hide();
            }
            WindowEvent::Focused(false) => {
                window.state::<Shortcuts>().quit.lock().unwrap().blur();
            }
            _ => {}
        })
}

pub fn on_event(app: &AppHandle, event: RunEvent) {
    match event {
        RunEvent::ExitRequested {
            code: None, api, ..
        } => api.prevent_exit(),
        RunEvent::Reopen { .. } => {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_press_requires_two_distinct_presses_within_the_deadline() {
        let mut quit = Quit::Idle;
        let start = Instant::now();
        assert!(quit.press(start, false));
        assert!(!quit.press(start + Duration::from_millis(200), true));
        assert_eq!(quit, Quit::Armed(start));
        let next = start + DOUBLE_PRESS + Duration::from_millis(1);
        assert!(quit.press(next, false));
        assert_eq!(quit, Quit::Armed(next));
        assert!(quit.press(next + Duration::from_millis(500), false));
        assert_eq!(quit, Quit::Confirming);
        assert!(!quit.press(next + HOLD, false));
    }

    #[test]
    fn hold_confirms_once_and_only_after_one_second() {
        let start = Instant::now();
        let mut quit = Quit::Armed(start);
        assert!(!quit.held(start, start + Duration::from_millis(999)));
        assert!(quit.held(start, start + HOLD));
        assert!(!quit.held(start, start + HOLD));
        assert_eq!(quit, Quit::Confirming);
    }

    #[test]
    fn losing_focus_cancels_both_the_hold_and_the_double_press() {
        let start = Instant::now();
        let mut quit = Quit::Armed(start);
        quit.blur();
        let next = start + Duration::from_millis(100);
        assert!(quit.press(next, false));
        assert!(!quit.held(start, start + HOLD));
        assert_eq!(quit, Quit::Armed(next));
    }
}
