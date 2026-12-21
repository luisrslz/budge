//! The background program: main window, single instance, hook thread and config watcher.

use crate::system::APP_NAME;
use crate::{config, cursor, drag, hook, settings, system, tray};
use std::sync::OnceLock;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindFirstChangeNotificationW,
    FindNextChangeNotification,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

const CLASS_NAME: PCWSTR = w!("Budge.Main");
/// Sent by a second instance before it gives up.
const WM_ALREADY_RUNNING: u32 = WM_APP + 2;
const WM_SETTINGS_CHANGED: u32 = WM_APP + 3;
const QUIT_TIMEOUT_MS: u32 = 5000;

/// Explorer announces with this message that it (re)started and lost all tray icons.
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

pub fn run(just_installed: bool) -> Result<()> {
    unsafe {
        // Held until the process ends.
        let _instance = CreateMutexW(None, false, w!("Local\\Budge.SingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(hwnd) = FindWindowW(CLASS_NAME, None) {
                // The running instance may only open a window if we pass on that right.
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                PostMessageW(Some(hwnd), WM_ALREADY_RUNNING, WPARAM(0), LPARAM(0))?;
            }
            return Ok(());
        }
    }
    // For the file dialog in the settings.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    // Without a writable config the defaults apply. No reason not to start.
    let _ = config::create_if_missing();
    config::load();
    system::follow_dark_mode();
    let hwnd = create_main_window()?;
    start_hook_thread()?;
    tray::update(hwnd);
    if just_installed {
        tray::notify(
            hwnd,
            "Budge is running",
            "Hold Win and drag a window: left button moves, right button resizes. \
             Click this icon for settings.",
        );
    }
    watch_config_and_messages();
    Ok(())
}

/// Lets the main window react to new settings.
pub fn settings_changed() {
    post_to_main_window(WM_SETTINGS_CHANGED);
}

pub fn quit() {
    post_to_main_window(WM_CLOSE);
}

fn post_to_main_window(msg: u32) {
    unsafe {
        if let Ok(hwnd) = FindWindowW(CLASS_NAME, None) {
            let _ = PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// Whether this very file is already running without a tray icon. Starting it again is then the
/// only way to the settings, so the setup dialog must not get in the way.
pub fn runs_hidden() -> bool {
    config::load();
    !config::current().tray_icon
        && unsafe { FindWindowW(CLASS_NAME, None) }
            .ok()
            .and_then(system::path_of)
            .is_some_and(|path| std::env::current_exe().is_ok_and(|own| own == path))
}

/// Ends a running instance and waits until it is really gone.
pub fn quit_running() -> Result<()> {
    unsafe {
        let Ok(hwnd) = FindWindowW(CLASS_NAME, None) else {
            return Ok(());
        };
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process = OpenProcess(PROCESS_SYNCHRONIZE, false, pid)?;
        let result = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        let waited = WaitForSingleObject(process, QUIT_TIMEOUT_MS);
        let _ = CloseHandle(process);
        result?;
        if waited != WAIT_OBJECT_0 {
            return Err(Error::new(
                ERROR_TIMEOUT.to_hresult(),
                format!("{APP_NAME} is still running and could not be closed."),
            ));
        }
    }
    Ok(())
}

/// Never shown. Receives tray messages and requests to quit.
fn create_main_window() -> Result<HWND> {
    unsafe {
        TASKBAR_CREATED.get_or_init(|| RegisterWindowMessageW(w!("TaskbarCreated")));
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(main_window_proc),
            hInstance: instance,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS_NAME,
            &HSTRING::from(APP_NAME),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }
}

unsafe extern "system" fn main_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_DESTROY => {
            settings::close();
            tray::remove(hwnd);
            unsafe { PostQuitMessage(0) };
        }
        tray::WM_TRAY => tray::handle(hwnd, lparam.0),
        WM_SETTINGS_CHANGED => tray::update(hwnd),
        WM_ALREADY_RUNNING => settings::open(),
        _ if Some(&msg) == TASKBAR_CREATED.get() => tray::restore(hwnd),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

/// The hook gets its own thread so nothing else can ever delay the mouse.
fn start_hook_thread() -> Result<()> {
    let mouse = drag::start()?;
    let shaker = cursor::start()?;
    let (ready, installed) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("hook".into())
        .spawn(move || {
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
            let result = hook::install(mouse, shaker);
            let ok = result.is_ok();
            let _ = ready.send(result);
            if ok {
                let mut msg = MSG::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                    unsafe { DispatchMessageW(&msg) };
                }
            }
        })?;
    installed.recv().expect("hook thread reports its result")
}

/// Sleeps until there is a message or something in the config directory changed.
fn watch_config_and_messages() {
    unsafe {
        let watch = config::directory().and_then(|directory| {
            FindFirstChangeNotificationW(
                &HSTRING::from(directory.as_path()),
                false,
                FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_FILE_NAME,
            )
        });
        let mut handles = Vec::from_iter(watch);
        loop {
            let event = MsgWaitForMultipleObjects(
                (!handles.is_empty()).then_some(&handles),
                false,
                INFINITE,
                QS_ALLINPUT,
            );
            if event == WAIT_OBJECT_0 && !handles.is_empty() {
                config::load();
                settings::refresh();
                settings_changed();
                if FindNextChangeNotification(handles[0]).is_err() {
                    handles.clear();
                }
                continue;
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}
