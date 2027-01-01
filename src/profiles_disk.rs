//! Independently bounded catalog records with a resident lookup index.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    sync::Mutex,
};
pub(super) const MAGIC: &[u8; 8] = b"ZEESMCT2";
const INDEX_LIMIT: usize = 2 * 1024 * 1024;
const RECORD_LIMIT: usize = 64 * 1024;
const FILE_LIMIT: u64 = 64 * 1024 * 1024;
const HEADER: u64 = 44;
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub id: String,
    pub version: String,
    pub description: String,
    models: Vec<String>,
    fallback: bool,
    offset: u64,
    length: u32,
    hash: [u8; 32],
}
#[derive(Debug)]
pub(super) struct Disk {
    file: Mutex<File>,
    pub entries: Vec<Entry>,
    start: u64,
    pub fingerprint: [u8; 32],
}
fn models(profile: &Profile) -> Vec<String> {
    profile
        .matches
        .iter()
        .filter_map(|m| m.model.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
fn fallback(profile: &Profile) -> bool {
    profile.matches.iter().any(|m| m.model.is_none())
}
fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8], index: bool) -> Result<T> {
    super::cbor::inspect(bytes, index)?;
    Ok(ciborium::from_reader(bytes)?)
}
struct Bounded {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(std::io::Error::other("catalog encoding exceeds budget"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn encode<T: Serialize>(value: &T, limit: usize) -> Result<Vec<u8>> {
    let mut output = Bounded {
        bytes: vec![],
        limit,
    };
    ciborium::into_writer(value, &mut output)?;
    Ok(output.bytes)
}
impl Disk {
    pub fn profile(&self, index: usize) -> Result<Profile> {
        let e = self
            .entries
            .get(index)
            .context("catalog record is absent")?;
        let mut bytes = vec![0; e.length as usize];
        {
            let mut file = self
                .file
                .lock()
                .map_err(|_| anyhow::anyhow!("catalog reader unavailable"))?;
            file.seek(SeekFrom::Start(self.start + e.offset))?;
            file.read_exact(&mut bytes)?;
        }
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != e.hash {
            bail!("catalog record hash mismatch");
        }
        let profile: Profile = decode(&bytes, false)?;
        profile.validate()?;
        if profile.id != e.id
            || profile.version != e.version
            || profile.description != e.description
            || models(&profile) != e.models
            || fallback(&profile) != e.fallback
        {
            bail!("catalog record does not match its index");
        }
        Ok(profile)
    }
    pub fn owned_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.entries.capacity() * std::mem::size_of::<Entry>()
            + self
                .entries
                .iter()
                .map(|e| {
                    e.id.capacity()
                        + e.version.capacity()
                        + e.description.capacity()
                        + e.models.capacity() * std::mem::size_of::<String>()
                        + e.models.iter().map(String::capacity).sum::<usize>()
                })
                .sum::<usize>()
    }
}
pub(super) fn load(mut file: File) -> Result<Catalog> {
    let length = file.metadata()?.len();
    if !(HEADER..=FILE_LIMIT).contains(&length) {
        bail!("catalog file size is invalid");
    }
    let mut header = [0u8; 44];
    file.read_exact(&mut header)?;
    if &header[..8] != MAGIC {
        bail!("unsupported catalog file format");
    }
    let index_length = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    if index_length > INDEX_LIMIT || index_length as u64 > length - HEADER {
        bail!("catalog index exceeds budget");
    }
    let mut bytes = vec![0; index_length];
    file.read_exact(&mut bytes)?;
    if Sha256::digest(&bytes)[..] != header[12..44] {
        bail!("catalog index hash mismatch");
    }
    let entries: Vec<Entry> = decode(&bytes, true)?;
    drop(bytes);
    let mut ids = BTreeSet::new();
    let mut model_index: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut fallbacks = vec![];
    let mut expected = 0u64;
    for (i, e) in entries.iter().enumerate() {
        if e.id.is_empty()
            || e.id.len() > 512
            || e.version.len() > 512
            || e.description.len() > 4096
            || e.models.len() > 64
            || e.models.iter().any(|m| m.len() > 512)
            || e.models.windows(2).any(|p| p[0] >= p[1])
            || !ids.insert(e.id.as_str())
            || e.offset != expected
            || e.length == 0
            || e.length as usize > RECORD_LIMIT
        {
            bail!("invalid catalog record index");
        }
        if e.id.starts_with(super::LOCAL_PREFIX) {
            bail!("the local. profile ID prefix is reserved for local profiles");
        }
        expected = expected
            .checked_add(e.length as u64)
            .context("catalog offset overflow")?;
        if expected > length - HEADER - index_length as u64 {
            bail!("catalog record extends beyond file");
        }
        for model in &e.models {
            model_index.entry(model.clone()).or_default().push(i);
        }
        if e.fallback {
            fallbacks.push(i);
        }
    }
    if expected != length - HEADER - index_length as u64 {
        bail!("trailing or missing catalog records");
    }
    let disk = std::sync::Arc::new(Disk {
        file: Mutex::new(file),
        entries,
        start: HEADER + index_length as u64,
        // The verified index commits to every record's length and SHA-256.
        fingerprint: Sha256::digest(header).into(),
    });
    // Validate one record at a time before making this generation usable. The
    // record bytes and decoded profile are discarded after each validation.
    for i in 0..disk.entries.len() {
        disk.profile(i)?;
    }
    let catalog = Catalog {
        schema_version: 1,
        profiles: vec![],
        model_index,
        fallback: fallbacks,
        disk: Some(disk),
    };
    if catalog.owned_bytes() > 4 * 1024 * 1024 {
        bail!("resident catalog index exceeds 4 MiB");
    }
    Ok(catalog)
}
fn private_new(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true).read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}
pub(super) fn save(catalog: &Catalog, path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let nonce = uuid::Uuid::new_v4();
    let records_path = parent.join(format!(".zeesm-records-{nonce}"));
    let final_path = parent.join(format!(".zeesm-catalog-{nonce}"));
    let mut records = private_new(&records_path)?;
    let result = (|| -> Result<()> {
        let mut entries = vec![];
        let mut offset = 0u64;
        for i in 0..catalog.len() {
            let profile = catalog.profile(i)?;
            profile.validate()?;
            let bytes = encode(profile.as_ref(), RECORD_LIMIT)?;
            entries.push(Entry {
                id: profile.id.clone(),
                version: profile.version.clone(),
                description: profile.description.clone(),
                models: models(&profile),
                fallback: fallback(&profile),
                offset,
                length: bytes.len() as u32,
                hash: Sha256::digest(&bytes).into(),
            });
            offset = offset
                .checked_add(bytes.len() as u64)
                .context("catalog offset overflow")?;
            if offset > FILE_LIMIT - HEADER {
                bail!("catalog exceeds 64 MiB");
            }
            records.write_all(&bytes)?;
        }
        let index = encode(&entries, INDEX_LIMIT)?;
        if HEADER + index.len() as u64 + offset > FILE_LIMIT {
            bail!("catalog exceeds 64 MiB");
        }
        let mut output = private_new(&final_path)?;
        output.write_all(MAGIC)?;
        output.write_all(&(index.len() as u32).to_le_bytes())?;
        output.write_all(&Sha256::digest(&index))?;
        output.write_all(&index)?;
        records.seek(SeekFrom::Start(0))?;
        std::io::copy(&mut records, &mut output)?;
        output.sync_all()?;
        drop(output);
        // Validate the completed candidate before replacing an existing output.
        load(File::open(&final_path)?)?;
        std::fs::rename(&final_path, path)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    drop(records);
    let _ = std::fs::remove_file(records_path);
    let _ = std::fs::remove_file(final_path);
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Profile {
        Profile::parse(include_str!("../profiles/standard-temperature.toml")).unwrap()
    }
    #[test]
    fn disk_catalog_validates_records_keeps_only_index_and_preserves_open_generations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.cbor");
        let mut profiles = vec![];
        for i in 0..1000 {
            let mut p = fixture();
            p.id = format!("fixture.{i}");
            p.matches[0].model = Some(format!("Model {i}"));
            for attribute in 1..32 {
                p.matches[0].attributes.push(AttributePredicate {
                    cluster: 1026,
                    attribute,
                    data_type: 0x21,
                    mask: 255,
                    equals: 0,
                });
            }
            profiles.push(p);
        }
        let original = Catalog::new(profiles).unwrap();
        original.save(&path).unwrap();
        let loaded = Catalog::load(&path).unwrap();
        assert!(loaded.profiles.is_empty());
        assert_eq!(loaded.summaries().count(), 1000);
        assert!(loaded.owned_bytes() < original.owned_bytes() / 2);
        assert_eq!(loaded.profile(999).unwrap().id, "fixture.999");
        let second = dir.path().join("copy.cbor");
        loaded.save(&second).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            std::fs::read(&second).unwrap()
        );
        let mut changed = fixture();
        changed.version = "2.0.0".into();
        Catalog::new(vec![changed]).unwrap().save(&path).unwrap();
        // Atomic replacement must not redirect readers of the prior generation.
        assert_eq!(loaded.profile(999).unwrap().id, "fixture.999");
        assert_eq!(
            Catalog::load(&path).unwrap().profile(0).unwrap().version,
            "2.0.0"
        );
    }
    #[test]
    fn disk_catalog_rejects_corrupt_offsets_hashes_structure_and_preserves_failed_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.cbor");
        let mut catalog = Catalog::new(vec![fixture()]).unwrap();
        catalog.save(&path).unwrap();
        let valid = std::fs::read(&path).unwrap();
        let loaded = Catalog::load(&path).unwrap();
        let mut damaged = valid.clone();
        *damaged.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &damaged).unwrap();
        assert!(Catalog::load(&path).is_err());
        assert!(loaded.profile(0).is_err());
        damaged = valid.clone();
        damaged.push(0);
        std::fs::write(&path, &damaged).unwrap();
        assert!(Catalog::load(&path).is_err());
        damaged = valid.clone();
        damaged[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        std::fs::write(&path, &damaged).unwrap();
        assert!(Catalog::load(&path).is_err());
        let length = u32::from_le_bytes(valid[8..12].try_into().unwrap()) as usize;
        let mut entries: Vec<Entry> = decode(&valid[44..44 + length], true).unwrap();
        entries[0].offset = u64::MAX;
        let index = encode(&entries, INDEX_LIMIT).unwrap();
        damaged = vec![];
        damaged.extend_from_slice(MAGIC);
        damaged.extend_from_slice(&(index.len() as u32).to_le_bytes());
        damaged.extend_from_slice(&Sha256::digest(&index));
        damaged.extend_from_slice(&index);
        damaged.extend_from_slice(&valid[44 + length..]);
        std::fs::write(&path, &damaged).unwrap();
        assert!(Catalog::load(&path).is_err());
        std::fs::write(&path, &valid).unwrap();
        catalog.profiles[0].description = "x".repeat(4097);
        assert!(catalog.save(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), valid);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(
            super::super::cbor::inspect(&[0x9b, 255, 255, 255, 255, 255, 255, 255, 255], true)
                .is_err()
        );
        let mut nested = vec![0x81; 20];
        nested.push(0);
        assert!(super::super::cbor::inspect(&nested, false).is_err());
        assert!(super::super::cbor::inspect(&[0x9f, 0xff], true).is_err());
    }
    #[test]
    fn legacy_catalogs_are_bounded_and_compatible_without_rewriting_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.cbor");
        let source = Catalog::builtin();
        let mut bytes = vec![];
        ciborium::into_writer(&source, &mut bytes).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let loaded = Catalog::load(&path).unwrap();
        assert_eq!(loaded.summaries().count(), source.profiles.len());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        bytes.resize(1024 * 1024 + 1, 0);
        std::fs::write(&path, &bytes).unwrap();
        assert!(Catalog::load(&path).is_err());
    }
}
