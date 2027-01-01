//! Put a release's file into a version's directory: a `.tar.zst` archive unpacked without its
//! top directory, or the Windows program as it is. The file matched its channel file before it
//! comes here; its form is checked all the same.
use anyhow::{Context, Result, bail, ensure};
use std::path::{Component, Path, PathBuf};

/// A release holds its program, the web UI's files with their compressed copies, and licences.
const MEMBERS: usize = 1024;
const UNPACKED_BYTES: u64 = 256 * 1024 * 1024;

pub fn unpack(file: &Path, destination: &Path) -> Result<()> {
    if cfg!(windows) {
        std::fs::create_dir_all(destination)?;
        std::fs::rename(file, destination.join(super::record::PROGRAM))?;
        return Ok(());
    }
    let archive = std::fs::File::open(file)?;
    let mut archive = tar::Archive::new(zstd::stream::read::Decoder::new(archive)?);
    let (mut members, mut bytes, mut top) = (0, 0, None);
    for entry in archive.entries()? {
        let mut entry = entry?;
        members += 1;
        bytes += entry.size();
        ensure!(
            members <= MEMBERS && bytes <= UNPACKED_BYTES,
            "the archive holds more than a release does"
        );
        ensure!(
            entry.header().entry_type().is_file(),
            "the archive holds something other than files"
        );
        let path = entry.path()?.into_owned();
        let mut parts = path.components();
        let first = parts.next().map(|part| part.as_os_str().to_owned());
        ensure!(
            *top.get_or_insert_with(|| first.clone()) == first,
            "the archive has more than one top directory"
        );
        let relative = parts.as_path();
        ensure!(
            !relative.as_os_str().is_empty()
                && path.components().all(|c| matches!(c, Component::Normal(_))),
            "the archive holds an invalid path"
        );
        let output = destination.join(relative);
        let parent = output.parent().context("a member without a directory")?;
        std::fs::create_dir_all(parent)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(entry.header().mode()? & 0o755)
                .custom_flags(libc::O_NOFOLLOW);
        }
        let mut output = options.open(&output)?;
        std::io::copy(&mut entry, &mut output)?;
        output.sync_all()?;
    }
    for needed in [super::record::PROGRAM, "ui/zeesm-ui.json"] {
        if !destination.join(needed).is_file() {
            bail!("the archive holds no {needed}");
        }
    }
    sync_all(destination)
}
/// The names of the files written, down to the last directory.
fn sync_all(directory: &Path) -> Result<()> {
    let mut left: Vec<PathBuf> = vec![directory.to_owned()];
    while let Some(directory) = left.pop() {
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                left.push(entry.path());
            }
        }
        super::record::sync(&directory)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn archive(members: &[(&str, tar::EntryType, u32)]) -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        let mut builder = tar::Builder::new(vec![]);
        for (path, kind, mode) in members {
            let mut header = tar::Header::new_gnu();
            // Written as it is: the builder refuses the paths an archive must not have.
            header.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
            header.set_entry_type(*kind);
            header.set_mode(*mode);
            header.set_size(if kind.is_file() { 4 } else { 0 });
            header.set_cksum();
            let body: &[u8] = if kind.is_file() { b"file" } else { b"" };
            builder.append(&header, body).unwrap();
        }
        let packed = zstd::encode_all(builder.into_inner().unwrap().as_slice(), 1).unwrap();
        std::fs::write(directory.path().join("release"), packed).unwrap();
        directory
    }
    const FILE: tar::EntryType = tar::EntryType::Regular;
    const RELEASE: [(&str, tar::EntryType, u32); 3] = [
        ("zeesm-1.0.0/bin/zeesm", FILE, 0o755),
        ("zeesm-1.0.0/ui/zeesm-ui.json", FILE, 0o644),
        ("zeesm-1.0.0/ui/assets/app.js", FILE, 0o4755),
    ];
    fn unpacked(members: &[(&str, tar::EntryType, u32)]) -> (tempfile::TempDir, Result<()>) {
        let directory = archive(members);
        let result = unpack(
            &directory.path().join("release"),
            &directory.path().join("version"),
        );
        (directory, result)
    }

    #[test]
    fn a_release_is_unpacked_without_its_top_directory() {
        let (directory, result) = unpacked(&RELEASE);
        result.unwrap();
        let version = directory.path().join("version");
        let mode = |path: &str| {
            let metadata = std::fs::metadata(version.join(path)).unwrap();
            metadata.permissions().mode() & 0o7777
        };
        assert_eq!(mode("bin/zeesm") & 0o700, 0o700);
        assert_eq!(mode("ui/zeesm-ui.json") & 0o111, 0);
        assert_eq!(mode("ui/assets/app.js") & 0o7000, 0, "no set-user-id bit");
    }

    #[test]
    fn an_archive_of_another_form_is_refused() {
        for (wrong, reason) in [
            (("zeesm-1.0.0/../../outside", FILE, 0o644), "invalid path"),
            (("/outside", FILE, 0o644), "top directory"),
            (("other/file", FILE, 0o644), "top directory"),
            (("zeesm-1.0.0", FILE, 0o644), "invalid path"),
            (
                ("zeesm-1.0.0/link", tar::EntryType::Symlink, 0o777),
                "other than files",
            ),
            (
                ("zeesm-1.0.0/hard", tar::EntryType::Link, 0o644),
                "other than files",
            ),
        ] {
            let mut members = RELEASE.to_vec();
            members.push(wrong);
            let (directory, result) = unpacked(&members);
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains(reason), "{}: {error}", wrong.0);
            assert!(!directory.path().join("outside").exists());
        }
        for missing in [0, 1] {
            let mut members = RELEASE.to_vec();
            members.remove(missing);
            let error = unpacked(&members).1.unwrap_err().to_string();
            assert!(error.contains("holds no"), "{error}");
        }
    }
}
