//! Known folders, registry, processes and dialogs.

use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, HWND, WIN32_ERROR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Programs, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT,
    SHGetKnownFolderPath,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::{BOOL, GUID, HSTRING, PCSTR, PCWSTR, PWSTR, Result, w};

pub const APP_NAME: &str = "Budge";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Resource id from build.rs.
pub const ICON_ID: PCWSTR = PCWSTR(1 as _);

fn known_folder(id: &GUID) -> Result<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0 as _));
        Ok(PathBuf::from(path?))
    }
}

pub fn roaming_app_data() -> Result<PathBuf> {
    known_folder(&FOLDERID_RoamingAppData)
}

pub fn local_app_data() -> Result<PathBuf> {
    known_folder(&FOLDERID_LocalAppData)
}

pub fn start_menu() -> Result<PathBuf> {
    known_folder(&FOLDERID_Programs)
}

/// File name of the program a window belongs to, e.g. "notepad.exe".
pub fn program_of(hwnd: HWND) -> Option<String> {
    Some(path_of(hwnd)?.file_name()?.to_string_lossy().into_owned())
}

pub fn path_of(hwnd: HWND) -> Option<PathBuf> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        result.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(
            &buffer[..len as usize],
        )))
    }
}

/// A key below HKEY_CURRENT_USER. Nothing here needs admin rights.
pub struct Key(pub &'static str);

impl Key {
    pub fn text(&self, name: &str) -> Option<String> {
        let mut buffer = [0u16; 1024];
        let mut bytes = size_of_val(&buffer) as u32;
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(self.0),
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        }
        .ok()
        .ok()?;
        let len = buffer.iter().position(|c| *c == 0)?;
        Some(String::from_utf16_lossy(&buffer[..len])).filter(|s| !s.is_empty())
    }

    pub fn number(&self, name: &str) -> Option<u32> {
        let mut value = 0u32;
        let mut bytes = size_of::<u32>() as u32;
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(self.0),
                &HSTRING::from(name),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut value).cast()),
                Some(&mut bytes),
            )
        }
        .ok()
        .ok()?;
        Some(value)
    }

    pub fn bytes(&self, name: &str) -> Option<Vec<u8>> {
        let mut buffer = [0u8; 64];
        let mut bytes = buffer.len() as u32;
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(self.0),
                &HSTRING::from(name),
                RRF_RT_REG_BINARY,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        }
        .ok()
        .ok()?;
        Some(buffer[..bytes as usize].to_vec())
    }

    pub fn set_text(&self, name: &str, value: &str) -> Result<()> {
        let value = HSTRING::from(value);
        // Including the terminating zero.
        let bytes = (value.len() as u32 + 1) * 2;
        self.set(name, REG_SZ, value.as_ptr().cast(), bytes)
    }

    pub fn set_number(&self, name: &str, value: u32) -> Result<()> {
        self.set(name, REG_DWORD, (&raw const value).cast(), 4)
    }

    fn set(&self, name: &str, kind: REG_VALUE_TYPE, data: *const u8, bytes: u32) -> Result<()> {
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(self.0),
                &HSTRING::from(name),
                kind.0,
                Some(data.cast()),
                bytes,
            )
        }
        .ok()
    }

    pub fn delete_value(&self, name: &str) -> Result<()> {
        ignore_missing(unsafe {
            RegDeleteKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(self.0),
                &HSTRING::from(name),
            )
        })
    }

    pub fn delete(&self) -> Result<()> {
        ignore_missing(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(self.0)) })
    }
}

fn ignore_missing(result: WIN32_ERROR) -> Result<()> {
    if result == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    result.ok()
}

const RUN: Key = Key(r"Software\Microsoft\Windows\CurrentVersion\Run");
/// Where Task Manager and Settings store that the user turned an entry off.
const RUN_APPROVED: Key =
    Key(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");

pub fn autostart_enabled() -> bool {
    let turned_off = RUN_APPROVED
        .bytes(APP_NAME)
        .and_then(|state| state.first().copied())
        .is_some_and(|state| state & 1 != 0);
    RUN.text(APP_NAME).is_some() && !turned_off
}

/// Starts with `--run`: without it, a copy that is not installed would show the setup dialog at
/// every sign-in.
pub fn set_autostart(exe: Option<&Path>) -> Result<()> {
    RUN_APPROVED.delete_value(APP_NAME)?;
    match exe {
        Some(exe) => RUN.set_text(APP_NAME, &format!("\"{}\" --run", exe.display())),
        None => RUN.delete_value(APP_NAME),
    }
}

/// Lets Windows draw our menus dark when the system is set to dark. There is no official
/// function for this; every Windows 10 and 11 since 2019 has this one, and without it menus
/// simply stay light.
pub fn follow_dark_mode() {
    const SET_PREFERRED_APP_MODE: PCSTR = PCSTR(135 as _);
    const ALLOW_DARK: i32 = 1;
    unsafe {
        let Ok(library) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
        else {
            return;
        };
        if let Some(function) = GetProcAddress(library, SET_PREFERRED_APP_MODE) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(function);
            set_mode(ALLOW_DARK);
        }
    }
}

pub struct Dialog<'a> {
    pub instruction: &'a str,
    pub content: &'a str,
    /// Large buttons with an id each. A normal "Cancel" button is added.
    pub choices: &'a [(i32, &'a str)],
    pub checkbox: Option<(&'a str, bool)>,
}

impl Dialog<'_> {
    /// Returns the id of the chosen button (None if cancelled) and the state of the checkbox.
    pub fn show(&self) -> Result<(Option<i32>, bool)> {
        let title = HSTRING::from(APP_NAME);
        let instruction = HSTRING::from(self.instruction);
        let content = HSTRING::from(self.content);
        let labels: Vec<HSTRING> = self.choices.iter().map(|c| HSTRING::from(c.1)).collect();
        let buttons: Vec<TASKDIALOG_BUTTON> = self
            .choices
            .iter()
            .zip(&labels)
            .map(|(choice, label)| TASKDIALOG_BUTTON {
                nButtonID: choice.0,
                pszButtonText: PCWSTR(label.as_ptr()),
            })
            .collect();
        let (checkbox, checked) = self.checkbox.unwrap_or_default();
        let checkbox = HSTRING::from(checkbox);

        let mut flags = TDF_ALLOW_DIALOG_CANCELLATION;
        if !buttons.is_empty() {
            flags |= TDF_USE_COMMAND_LINKS;
        }
        if checked {
            flags |= TDF_VERIFICATION_FLAG_CHECKED;
        }
        let mut config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            hInstance: unsafe { GetModuleHandleW(None)? }.into(),
            dwFlags: flags,
            dwCommonButtons: if buttons.is_empty() {
                TDCBF_OK_BUTTON
            } else {
                TDCBF_CANCEL_BUTTON
            },
            pszWindowTitle: PCWSTR(title.as_ptr()),
            pszMainInstruction: PCWSTR(instruction.as_ptr()),
            pszContent: PCWSTR(content.as_ptr()),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            ..Default::default()
        };
        config.Anonymous1.pszMainIcon = ICON_ID;
        if self.checkbox.is_some() {
            config.pszVerificationText = PCWSTR(checkbox.as_ptr());
        }

        let (mut button, mut verified) = (0, BOOL(0));
        unsafe { TaskDialogIndirect(&config, Some(&mut button), None, Some(&mut verified))? };
        let chosen = self.choices.iter().any(|c| c.0 == button);
        Ok((chosen.then_some(button), verified.as_bool()))
    }
}

/// For errors in the middle of handling input, where a dialog must not run its own loop yet.
pub fn report(error: &windows::core::Error) {
    let message = error.message();
    std::thread::spawn(move || show_error(&message));
}

pub fn show_error(message: &str) {
    unsafe {
        let _ = TaskDialog(
            None,
            None,
            &HSTRING::from(APP_NAME),
            w!("Something went wrong."),
            &HSTRING::from(message),
            TDCBF_OK_BUTTON,
            TD_ERROR_ICON,
            None,
        );
    }
}
