//! The zip reader on archives built here, byte by byte.

use std::io::Write as _;

use super::*;

struct Entry<'a> {
    name: &'a str,
    data: &'a [u8],
    deflate: bool,
    flags: u16,
    /// Overrides the CRC stored in the central directory.
    crc: Option<u32>,
}

impl<'a> Entry<'a> {
    fn stored(name: &'a str, data: &'a [u8]) -> Self {
        Self { name, data, deflate: false, flags: 0, crc: None }
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(data);
    crc.sum()
}

fn zip(entries: &[Entry<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for entry in entries {
        let raw = if entry.deflate {
            let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(entry.data).unwrap();
            encoder.finish().unwrap()
        } else {
            entry.data.to_vec()
        };
        let method: u16 = if entry.deflate { 8 } else { 0 };
        let crc = entry.crc.unwrap_or_else(|| crc32(entry.data));
        let offset = out.len() as u32;
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend(20u16.to_le_bytes());
        out.extend(entry.flags.to_le_bytes());
        out.extend(method.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(crc.to_le_bytes());
        out.extend((raw.len() as u32).to_le_bytes());
        out.extend((entry.data.len() as u32).to_le_bytes());
        out.extend((entry.name.len() as u16).to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend(entry.name.as_bytes());
        out.extend(&raw);

        central.extend(0x0201_4b50u32.to_le_bytes());
        central.extend(20u16.to_le_bytes());
        central.extend(20u16.to_le_bytes());
        central.extend(entry.flags.to_le_bytes());
        central.extend(method.to_le_bytes());
        central.extend([0u8; 4]);
        central.extend(crc.to_le_bytes());
        central.extend((raw.len() as u32).to_le_bytes());
        central.extend((entry.data.len() as u32).to_le_bytes());
        central.extend((entry.name.len() as u16).to_le_bytes());
        central.extend([0u8; 2 + 2 + 2 + 2 + 4]);
        central.extend(offset.to_le_bytes());
        central.extend(entry.name.as_bytes());
    }
    let central_at = out.len() as u32;
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(central_at.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

#[test]
fn a_stored_entry_is_read_by_its_last_path_segment() {
    let archive =
        zip(&[Entry::stored("other.txt", b"no"), Entry::stored("dir/sub\\rust-analyzer.exe", b"MZ-binary")]);
    assert_eq!(entry_bytes(&archive, "rust-analyzer.exe").unwrap(), b"MZ-binary");
}

#[test]
fn a_deflated_entry_is_inflated() {
    let data = b"abcabcabcabc".repeat(100);
    let archive = zip(&[Entry { deflate: true, ..Entry::stored("rust-analyzer.exe", &data) }]);
    assert_eq!(entry_bytes(&archive, "rust-analyzer.exe").unwrap(), data);
}

/// *Control:* drop the CRC comparison in `entry_bytes` -> this fails.
#[test]
fn an_entry_whose_crc_differs_is_refused() {
    let archive = zip(&[Entry { crc: Some(0xDEAD_BEEF), ..Entry::stored("rust-analyzer.exe", b"abc") }]);
    let err = entry_bytes(&archive, "rust-analyzer.exe").expect_err("a corrupt entry");
    assert!(format!("{err:#}").contains("CRC"), "{err:#}");
}

#[test]
fn an_encrypted_entry_is_refused() {
    let archive = zip(&[Entry { flags: 1, ..Entry::stored("rust-analyzer.exe", b"abc") }]);
    let err = entry_bytes(&archive, "rust-analyzer.exe").expect_err("encrypted");
    assert!(format!("{err:#}").contains("encrypted"), "{err:#}");
}

#[test]
fn a_zip64_directory_offset_is_refused() {
    let mut archive = zip(&[Entry::stored("rust-analyzer.exe", b"abc")]);
    let eocd = archive.len() - 22;
    archive[eocd + 16..eocd + 20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    let err = entry_bytes(&archive, "rust-analyzer.exe").expect_err("zip64");
    assert!(format!("{err:#}").contains("ZIP64"), "{err:#}");
}

#[test]
fn a_missing_entry_and_a_truncated_archive_are_errors_not_panics() {
    let archive = zip(&[Entry::stored("a.txt", b"abc")]);
    assert!(format!("{:#}", entry_bytes(&archive, "b.txt").unwrap_err()).contains("no entry named b.txt"));
    assert!(entry_bytes(&archive[..archive.len() - 5], "a.txt").is_err());
    assert!(entry_bytes(b"", "a.txt").is_err());
    assert!(entry_bytes(b"not a zip at all, but long enough to scan for a record", "a.txt").is_err());
}

/// An entry named with `..` cannot move the output: the destination is the
/// caller's and only the entry's last segment is matched.
///
/// *Control:* write to a path built from the entry name instead of `dest` ->
/// `evil/` appears beside the destination and this fails.
#[test]
fn an_entry_named_with_dotdot_writes_only_to_the_destination() {
    let work = tempfile::tempdir().unwrap();
    let archive_path = work.path().join("ra.zip");
    fs::write(&archive_path, zip(&[Entry::stored("../../evil/rust-analyzer.exe", b"payload")])).unwrap();
    let bin = work.path().join("tree/bin");
    fs::create_dir_all(&bin).unwrap();
    let dest = bin.join("rust-analyzer.exe");

    extract_file(&archive_path, "rust-analyzer.exe", &dest).unwrap();

    assert_eq!(fs::read(&dest).unwrap(), b"payload");
    assert!(!work.path().join("evil").exists());
    assert!(!work.path().join("tree/evil").exists());
    let mut siblings: Vec<_> = fs::read_dir(work.path()).unwrap().flatten().map(|e| e.file_name()).collect();
    siblings.sort();
    assert_eq!(siblings, vec!["ra.zip", "tree"], "nothing else was created");
}
