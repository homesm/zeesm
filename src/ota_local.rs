//! Firmware images an administrator places in configured directories on the gateway
//! (`[ota].local_directories`). A directory is read only while a firmware check runs: nothing
//! watches, polls or caches it. A check lists at most `ENTRIES` directory entries, reads the
//! OTA header of each regular file (the file identifier within the first 64 KiB, the header,
//! and the sub-element tiling, six bytes per element) and hashes only the images it offers.
//! The OTA header is the image's own description: manufacturer code, image type, file version,
//! hardware range and an optional destination address.
use crate::{artifacts::Kind, ota, ota_index};
use anyhow::ensure;
use reqwest::Url;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Component, Path, PathBuf},
    time::Instant,
};

/// Configured local directories.
pub const DIRECTORIES: usize = 4;
/// Directory entries a check reads; a directory with more is refused, not read in part.
pub const ENTRIES: usize = 256;
const PATH_BYTES: usize = 1024;
/// The longest OTA header: the fixed 56 bytes, security credential version, destination and
/// hardware range.
const HEADER_BYTES: usize = 69;

/// A configured directory: an absolute path without `.` or `..` components or a trailing
/// separator, at most 1,024 bytes.
pub fn validate(directory: &str) -> anyhow::Result<()> {
    let path = Path::new(directory);
    ensure!(
        !directory.is_empty()
            && directory.len() <= PATH_BYTES
            && !directory.contains('\0')
            && path.is_absolute()
            && !directory.ends_with(['/', '\\'])
            // `Path::components` drops interior `.` segments, so the text is split itself.
            && directory
                .split(['/', '\\'])
                .all(|segment| segment != "." && segment != "..")
            && path
                .components()
                .all(|c| !matches!(c, Component::CurDir | Component::ParentDir))
            && url(directory).is_some(),
        "local firmware directories are absolute paths of at most 1,024 bytes without '.' or '..' and without a trailing separator"
    );
    Ok(())
}
/// The `file:` URL that names a directory as an update source (with a trailing slash).
pub fn url(directory: &str) -> Option<Url> {
    Url::from_directory_path(directory).ok()
}
/// The `file:` URL of a checked image: a file directly inside its directory's URL.
pub fn image_url(directory: &str, image: &str) -> anyhow::Result<Url> {
    let index = Url::parse(directory)?;
    let url = Url::parse(image)?;
    let name = url
        .as_str()
        .strip_prefix(index.as_str())
        .filter(|_| index.as_str().ends_with('/'));
    ensure!(
        index.scheme() == "file"
            && url.scheme() == "file"
            && index.query().is_none()
            && index.fragment().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && name.is_some_and(|name| !name.is_empty() && !name.contains('/')),
        "invalid checked firmware image"
    );
    Ok(url)
}

/// One OTA file in a directory.
#[derive(Debug)]
pub struct Image {
    pub path: PathBuf,
    pub length: u64,
    pub header: ota::Image,
}
/// What one directory held, by file.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Summary {
    /// OTA files that can be offered.
    pub images: u16,
    /// Not a Zigbee OTA file: no file identifier in the first 64 KiB, a header or sub-elements
    /// that do not describe the file, or no upgrade image.
    pub malformed: u16,
    /// Larger than the 32 MiB image limit; not read.
    pub oversized: u16,
    /// The same image description (manufacturer code, image type, file version, hardware range
    /// and destination) as a file whose name sorts first.
    pub duplicate: u16,
    /// Could not be opened or read, or has a name that is not UTF-8.
    pub unreadable: u16,
    /// Subdirectories, links, other special files and names starting with a dot; not read.
    pub skipped: u16,
}
impl Summary {
    /// The non-zero counts of files that are not offered.
    pub fn ignored(&self) -> Value {
        let mut ignored = serde_json::Map::new();
        for (name, count) in [
            ("malformed", self.malformed),
            ("oversized", self.oversized),
            ("duplicate", self.duplicate),
            ("unreadable", self.unreadable),
        ] {
            if count > 0 {
                ignored.insert(name.into(), json!(count));
            }
        }
        Value::Object(ignored)
    }
}

/// Opens a regular file for reading without following a link at its last component.
fn open_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

/// Read a directory's OTA images, sorted by file name; malformed, oversized, duplicate and
/// unreadable files are counted, not offered. A missing or unreadable directory, or one with
/// more than `ENTRIES` entries, is refused.
pub fn read(directory: &Path, deadline: Instant) -> Result<(Vec<Image>, Summary), &'static str> {
    let entries = std::fs::read_dir(directory).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => "directory_missing",
        _ => "directory_unreadable",
    })?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| "directory_unreadable")?;
        if names.len() == ENTRIES {
            return Err("directory_too_large");
        }
        names.push((entry.file_name(), entry.path()));
    }
    names.sort();
    let mut summary = Summary::default();
    let mut images: Vec<Image> = Vec::new();
    for (name, path) in names {
        if Instant::now() >= deadline {
            return Err("time_limit");
        }
        let Some(name) = name.to_str() else {
            summary.unreadable += 1;
            continue;
        };
        let regular = std::fs::symlink_metadata(&path).map(|m| m.file_type().is_file());
        match regular {
            Ok(true) if !name.starts_with('.') => {}
            Ok(_) => {
                summary.skipped += 1;
                continue;
            }
            Err(_) => {
                summary.unreadable += 1;
                continue;
            }
        }
        match inspect(&path) {
            Ok(image) => {
                let same = |other: &Image| {
                    let (a, b) = (&image.header, &other.header);
                    (a.manufacturer_code, a.image_type, a.file_version)
                        == (b.manufacturer_code, b.image_type, b.file_version)
                        && (a.minimum_hardware_version, a.maximum_hardware_version)
                            == (b.minimum_hardware_version, b.maximum_hardware_version)
                        && a.destination == b.destination
                };
                if images.iter().any(same) {
                    summary.duplicate += 1;
                } else {
                    summary.images += 1;
                    images.push(image);
                }
            }
            Err(Inspection::Oversized) => summary.oversized += 1,
            Err(Inspection::Malformed) => summary.malformed += 1,
            Err(Inspection::Unreadable) => summary.unreadable += 1,
        }
    }
    Ok((images, summary))
}
enum Inspection {
    Oversized,
    Malformed,
    Unreadable,
}
/// The header of one file: identifier within the first 64 KiB, the header from there,
/// a total image size equal to the rest of the file, and sub-elements that tile it.
fn inspect(path: &Path) -> Result<Image, Inspection> {
    let mut file = open_file(path).map_err(|_| Inspection::Unreadable)?;
    let metadata = file.metadata().map_err(|_| Inspection::Unreadable)?;
    if !metadata.is_file() {
        return Err(Inspection::Unreadable);
    }
    let length = metadata.len();
    if length > Kind::Ota.max_bytes() {
        return Err(Inspection::Oversized);
    }
    let mut head = vec![0; length.min((ota_index::PREFIX_BYTES + HEADER_BYTES) as u64) as usize];
    file.read_exact(&mut head)
        .map_err(|_| Inspection::Unreadable)?;
    let at = ota_index::identifier(&head)
        .filter(|at| *at <= ota_index::PREFIX_BYTES)
        .ok_or(Inspection::Malformed)?;
    let (header, header_length) =
        ota::parse_header(&head[at..], length - at as u64).map_err(|_| Inspection::Malformed)?;
    ota::elements(&mut file, (at + header_length) as u64, length)
        .map_err(|_| Inspection::Malformed)?;
    Ok(Image {
        path: path.to_path_buf(),
        length,
        header,
    })
}
/// SHA-256 of a whole file, as an install will read it; its length must be unchanged.
pub fn hash(image: &Image, deadline: Instant) -> Result<String, &'static str> {
    use sha2::Digest as _;
    let mut file = open_file(&image.path).map_err(|_| "directory_unreadable")?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0; crate::artifacts::CHUNK];
    let mut read = 0u64;
    loop {
        if Instant::now() >= deadline {
            return Err("time_limit");
        }
        let n = file.read(&mut buffer).map_err(|_| "directory_unreadable")?;
        if n == 0 {
            break;
        }
        read += n as u64;
        if read > image.length {
            return Err("directory_unreadable");
        }
        hasher.update(&buffer[..n]);
    }
    if read != image.length {
        return Err("directory_unreadable");
    }
    Ok(hex::encode(hasher.finalize()))
}
/// Open a checked image for an install: a regular file, not a link, of the checked size.
pub async fn open(path: &Path, size: u64) -> std::io::Result<tokio::fs::File> {
    let file = tokio::fs::File::from_std(open_file(path)?);
    let metadata = file.metadata().await?;
    if !metadata.is_file() || metadata.len() != size {
        return Err(std::io::Error::other("firmware file changed"));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(manufacturer: u16, kind: u16, version: u32) -> Vec<u8> {
        crate::ota::tests::image(manufacturer, kind, version, &[7; 40])
    }
    fn later() -> Instant {
        Instant::now() + std::time::Duration::from_secs(60)
    }

    #[test]
    fn directories_are_absolute_canonical_paths() {
        #[cfg(unix)]
        let (good, relative) = ("/srv/zeesm/ota", "srv/ota");
        #[cfg(windows)]
        let (good, relative) = ("C:\\zeesm\\ota", "zeesm\\ota");
        assert!(validate(good).is_ok());
        for bad in [
            relative,
            "",
            "/srv/ota/",
            "/srv/../etc",
            "/srv/./ota",
            "C:\\ota\\",
        ] {
            assert!(validate(bad).is_err(), "{bad}");
        }
        assert!(validate(&format!("/{}", "a".repeat(1024))).is_err());
        let source = url(good).unwrap();
        assert!(source.as_str().starts_with("file:///") && source.as_str().ends_with("ota/"));
    }

    #[test]
    fn checked_images_are_files_directly_in_their_directory() {
        let dir = "file:///srv/ota/";
        assert!(image_url(dir, "file:///srv/ota/a.ota").is_ok());
        for bad in [
            "file:///srv/ota/",
            "file:///srv/ota/sub/a.ota",
            "file:///srv/other/a.ota",
            "https://example.org/srv/ota/a.ota",
            "file:///srv/ota/a.ota?x",
        ] {
            assert!(image_url(dir, bad).is_err(), "{bad}");
        }
        assert!(image_url("file:///srv/ota", "file:///srv/ota/a.ota").is_err());
    }

    #[test]
    fn a_directory_offers_valid_images_and_counts_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        std::fs::write(path.join("a.ota"), image(0x1234, 0x5678, 5)).unwrap();
        // A vendor prefix before the file identifier is accepted.
        let mut prefixed = vec![0xAB; 100];
        prefixed.extend(image(0x1234, 0x5679, 3));
        std::fs::write(path.join("b.bin"), prefixed).unwrap();
        // The same image under a later name is a duplicate.
        std::fs::write(path.join("c.ota"), image(0x1234, 0x5678, 5)).unwrap();
        std::fs::write(path.join("d.txt"), b"not firmware").unwrap();
        // A truncated image: its header states more bytes than the file has.
        let mut cut = image(0x1234, 0x5678, 6);
        cut.truncate(cut.len() - 1);
        std::fs::write(path.join("e.ota"), cut).unwrap();
        std::fs::write(path.join(".hidden.ota"), image(0x1234, 0x5678, 9)).unwrap();
        std::fs::create_dir(path.join("sub")).unwrap();
        let (images, summary) = read(path, later()).unwrap();
        assert_eq!(
            summary,
            Summary {
                images: 2,
                malformed: 2,
                oversized: 0,
                duplicate: 1,
                unreadable: 0,
                skipped: 2,
            }
        );
        assert_eq!(summary.ignored(), json!({"malformed":2,"duplicate":1}));
        let names: Vec<_> = images
            .iter()
            .map(|i| i.path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["a.ota", "b.bin"]);
        assert_eq!(images[1].header.image_type, 0x5679);
        assert_eq!(images[1].length, 100 + images[0].length);
        // The digest covers the whole file, prefix included, and needs the scanned length.
        let digest = hash(&images[1], later()).unwrap();
        use sha2::Digest as _;
        assert_eq!(
            digest,
            hex::encode(sha2::Sha256::digest(
                std::fs::read(path.join("b.bin")).unwrap()
            ))
        );
        std::fs::write(path.join("b.bin"), b"replaced").unwrap();
        assert_eq!(hash(&images[1], later()), Err("directory_unreadable"));
        assert_eq!(hash(&images[0], Instant::now()), Err("time_limit"));
    }

    #[test]
    fn oversized_files_are_not_read_and_a_full_or_missing_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let big = std::fs::File::create(dir.path().join("big.ota")).unwrap();
        big.set_len(Kind::Ota.max_bytes() + 1).unwrap();
        let (images, summary) = read(dir.path(), later()).unwrap();
        assert!(images.is_empty());
        assert_eq!((summary.oversized, summary.images), (1, 0));
        assert_eq!(
            read(&dir.path().join("absent"), later()).unwrap_err(),
            "directory_missing"
        );
        assert_eq!(
            read(&dir.path().join("big.ota"), later()).unwrap_err(),
            "directory_unreadable"
        );
        let full = tempfile::tempdir().unwrap();
        for i in 0..ENTRIES {
            std::fs::write(full.path().join(format!("{i:03}")), b"x").unwrap();
        }
        assert_eq!(read(full.path(), later()).unwrap().1.malformed, 256);
        std::fs::write(full.path().join("one-more"), b"x").unwrap();
        assert_eq!(
            read(full.path(), later()).unwrap_err(),
            "directory_too_large"
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("a.ota"), image(1, 2, 3)).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("a.ota"), dir.path().join("a.ota"))
            .unwrap();
        let (images, summary) = read(dir.path(), later()).unwrap();
        assert!(images.is_empty());
        assert_eq!(summary.skipped, 1);
    }
}
