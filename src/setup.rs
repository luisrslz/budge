//! Installs, updates and removes the program for the current user, without admin rights.

use crate::app;
use crate::config;
use crate::system::{self, APP_NAME, Dialog, Key, VERSION};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{Error, HSTRING, Interface, Result};

const EXE_NAME: &str = "budge.exe";
const UNINSTALL: Key = Key(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Budge");

const INSTALL: i32 = 101;
const RUN_ONCE: i32 = 102;
const REMOVE: i32 = 103;

pub enum Choice {
    RunOnce,
    Done,
}

fn programs_directory() -> Result<PathBuf> {
    Ok(system::local_app_data()?.join("Programs"))
}

fn install_directory() -> Result<PathBuf> {
    Ok(programs_directory()?.join(APP_NAME))
}

fn installed_exe() -> Result<PathBuf> {
    Ok(install_directory()?.join(EXE_NAME))
}

fn shortcut() -> Result<PathBuf> {
    Ok(system::start_menu()?.join(format!("{APP_NAME}.lnk")))
}

pub fn runs_from_install_directory() -> bool {
    let canonical = |p: PathBuf| std::fs::canonicalize(p).ok();
    let own = std::env::current_exe().ok().and_then(canonical);
    own.is_some() && own == installed_exe().ok().and_then(canonical)
}

/// Refers to the installed program if there is one, otherwise to this file.
pub fn toggle_autostart(on: bool) -> Result<()> {
    if !on {
        return system::set_autostart(None);
    }
    let installed = installed_exe()?;
    if installed.exists() {
        system::set_autostart(Some(&installed))
    } else {
        system::set_autostart(Some(&std::env::current_exe()?))
    }
}

fn parse_version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.split('.').map(|p| p.parse().ok());
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

struct Texts {
    instruction: String,
    content: String,
    install: String,
}

/// Wording depends on which version is already there, if any.
fn texts(installed: Option<&str>) -> Texts {
    let keep = "Your settings are kept.";
    let Some(installed) = installed else {
        return Texts {
            instruction: format!("Install {APP_NAME} {VERSION}?"),
            content: concat!(env!("CARGO_PKG_DESCRIPTION"), ".").into(),
            install: "Install\nFor your account only, with a Start menu entry.".into(),
        };
    };
    let order = parse_version(VERSION).cmp(&parse_version(installed));
    let (instruction, action) = match order {
        std::cmp::Ordering::Greater => (format!("Update {APP_NAME} to {VERSION}?"), "Update"),
        std::cmp::Ordering::Equal => (
            format!("{APP_NAME} {VERSION} is already installed."),
            "Reinstall",
        ),
        std::cmp::Ordering::Less => (
            format!("A newer version of {APP_NAME} is already installed."),
            "Install the older version anyway",
        ),
    };
    Texts {
        instruction,
        content: format!("Installed version: {installed}. This file: {VERSION}."),
        install: format!("{action}\n{keep}"),
    }
}

/// Shown when the program is started from anywhere but its install directory.
pub fn ask() -> Result<Choice> {
    let exists = installed_exe()?.exists();
    let installed = exists.then(|| {
        UNINSTALL
            .text("DisplayVersion")
            .unwrap_or_else(|| "unknown".into())
    });
    let texts = texts(installed.as_deref());
    let (choice, autostart) = Dialog {
        instruction: &texts.instruction,
        content: &texts.content,
        choices: &[
            (INSTALL, &texts.install),
            (
                RUN_ONCE,
                "Run without installing\nRuns from the folder it is in now.",
            ),
        ],
        checkbox: Some(("Start with Windows", !exists || system::autostart_enabled())),
    }
    .show()?;
    match choice {
        Some(INSTALL) => {
            install(autostart)?;
            Ok(Choice::Done)
        }
        Some(RUN_ONCE) => {
            app::quit_running()?;
            // The checkbox counts for both choices.
            toggle_autostart(autostart)?;
            Ok(Choice::RunOnce)
        }
        _ => Ok(Choice::Done),
    }
}

fn install(autostart: bool) -> Result<()> {
    let exe = installed_exe()?;
    app::quit_running()?;
    replace_exe(&exe)?;
    config::create_if_missing()?;
    create_shortcut(&exe)?;
    register(&exe)?;
    system::set_autostart(autostart.then_some(&exe))?;
    Command::new(&exe).arg("--installed").spawn()?;
    Ok(())
}

/// Writes next to the old file first, so an error never leaves half a program behind.
fn replace_exe(exe: &Path) -> Result<()> {
    std::fs::create_dir_all(install_directory()?)?;
    let new = exe.with_extension("new");
    // Plain bytes instead of a file copy: the "downloaded from the internet" mark stays behind.
    std::fs::write(&new, std::fs::read(std::env::current_exe()?)?)?;
    let mut attempts = 0;
    while let Err(error) = std::fs::rename(&new, exe) {
        // Windows and virus scanners may hold the old file for a moment.
        attempts += 1;
        if attempts == 20 {
            let _ = std::fs::remove_file(&new);
            return Err(error.into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn create_shortcut(exe: &Path) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetDescription(&HSTRING::from(env!("CARGO_PKG_DESCRIPTION")))?;
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(shortcut()?.as_path()), true)
    }
}

/// The entry under "Installed apps".
fn register(exe: &Path) -> Result<()> {
    let path = exe.display();
    let size = std::fs::metadata(exe)?.len().div_ceil(1024);
    UNINSTALL.set_text("DisplayName", APP_NAME)?;
    UNINSTALL.set_text("DisplayVersion", VERSION)?;
    UNINSTALL.set_text("DisplayIcon", &path.to_string())?;
    UNINSTALL.set_text("Publisher", "luisrslz")?;
    UNINSTALL.set_text(
        "InstallLocation",
        &install_directory()?.display().to_string(),
    )?;
    UNINSTALL.set_text("UninstallString", &format!("\"{path}\" --uninstall"))?;
    UNINSTALL.set_number("EstimatedSize", size as u32)?;
    UNINSTALL.set_number("NoModify", 1)?;
    UNINSTALL.set_number("NoRepair", 1)
}

pub fn uninstall() -> Result<()> {
    let (choice, delete_config) = Dialog {
        instruction: &format!("Uninstall {APP_NAME}?"),
        content: "This removes the app, its Start menu entry and its startup entry.",
        choices: &[(REMOVE, "Uninstall")],
        checkbox: Some(("Also delete my settings", false)),
    }
    .show()?;
    if choice != Some(REMOVE) {
        return Ok(());
    }
    app::quit_running()?;
    system::set_autostart(None)?;
    match std::fs::remove_file(shortcut()?) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    if delete_config {
        let _ = std::fs::remove_file(config::file()?);
        // Only if empty: never delete files we did not create.
        let _ = std::fs::remove_dir(config::directory()?);
    }
    UNINSTALL.delete()?;
    Dialog {
        instruction: &format!("{APP_NAME} has been uninstalled."),
        content: if delete_config {
            "Your settings were deleted."
        } else {
            "Your settings were kept."
        },
        choices: &[],
        checkbox: None,
    }
    .show()?;
    delete_program_after_exit()
}

/// A running program cannot delete itself, so a hidden command prompt does it once we are gone.
/// It starts in the parent directory: that way no user path ends up in the command line.
fn delete_program_after_exit() -> Result<()> {
    if !installed_exe()?.exists() {
        return Ok(());
    }
    let script = format!(
        "/d /c \"for /l %i in (1,1,30) do @(del /f /q \"{APP_NAME}\\{EXE_NAME}\" 2>nul & \
         if exist \"{APP_NAME}\\{EXE_NAME}\" (ping -n 2 127.0.0.1 >nul) else \
         (rd \"{APP_NAME}\" 2>nul & exit))\""
    );
    let system_root = std::env::var_os("SystemRoot").ok_or_else(Error::empty)?;
    Command::new(PathBuf::from(system_root).join(r"System32\cmd.exe"))
        .raw_arg(script)
        .current_dir(programs_directory()?)
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(parse_version("0.10.0") > parse_version("0.9.9"));
        assert!(parse_version("1.0.0") > parse_version("unknown"));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
    }

    #[test]
    fn wording_fits_the_installed_version() {
        assert!(texts(None).install.starts_with("Install\n"));
        assert!(texts(Some("0.0.1")).install.starts_with("Update"));
        assert!(texts(Some(VERSION)).install.starts_with("Reinstall"));
        assert!(
            texts(Some("999.0.0"))
                .install
                .starts_with("Install the older")
        );
        assert!(texts(Some("unknown")).install.starts_with("Update"));
    }
}
