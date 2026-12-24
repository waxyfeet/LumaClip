//! The files that LumaClipSetup.exe carries.

use super::*;
use crate::bundle::{
    extract_bundle_entry, is_safe_bundle_entry_name, parse_appended_bundle, write_uninstaller_stub,
};

const FILES: [&str; 4] = ["LumaClip.exe", "ffmpeg.exe", "avcodec-63.dll", "FFMPEG-LICENSE.txt"];

/// Where the place and the size of the signature are noted in [`program_header`].
const SIGNATURE_ENTRY: usize = 0x80 + 24 + 112 + 32;

fn unpack_all(setup: &Path, to: &Path) {
    let bundle = parse_appended_bundle(setup).unwrap();
    assert_eq!(bundle.entries.len(), FILES.len());
    fs::create_dir_all(to).unwrap();
    for entry in &bundle.entries {
        extract_bundle_entry(setup, bundle.zip_offset, entry, &to.join(&entry.name)).unwrap();
        assert_eq!(fs::read(to.join(&entry.name)).unwrap(), program(&entry.name));
    }
}

#[test]
fn what_was_packed_comes_out_again() {
    let dir = TestDir::new("bundle");
    let setup = dir.join("Setup.exe");
    write_setup(&setup, &FILES.map(|name| (name, program(name))));
    unpack_all(&setup, &dir.join("out"));

    let uninstaller = dir.join("Uninstaller.exe");
    let bundle = parse_appended_bundle(&setup).unwrap();
    write_uninstaller_stub(&setup, bundle.zip_offset, &uninstaller).unwrap();
    assert_eq!(fs::read(&uninstaller).unwrap(), program_header());
    assert!(parse_appended_bundle(&uninstaller).is_err(), "the uninstaller carries nothing");
}

/// Setups are packed by `scripts/build-release.ps1`, not by the function the tests here use.
#[test]
fn a_setup_from_the_release_script_can_be_read() {
    let dir = TestDir::new("script");
    write(dir.join("stub.exe"), program_header());
    for name in FILES {
        write(dir.join(name), program(name));
    }
    let files = FILES.map(|name| format!("'{name}' = \"$PWD\\{name}\"")).join("; ");
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command"])
        .arg(format!(
            "$ErrorActionPreference = 'Stop'; . $env:RELEASE_PARTS; \
             Write-SetupFile \"$PWD\\stub.exe\" ([ordered]@{{ {files} }}) \"$PWD\\Setup.exe\""
        ))
        .env("RELEASE_PARTS", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\scripts\release-parts.ps1"))
        .current_dir(&dir.0)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    unpack_all(&dir.join("Setup.exe"), &dir.join("out"));
    assert_eq!(parse_appended_bundle(&dir.join("Setup.exe")).unwrap().zip_offset, program_header().len() as u64);
}

/// Signing appends a signature and notes its place in the header, after the files were added.
#[test]
fn a_signed_setup_still_finds_its_files_and_its_uninstaller_claims_no_signature() {
    let dir = TestDir::new("signed");
    let setup = dir.join("Setup.exe");
    write_setup(&setup, &FILES.map(|name| (name, program(name))));
    let unsigned = fs::read(&setup).unwrap();
    // One of these needs no zeros in between, the others do.
    for extra in 0..8 {
        let mut signed = unsigned.clone();
        // A longer program moves everything behind it, as a real one of another size would.
        signed.splice(0x200..0x200, vec![b'x'; extra]);
        let zip_at = 0x200 + extra as u64;
        let trailer = signed.len() - 24;
        signed[trailer..trailer + 8].copy_from_slice(&zip_at.to_le_bytes());
        signed.resize(signed.len().next_multiple_of(8), 0);
        let signature_at = signed.len() as u32;
        signed.extend([0xAB; 1000]);
        signed[SIGNATURE_ENTRY..SIGNATURE_ENTRY + 4].copy_from_slice(&signature_at.to_le_bytes());
        signed[SIGNATURE_ENTRY + 4..SIGNATURE_ENTRY + 8].copy_from_slice(&1000u32.to_le_bytes());
        fs::write(&setup, &signed).unwrap();

        unpack_all(&setup, &dir.join("out"));
        let uninstaller = dir.join("Uninstaller.exe");
        write_uninstaller_stub(&setup, zip_at, &uninstaller).unwrap();
        let written = fs::read(&uninstaller).unwrap();
        assert_eq!(written.len(), zip_at as usize);
        assert_eq!(written[SIGNATURE_ENTRY..SIGNATURE_ENTRY + 8], [0; 8]);
    }
}

#[test]
fn a_cut_off_or_changed_setup_is_noticed() {
    let dir = TestDir::new("damaged");
    let setup = dir.join("Setup.exe");
    write_setup(&setup, &FILES.map(|name| (name, program(name))));
    let whole = fs::read(&setup).unwrap();
    for length in [0, 10, 0x200, whole.len() / 2, whole.len() - 1] {
        fs::write(&setup, &whole[..length]).unwrap();
        assert!(parse_appended_bundle(&setup).is_err(), "cut off after {length}");
    }
    // Numbers in the trailer that lead nowhere.
    let trailer = whole.len() - 24;
    for (zip_at, zip_len) in [(u64::MAX, 100), (100, u64::MAX), (0, 0), (whole.len() as u64, 100)] {
        let mut changed = whole.clone();
        changed[trailer..trailer + 8].copy_from_slice(&zip_at.to_le_bytes());
        changed[trailer + 8..trailer + 16].copy_from_slice(&zip_len.to_le_bytes());
        fs::write(&setup, &changed).unwrap();
        assert!(parse_appended_bundle(&setup).is_err(), "{zip_at} {zip_len}");
    }
}

#[test]
fn only_programs_and_the_licences_are_accepted() {
    for name in ["LumaClip.exe", "avcodec-63.dll", "FFMPEG-LICENSE.txt", "third-party-notices.TXT"] {
        assert!(is_safe_bundle_entry_name(name), "{name}");
    }
    for name in ["notes.txt", "run.bat", "installed-files.txt", r"..\FFMPEG-LICENSE.txt", r"..\a.exe", "C:a.exe", "x/a.dll"] {
        assert!(!is_safe_bundle_entry_name(name), "{name}");
    }
    let dir = TestDir::new("unsafe");
    let setup = dir.join("Setup.exe");
    write_setup(&setup, &[("LumaClip.exe", program("x")), (r"..\evil.exe", program("x"))]);
    assert!(parse_appended_bundle(&setup).is_err());
    write_setup(&setup, &[("ffmpeg.exe", program("x"))]);
    assert!(parse_appended_bundle(&setup).is_err(), "there is no LumaClip in it");
}
