//! Thin helpers around foreign top-level windows. All coordinates are physical pixels.

use crate::geometry::{Point, Rect, Size};
use crate::{config, system};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

/// Upper bound for waiting on a window that does not respond.
const RESPONSE_TIMEOUT_MS: u32 = 100;

/// Desktop, taskbar, Start menu, menus: nothing the user would want to drag.
const SHELL_CLASSES: [&str; 9] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "XamlExplorerHostIslandWindow",
    "Windows.UI.Core.CoreWindow",
    "#32768",
];

impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

/// The draggable window under the cursor, if any. Called from the hook, so it must never send
/// messages to other windows: a hung program would stall the mouse.
pub fn draggable_at(p: Point) -> Option<HWND> {
    unsafe {
        let hit = WindowFromPoint(POINT { x: p.x, y: p.y });
        let hwnd = GetAncestor(hit, GA_ROOT);
        if hwnd.is_invalid() {
            return None;
        }
        if belongs_to_shell(hwnd) || is_fullscreen(hwnd) {
            return None;
        }
        let config = config::current();
        let excluded = !config.excluded.is_empty()
            && system::program_of(hwnd).is_some_and(|program| config.excludes(&program));
        (!excluded).then_some(hwnd)
    }
}

fn belongs_to_shell(hwnd: HWND) -> bool {
    let mut buffer = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) } as usize;
    let class = String::from_utf16_lossy(&buffer[..len]);
    SHELL_CLASSES.contains(&class.as_str())
}

fn style(hwnd: HWND) -> u32 {
    unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 }
}

/// Fullscreen games and videos: they cover the monitor and have no title bar. The desktop looks
/// the same, but is none.
pub fn is_fullscreen(hwnd: HWND) -> bool {
    let style = style(hwnd);
    let normal_frame = style & WS_CAPTION.0 == WS_CAPTION.0
        || (is_maximized(hwnd) && style & WS_THICKFRAME.0 != 0);
    !normal_frame
        && !belongs_to_shell(hwnd)
        && match (rect(hwnd), monitor_info(hwnd)) {
            (Some(window), Some(info)) => window.covers(&info.rcMonitor.into()),
            _ => false,
        }
}

pub fn is_resizable(hwnd: HWND) -> bool {
    style(hwnd) & WS_THICKFRAME.0 != 0
}

pub fn is_maximizable(hwnd: HWND) -> bool {
    style(hwnd) & WS_MAXIMIZEBOX.0 != 0
}

/// Like the button in the title bar. Does nothing for windows that do not have it.
pub fn minimize(hwnd: HWND) {
    if style(hwnd) & WS_MINIMIZEBOX.0 != 0 {
        system_command(hwnd, SC_MINIMIZE);
    }
}

/// Like a double-click on the title bar.
pub fn toggle_maximized(hwnd: HWND) {
    if is_maximized(hwnd) {
        system_command(hwnd, SC_RESTORE);
    } else if is_maximizable(hwnd) {
        system_command(hwnd, SC_MAXIMIZE);
    }
}

fn system_command(hwnd: HWND, command: u32) {
    let command = WPARAM(command as usize);
    let _ = unsafe { PostMessageW(Some(hwnd), WM_SYSCOMMAND, command, LPARAM(0)) };
}

/// Whether the user wants windows to snap to the screen edges (Windows settings).
pub fn snapping_enabled() -> bool {
    [SPI_GETWINARRANGING, SPI_GETDOCKMOVING]
        .into_iter()
        .all(|setting| {
            let mut on = BOOL(1);
            let result = unsafe {
                SystemParametersInfoW(setting, 0, Some((&raw mut on).cast()), Default::default())
            };
            result.is_err() || on.as_bool()
        })
}

pub fn is_maximized(hwnd: HWND) -> bool {
    unsafe { IsZoomed(hwnd).as_bool() }
}

pub fn rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some(r.into())
}

fn monitor_info(hwnd: HWND) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut info).as_bool()
    }
    .then_some(info)
}

pub fn work_area(hwnd: HWND) -> Option<Rect> {
    monitor_info(hwnd).map(|info| info.rcWork.into())
}

pub fn monitors() -> Vec<Rect> {
    unsafe extern "system" fn add(_: HMONITOR, _: HDC, r: *mut RECT, list: LPARAM) -> BOOL {
        unsafe { (*(list.0 as *mut Vec<Rect>)).push((*r).into()) };
        true.into()
    }
    let mut list: Vec<Rect> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut list as isize));
    }
    list
}

/// Scaling of the monitor the window is on, 1.0 = 96 DPI.
pub fn scale(hwnd: HWND) -> f32 {
    unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0
}

/// File names of all programs with an ordinary window, sorted, without ourselves.
pub fn open_programs() -> Vec<String> {
    unsafe extern "system" fn add(hwnd: HWND, list: LPARAM) -> BOOL {
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(hwnd) };
        true.into()
    }
    let mut windows: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(add), LPARAM(&raw mut windows as isize));
    }
    let own = std::env::current_exe().ok();
    let own = own.as_ref().and_then(|p| p.file_name()?.to_str());
    let mut names: Vec<String> = windows
        .into_iter()
        .filter(|hwnd| is_ordinary(*hwnd))
        .filter_map(system::program_of)
        // Hosts all Store apps at once, so excluding it would do more than expected.
        .filter(|name| !name.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
        .filter(|name| own.is_none_or(|own| !name.eq_ignore_ascii_case(own)))
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

/// Visible, with a title, and not one of the invisible helpers many programs keep around.
fn is_ordinary(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        let extended = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        IsWindowVisible(hwnd).as_bool()
            && cloaked == 0
            && extended & WS_EX_TOOLWINDOW.0 == 0
            && GetWindowTextLengthW(hwnd) > 0
    }
}

/// Waits until the window has handled what was sent so far. Returns false if it hangs.
pub fn settle(hwnd: HWND) -> bool {
    send(hwnd, WM_NULL, LPARAM(0))
}

fn send(hwnd: HWND, msg: u32, lparam: LPARAM) -> bool {
    unsafe {
        SendMessageTimeoutW(
            hwnd,
            msg,
            WPARAM(0),
            lparam,
            SMTO_ABORTIFHUNG,
            RESPONSE_TIMEOUT_MS,
            None,
        )
        .0 != 0
    }
}

/// SWP_ASYNCWINDOWPOS keeps a hung window from blocking us.
const PLACE_FLAGS: SET_WINDOW_POS_FLAGS = SET_WINDOW_POS_FLAGS(
    SWP_NOZORDER.0 | SWP_NOOWNERZORDER.0 | SWP_NOACTIVATE.0 | SWP_ASYNCWINDOWPOS.0,
);

/// Moves without touching the size. This matters for programs that are not DPI-aware: their
/// size would be rounded on every step and slowly drift.
pub fn move_to(hwnd: HWND, r: &Rect) -> bool {
    unsafe { SetWindowPos(hwnd, None, r.left, r.top, 0, 0, PLACE_FLAGS | SWP_NOSIZE) }.is_ok()
}

pub fn place(hwnd: HWND, r: &Rect) -> bool {
    let size = r.size();
    unsafe { SetWindowPos(hwnd, None, r.left, r.top, size.w, size.h, PLACE_FLAGS) }.is_ok()
}

/// Size the window had before it was maximized.
pub fn normal_size(hwnd: HWND) -> Option<Size> {
    placement(hwnd).map(|p| Rect::from(p.rcNormalPosition).size())
}

fn placement(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    let mut p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut p) }.ok()?;
    Some(p)
}

/// Un-maximizes straight to `target`, without a detour via the old position.
pub fn restore_to(hwnd: HWND, target: &Rect) -> bool {
    set_placement(hwnd, SW_SHOWNORMAL, target)
        && (0..5).any(|_| settle(hwnd) && !is_maximized(hwnd))
}

/// Maximizes on the current monitor. `normal` is where the window goes when restored later.
pub fn maximize(hwnd: HWND, normal: &Rect) -> bool {
    set_placement(hwnd, SW_SHOWMAXIMIZED, normal)
}

fn set_placement(hwnd: HWND, show: SHOW_WINDOW_CMD, target: &Rect) -> bool {
    let (Some(mut p), Some(info)) = (placement(hwnd), monitor_info(hwnd)) else {
        return false;
    };
    // Placement uses workspace coordinates, which do not count a taskbar at the top or left.
    let dx = info.rcWork.left - info.rcMonitor.left;
    let dy = info.rcWork.top - info.rcMonitor.top;
    p.flags = WPF_ASYNCWINDOWPLACEMENT;
    p.showCmd = show.0 as u32;
    p.rcNormalPosition = RECT {
        left: target.left - dx,
        top: target.top - dy,
        right: target.right - dx,
        bottom: target.bottom - dy,
    };
    unsafe { SetWindowPlacement(hwnd, &p) }.is_ok()
}

/// Smallest size the program allows, in physical pixels.
pub fn min_size(hwnd: HWND) -> Size {
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let mut info = MINMAXINFO::default();
        info.ptMinTrackSize.x = GetSystemMetricsForDpi(SM_CXMINTRACK, dpi);
        info.ptMinTrackSize.y = GetSystemMetricsForDpi(SM_CYMINTRACK, dpi);
        send(hwnd, WM_GETMINMAXINFO, LPARAM(&raw mut info as isize));

        // Programs that are not DPI-aware answer in their own, unscaled pixels.
        let (mut monitor_dpi, mut unused) = (dpi, 0);
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut monitor_dpi, &mut unused);
        let scale = |v: i32| (i64::from(v) * i64::from(monitor_dpi) / i64::from(dpi)).max(1) as i32;
        Size {
            w: scale(info.ptMinTrackSize.x),
            h: scale(info.ptMinTrackSize.y),
        }
    }
}
