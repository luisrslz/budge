//! Settings, stored in `%APPDATA%\Budge\config.ini`. The settings window writes the file, but
//! it can also be edited by hand; changes apply as soon as it is saved.

use crate::system;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

pub const SENSITIVITY: RangeInclusive<f32> = 1.0..=10.0;
pub const CURSOR_SIZE: RangeInclusive<f32> = 2.0..=8.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub shake: bool,
    /// 1 (hard shaking) to 10 (slight shaking).
    pub sensitivity: u8,
    /// Factor by which the cursor grows.
    pub cursor_size: f32,
    /// File names such as "game.exe". Upper and lower case do not matter.
    pub excluded: Vec<String>,
    pub tray_icon: bool,
}

impl Config {
    const DEFAULT: Self = Self {
        shake: true,
        sensitivity: 5,
        cursor_size: 4.0,
        excluded: Vec::new(),
        tray_icon: true,
    };

    /// Unknown or broken lines keep their default, so a typo never stops the program.
    fn parse(text: &str) -> Self {
        let mut config = Self::DEFAULT;
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim();
            if line.starts_with(['#', ';']) {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            let number = value.parse::<f32>().ok().filter(|n| n.is_finite());
            let within = |range: RangeInclusive<f32>, n: f32| n.clamp(*range.start(), *range.end());
            match (key.trim().to_lowercase().as_str(), number) {
                ("shake", _) => config.shake = switch(value).unwrap_or(config.shake),
                ("tray_icon", _) => {
                    config.tray_icon = switch(value).unwrap_or(config.tray_icon);
                }
                ("sensitivity", Some(n)) => {
                    config.sensitivity = within(SENSITIVITY, n).round() as u8;
                }
                ("cursor_size", Some(n)) => config.cursor_size = within(CURSOR_SIZE, n),
                ("excluded_apps", _) => {
                    for entry in value.split(',') {
                        config.exclude(entry);
                    }
                }
                _ => {}
            }
        }
        config
    }

    fn to_ini(&self) -> String {
        format!(
            "# Budge settings. Use the settings window, or edit this file: changes apply on save.\r\n\
             # shake: on, off\r\n\
             # sensitivity: 1 to 10\r\n\
             # cursor_size: 2 to 8\r\n\
             # excluded_apps: game.exe, photoshop.exe\r\n\
             # tray_icon: on, off\r\n\
             \r\n\
             shake = {}\r\n\
             sensitivity = {}\r\n\
             cursor_size = {}\r\n\
             excluded_apps = {}\r\n\
             tray_icon = {}\r\n",
            on_off(self.shake),
            self.sensitivity,
            self.cursor_size,
            self.excluded.join(", "),
            on_off(self.tray_icon)
        )
    }

    pub fn excludes(&self, program: &str) -> bool {
        let program = program.to_lowercase();
        self.excluded.iter().any(|e| e.to_lowercase() == program)
    }

    /// Accepts a file name or a full path. Returns false if there is nothing to add.
    pub fn exclude(&mut self, entry: &str) -> bool {
        let entry = entry.trim().trim_matches('"');
        let name = entry.rsplit(['\\', '/']).next().unwrap_or_default().trim();
        if name.is_empty() {
            return false;
        }
        let mut name = name.to_string();
        if !name.to_lowercase().ends_with(".exe") {
            name.push_str(".exe");
        }
        let new = !self.excludes(&name);
        if new {
            self.excluded.push(name);
        }
        new
    }
}

fn switch(value: &str) -> Option<bool> {
    match value.to_lowercase().as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

static CURRENT: RwLock<Option<Arc<Config>>> = RwLock::new(None);

pub fn current() -> Arc<Config> {
    let current = CURRENT.read().unwrap_or_else(|e| e.into_inner());
    current
        .clone()
        .unwrap_or_else(|| Arc::new(Config::DEFAULT.clone()))
}

/// Applies the settings right away, without writing them to disk.
pub fn apply(config: Config) {
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(config));
}

pub fn directory() -> windows::core::Result<PathBuf> {
    Ok(system::roaming_app_data()?.join(system::APP_NAME))
}

pub fn file() -> windows::core::Result<PathBuf> {
    Ok(directory()?.join("config.ini"))
}

/// Writes next to the old file first, so an error never leaves half a file behind.
pub fn save(config: &Config) -> windows::core::Result<()> {
    std::fs::create_dir_all(directory()?)?;
    let file = file()?;
    let new = file.with_extension("new");
    std::fs::write(&new, config.to_ini())?;
    std::fs::rename(&new, &file)?;
    Ok(())
}

pub fn create_if_missing() -> windows::core::Result<()> {
    if file()?.exists() {
        return Ok(());
    }
    save(&Config::DEFAULT)
}

/// Keeps the previous settings if the file cannot be read, e.g. while an editor saves it.
pub fn load() {
    if let Some(bytes) = file().ok().and_then(|f| std::fs::read(f).ok()) {
        apply(Config::parse(&String::from_utf8_lossy(&bytes)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_settings_are_read_back() {
        assert_eq!(Config::parse(&Config::DEFAULT.to_ini()), Config::DEFAULT);
        let config = Config {
            shake: false,
            sensitivity: 8,
            cursor_size: 2.5,
            excluded: vec!["Game.exe".into(), "Foo Bar.exe".into()],
            tray_icon: false,
        };
        assert_eq!(Config::parse(&config.to_ini()), config);
    }

    #[test]
    fn values_are_limited() {
        let config = Config::parse("\u{feff}Sensitivity=99\r\ncursor_size = 0.1\r\nshake=OFF");
        assert_eq!(config.sensitivity, 10);
        assert_eq!(config.cursor_size, 2.0);
        assert!(!config.shake);
    }

    #[test]
    fn excluded_apps_are_cleaned_up() {
        let config = Config::parse(
            "excluded_apps = Game.EXE, \"C:\\Games\\Foo Bar.exe\", blender,,game.exe\n\
             excluded_apps = b.exe",
        );
        assert_eq!(
            config.excluded,
            ["Game.EXE", "Foo Bar.exe", "blender.exe", "b.exe"]
        );
        assert!(config.excludes("GAME.exe"));
        assert!(!config.excludes("other.exe"));
    }

    #[test]
    fn nonsense_keeps_defaults() {
        let text = "hello\nsensitivity = lots\ncursor_size = NaN\n= 3\nx = 1\nshake = maybe";
        assert_eq!(Config::parse(text), Config::DEFAULT);
    }
}
