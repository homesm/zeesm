//! Bounded reading of single-disk ZIP archives as untrusted input: the central directory is
//! read once, and a member is read only when asked for, stored or deflated, within a byte
//! limit and checked against its CRC-32. Encrypted members, ZIP64 archives, archives that span
//! disks and other compression methods are refused. Layouts follow the PKWARE APPNOTE
//! (sections 4.3.7, 4.3.12 and 4.3.16); no code was copied.
use anyhow::{Result, bail, ensure};
use std::io::{Read, Seek, SeekFrom};

/// At most this many members are listed; a larger archive is refused.
const MEMBERS: usize = 10_000;
const END_SIGNATURE: u32 = 0x0605_4b50;
const CENTRAL_SIGNATURE: u32 = 0x0201_4b50;
const LOCAL_SIGNATURE: u32 = 0x0403_4b50;
/// The end-of-central-directory record without its comment.
const END_LENGTH: u64 = 22;

/// One listed member: its name with `/` separators, where its data starts, and its sizes.
#[derive(Clone, Debug)]
struct Member {
    name: String,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    header: u64,
}

pub struct Archive<R> {
    reader: R,
    members: Vec<Member>,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Whether the input starts like a ZIP archive (a local file header, or the end record of an
/// empty archive).
pub fn is_zip(prefix: &[u8]) -> bool {
    prefix.starts_with(&LOCAL_SIGNATURE.to_le_bytes())
        || prefix.starts_with(&END_SIGNATURE.to_le_bytes())
}

impl<R: Read + Seek> Archive<R> {
    /// Reads the central directory of an archive of `length` bytes.
    pub fn open(mut reader: R, length: u64) -> Result<Self> {
        ensure!(length >= END_LENGTH, "the archive is not a ZIP file");
        // The end record follows the central directory, with a comment of at most 65,535
        // bytes after it.
        let tail_length = length.min(END_LENGTH + 65_535);
        let mut tail = vec![0; tail_length as usize];
        reader.seek(SeekFrom::Start(length - tail_length))?;
        reader.read_exact(&mut tail)?;
        let end = (0..=tail.len() - END_LENGTH as usize)
            .rev()
            .find(|&at| {
                u32_at(&tail, at) == END_SIGNATURE
                    && at + END_LENGTH as usize + usize::from(u16_at(&tail, at + 20)) == tail.len()
            })
            .ok_or_else(|| anyhow::anyhow!("the archive is not a ZIP file"))?;
        let record = &tail[end..];
        ensure!(
            u16_at(record, 4) == 0
                && u16_at(record, 6) == 0
                && u16_at(record, 8) == u16_at(record, 10),
            "archives that span several disks are not read"
        );
        let count = usize::from(u16_at(record, 10));
        let size = u64::from(u32_at(record, 12));
        let offset = u64::from(u32_at(record, 16));
        ensure!(
            count != 0xffff && size != 0xffff_ffff && offset != 0xffff_ffff,
            "ZIP64 archives are not read"
        );
        ensure!(count <= MEMBERS, "the archive has too many files");
        let directory_end = length - tail_length + end as u64;
        ensure!(
            offset.checked_add(size) == Some(directory_end),
            "the archive's central directory is damaged"
        );
        let mut directory = vec![0; size as usize];
        reader.seek(SeekFrom::Start(offset))?;
        reader.read_exact(&mut directory)?;
        let mut members = Vec::with_capacity(count);
        let mut at = 0;
        for _ in 0..count {
            ensure!(
                directory.len() >= at + 46 && u32_at(&directory, at) == CENTRAL_SIGNATURE,
                "the archive's central directory is damaged"
            );
            let entry = &directory[at..];
            let flags = u16_at(entry, 8);
            let name_length = usize::from(u16_at(entry, 28));
            let skip =
                name_length + usize::from(u16_at(entry, 30)) + usize::from(u16_at(entry, 32));
            ensure!(
                entry.len() >= 46 + skip,
                "the archive's central directory is damaged"
            );
            let compressed = u64::from(u32_at(entry, 20));
            let size = u64::from(u32_at(entry, 24));
            let header = u64::from(u32_at(entry, 42));
            ensure!(
                compressed != 0xffff_ffff && size != 0xffff_ffff && header != 0xffff_ffff,
                "ZIP64 archives are not read"
            );
            ensure!(
                header < offset,
                "the archive's central directory is damaged"
            );
            // Names are compared as bytes; a name that is not UTF-8 never matches one that is
            // looked up.
            let name = String::from_utf8_lossy(&entry[46..46 + name_length]).replace('\\', "/");
            if flags & 1 == 0 {
                members.push(Member {
                    name,
                    method: u16_at(entry, 10),
                    crc: u32_at(entry, 16),
                    compressed,
                    size,
                    header,
                });
            } else {
                // Encrypted: listed under its name so that reading it is refused by name.
                members.push(Member {
                    name,
                    method: u16::MAX,
                    crc: 0,
                    compressed,
                    size,
                    header,
                });
            }
            at += 46 + skip;
        }
        Ok(Self { reader, members })
    }
    /// The names of the listed members.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.members.iter().map(|m| m.name.as_str())
    }
    /// The contents of the member named `name`, at most `limit` bytes; `None` when the archive
    /// has no such member. A name listed twice is refused.
    pub fn member(&mut self, name: &str, limit: usize) -> Result<Option<Vec<u8>>> {
        let mut found = self.members.iter().filter(|m| m.name == name);
        let Some(member) = found.next().cloned() else {
            return Ok(None);
        };
        ensure!(found.next().is_none(), "the archive lists a file twice");
        ensure!(
            member.method != u16::MAX,
            "encrypted archive files are not read"
        );
        ensure!(
            member.size <= limit as u64 && member.compressed <= limit as u64,
            "an archive file exceeds its byte limit"
        );
        let mut local = [0; 30];
        self.reader.seek(SeekFrom::Start(member.header))?;
        self.reader.read_exact(&mut local)?;
        ensure!(
            u32_at(&local, 0) == LOCAL_SIGNATURE,
            "the archive's file header is damaged"
        );
        let data =
            member.header + 30 + u64::from(u16_at(&local, 26)) + u64::from(u16_at(&local, 28));
        let mut stored = vec![0; member.compressed as usize];
        self.reader.seek(SeekFrom::Start(data))?;
        self.reader.read_exact(&mut stored)?;
        let content = match member.method {
            0 => stored,
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(&stored, limit)
                .map_err(|_| anyhow::anyhow!("an archive file cannot be decompressed"))?,
            _ => bail!("an archive file uses a compression method zeesm does not read"),
        };
        ensure!(
            content.len() as u64 == member.size && crc32(&content) == member.crc,
            "an archive file is damaged"
        );
        Ok(Some(content))
    }
}

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
}
static CRC_TABLE: [u32; 256] = crc_table();
/// CRC-32 as ZIP members carry it (ISO-HDLC, reflected polynomial 0xEDB88320).
pub fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |c, &b| {
        CRC_TABLE[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8)
    })
}

/// A small archive writer for tests: stored (method 0) or deflated (method 8) members.
#[cfg(test)]
pub(crate) fn write_test_archive(members: &[(&str, &[u8], bool)]) -> Vec<u8> {
    let mut out = vec![];
    let mut directory = vec![];
    for (name, content, deflate) in members {
        let data = if *deflate {
            miniz_oxide::deflate::compress_to_vec(content, 6)
        } else {
            content.to_vec()
        };
        let method: u16 = if *deflate { 8 } else { 0 };
        let offset = out.len() as u32;
        let crc = crc32(content);
        let mut common = vec![];
        common.extend(20u16.to_le_bytes());
        common.extend(0u16.to_le_bytes());
        common.extend(method.to_le_bytes());
        common.extend([0, 0, 0x21, 0]);
        common.extend(crc.to_le_bytes());
        common.extend((data.len() as u32).to_le_bytes());
        common.extend((content.len() as u32).to_le_bytes());
        common.extend((name.len() as u16).to_le_bytes());
        common.extend(0u16.to_le_bytes());
        out.extend(LOCAL_SIGNATURE.to_le_bytes());
        out.extend(&common);
        out.extend(name.as_bytes());
        out.extend(&data);
        directory.extend(CENTRAL_SIGNATURE.to_le_bytes());
        directory.extend(20u16.to_le_bytes());
        directory.extend(&common);
        // Comment length, first disk and internal attributes, then external attributes.
        directory.extend([0; 6]);
        directory.extend(0u32.to_le_bytes());
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let start = out.len() as u32;
    out.extend(&directory);
    out.extend(END_SIGNATURE.to_le_bytes());
    out.extend([0; 4]);
    out.extend((members.len() as u16).to_le_bytes());
    out.extend((members.len() as u16).to_le_bytes());
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn open(bytes: Vec<u8>) -> Result<Archive<Cursor<Vec<u8>>>> {
        let length = bytes.len() as u64;
        Archive::open(Cursor::new(bytes), length)
    }

    #[test]
    fn crc32_matches_the_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn stored_and_deflated_members_are_read_by_name() {
        let text = "advanced:\n  channel: 15\n".repeat(50);
        let bytes = write_test_archive(&[
            ("configuration.yaml", text.as_bytes(), true),
            ("log\\2026\\log.txt", b"ignored", false),
            ("database.db", b"{\"id\":1}", false),
        ]);
        assert!(is_zip(&bytes));
        let mut archive = open(bytes).unwrap();
        assert_eq!(
            archive.names().collect::<Vec<_>>(),
            vec!["configuration.yaml", "log/2026/log.txt", "database.db"]
        );
        assert_eq!(
            archive
                .member("configuration.yaml", 1 << 20)
                .unwrap()
                .unwrap(),
            text.as_bytes()
        );
        assert_eq!(
            archive.member("database.db", 64).unwrap().unwrap(),
            b"{\"id\":1}"
        );
        assert_eq!(archive.member("state.json", 64).unwrap(), None);
        // A member larger than the caller's limit is refused before it is inflated.
        assert!(archive.member("configuration.yaml", 100).is_err());
    }

    #[test]
    fn damaged_encrypted_and_unsupported_archives_are_refused() {
        let good = write_test_archive(&[("database.db", b"{\"id\":1}", true)]);
        // A changed byte of the compressed data fails decompression or the CRC check.
        let mut flipped = good.clone();
        flipped[30 + "database.db".len() + 2] ^= 0x55;
        assert!(open(flipped).unwrap().member("database.db", 64).is_err());
        // Encrypted members are refused by name.
        let mut encrypted = good.clone();
        let central = encrypted.len() - 22 - (46 + "database.db".len());
        encrypted[central + 8] |= 1;
        assert!(open(encrypted).unwrap().member("database.db", 64).is_err());
        // Another compression method.
        let mut method = good.clone();
        method[central + 10] = 12;
        assert!(open(method).unwrap().member("database.db", 64).is_err());
        // A truncated archive, a directory past its end and plain JSON are no ZIP files.
        assert!(open(good[..good.len() - 1].to_vec()).is_err());
        let mut offset = good.clone();
        let at = offset.len() - 6;
        offset[at] = offset[at].wrapping_add(1);
        assert!(open(offset).is_err());
        assert!(open(b"{\"metadata\":{}}".repeat(4)).is_err());
        assert!(!is_zip(b"{\"metadata\":{}}"));
        // Two members of one name are ambiguous.
        let twice =
            write_test_archive(&[("database.db", b"a", false), ("database.db", b"b", false)]);
        assert!(open(twice).unwrap().member("database.db", 64).is_err());
    }
}
