//! Hands a drag over to Windows, as if the user had grabbed the title bar. This brings
//! everything Windows does with dragged windows: the snap bar at the top, snapping to the
//! sides and corners, and the preview of where the window will land.
//!
//! Windows only starts moving a window while that window's thread sees the left button down. The
//! hook has swallowed the click, so it is repeated here, and an invisible window under the cursor
//! catches it. A thread learns about buttons pressed elsewhere with its next input, so a key
//! without meaning follows. The program itself never notices a click.

use crate::geometry::Point;
use crate::window;
use std::sync::Once;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEINPUT, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

/// Marks our own mouse events, so that the hook lets them pass.
pub const OWN_INPUT: usize = 0x4275_6467;

const CLASS_NAME: PCWSTR = w!("Budge.Shield");
/// Large enough that the cursor cannot leave it before the click arrives.
const SHIELD_SIZE: i32 = 1000;
/// Activating a window takes a moment.
const FOREGROUND_TIMEOUT: Duration = Duration::from_millis(50);
const CLICK_TIMEOUT: Duration = Duration::from_millis(100);
const RELEASE_TIMEOUT: Duration = Duration::from_millis(30);
/// How long to wait for Windows to start moving, for each attempt.
const ATTEMPTS: [Duration; 3] = [
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(100),
];

/// A window being moved by Windows. Dropping it releases the button.
pub struct NativeMove {
    hwnd: HWND,
    from: Point,
    /// Windows has noticed that the mouse moved.
    moving: bool,
}

impl NativeMove {
    /// Returns None if the program does not play along. Nothing has happened then.
    pub fn start(hwnd: HWND, from: Point) -> Option<Self> {
        if !window::settle(hwnd) {
            return None;
        }
        wait_until(FOREGROUND_TIMEOUT, || {
            (unsafe { GetForegroundWindow() }) == hwnd
        })?;
        let shield = Shield::new()?;
        // From here on, every way out releases the button again.
        press();
        let this = Self {
            hwnd,
            from,
            moving: false,
        };
        wait_until(CLICK_TIMEOUT, || shield.clicked())?;
        const MOVE_BY_TITLE_BAR: usize = SC_MOVE as usize | HTCAPTION as usize;
        let at = (from.y as u16 as isize) << 16 | from.x as u16 as isize;
        // Windows ignores the command as long as the button seems to be up, so trying again does
        // no harm.
        let started = ATTEMPTS.iter().find_map(|patience| {
            tap_unused_key();
            std::thread::sleep(Duration::from_millis(2));
            unsafe {
                PostMessageW(
                    Some(hwnd),
                    WM_SYSCOMMAND,
                    WPARAM(MOVE_BY_TITLE_BAR),
                    LPARAM(at),
                )
            }
            .ok()?;
            wait_until(*patience, || has_mouse(hwnd))
        });
        if started.is_none() {
            drop(this);
            // Should the program get to the command later, the window would stick to the cursor.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0)) };
            return None;
        }
        Some(this)
    }

    /// Passes a mouse movement on to the window. Some programs, such as Windows Terminal, have
    /// content that takes the mouse for itself, so the window would hardly notice it is dragged.
    pub fn moved(&mut self, p: Point) {
        self.watch();
        // Not after Esc: the program would take it for a drag inside its window.
        if has_mouse(self.hwnd) {
            const LEFT_BUTTON_DOWN: usize = 1;
            let mut at = POINT { x: p.x, y: p.y };
            unsafe {
                let _ = ScreenToClient(self.hwnd, &mut at);
                let at = (at.y as u16 as isize) << 16 | at.x as u16 as isize;
                let button = WPARAM(LEFT_BUTTON_DOWN);
                let _ = PostMessageW(Some(self.hwnd), WM_MOUSEMOVE, button, LPARAM(at));
            }
        }
    }

    fn watch(&mut self) {
        self.moving = self.moving || is_moving(self.hwnd);
    }

    /// Releases the button. Returns the window and where it was grabbed if the drag was over
    /// before Windows had noticed any movement.
    pub fn finish(mut self) -> Option<(HWND, Point)> {
        self.watch();
        let missed = (!self.moving).then_some((self.hwnd, self.from));
        drop(self);
        missed.filter(|(hwnd, _)| window::settle(*hwnd))
    }
}

impl Drop for NativeMove {
    fn drop(&mut self) {
        let button = if buttons_swapped() {
            MOUSEEVENTF_RIGHTUP
        } else {
            MOUSEEVENTF_LEFTUP
        };
        send(button);
        // The content of some programs takes the release for itself, like the movements.
        if wait_until(RELEASE_TIMEOUT, || !has_mouse(self.hwnd)).is_none() {
            let _ = unsafe { PostMessageW(Some(self.hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(0)) };
            let _ = wait_until(RELEASE_TIMEOUT, || !has_mouse(self.hwnd));
        }
    }
}

fn press() {
    let button = if buttons_swapped() {
        MOUSEEVENTF_RIGHTDOWN
    } else {
        MOUSEEVENTF_LEFTDOWN
    };
    send(button);
}

/// Injected buttons are physical ones, which left-handed users may have swapped.
fn buttons_swapped() -> bool {
    unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
}

fn send(event: MOUSE_EVENT_FLAGS) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: event,
                dwExtraInfo: OWN_INPUT,
                ..Default::default()
            },
        },
    };
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
}

/// Presses a key that has no meaning to any program.
pub fn tap_unused_key() {
    const VK_UNASSIGNED: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_UNASSIGNED,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let keys = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    unsafe { SendInput(&keys, size_of::<INPUT>() as i32) };
}

fn wait_until(timeout: Duration, done: impl Fn() -> bool) -> Option<()> {
    let start = Instant::now();
    while !done() {
        if start.elapsed() > timeout {
            return None;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Some(())
}

/// Whether Windows has started to move the window and sends all mouse input there.
fn has_mouse(hwnd: HWND) -> bool {
    foreground_info().is_some_and(|info| info.hwndCapture == hwnd) || is_moving(hwnd)
}

fn is_moving(hwnd: HWND) -> bool {
    foreground_info()
        .is_some_and(|info| info.flags.contains(GUI_INMOVESIZE) && info.hwndMoveSize == hwnd)
}

/// Asking for the thread of the window instead would fail for consoles, which name a wrong one.
fn foreground_info() -> Option<GUITHREADINFO> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(0, &mut info) }.ok()?;
    Some(info)
}

/// Invisible window that catches the repeated click.
struct Shield(HWND);

impl Shield {
    fn new() -> Option<Self> {
        static REGISTER: Once = Once::new();
        unsafe {
            // The cursor may have moved on since the click.
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor).ok()?;
            let instance = GetModuleHandleW(None).ok()?.into();
            REGISTER.call_once(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(shield_proc),
                    hInstance: instance,
                    hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                    lpszClassName: CLASS_NAME,
                    ..Default::default()
                });
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                CLASS_NAME,
                None,
                WS_POPUP,
                cursor.x - SHIELD_SIZE / 2,
                cursor.y - SHIELD_SIZE / 2,
                SHIELD_SIZE,
                SHIELD_SIZE,
                None,
                None,
                Some(instance),
                None,
            )
            .ok()?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Some(Self(hwnd))
        }
    }

    fn clicked(&self) -> bool {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, Some(self.0), 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_LBUTTONDOWN {
                return true;
            }
            unsafe { DispatchMessageW(&msg) };
        }
        false
    }
}

impl Drop for Shield {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

unsafe extern "system" fn shield_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(h, msg, w, l) },
    }
}
