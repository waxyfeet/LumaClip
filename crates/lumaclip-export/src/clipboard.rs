use anyhow::{anyhow, Context, Result};
use std::path::Path;
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP};
use windows::Win32::UI::Shell::DROPFILES;

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct HGlobalGuard(Option<HGLOBAL>);

impl HGlobalGuard {
    fn new(hglobal: HGLOBAL) -> Self {
        Self(Some(hglobal))
    }

    fn as_hglobal(&self) -> HGLOBAL {
        self.0.expect("HGLOBAL already transferred to clipboard")
    }

    /// Disarms automatic `GlobalFree` once `SetClipboardData` takes ownership.
    fn disarm(mut self) -> HGLOBAL {
        self.0
            .take()
            .expect("HGLOBAL already transferred to clipboard")
    }
}

impl Drop for HGlobalGuard {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            unsafe {
                let _ = GlobalFree(h);
            }
        }
    }
}

/// `\\?\C:\x` -> `C:\x` and `\\?\UNC\server\share\x` -> `\\server\share\x`. Stripping only
/// `\\?\` from a network path leaves `UNC\server\...`, which names nothing, so the paste
/// silently did nothing for clips stored on a NAS or mapped drive.
fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

/// UTF-16 paths, each ended by a zero and the list by one more, as DROPFILES wants them. A
/// file that is not there is refused: pasting it would do nothing, without a word.
fn drop_list(paths: &[&Path]) -> Result<Vec<u16>> {
    if paths.is_empty() {
        return Err(anyhow!("There is no file to copy"));
    }
    let mut wide: Vec<u16> = Vec::new();
    for path in paths {
        if !path.is_file() {
            return Err(anyhow!("'{}' is not there any more", path.display()));
        }
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        // Strip `\\?\` verbatim prefix which some apps (including Electron/Discord) dislike in CF_HDROP
        wide.extend(strip_verbatim_prefix(&canonical.to_string_lossy()).encode_utf16());
        wide.push(0);
    }
    wide.push(0);
    Ok(wide)
}

/// What is on the clipboard gets another number with every change, whoever makes it. 0: Windows
/// does not say.
pub fn clipboard_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Puts files on the Windows clipboard as `CF_HDROP`, so that `Ctrl+V` in Discord uploads
/// them: one paste sends them all.
pub fn copy_files_to_clipboard(paths: &[&Path]) -> Result<()> {
    copy_files_to_clipboard_if(paths, |_| true).map(|_| ())
}

/// The same if `may` agrees. It hears the [`clipboard_number`] of what is there, at a time when
/// nobody else can change that. Gives the number before and after, `None` when it did not agree.
pub fn copy_files_to_clipboard_if(paths: &[&Path], may: impl FnOnce(u32) -> bool) -> Result<Option<(u32, u32)>> {
    let wide = drop_list(paths)?;
    let header_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = header_size + wide.len() * 2;

    let before = unsafe {
        let mut opened = false;
        let mut last_err = None;
        for attempt in 0..3 {
            match OpenClipboard(None) {
                Ok(()) => {
                    opened = true;
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 2 {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        }
        if !opened {
            return Err(last_err.unwrap()).context("OpenClipboard failed");
        }
        let _clipboard_guard = ClipboardGuard;
        let before = clipboard_number();
        if !may(before) {
            return Ok(None);
        }

        EmptyClipboard().context("EmptyClipboard failed")?;
        let raw_hglobal = GlobalAlloc(GHND, total_bytes).context("GlobalAlloc for CF_HDROP failed")?;
        let hglobal_guard = HGlobalGuard::new(raw_hglobal);

        let ptr = GlobalLock(hglobal_guard.as_hglobal());
        if ptr.is_null() {
            return Err(anyhow!("GlobalLock returned null"));
        }

        let dropfiles = DROPFILES {
            pFiles: header_size as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: false.into(),
            fWide: true.into(),
        };
        std::ptr::copy_nonoverlapping(
            &dropfiles as *const DROPFILES as *const u8,
            ptr as *mut u8,
            header_size,
        );
        std::ptr::copy_nonoverlapping(
            wide.as_ptr() as *const u8,
            (ptr as *mut u8).add(header_size),
            wide.len() * 2,
        );
        let _ = GlobalUnlock(hglobal_guard.as_hglobal());

        SetClipboardData(CF_HDROP.0 as u32, HANDLE(hglobal_guard.as_hglobal().0))
            .context("SetClipboardData(CF_HDROP) failed")?;
        // Ownership transferred to the Windows clipboard; prevent GlobalFree on drop.
        hglobal_guard.disarm();
        before
    };
    // Closed by now: that can count as a change of its own.
    Ok(Some((before, clipboard_number())))
}

fn write_clipboard_bytes(format_id: u32, data: &[u8], label: &str) -> Result<()> {
    unsafe {
        let raw_hglobal =
            GlobalAlloc(GHND, data.len()).with_context(|| format!("GlobalAlloc for {label} failed"))?;
        let guard = HGlobalGuard::new(raw_hglobal);
        let ptr = GlobalLock(guard.as_hglobal());
        if ptr.is_null() {
            return Err(anyhow!("GlobalLock returned null for {label}"));
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
        let _ = GlobalUnlock(guard.as_hglobal());
        SetClipboardData(format_id, HANDLE(guard.as_hglobal().0))
            .with_context(|| format!("SetClipboardData({label}) failed"))?;
        guard.disarm();
    }
    Ok(())
}

/// Copies a captured still frame to the Windows clipboard in both `PNG` (preferred by Discord/Slack/browsers)
/// and `CF_DIB` (universal Windows bitmap fallback).
pub fn copy_png_and_dib_to_clipboard(png_bytes: &[u8], bmp_bytes: &[u8]) -> Result<()> {
    if png_bytes.is_empty() {
        return Err(anyhow!("PNG image payload is empty"));
    }
    if bmp_bytes.len() <= 54 || &bmp_bytes[..2] != b"BM" {
        return Err(anyhow!("BMP image payload is invalid"));
    }
    // CF_DIB expects BITMAPINFOHEADER + pixels without the 14-byte BITMAPFILEHEADER
    let dib_bytes = &bmp_bytes[14..];

    unsafe {
        let mut opened = false;
        let mut last_err = None;
        for attempt in 0..3 {
            match OpenClipboard(None) {
                Ok(()) => {
                    opened = true;
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 2 {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        }
        if !opened {
            return Err(last_err.unwrap()).context("OpenClipboard failed");
        }
        let _clipboard_guard = ClipboardGuard;

        EmptyClipboard().context("EmptyClipboard failed")?;

        let png_fmt = RegisterClipboardFormatW(w!("PNG"));
        if png_fmt != 0 {
            write_clipboard_bytes(png_fmt, png_bytes, "PNG")?;
        }
        write_clipboard_bytes(CF_DIB.0 as u32, dib_bytes, "CF_DIB")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_prefix_is_removed_for_local_and_network_paths() {
        assert_eq!(strip_verbatim_prefix(r"\\?\C:\Clips\a.mp4"), r"C:\Clips\a.mp4");
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\nas\share\a.mp4"),
            r"\\nas\share\a.mp4"
        );
        assert_eq!(strip_verbatim_prefix(r"D:\a.mp4"), r"D:\a.mp4");
    }

    #[test]
    fn a_file_that_is_not_there_is_refused_before_the_clipboard_is_opened() {
        let there = std::env::temp_dir().join(format!("lumaclip_drop_list_{}.mp4", std::process::id()));
        std::fs::write(&there, "a clip").unwrap();
        let list = String::from_utf16(&drop_list(&[&there, &there]).unwrap()).unwrap();
        let names: Vec<&str> = list.split('\0').collect();
        assert!(matches!(names[..], [first, second, "", ""] if first == second && Path::new(first).is_file()), "{list:?}");

        assert!(drop_list(&[&there, &there.with_extension("gone")]).is_err());
        assert!(drop_list(&[]).is_err());
        std::fs::remove_file(&there).unwrap();
    }
}
