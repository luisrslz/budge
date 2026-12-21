<img src="assets/icon.png" width="72" alt="">

# Budge

[![Release](https://img.shields.io/github/v/release/luisrslz/budge)](https://github.com/luisrslz/budge/releases/latest)
[![Issues](https://img.shields.io/github/issues/luisrslz/budge)](https://github.com/luisrslz/budge/issues)
[![License](https://img.shields.io/github/license/luisrslz/budge)](LICENSE)

Bring Linux and macOS Desktop behaviour to Windows:

- Grab a window anywhere and drag it.
- Shake the mouse to find the cursor.

| Do this | What happens |
|---|---|
| Win + left drag | Moves the window, or snaps it at a screen edge |
| Win + right drag | Resizes it |
| Win + double-click | Maximizes or restores it |
| Win + middle click | Minimizes it |
| Shake the mouse | Makes the cursor big, so you can find it |

Tiny EXE that sits in the background: under 1 MB on disk, about 2 MB of memory. No admin rights, no internet connection.

## Install

Get `budge.exe` from the [latest release](https://github.com/luisrslz/budge/releases/latest) and
run it.

Windows may warn you because the EXE isn't signed. If you want to be sure, compare its hash with
`budge.exe.sha256`.

## Settings

Click the tray icon to get here. If you've hidden the icon, just start Budge again.

## Build it yourself

With [Rust](https://rustup.rs) and the Visual Studio Build Tools installed:

```powershell
cargo build --release
```

## License

[MIT](LICENSE)
