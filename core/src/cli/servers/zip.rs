//! Reads one file out of a `.zip` archive: just enough of the format for the
//! rust-analyzer Windows release asset, which GitHub publishes only as a zip.
//! Stored and deflated entries are supported; ZIP64 and encrypted entries are
//! refused.

use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{bail, Context, Result};

const EOCD_SIGNATURE: u32 = 0x0605_4b50;
const CENTRAL_SIGNATURE: u32 = 0x0201_4b50;
const LOCAL_SIGNATURE: u32 = 0x0403_4b50;

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    let slice = bytes.get(at..at + 2).context("truncated zip archive")?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    let slice = bytes.get(at..at + 4).context("truncated zip archive")?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Writes the entry of `archive` whose last path segment is `file_name` to
/// `dest`, checking its size and CRC-32 against the central directory.
pub(super) fn extract_file(archive: &Path, file_name: &str, dest: &Path) -> Result<()> {
    let bytes = fs::read(archive).with_context(|| format!("cannot read {}", archive.display()))?;
    let data = entry_bytes(&bytes, file_name)
        .with_context(|| format!("{} is not a usable zip archive", archive.display()))?;
    fs::write(dest, data).with_context(|| format!("failed to write {}", dest.display()))
}

fn entry_bytes(bytes: &[u8], file_name: &str) -> Result<Vec<u8>> {
    // The end-of-central-directory record is the last 22 bytes plus a comment
    // of at most 65535 bytes.
    let lowest = bytes.len().saturating_sub(22 + 65535);
    let eocd = (lowest..=bytes.len().saturating_sub(22))
        .rev()
        .find(|&at| u32_at(bytes, at).is_ok_and(|sig| sig == EOCD_SIGNATURE))
        .context("no end-of-central-directory record")?;
    let entries = u16_at(bytes, eocd + 10)?;
    let mut at = u32_at(bytes, eocd + 16)? as usize;
    if at == 0xFFFF_FFFF {
        bail!("ZIP64 archives are not supported");
    }

    for _ in 0..entries {
        if u32_at(bytes, at)? != CENTRAL_SIGNATURE {
            bail!("corrupt central directory");
        }
        let flags = u16_at(bytes, at + 8)?;
        let method = u16_at(bytes, at + 10)?;
        let crc = u32_at(bytes, at + 16)?;
        let compressed = u32_at(bytes, at + 20)?;
        let size = u32_at(bytes, at + 24)?;
        let name_len = u16_at(bytes, at + 28)? as usize;
        let extra_len = u16_at(bytes, at + 30)? as usize;
        let comment_len = u16_at(bytes, at + 32)? as usize;
        let local = u32_at(bytes, at + 42)? as usize;
        let name = bytes.get(at + 46..at + 46 + name_len).context("truncated zip archive")?;
        at += 46 + name_len + extra_len + comment_len;

        let name = String::from_utf8_lossy(name);
        if name.rsplit(['/', '\\']).next() != Some(file_name) {
            continue;
        }
        if flags & 1 != 0 {
            bail!("{name} is encrypted");
        }
        if compressed == 0xFFFF_FFFF || size == 0xFFFF_FFFF || local == 0xFFFF_FFFF {
            bail!("ZIP64 entries are not supported");
        }
        if u32_at(bytes, local)? != LOCAL_SIGNATURE {
            bail!("corrupt local header for {name}");
        }
        let start = local + 30 + u16_at(bytes, local + 26)? as usize + u16_at(bytes, local + 28)? as usize;
        let raw = bytes.get(start..start + compressed as usize).context("truncated zip archive")?;
        let data = match method {
            0 => raw.to_vec(),
            8 => {
                let mut out = Vec::with_capacity(size as usize);
                flate2::read::DeflateDecoder::new(raw)
                    .read_to_end(&mut out)
                    .with_context(|| format!("cannot inflate {name}"))?;
                out
            }
            other => bail!("{name} uses compression method {other}, which is not supported"),
        };
        let mut check = flate2::Crc::new();
        check.update(&data);
        if data.len() != size as usize || check.sum() != crc {
            bail!("{name} fails its size or CRC-32 check");
        }
        return Ok(data);
    }
    bail!("no entry named {file_name}")
}

#[cfg(test)]
mod tests;
