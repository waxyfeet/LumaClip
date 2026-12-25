//! The files LumaClipSetup.exe carries: a ZIP appended to the program itself, with a trailer
//! that says where it begins. A signature, if there is one, comes after that.

use crate::files::{is_plain_file_name, remove_file_if_exists};
use anyhow::{anyhow, bail, Context, Result};
use flate2::read::DeflateDecoder;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

pub(crate) const BUNDLE_TRAILER_MAGIC: &[u8; 8] = b"LUMAPKG1";
pub(crate) const BUNDLE_TRAILER_LEN: u64 = 24;
pub(crate) const BUNDLE_REQUIRED_FILES: [&str; 1] = ["LumaClip.exe"];

#[derive(Debug, Clone)]
pub(crate) struct BundleEntry {
    pub(crate) name: String,
    pub(crate) method: u16,
    pub(crate) crc32: u32,
    pub(crate) comp_size: u64,
    pub(crate) uncomp_size: u64,
    pub(crate) local_header_offset: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct AppendedBundle {
    pub(crate) zip_offset: u64,
    pub(crate) entries: Vec<BundleEntry>,
}

pub(crate) fn read_u16_le(buf: &[u8]) -> u16 {
    u16::from_le_bytes([buf[0], buf[1]])
}

pub(crate) fn read_u32_le(buf: &[u8]) -> u32 {
    u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])
}

pub(crate) fn read_u64_le(buf: &[u8]) -> u64 {
    u64::from_le_bytes([
        buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
    ])
}

pub(crate) fn parse_appended_bundle(exe_path: &Path) -> Result<AppendedBundle> {
    let mut f = fs::File::open(exe_path)
        .with_context(|| format!("Failed to open installer executable {}", exe_path.display()))?;
    let total_len = length_without_signature(&mut f)?;
    if total_len < BUNDLE_TRAILER_LEN + 22 {
        bail!("Installer binary is missing embedded release bundle trailer");
    }

    f.seek(SeekFrom::Start(total_len - BUNDLE_TRAILER_LEN))?;
    let mut trailer = [0u8; 24];
    f.read_exact(&mut trailer)?;
    if &trailer[16..24] != BUNDLE_TRAILER_MAGIC {
        bail!("There are no files in this setup (see scripts/build-release.ps1)");
    }

    let zip_offset = read_u64_le(&trailer[0..8]);
    let zip_len = read_u64_le(&trailer[8..16]);
    let ends_at = zip_offset.checked_add(zip_len).and_then(|n| n.checked_add(BUNDLE_TRAILER_LEN));
    if zip_len < 22 || ends_at != Some(total_len) {
        bail!("Corrupt embedded bundle trailer offsets");
    }

    // Locate PKZIP EOCD (0x06054b50) near end of embedded ZIP slice
    let tail_scan = zip_len.min(65_557) as usize;
    f.seek(SeekFrom::Start(zip_offset + zip_len - tail_scan as u64))?;
    let mut tail = vec![0u8; tail_scan];
    f.read_exact(&mut tail)?;

    let eocd_pos = (0..=tail_scan.saturating_sub(22))
        .rev()
        .find(|&i| &tail[i..i + 4] == b"PK\x05\x06")
        .ok_or_else(|| anyhow!("Missing ZIP End of Central Directory record"))?;

    let entry_count = read_u16_le(&tail[eocd_pos + 10..eocd_pos + 12]) as usize;
    let cd_size = read_u32_le(&tail[eocd_pos + 12..eocd_pos + 16]) as u64;
    let cd_offset = read_u32_le(&tail[eocd_pos + 16..eocd_pos + 20]) as u64;
    if cd_offset + cd_size > zip_len {
        bail!("Invalid ZIP Central Directory bounds");
    }

    f.seek(SeekFrom::Start(zip_offset + cd_offset))?;
    let mut cd_buf = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd_buf)?;

    let mut cursor = 0usize;
    let mut entries = Vec::with_capacity(entry_count);
    for _ in 0..entry_count {
        if cursor + 46 > cd_buf.len() || &cd_buf[cursor..cursor + 4] != b"PK\x01\x02" {
            bail!("Invalid ZIP Central Directory header");
        }
        let method = read_u16_le(&cd_buf[cursor + 10..cursor + 12]);
        let crc32 = read_u32_le(&cd_buf[cursor + 16..cursor + 20]);
        let mut comp_size = read_u32_le(&cd_buf[cursor + 20..cursor + 24]) as u64;
        let mut uncomp_size = read_u32_le(&cd_buf[cursor + 24..cursor + 28]) as u64;
        let name_len = read_u16_le(&cd_buf[cursor + 28..cursor + 30]) as usize;
        let extra_len = read_u16_le(&cd_buf[cursor + 30..cursor + 32]) as usize;
        let comment_len = read_u16_le(&cd_buf[cursor + 32..cursor + 34]) as usize;
        let mut local_off = read_u32_le(&cd_buf[cursor + 42..cursor + 46]) as u64;

        let name_start = cursor + 46;
        let extra_start = name_start + name_len;
        let next = extra_start + extra_len + comment_len;
        if next > cd_buf.len() {
            bail!("Truncated ZIP Central Directory entry");
        }
        let name = String::from_utf8_lossy(&cd_buf[name_start..extra_start]).into_owned();

        // Parse optional Zip64 extra field (tag 0x0001)
        let extra = &cd_buf[extra_start..extra_start + extra_len];
        let mut ex_pos = 0usize;
        while ex_pos + 4 <= extra.len() {
            let tag = read_u16_le(&extra[ex_pos..ex_pos + 2]);
            let sz = read_u16_le(&extra[ex_pos + 2..ex_pos + 4]) as usize;
            let data = &extra[ex_pos + 4..(ex_pos + 4 + sz).min(extra.len())];
            if tag == 0x0001 {
                let mut d_pos = 0usize;
                if uncomp_size == 0xFFFF_FFFF && d_pos + 8 <= data.len() {
                    uncomp_size = read_u64_le(&data[d_pos..d_pos + 8]);
                    d_pos += 8;
                }
                if comp_size == 0xFFFF_FFFF && d_pos + 8 <= data.len() {
                    comp_size = read_u64_le(&data[d_pos..d_pos + 8]);
                    d_pos += 8;
                }
                if local_off == 0xFFFF_FFFF && d_pos + 8 <= data.len() {
                    local_off = read_u64_le(&data[d_pos..d_pos + 8]);
                }
                break;
            }
            ex_pos += 4 + sz;
        }

        entries.push(BundleEntry {
            name,
            method,
            crc32,
            comp_size,
            uncomp_size,
            local_header_offset: local_off,
        });
        cursor = next;
    }

    for req in BUNDLE_REQUIRED_FILES {
        if !entries
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case(req) && e.uncomp_size >= 1024)
        {
            bail!("Embedded release bundle is missing required binary: {req}");
        }
    }

    for entry in &entries {
        if !is_safe_bundle_entry_name(&entry.name) {
            bail!("Unsafe or unsupported entry in embedded bundle: {}", entry.name);
        }
    }

    Ok(AppendedBundle {
        zip_offset,
        entries,
    })
}

/// Where a signature is noted in a program file: the offset of the eight bytes with its place
/// and size. `None` for a file that is not a program or has no room for it.
fn signature_entry(f: &mut fs::File) -> Result<Option<u64>> {
    const HEADERS_BEFORE_DIRECTORIES: u64 = 24 + 112; // of a 64-bit program
    const SIGNATURE: u64 = 4;
    let mut offset = [0u8; 4];
    f.seek(SeekFrom::Start(0x3C))?;
    if f.read_exact(&mut offset).is_err() {
        return Ok(None);
    }
    let pe = u32::from_le_bytes(offset) as u64;
    let mut head = [0u8; 26];
    f.seek(SeekFrom::Start(pe))?;
    if f.read_exact(&mut head).is_err() || &head[..4] != b"PE\0\0" || head[24..] != [0x0B, 0x02] {
        return Ok(None);
    }
    Ok(Some(pe + HEADERS_BEFORE_DIRECTORIES + SIGNATURE * 8))
}

/// Where the file ended before it was signed. Signing fills it up to a multiple of eight with
/// zeros and appends the signature.
fn length_without_signature(f: &mut fs::File) -> Result<u64> {
    let total_len = f.metadata()?.len();
    let Some(entry) = signature_entry(f)? else { return Ok(total_len) };
    let mut place = [0u8; 4];
    f.seek(SeekFrom::Start(entry))?;
    f.read_exact(&mut place)?;
    let signature_at = u32::from_le_bytes(place) as u64;
    if signature_at < BUNDLE_TRAILER_LEN || signature_at >= total_len {
        return Ok(total_len);
    }
    let mut before = [0u8; 7];
    f.seek(SeekFrom::Start(signature_at - 7))?;
    f.read_exact(&mut before)?;
    let zeros = before.iter().rev().take_while(|&&b| b == 0).count();
    Ok(signature_at - zeros as u64)
}

/// The licences that have to come with the programs: LumaClip's own, those of the libraries
/// in it, and FFmpeg's with its build notice. They are installed next to the programs and are
/// the only files in the payload that are not programs themselves.
pub(crate) const BUNDLE_NOTICE_FILES: &[&str] = &[
    "LUMACLIP-LICENSE.txt",
    "THIRD-PARTY-NOTICES.txt",
    "FFMPEG-LICENSE.txt",
    "FFMPEG-README.txt",
];

pub(crate) fn is_bundle_notice_file(name: &str) -> bool {
    BUNDLE_NOTICE_FILES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

pub(crate) fn is_safe_bundle_entry_name(name: &str) -> bool {
    if !is_plain_file_name(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".exe") || lower.ends_with(".dll") || is_bundle_notice_file(name)
}

pub(crate) fn extract_bundle_entry(
    exe_path: &Path,
    zip_offset: u64,
    entry: &BundleEntry,
    dest_path: &Path,
) -> Result<()> {
    let mut src = fs::File::open(exe_path)?;
    src.seek(SeekFrom::Start(zip_offset + entry.local_header_offset))?;
    let mut lfh = [0u8; 30];
    src.read_exact(&mut lfh)?;
    if &lfh[0..4] != b"PK\x03\x04" {
        bail!("Invalid ZIP local file header for {}", entry.name);
    }
    let name_len = read_u16_le(&lfh[26..28]) as u64;
    let extra_len = read_u16_le(&lfh[28..30]) as u64;
    src.seek(SeekFrom::Current((name_len + extra_len) as i64))?;

    let tmp_path = dest_path.with_extension("tmp");
    let limited = src.take(entry.comp_size);
    let mut decoder: Box<dyn Read> = match entry.method {
        0 => Box::new(limited),
        8 => Box::new(DeflateDecoder::new(limited)),
        other => bail!("Unsupported ZIP compression method {other} for {}", entry.name),
    };

    let res = (|| -> Result<()> {
        let mut out = fs::File::create(&tmp_path)
            .with_context(|| format!("Failed to create {}", tmp_path.display()))?;
        let mut hasher = crc32fast::Hasher::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total_written = 0u64;
        let mut first_two = [0u8; 2];

        loop {
            let n = decoder.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if total_written == 0 && n >= 2 {
                first_two.copy_from_slice(&buf[..2]);
            } else if total_written < 2 {
                for (i, &b) in buf[..n].iter().enumerate() {
                    let idx = total_written as usize + i;
                    if idx < 2 {
                        first_two[idx] = b;
                    }
                }
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            total_written += n as u64;
        }
        if total_written != entry.uncomp_size {
            bail!(
                "Extracted size mismatch for {}: expected {} bytes, got {}",
                entry.name,
                entry.uncomp_size,
                total_written
            );
        }
        let actual_crc = hasher.finalize();
        if actual_crc != entry.crc32 {
            bail!(
                "CRC32 checksum mismatch for {} (expected {:08x}, got {:08x})",
                entry.name,
                entry.crc32,
                actual_crc
            );
        }
        if &first_two != b"MZ" && !is_bundle_notice_file(&entry.name) {
            bail!("Extracted binary {} is not a valid PE executable", entry.name);
        }
        // Windows may keep what was written in memory for a while. If the power went in that
        // time, the file would have its name and its size and nothing in it, with the old one
        // deleted. So it has to be on the drive before it gets its name.
        out.sync_all()?;
        drop(out);

        let mut last_err = None;
        for attempt in 0..8 {
            let _ = remove_file_if_exists(dest_path);
            match fs::rename(&tmp_path, dest_path) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 7 {
                        std::thread::sleep(Duration::from_millis(150));
                    }
                }
            }
        }
        Err(last_err.unwrap()).with_context(|| format!("Failed to finalize {}", dest_path.display()))
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

/// Writes the uninstaller: this same program without the files it carries.
pub(crate) fn write_uninstaller_stub(
    installer_exe: &Path,
    stub_len: u64,
    dest_path: &Path,
) -> Result<()> {
    let mut stub = Vec::new();
    fs::File::open(installer_exe)?.take(stub_len).read_to_end(&mut stub)?;
    fs::write(dest_path, stub)
        .with_context(|| format!("Failed to create {}", dest_path.display()))?;
    // Setup's signature is not in this part, so its place must not be named there either:
    // Windows would report a damaged signature instead of none.
    let mut out = fs::OpenOptions::new().read(true).write(true).open(dest_path)?;
    if let Some(entry) = signature_entry(&mut out)? {
        out.seek(SeekFrom::Start(entry))?;
        out.write_all(&[0u8; 8])?;
    }
    out.sync_all().with_context(|| format!("Failed to write {}", dest_path.display()))
}
