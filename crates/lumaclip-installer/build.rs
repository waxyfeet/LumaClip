//! Puts the icon, the version details and the manifest into setup and uninstaller. Windows
//! shows them in Explorer and in its questions, and without them an unsigned file looks worse
//! than it is.
//!
//! The linker takes a resource file (`.res`) as it is. Writing the four resources here needs
//! neither Microsoft's resource compiler nor another package.

use std::path::PathBuf;
use std::{env, fs};

const ICON: &str = "../../apps/lumaclip-studio/src-tauri/icons/icon.ico";

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-env-changed=LUMACLIP_COMMIT");
    println!("cargo:rerun-if-env-changed=LUMACLIP_BUILD_DATE");

    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let mut res = resource(0, 0, &[]); // the file begins with an empty one
    add_icon(&mut res, &fs::read(ICON).expect("icon.ico of the app"));
    res.extend(resource(RT_VERSION, 1, &version_details(&version, &build_details())));
    res.extend(resource(RT_MANIFEST, 1, MANIFEST.as_bytes()));

    let file = PathBuf::from(env::var("OUT_DIR").unwrap()).join("setup.res");
    fs::write(&file, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", file.display());
    // Load the libraries this program is linked to from the system folder only. Otherwise one
    // of the same name next to setup, in the Downloads folder, would be taken.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    // The C runtime goes into the program. As a library of its own (VCRUNTIME140.dll) it is not
    // a part of Windows, and on a PC without it setup would not even open.
    println!("cargo:rustc-link-arg-bins=/NODEFAULTLIB:msvcrt");
    println!("cargo:rustc-link-arg-bins=/DEFAULTLIB:libcmt");
}

/// What the release script knows about this build: "b4549b8, 2026-12-25".
fn build_details() -> String {
    ["LUMACLIP_COMMIT", "LUMACLIP_BUILD_DATE"]
        .iter()
        .filter_map(|name| env::var(name).ok().filter(|value| !value.trim().is_empty()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn pad(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.len().next_multiple_of(4), 0);
}

fn resource(kind: u16, id: u16, data: &[u8]) -> Vec<u8> {
    const HEADER_LEN: u32 = 32;
    const ENGLISH: u16 = 0x0409;
    let mut out = Vec::new();
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(HEADER_LEN.to_le_bytes());
    for number in [0xFFFF, kind, 0xFFFF, id] {
        out.extend(number.to_le_bytes());
    }
    out.extend([0; 6]); // data version, memory flags
    out.extend(if kind == 0 { 0 } else { ENGLISH }.to_le_bytes());
    out.extend([0; 8]); // version, characteristics
    out.extend(data);
    pad(&mut out);
    out
}

/// Every picture in the file is a resource of its own, and a list of them is the icon.
fn add_icon(res: &mut Vec<u8>, ico: &[u8]) {
    const ENTRY_LEN: usize = 16;
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    let mut list = ico[..6].to_vec();
    for id in 1..=count {
        let entry = &ico[6 + (id as usize - 1) * ENTRY_LEN..][..ENTRY_LEN];
        let number = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
        let (len, offset) = (number(8), number(12));
        res.extend(resource(RT_ICON, id, &ico[offset..offset + len]));
        list.extend(&entry[..12]);
        list.extend(id.to_le_bytes());
    }
    res.extend(resource(RT_GROUP_ICON, 1, &list));
}

/// One entry of the version details. `text`: whether the value is text.
fn node(name: &str, value: &[u8], text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let value_len = if text { value.len() / 2 } else { value.len() };
    let mut out = vec![0, 0];
    out.extend((value_len as u16).to_le_bytes());
    out.extend((text as u16).to_le_bytes());
    out.extend(wide(name));
    pad(&mut out);
    out.extend(value);
    for child in children {
        pad(&mut out);
        out.extend(child);
    }
    let len = out.len() as u16;
    out[..2].copy_from_slice(&len.to_le_bytes());
    out
}

fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn version_details(version: &str, build: &str) -> Vec<u8> {
    let mut parts = version.split(['.', '-', '+']).map(|p| p.parse::<u32>().unwrap_or(0));
    let mut part = || parts.next().unwrap_or(0);
    let (major_minor, patch) = (part() << 16 | part(), part() << 16);
    const SIGNATURE: u32 = 0xFEEF_04BD;
    const WINDOWS_NT: u32 = 0x0004_0004;
    const PROGRAM: u32 = 1;
    let fixed: Vec<u8> = [
        SIGNATURE,
        0x0001_0000,
        major_minor,
        patch,
        major_minor,
        patch,
        0x3F,
        0,
        WINDOWS_NT,
        PROGRAM,
        0,
        0,
        0,
    ]
    .iter()
    .flat_map(|n| n.to_le_bytes())
    .collect();

    let product_version =
        if build.is_empty() { version.to_string() } else { format!("{version} ({build})") };
    let strings: Vec<Vec<u8>> = [
        ("CompanyName", "LumaClip"),
        ("FileDescription", "LumaClip Setup and Uninstaller"),
        ("FileVersion", version),
        ("InternalName", "LumaClipSetup"),
        ("LegalCopyright", "Copyright (c) 2026 LumaClip Contributors. MIT License."),
        ("OriginalFilename", "LumaClipSetup.exe"),
        ("ProductName", "LumaClip"),
        ("ProductVersion", &product_version),
    ]
    .iter()
    .map(|(name, value)| node(name, &wide(value), true, &[]))
    .collect();

    const ENGLISH_UNICODE: [u8; 4] = [0x09, 0x04, 0xB0, 0x04];
    let table = node("040904B0", &[], true, &strings);
    let translation = node("Translation", &ENGLISH_UNICODE, false, &[]);
    node(
        "VS_VERSION_INFO",
        &fixed,
        false,
        &[
            node("StringFileInfo", &[], true, &[table]),
            node("VarFileInfo", &[], true, &[translation]),
        ],
    )
}

/// `asInvoker`: setup installs for the one user and asks for no more rights than it is given.
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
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
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;
