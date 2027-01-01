//! Streaming age/Zstandard/TAR envelope. No decrypted archive is extracted to disk.
//! A verified envelope proves integrity, not radio compatibility or safe counter reuse.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{self, BufReader, Read, Write},
    path::Path,
};
use uuid::Uuid;

pub const ENCRYPTED_LIMIT: u64 = 128 * 1024 * 1024;
const TAR_LIMIT: u64 = 138 * 1024 * 1024;
const MANIFEST_LIMIT: usize = 16 * 1024;
const AGE_HEADER_LIMIT: usize = 8 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub path: String,
    pub length: u64,
    pub sha256: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub kind: String,
    pub schema_version: u32,
    pub created_at: String,
    pub network_id: Uuid,
    pub source_backend: String,
    pub source_firmware: String,
    pub coordinator_ieee: String,
    /// A claim from the exporter; consuming backends must validate required fields.
    pub security_state_complete: bool,
    pub exclusions: Vec<String>,
    pub files: Vec<Member>,
}
fn member_limit(path: &str) -> Option<u64> {
    Some(match path {
        "application.cbor" => 128 * 1024 * 1024,
        "coordinator.json" | "coordinator.native" => 4 * 1024 * 1024,
        "identity-map.json" => 1024 * 1024,
        "catalog.json" | "connectors.json" => 64 * 1024,
        _ => return None,
    })
}
impl Manifest {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.kind == "zeesm-backup" && self.schema_version == 1,
            "unsupported backup envelope"
        );
        ensure!(
            self.created_at.len() <= 40
                && chrono::DateTime::parse_from_rfc3339(&self.created_at).is_ok(),
            "invalid backup timestamp"
        );
        ensure!(
            matches!(
                self.source_backend.as_str(),
                "emulator" | "ezsp" | "ember" | "espzb" | "znp" | "deconz" | "xbee" | "zhs"
            ) && !self.source_firmware.is_empty()
                && self.source_firmware.len() <= 128
                && !self.source_firmware.chars().any(char::is_control)
                && crate::topology::ieee(&self.coordinator_ieee),
            "invalid backup provenance"
        );
        ensure!(
            (4..=6).contains(&self.files.len()) && self.exclusions.len() <= 16,
            "backup manifest exceeds record bounds"
        );
        let mut exclusions = BTreeSet::new();
        for exclusion in &self.exclusions {
            ensure!(
                matches!(
                    exclusion.as_str(),
                    "api_credentials"
                        | "browser_sessions"
                        | "tls_private_keys"
                        | "broker_credentials"
                        | "radio_security"
                        | "transient_observations"
                        | "temporary_join_authorizations"
                        | "zigbee4_authentication_tokens"
                ) && exclusions.insert(exclusion.as_str()),
                "invalid backup exclusion"
            );
        }
        ensure!(
            ["api_credentials", "browser_sessions", "tls_private_keys"]
                .iter()
                .all(|v| exclusions.contains(v)),
            "backup must exclude host authority secrets"
        );
        ensure!(
            !self.security_state_complete
                || (!exclusions.contains("radio_security")
                    && !exclusions.contains("zigbee4_authentication_tokens")),
            "contradictory backup security completeness"
        );
        let mut names = BTreeSet::new();
        let mut total = 0u64;
        for file in &self.files {
            ensure!(
                names.insert(file.path.as_str())
                    && file.length > 0
                    && member_limit(&file.path).is_some_and(|limit| file.length <= limit)
                    && crate::catalog_package::digest(&file.sha256),
                "invalid backup member"
            );
            total = total
                .checked_add(file.length)
                .context("backup size overflow")?;
        }
        ensure!(
            ["application.cbor", "catalog.json", "identity-map.json"]
                .iter()
                .all(|v| names.contains(v))
                && (names.contains("coordinator.json") || names.contains("coordinator.native"))
                && total < TAR_LIMIT - 32 * 1024,
            "backup contents missing or exceed bounds"
        );
        Ok(())
    }
}
/// Repeatable serialization avoids keeping an encoded application copy in RAM.
pub struct Input<'a> {
    pub name: &'static str,
    pub encode: &'a dyn Fn(&mut dyn Write) -> Result<()>,
}
/// The key a backup is encrypted to: age's classic X25519 recipient, which every age tool reads
/// (docs/backup-format.md). The age crate deprecates it for its post-quantum keys.
#[expect(deprecated)]
pub type Recipient = age::x25519::Recipient;
/// A new classic X25519 identity, the private counterpart of a [`Recipient`].
#[expect(deprecated)]
pub fn generate_identity() -> age::x25519::Identity {
    age::x25519::Identity::generate()
}
/// Counts and hashes what passes to `inner`, up to `limit` bytes.
pub(crate) struct CountHash<W> {
    inner: W,
    limit: u64,
    count: u64,
    hash: Sha256,
}
impl<W: Write> CountHash<W> {
    pub(crate) fn new(inner: W, limit: u64) -> Self {
        Self {
            inner,
            limit,
            count: 0,
            hash: Sha256::new(),
        }
    }
    pub(crate) fn member(&self, name: &str) -> Member {
        Member {
            path: name.into(),
            length: self.count,
            sha256: hex::encode(self.hash.clone().finalize()),
        }
    }
}
impl<W: Write> Write for CountHash<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.limit - self.count {
            return Err(io::Error::other("backup output bound exceeded"));
        }
        let count = self.inner.write(bytes)?;
        self.count += count as u64;
        self.hash.update(&bytes[..count]);
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
struct Bounded<R> {
    inner: R,
    remaining: u64,
}
impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            return if self.inner.read(&mut [0u8])? == 0 {
                Ok(0)
            } else {
                Err(io::Error::other("backup input bound exceeded"))
            };
        }
        let length = bytes.len().min(self.remaining as usize);
        let count = self.inner.read(&mut bytes[..length])?;
        self.remaining -= count as u64;
        Ok(count)
    }
}
fn append<W: Write>(
    writer: &mut W,
    member: &Member,
    encode: &dyn Fn(&mut dyn Write) -> Result<()>,
) -> Result<()> {
    let mut header = tar::Header::new_ustar();
    header.set_path(&member.path)?;
    header.set_mode(0o600);
    header.set_uid(0);
    header.set_gid(0);
    header.set_size(member.length);
    header.set_mtime(0);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    writer.write_all(header.as_bytes())?;
    let mut content = CountHash::new(&mut *writer, member.length);
    encode(&mut content)?;
    ensure!(
        content.count == member.length && content.member(&member.path).sha256 == member.sha256,
        "backup snapshot changed during encoding"
    );
    let padding = (512 - member.length % 512) % 512;
    writer.write_all(&[0; 512][..padding as usize])?;
    Ok(())
}
/// Encrypt to classic age X25519 recipients. Compression and encryption are streaming.
/// The caller publishes an output only after this returns and the file is synchronized.
pub fn write<W: Write>(
    output: W,
    recipients: &[String],
    mut manifest: Manifest,
    inputs: &[Input<'_>],
) -> Result<(Manifest, u64, String)> {
    ensure!(
        (1..=8).contains(&recipients.len()),
        "backup requires one to eight recipients"
    );
    let keys: Vec<Recipient> = recipients
        .iter()
        .map(|r| {
            ensure!(r.len() <= 128, "invalid backup recipient");
            r.parse()
                .map_err(|_| anyhow::anyhow!("invalid X25519 backup recipient"))
        })
        .collect::<Result<_>>()?;
    ensure!(
        recipients.iter().collect::<BTreeSet<_>>().len() == recipients.len(),
        "duplicate backup recipient"
    );
    manifest.files.clear();
    for input in inputs {
        let limit = member_limit(input.name).context("unknown backup member")?;
        let mut counter = CountHash::new(io::sink(), limit);
        (input.encode)(&mut counter)?;
        manifest.files.push(counter.member(input.name));
    }
    manifest.validate()?;
    let document = serde_json::to_vec(&manifest)?;
    ensure!(
        document.len() <= MANIFEST_LIMIT,
        "backup manifest exceeds byte bound"
    );
    let encrypted = age::Encryptor::with_recipients(keys.iter().map(|k| k as &dyn age::Recipient))?
        .wrap_output(CountHash::new(output, ENCRYPTED_LIMIT))?;
    // A 512 KiB history covers multiple bounded application records without the
    // measured 8 MiB window allocation. Favor CPU/RAM over maximum compression.
    let mut compressed = zstd::stream::write::Encoder::new(encrypted, 1)?;
    compressed.window_log(19)?;
    append(
        &mut compressed,
        &Member {
            path: "manifest.json".into(),
            length: document.len() as u64,
            sha256: hex::encode(Sha256::digest(&document)),
        },
        &|w| Ok(w.write_all(&document)?),
    )?;
    for (member, input) in manifest.files.iter().zip(inputs) {
        append(&mut compressed, member, input.encode)?;
    }
    compressed.write_all(&[0; 1024])?;
    let output = compressed.finish()?.finish()?;
    Ok((manifest, output.count, hex::encode(output.hash.finalize())))
}
/// Encrypts one portable coordinator backup (Open Coordinator Backup v1 JSON) to classic age
/// X25519 recipients, without compression or archive framing, so any age tool decrypts it into
/// the file another application imports. Returns the encrypted length and SHA-256.
pub fn write_portable<W: Write>(
    output: W,
    recipients: &[String],
    encode: &dyn Fn(&mut dyn Write) -> Result<()>,
) -> Result<(u64, String)> {
    ensure!(
        (1..=8).contains(&recipients.len())
            && recipients.iter().collect::<BTreeSet<_>>().len() == recipients.len(),
        "backup requires one to eight distinct recipients"
    );
    let keys: Vec<Recipient> = recipients
        .iter()
        .map(|r| {
            ensure!(r.len() <= 128, "invalid backup recipient");
            r.parse()
                .map_err(|_| anyhow::anyhow!("invalid X25519 backup recipient"))
        })
        .collect::<Result<_>>()?;
    let mut encrypted =
        age::Encryptor::with_recipients(keys.iter().map(|k| k as &dyn age::Recipient))?
            .wrap_output(CountHash::new(
                output,
                crate::coordinator_backup::LIMIT as u64 + AGE_HEADER_LIMIT as u64 + 64 * 1024,
            ))?;
    let mut content = CountHash::new(&mut encrypted, crate::coordinator_backup::LIMIT as u64);
    encode(&mut content)?;
    let output = encrypted.finish()?;
    Ok((output.count, hex::encode(output.hash.finalize())))
}
fn header<R: Read>(reader: &mut R) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(512);
    let mut line_start = 0;
    let mut recipients = 0;
    let mut stanzas = 0;
    loop {
        ensure!(
            bytes.len() < AGE_HEADER_LIMIT,
            "age header exceeds backup bound"
        );
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        bytes.push(byte[0]);
        if byte[0] != b'\n' {
            continue;
        }
        let line = &bytes[line_start..];
        if line_start == 0 {
            ensure!(
                line == b"age-encryption.org/v1\n",
                "unsupported encrypted backup header"
            );
        } else if line.starts_with(b"-> ") {
            stanzas += 1;
            ensure!(
                stanzas <= 16 && !line.starts_with(b"-> scrypt "),
                "backup recipient type/count is unsupported"
            );
            // age deliberately includes an unknown stanza for forward compatibility.
            // Only an X25519 identity is supplied to the library; unknown types
            // cannot invoke password derivation, plugins, SSH or other identities.
            if line.starts_with(b"-> X25519 ") {
                recipients += 1;
                ensure!(recipients <= 8, "too many backup recipients");
            }
        } else if line.starts_with(b"--- ") {
            ensure!(recipients > 0, "encrypted backup has no recipients");
            return Ok(bytes);
        }
        line_start = bytes.len();
    }
}
/// Decode only into private candidate values. Do not apply side effects in `decode`:
/// the entire archive, final age tag and trailing-byte checks must succeed first.
/// Member readers are bounded; unread content is drained and hashed here.
pub fn read<R: Read, T>(
    input: R,
    identity: &age::x25519::Identity,
    mut decode: impl FnMut(&str, &mut dyn Read) -> Result<T>,
) -> Result<(Manifest, Vec<T>)> {
    let mut input = BufReader::with_capacity(
        64 * 1024,
        Bounded {
            inner: input,
            remaining: ENCRYPTED_LIMIT,
        },
    );
    let prefix = header(&mut input)?;
    let decrypted = age::Decryptor::new(prefix.as_slice().chain(input))?
        .decrypt(std::iter::once(identity as &dyn age::Identity))?;
    let mut compressed = zstd::stream::read::Decoder::new(decrypted)?.single_frame();
    compressed.window_log_max(23)?;
    let (manifest, values) = {
        let mut bounded = Bounded {
            inner: &mut compressed,
            remaining: TAR_LIMIT,
        };
        let (manifest, values) = {
            let mut archive = tar::Archive::new(&mut bounded);
            let mut entries = archive.entries()?.raw(true);
            let manifest = {
                let mut entry = entries.next().context("missing backup manifest")??;
                ensure!(
                    entry.header().entry_type().is_file()
                        && &entry.path_bytes()[..] == b"manifest.json"
                        && entry.size() <= MANIFEST_LIMIT as u64,
                    "invalid backup manifest member"
                );
                let mut bytes = Vec::with_capacity(entry.size() as usize);
                entry.read_to_end(&mut bytes)?;
                ensure!(
                    crate::json_input::allowed(&bytes),
                    "backup manifest nesting exceeds bound"
                );
                let manifest: Manifest = serde_json::from_slice(&bytes)?;
                manifest.validate()?;
                manifest
            };
            let mut values = Vec::with_capacity(manifest.files.len());
            for member in &manifest.files {
                let mut entry = entries.next().context("missing backup member")??;
                ensure!(
                    entry.header().entry_type().is_file()
                        && &entry.path_bytes()[..] == member.path.as_bytes()
                        && entry.size() == member.length,
                    "backup member type/order/length mismatch"
                );
                struct HashRead<'a, R> {
                    inner: &'a mut R,
                    hash: Sha256,
                    count: u64,
                }
                impl<R: Read> Read for HashRead<'_, R> {
                    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                        let n = self.inner.read(b)?;
                        self.hash.update(&b[..n]);
                        self.count += n as u64;
                        Ok(n)
                    }
                }
                let mut reader = HashRead {
                    inner: &mut entry,
                    hash: Sha256::new(),
                    count: 0,
                };
                values.push(decode(&member.path, &mut reader)?);
                io::copy(&mut reader, &mut io::sink())?;
                ensure!(
                    reader.count == member.length
                        && hex::encode(reader.hash.finalize()) == member.sha256,
                    "backup member integrity mismatch"
                );
            }
            ensure!(entries.next().is_none(), "unexpected backup member");
            (manifest, values)
        };
        // TAR readers stop at an end marker. Only the remaining zero padding is valid.
        // Standard TAR writers may pad their final record to 10 KiB.
        // Check it with fixed scratch space instead of retaining padding.
        let mut padding = [0; 512];
        let mut length = 0usize;
        loop {
            let count = bounded.read(&mut padding)?;
            if count == 0 {
                break;
            }
            length += count;
            ensure!(
                length <= 10 * 1024 && padding[..count].iter().all(|b| *b == 0),
                "unexpected backup TAR trailer"
            );
        }
        (manifest, values)
    };
    let mut rest = compressed.finish();
    ensure!(
        rest.read(&mut [0u8])? == 0,
        "unexpected compressed backup trailer"
    );
    Ok((manifest, values))
}
pub(crate) fn identity_file(path: &Path) -> Result<age::x25519::Identity> {
    use age::secrecy::{ExposeSecret, ExposeSecretMut, SecretBox};
    let mut bytes = SecretBox::new(Box::new(Vec::new()));
    crate::file_input::open(path, 256, true)?
        .take(257)
        .read_to_end(bytes.expose_secret_mut())?;
    ensure!(
        bytes.expose_secret().len() <= 256,
        "identity input exceeds bound"
    );
    std::str::from_utf8(bytes.expose_secret())
        .context("invalid identity encoding")?
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid X25519 backup identity"))
}
pub fn inspect(path: &Path, identity_path: &Path) -> Result<Manifest> {
    let identity = identity_file(identity_path)?;
    let input = crate::file_input::open(path, ENCRYPTED_LIMIT, false)?;
    let (manifest, _) = read(input, &identity, |_, _| Ok(()))?;
    Ok(manifest)
}
pub fn keygen(path: &Path) -> Result<String> {
    use age::secrecy::ExposeSecret;
    let identity = generate_identity();
    let mut file = crate::catalog_package::create(path)?;
    writeln!(file, "{}", identity.to_string().expose_secret())?;
    file.sync_all()?;
    #[cfg(unix)]
    std::fs::File::open(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new(".")),
    )?
    .sync_all()?;
    Ok(identity.to_public().to_string())
}
