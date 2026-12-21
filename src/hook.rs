//! Low-level mouse hook. Every mouse event of the whole system passes through here, so the
//! callback only decides and hands over; the actual work happens in the `drag` thread.

// False positive on the GNU toolchain: the initializer below already is const.
#![allow(clippy::missing_const_for_thread_local)]

use crate::cursor::Shaker;
use crate::drag::{Command, Mode, Mouse};
use crate::geometry::Point;
use crate::native::OWN_INPUT;
use crate::shake::Detector;
use crate::{config, window};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, VK_LWIN, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const LEFT: u8 = 1;
const RIGHT: u8 = 2;
const MIDDLE: u8 = 4;
const OTHER: u8 = 8;

struct State {
    mouse: Mouse,
    shaker: Shaker,
    detector: Detector,
    /// Buttons currently down. Drawing or selecting is not shaking.
    pressed: u8,
    /// Button that started the current drag, 0 if none.
    dragging: u8,
    /// Buttons whose press was swallowed, so the release has to be swallowed as well.
    swallowed: u8,
    last_click: Option<Click>,
}

/// A press of the left button with the Win key, which may become a double-click.
#[derive(Clone, Copy)]
struct Click {
    hwnd: HWND,
    at: Point,
    time_ms: u32,
}

impl Click {
    /// By the same rules as any double-click in Windows.
    fn is_followed_by(&self, next: &Self) -> bool {
        let (time, width, height) = unsafe {
            (
                GetDoubleClickTime(),
                GetSystemMetrics(SM_CXDOUBLECLK),
                GetSystemMetrics(SM_CYDOUBLECLK),
            )
        };
        self.hwnd == next.hwnd
            && next.time_ms.wrapping_sub(self.time_ms) <= time
            && (next.at.x - self.at.x).abs() <= width / 2
            && (next.at.y - self.at.y).abs() <= height / 2
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static KEYBOARD_HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
}

/// Installs the hooks for the calling thread, which must then run a message loop.
pub fn install(mouse: Mouse, shaker: Shaker) -> windows::core::Result<()> {
    STATE.set(Some(State {
        mouse,
        shaker,
        detector: Detector::new(unsafe { GetDpiForSystem() } as f32 / 96.0),
        pressed: 0,
        dragging: 0,
        swallowed: 0,
        last_click: None,
    }));
    unsafe {
        let module = GetModuleHandleW(None)?;
        SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(module.into()), 0)?;
        // Lock screen and UAC prompts take the mouse away; the button release never arrives.
        SetWinEventHook(
            EVENT_SYSTEM_DESKTOPSWITCH,
            EVENT_SYSTEM_DESKTOPSWITCH,
            None,
            Some(desktop_switched),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
    }
    Ok(())
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let p = Point {
            x: info.pt.x,
            y: info.pt.y,
        };
        let own = info.dwExtraInfo == OWN_INPUT;
        if !own && with_state(|s| s.handle(wparam.0 as u32, p, info.time)) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn desktop_switched(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    stop_keyboard_hook();
    with_state(|s| {
        s.mouse.cancel();
        s.dragging = 0;
        s.swallowed = 0;
        s.pressed = 0;
        s.last_click = None;
        false
    });
}

fn with_state(f: impl FnOnce(&mut State) -> bool) -> bool {
    STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => s.as_mut().is_some_and(f),
        Err(_) => false,
    })
}

fn win_key_down() -> bool {
    unsafe { GetAsyncKeyState(VK_LWIN.0.into()) < 0 || GetAsyncKeyState(VK_RWIN.0.into()) < 0 }
}

/// While the Win key is held, the keyboard keeps repeating it, and each repeat re-arms the Start
/// menu. This hook drops the repeats. It exists only from the click until the key is released.
fn start_keyboard_hook() {
    if KEYBOARD_HOOK.get().is_none() {
        let hook = unsafe {
            let module = GetModuleHandleW(None).ok().map(Into::into);
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0)
        };
        KEYBOARD_HOOK.set(hook.ok());
    }
}

fn stop_keyboard_hook() {
    if let Some(hook) = KEYBOARD_HOOK.take() {
        let _ = unsafe { UnhookWindowsHookEx(hook) };
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let key = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) }.vkCode;
        let is_win = key == VK_LWIN.0.into() || key == VK_RWIN.0.into();
        let released = matches!(wparam.0 as u32, WM_KEYUP | WM_SYSKEYUP);
        // The key state does not include the current event yet.
        if !win_key_down() || (is_win && released) {
            stop_keyboard_hook();
        } else if is_win {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

impl State {
    /// Returns true if the event must not reach any program.
    fn handle(&mut self, msg: u32, p: Point, time_ms: u32) -> bool {
        self.track_buttons(msg);
        match msg {
            WM_MOUSEMOVE => {
                if self.dragging != 0 {
                    self.mouse.moved(p);
                } else if self.pressed == 0 {
                    self.watch_for_shaking(p);
                }
                false
            }
            WM_LBUTTONDOWN => self.press(LEFT, p, time_ms),
            WM_RBUTTONDOWN => self.press(RIGHT, p, time_ms),
            WM_MBUTTONDOWN => self.press(MIDDLE, p, time_ms),
            WM_LBUTTONUP => self.release(LEFT, p),
            WM_RBUTTONUP => self.release(RIGHT, p),
            WM_MBUTTONUP => self.release(MIDDLE, p),
            _ => false,
        }
    }

    fn track_buttons(&mut self, msg: u32) {
        let (button, down) = match msg {
            WM_LBUTTONDOWN => (LEFT, true),
            WM_LBUTTONUP => (LEFT, false),
            WM_RBUTTONDOWN => (RIGHT, true),
            WM_RBUTTONUP => (RIGHT, false),
            WM_MBUTTONDOWN => (MIDDLE, true),
            WM_MBUTTONUP => (MIDDLE, false),
            WM_XBUTTONDOWN => (OTHER, true),
            WM_XBUTTONUP => (OTHER, false),
            _ => return,
        };
        if down {
            self.pressed |= button;
            self.detector.reset();
        } else {
            self.pressed &= !button;
        }
    }

    fn watch_for_shaking(&mut self, p: Point) {
        let now = self.shaker.now_ms();
        let config = config::current();
        let sensitivity = if config.shake { config.sensitivity } else { 0 };
        if self.detector.is_shaking(now, p, sensitivity) {
            self.shaker.shaken(now);
        }
    }

    fn press(&mut self, button: u8, p: Point, time_ms: u32) -> bool {
        if self.dragging == button {
            // The release got lost somewhere. Start over.
            self.mouse.cancel();
            self.dragging = 0;
        }
        if self.dragging != 0 {
            self.swallowed |= button;
            return true;
        }
        self.swallowed &= !button;
        if !win_key_down() {
            return false;
        }
        let Some(hwnd) = window::draggable_at(p) else {
            return false;
        };
        // Must be in place before the drag thread masks the Win key.
        start_keyboard_hook();
        self.swallowed |= button;
        let last_click = self.last_click.take();
        let mode = match button {
            MIDDLE => {
                self.mouse.command(Command::Minimize, hwnd);
                return true;
            }
            LEFT => {
                let click = Click {
                    hwnd,
                    at: p,
                    time_ms,
                };
                if last_click.is_some_and(|last| last.is_followed_by(&click)) {
                    self.mouse.command(Command::ToggleMaximized, hwnd);
                    return true;
                }
                self.last_click = Some(click);
                Mode::Move
            }
            _ => Mode::Resize,
        };
        self.mouse.pressed(mode, hwnd, p);
        self.dragging = button;
        true
    }

    fn release(&mut self, button: u8, p: Point) -> bool {
        if self.dragging == button {
            self.mouse.released(p);
            self.dragging = 0;
        }
        let swallow = self.swallowed & button != 0;
        self.swallowed &= !button;
        swallow
    }
}
