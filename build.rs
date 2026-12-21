//! Embeds icon, version and manifest. A .res file is simple enough to write by hand, and both
//! the Microsoft linker and lld accept it, so no resource compiler is needed.

use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }

    let mut res = Vec::new();
    // Every .res file starts with an empty entry.
    add(&mut res, 0, 0, &[]);
    add_icon(&mut res, &std::fs::read("assets/icon.ico").unwrap());
    add(&mut res, RT_VERSION, 1, &version_info());
    add(&mut res, RT_MANIFEST, 1, MANIFEST.as_bytes());

    let file = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("resources.res");
    std::fs::write(&file, res).unwrap();
    // For tests as well: without the manifest they would load the old common controls, which
    // have no task dialogs, and would not start.
    println!("cargo::rustc-link-arg={}", file.display());
}

fn add(res: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    let language: u16 = if kind == 0 { 0 } else { 0x0409 };
    res.extend((data.len() as u32).to_le_bytes());
    res.extend(32u32.to_le_bytes());
    for value in [0xffff, kind, 0xffff, id] {
        res.extend(value.to_le_bytes());
    }
    res.extend(0u32.to_le_bytes());
    res.extend(0u16.to_le_bytes());
    res.extend(language.to_le_bytes());
    res.extend([0; 8]);
    res.extend(data);
    pad(res);
}

fn pad(data: &mut Vec<u8>) {
    data.resize(data.len().next_multiple_of(4), 0);
}

/// An .ico file is a directory with offsets, followed by the images. As a resource, each image
/// is stored separately and the directory refers to it by id.
fn add_icon(res: &mut Vec<u8>, ico: &[u8]) {
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let entry = &ico[6 + usize::from(i) * 16..][..16];
        let number = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
        group.extend(&entry[..12]);
        group.extend((i + 1).to_le_bytes());
        add(res, RT_ICON, i + 1, &ico[number(12)..][..number(8)]);
    }
    add(res, RT_GROUP_ICON, 1, &group);
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// A node of the version tree. `value_length` counts bytes for binary data, characters for text.
fn node(key: &str, text: bool, value_length: usize, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut data = vec![0, 0];
    data.extend((value_length as u16).to_le_bytes());
    data.extend(u16::from(text).to_le_bytes());
    data.extend(utf16(key));
    pad(&mut data);
    data.extend(value);
    for child in children {
        pad(&mut data);
        data.extend(child);
    }
    let length = data.len() as u16;
    data[..2].copy_from_slice(&length.to_le_bytes());
    data
}

fn version_info() -> Vec<u8> {
    let part = |name: &str| -> u32 {
        let value = std::env::var(format!("CARGO_PKG_VERSION_{name}")).unwrap();
        value.parse().unwrap()
    };
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let high = part("MAJOR") << 16 | part("MINOR");
    let low = part("PATCH") << 16;
    let fixed: Vec<u8> = [
        0xfeef_04bd,
        0x0001_0000,
        high,
        low,
        high,
        low,
        0x3f,
        0,
        // Windows NT, application.
        0x0004_0004,
        1,
        0,
        0,
        0,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();

    let strings: Vec<Vec<u8>> = [
        // Task Manager and Settings show the description as the name of the program.
        ("FileDescription", "Budge"),
        ("ProductName", "Budge"),
        ("CompanyName", "luisrslz"),
        ("LegalCopyright", "MIT License"),
        ("OriginalFilename", "budge.exe"),
        ("InternalName", "budge"),
        ("FileVersion", &version),
        ("ProductVersion", &version),
    ]
    .into_iter()
    .map(|(key, value)| {
        let bytes = utf16(value);
        node(key, true, bytes.len() / 2, &bytes, &[])
    })
    .collect();
    let table = node("040904B0", true, 0, &[], &strings);
    let translation: Vec<u8> = [0x0409u16, 0x04b0]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();
    node(
        "VS_VERSION_INFO",
        false,
        fixed.len(),
        &fixed,
        &[
            node("StringFileInfo", true, 0, &[], &[table]),
            node(
                "VarFileInfo",
                true,
                0,
                &[],
                &[node("Translation", false, 4, &translation, &[])],
            ),
        ],
    )
}
