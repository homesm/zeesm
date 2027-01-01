use age::secrecy::ExposeSecret;
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::{cell::Cell, io::Write};
use zeesm::backup_archive::{self as archive, Input, Manifest, Member};

fn manifest() -> Manifest {
    Manifest {
        kind: "zeesm-backup".into(),
        schema_version: 1,
        created_at: "2026-10-03T00:00:00Z".into(),
        network_id: uuid::Uuid::new_v4(),
        source_backend: "emulator".into(),
        source_firmware: "synthetic-fixture/1".into(),
        coordinator_ieee: "0x00124b0000000001".into(),
        security_state_complete: false,
        exclusions: vec![
            "api_credentials".into(),
            "browser_sessions".into(),
            "tls_private_keys".into(),
            "radio_security".into(),
        ],
        files: vec![],
    }
}
fn bodies() -> Vec<(&'static str, Vec<u8>)> {
    // These are archive-codec records, not a claim of valid coordinator security data.
    vec![
        ("application.cbor", vec![0xa0]),
        ("coordinator.json", b"{}".to_vec()),
        ("catalog.json", b"{}".to_vec()),
        ("identity-map.json", b"[]".to_vec()),
    ]
}
fn encoded(keys: &[String]) -> (Vec<u8>, Manifest) {
    let bodies = bodies();
    let serializers: Vec<_> = bodies
        .iter()
        .map(|(_, bytes)| move |w: &mut dyn Write| -> Result<()> { Ok(w.write_all(bytes)?) })
        .collect();
    let inputs: Vec<_> = bodies
        .iter()
        .zip(&serializers)
        .map(|((name, _), encode)| Input { name, encode })
        .collect();
    let mut output = vec![];
    let (manifest, length, digest) =
        archive::write(&mut output, keys, manifest(), &inputs).unwrap();
    assert_eq!(length, output.len() as u64);
    assert_eq!(digest, hex::encode(Sha256::digest(&output)));
    (output, manifest)
}
#[test]
fn backup_archive_roundtrip_supports_multiple_recipients_and_independent_tar_reading() {
    let a = zeesm::backup_archive::generate_identity();
    let b = zeesm::backup_archive::generate_identity();
    let (bytes, expected) = encoded(&[a.to_public().to_string(), b.to_public().to_string()]);
    for key in [&a, &b] {
        let (actual, values) = archive::read(bytes.as_slice(), key, |name, r| {
            let mut v = vec![];
            r.read_to_end(&mut v)?;
            Ok((name.to_owned(), v))
        })
        .unwrap();
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
        assert_eq!(
            values,
            bodies()
                .into_iter()
                .map(|(n, b)| (n.to_owned(), b))
                .collect::<Vec<_>>()
        );
    }
    let decrypted = age::Decryptor::new(bytes.as_slice())
        .unwrap()
        .decrypt(std::iter::once(&a as &dyn age::Identity))
        .unwrap();
    let compressed = zstd::stream::read::Decoder::new(decrypted).unwrap();
    let mut tar = tar::Archive::new(compressed);
    let names: Vec<_> = tar
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec![
            "manifest.json",
            "application.cbor",
            "coordinator.json",
            "catalog.json",
            "identity-map.json"
        ]
    );
}
#[test]
fn backup_archive_rejects_wrong_keys_truncation_corruption_and_ciphertext_trailers() {
    let key = zeesm::backup_archive::generate_identity();
    let (bytes, _) = encoded(&[key.to_public().to_string()]);
    assert!(
        archive::read(
            bytes.as_slice(),
            &zeesm::backup_archive::generate_identity(),
            |_, _| Ok(())
        )
        .is_err()
    );
    for n in [0, 10, bytes.len() / 2, bytes.len() - 17, bytes.len() - 1] {
        assert!(
            archive::read(&bytes[..n], &key, |_, _| Ok(())).is_err(),
            "accepted truncation at {n}"
        );
    }
    for n in [30, bytes.len() / 2, bytes.len() - 1] {
        let mut changed = bytes.clone();
        changed[n] ^= 0x80;
        assert!(
            archive::read(changed.as_slice(), &key, |_, _| Ok(())).is_err(),
            "accepted corruption at {n}"
        );
    }
    let mut changed = bytes;
    changed.push(1);
    assert!(archive::read(changed.as_slice(), &key, |_, _| Ok(())).is_err());
}
fn raw_archive(
    key: &age::x25519::Identity,
    change: impl FnOnce(&mut Manifest, &mut Vec<(&'static str, Vec<u8>)>),
    kind: Option<tar::EntryType>,
    tail: &[u8],
    compressed_tail: &[u8],
) -> Vec<u8> {
    let mut members = bodies();
    let mut m = manifest();
    m.files = members
        .iter()
        .map(|(name, b)| Member {
            path: (*name).into(),
            length: b.len() as u64,
            sha256: hex::encode(Sha256::digest(b)),
        })
        .collect();
    change(&mut m, &mut members);
    let mut tar_bytes = vec![];
    {
        let mut tar = tar::Builder::new(&mut tar_bytes);
        for (index, (name, bytes)) in
            std::iter::once(("manifest.json", serde_json::to_vec(&m).unwrap()))
                .chain(members)
                .enumerate()
        {
            let mut h = tar::Header::new_ustar();
            h.set_mode(0o600);
            h.set_size(bytes.len() as u64);
            h.set_entry_type(if index == 1 {
                kind.unwrap_or(tar::EntryType::Regular)
            } else {
                tar::EntryType::Regular
            });
            // Deliberately bypass the writer's safe-path helper for hostile fixtures.
            h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            h.set_cksum();
            tar.append(&h, bytes.as_slice()).unwrap();
        }
        tar.finish().unwrap();
    }
    tar_bytes.extend_from_slice(tail);
    let mut compressed = zstd::stream::encode_all(tar_bytes.as_slice(), 1).unwrap();
    compressed.extend_from_slice(compressed_tail);
    let mut bytes = vec![];
    let recipient = key.to_public();
    let mut w = age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
        .unwrap()
        .wrap_output(&mut bytes)
        .unwrap();
    w.write_all(&compressed).unwrap();
    w.finish().unwrap();
    bytes
}
#[test]
fn backup_archive_rejects_path_links_duplicates_length_digest_and_trailing_plaintext() {
    let key = zeesm::backup_archive::generate_identity();
    let valid = raw_archive(&key, |_, _| {}, None, &[], &[]);
    archive::read(valid.as_slice(), &key, |_, _| Ok(())).unwrap();
    let padded = raw_archive(&key, |_, _| {}, None, &[0; 8192], &[]);
    archive::read(padded.as_slice(), &key, |_, _| Ok(())).unwrap();
    let attacks = vec![
        raw_archive(&key, |_, b| b[0].0 = "../outside", None, &[], &[]),
        raw_archive(&key, |_, _| {}, Some(tar::EntryType::Symlink), &[], &[]),
        raw_archive(
            &key,
            |m, _| m.files[1].path = "application.cbor".into(),
            None,
            &[],
            &[],
        ),
        raw_archive(&key, |m, _| m.files[0].length = u64::MAX, None, &[], &[]),
        raw_archive(
            &key,
            |m, _| m.files[0].sha256 = "0".repeat(64),
            None,
            &[],
            &[],
        ),
        raw_archive(
            &key,
            |_, b| b.push(("unexpected.json", b"{}".to_vec())),
            None,
            &[],
            &[],
        ),
        raw_archive(&key, |_, _| {}, None, b"trailing hidden content", &[]),
        raw_archive(&key, |_, _| {}, None, &[0; 10 * 1024], &[]),
        raw_archive(&key, |_, _| {}, None, &[], b"another compressed frame"),
        raw_archive(
            &key,
            |m, _| m.security_state_complete = true,
            None,
            &[],
            &[],
        ),
        raw_archive(&key, |m, _| m.exclusions.clear(), None, &[], &[]),
        // Left-out Zigbee 4.0 authentication tokens contradict a complete security claim.
        raw_archive(
            &key,
            |m, _| {
                m.exclusions.pop();
                m.exclusions.push("zigbee4_authentication_tokens".into());
                m.security_state_complete = true;
            },
            None,
            &[],
            &[],
        ),
    ];
    for (i, bytes) in attacks.iter().enumerate() {
        assert!(
            archive::read(bytes.as_slice(), &key, |_, _| Ok(())).is_err(),
            "accepted hostile archive {i}"
        );
    }
}
#[test]
fn backup_archive_rejects_unbounded_or_expensive_header_types_without_decrypting() {
    let key = zeesm::backup_archive::generate_identity();
    for input in [
        b"age-encryption.org/v1\n-> scrypt ZmFrZQ 63\n".to_vec(),
        b"age-encryption.org/v1\n-> ssh-rsa fake\n".to_vec(),
        vec![b'x'; 16384],
    ] {
        assert!(archive::read(input.as_slice(), &key, |_, _| Ok(())).is_err());
    }
}
#[test]
fn backup_archive_encoding_detects_snapshot_mutation_and_recipient_errors() {
    let key = zeesm::backup_archive::generate_identity();
    let b = bodies();
    let changed = Cell::new(false);
    let serializers: Vec<_> = b
        .iter()
        .enumerate()
        .map(|(i, (_, v))| {
            let changed = &changed;
            move |w: &mut dyn Write| -> Result<()> {
                if i == 0 && changed.replace(true) {
                    w.write_all(&[0xa1])?;
                } else {
                    w.write_all(v)?;
                }
                Ok(())
            }
        })
        .collect();
    let inputs: Vec<_> = b
        .iter()
        .zip(&serializers)
        .map(|((name, _), encode)| Input { name, encode })
        .collect();
    assert!(archive::write(vec![], &[], manifest(), &inputs).is_err());
    assert!(archive::write(vec![], &["invalid".into()], manifest(), &inputs).is_err());
    assert!(archive::write(vec![], &[key.to_public().to_string()], manifest(), &inputs).is_err());
}
#[test]
fn backup_keygen_creates_private_nonreplaceable_identity_and_inspects_only_metadata() {
    let root = tempfile::tempdir().unwrap();
    let keypath = root.path().join("backup.key");
    let recipient = archive::keygen(&keypath).unwrap();
    let original = std::fs::read(&keypath).unwrap();
    assert!(archive::keygen(&keypath).is_err());
    assert_eq!(std::fs::read(&keypath).unwrap(), original);
    let key: age::x25519::Identity = std::str::from_utf8(&original)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(key.to_public().to_string(), recipient);
    let (bytes, m) = encoded(&[recipient]);
    let file = root.path().join("backup.tar.zst.age");
    std::fs::write(&file, bytes).unwrap();
    let inspected = archive::inspect(&file, &keypath).unwrap();
    assert_eq!(inspected.network_id, m.network_id);
    let public = serde_json::to_string(&inspected).unwrap();
    assert!(!public.contains(key.to_string().expose_secret()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&keypath).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&keypath, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(archive::inspect(&file, &keypath).is_err());
    }
}

#[test]
fn backup_cli_keygen_and_inspect_preserve_secrets_and_existing_files() {
    use std::process::Command;
    let root = tempfile::tempdir().unwrap();
    let keypath = root.path().join("recovery.key");
    let keygen = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["backup", "keygen", "--output"])
        .arg(&keypath)
        .output()
        .unwrap();
    assert!(keygen.status.success());
    let recipient = String::from_utf8(keygen.stdout).unwrap().trim().to_owned();
    assert!(recipient.starts_with("age1"));
    let keybytes = std::fs::read(&keypath).unwrap();
    let second = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["backup", "keygen", "--output"])
        .arg(&keypath)
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(std::fs::read(&keypath).unwrap() == keybytes);
    let (bytes, m) = encoded(&[recipient]);
    let file = root.path().join("backup.tar.zst.age");
    std::fs::write(&file, bytes).unwrap();
    let inspected = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["backup", "inspect", "--archive"])
        .arg(&file)
        .arg("--identity-file")
        .arg(&keypath)
        .output()
        .unwrap();
    assert!(inspected.status.success());
    let json: serde_json::Value = serde_json::from_slice(&inspected.stdout).unwrap();
    assert_eq!(json["network_id"], m.network_id.to_string());
    assert!(!String::from_utf8_lossy(&inspected.stdout).contains("AGE-SECRET-KEY"));
    assert!(!String::from_utf8_lossy(&inspected.stderr).contains("AGE-SECRET-KEY"));
    std::fs::write(&file, b"secret-test-marker-invalid-file").unwrap();
    let bad = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["backup", "inspect", "--archive"])
        .arg(&file)
        .arg("--identity-file")
        .arg(&keypath)
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(bad.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&bad.stderr).contains("secret-test-marker"));
}
#[test]
#[ignore = "requires the independently implemented Go age executable on PATH"]
fn backup_archive_interoperates_with_go_age_in_both_directions() {
    use std::process::{Command, Stdio};
    let version = Command::new("age").arg("--version").output().unwrap();
    assert!(version.status.success());
    println!(
        "independent age version: {}",
        String::from_utf8_lossy(&version.stdout).trim()
    );
    let root = tempfile::tempdir().unwrap();
    let keypath = root.path().join("identity.key");
    let recipient = archive::keygen(&keypath).unwrap();
    let identity: age::x25519::Identity = std::fs::read_to_string(&keypath)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let (bytes, m) = encoded(std::slice::from_ref(&recipient));
    let original = root.path().join("rust.age");
    let compressed = root.path().join("private.tar.zst");
    let reencrypted = root.path().join("go.age");
    std::fs::write(&original, &bytes).unwrap();
    let decrypted = Command::new("age")
        .args(["--decrypt", "--identity"])
        .arg(&keypath)
        .arg("--output")
        .arg(&compressed)
        .arg(&original)
        .output()
        .unwrap();
    assert!(decrypted.status.success());
    let clear = zstd::stream::decode_all(std::fs::File::open(&compressed).unwrap()).unwrap();
    let mut tar = tar::Archive::new(clear.as_slice());
    let names: Vec<_> = tar
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), m.files.len() + 1);
    let encrypted = Command::new("age")
        .arg("--recipient")
        .arg(&recipient)
        .arg("--output")
        .arg(&reencrypted)
        .stdin(Stdio::from(std::fs::File::open(&compressed).unwrap()))
        .output()
        .unwrap();
    assert!(encrypted.status.success());
    let (verified, values) = archive::read(
        std::fs::File::open(&reencrypted).unwrap(),
        &identity,
        |_, r| {
            let mut content = vec![];
            r.read_to_end(&mut content)?;
            Ok(content)
        },
    )
    .unwrap();
    assert_eq!(verified.network_id, m.network_id);
    assert_eq!(
        values,
        bodies().into_iter().map(|(_, v)| v).collect::<Vec<_>>()
    );
}

#[test]
fn backup_archive_large_member_roundtrips_and_preserves_older_compression_compatibility() {
    use std::io::Read;
    let key = zeesm::backup_archive::generate_identity();
    let recipient = key.to_public();
    let mut content = bodies();
    content[0].1 = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
    let serializers: Vec<_> = content
        .iter()
        .map(|(_, b)| move |w: &mut dyn Write| -> Result<()> { Ok(w.write_all(b)?) })
        .collect();
    let inputs: Vec<_> = content
        .iter()
        .zip(&serializers)
        .map(|((name, _), encode)| Input { name, encode })
        .collect();
    let mut current = vec![];
    archive::write(&mut current, &[recipient.to_string()], manifest(), &inputs).unwrap();
    let mut tar = vec![];
    zstd::stream::read::Decoder::new(
        age::Decryptor::new(current.as_slice())
            .unwrap()
            .decrypt(std::iter::once(&key as &dyn age::Identity))
            .unwrap(),
    )
    .unwrap()
    .read_to_end(&mut tar)
    .unwrap();
    // Re-encode the same independent TAR with the previous writer's parameters.
    let mut old = vec![];
    let encrypted =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .unwrap()
            .wrap_output(&mut old)
            .unwrap();
    let mut compressed = zstd::stream::write::Encoder::new(encrypted, 3).unwrap();
    compressed.window_log(23).unwrap();
    compressed.write_all(&tar).unwrap();
    compressed.finish().unwrap().finish().unwrap();
    for bytes in [current, old] {
        let (_, decoded) = archive::read(bytes.as_slice(), &key, |_, r| {
            let mut bytes = vec![];
            r.read_to_end(&mut bytes)?;
            Ok(bytes)
        })
        .unwrap();
        assert_eq!(
            decoded,
            content.iter().map(|(_, b)| b.clone()).collect::<Vec<_>>()
        );
    }
}
