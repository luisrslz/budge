//! Icon in the notification area with its menu.

use crate::system::{self, APP_NAME, ICON_ID};
use crate::{config, settings, setup};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{LIM_SMALL, LoadIconMetric};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

/// Message the icon sends to the main window.
pub const WM_TRAY: u32 = WM_APP + 1;

static SHOWN: AtomicBool = AtomicBool::new(false);

const AUTOSTART: usize = 1;
const SETTINGS: usize = 2;
const QUIT: usize = 3;

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

/// Cuts off instead of overflowing; the rest stays zero.
fn copy(text: &str, target: &mut [u16]) {
    let end = target.len() - 1;
    for (t, c) in target[..end].iter_mut().zip(text.encode_utf16()) {
        *t = c;
    }
}

/// Shows or hides the icon, depending on the settings.
pub fn update(hwnd: HWND) {
    let wanted = config::current().tray_icon;
    if SHOWN.swap(wanted, Ordering::Relaxed) != wanted {
        if wanted {
            add(hwnd);
        } else {
            remove(hwnd);
        }
    }
}

/// Explorer restarted and forgot all icons.
pub fn restore(hwnd: HWND) {
    SHOWN.store(false, Ordering::Relaxed);
    update(hwnd);
}

fn add(hwnd: HWND) {
    let mut icon = data(hwnd);
    icon.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    icon.uCallbackMessage = WM_TRAY;
    copy(APP_NAME, &mut icon.szTip);
    icon.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    unsafe {
        let module = GetModuleHandleW(None).ok().map(Into::into);
        icon.hIcon = LoadIconMetric(module, ICON_ID, LIM_SMALL).unwrap_or_default();
        let _ = Shell_NotifyIconW(NIM_ADD, &icon);
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &icon);
        let _ = DestroyIcon(icon.hIcon);
    }
}

pub fn remove(hwnd: HWND) {
    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data(hwnd)) };
}

pub fn notify(hwnd: HWND, title: &str, text: &str) {
    let mut icon = data(hwnd);
    icon.uFlags = NIF_INFO;
    icon.dwInfoFlags = NIIF_RESPECT_QUIET_TIME;
    copy(title, &mut icon.szInfoTitle);
    copy(text, &mut icon.szInfo);
    let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &icon) };
}

/// `event` is the lParam of WM_TRAY.
pub fn handle(hwnd: HWND, event: isize) {
    let event = event as u32 & 0xffff;
    match event {
        WM_CONTEXTMENU => show_menu(hwnd),
        _ if event == NIN_SELECT || event == NIN_SELECT | NINF_KEY => settings::open(),
        _ => {}
    }
}

fn show_menu(hwnd: HWND) {
    let autostart = system::autostart_enabled();
    let chosen = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let check = if autostart { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING, SETTINGS, w!("Settings"));
        let _ = SetMenuDefaultItem(menu, SETTINGS as u32, 0);
        let _ = AppendMenuW(menu, MF_STRING | check, AUTOSTART, w!("Start with Windows"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, QUIT, w!("Quit"));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // Without this the menu would stay open when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        let chosen = TrackPopupMenuEx(menu, flags.0, p.x, p.y, hwnd, None);
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    };
    match chosen {
        AUTOSTART => {
            if let Err(error) = setup::toggle_autostart(!autostart) {
                system::show_error(&error.message());
            }
            settings::refresh();
        }
        SETTINGS => settings::open(),
        QUIT => {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        _ => {}
    }
}
