//! The inventory is stored one row per map entry (scalars as one row per field), so a commit
//! writes only the entries it changed instead of the whole inventory. The storage worker keeps
//! one keyed 64-bit hash pair per entry to find them; nothing else of the inventory is retained.
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::value::RawValue;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    hash::BuildHasher,
};

pub(super) const TABLE: &str = "CREATE TABLE inventory_entries (section TEXT NOT NULL, key TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY(section,key)) WITHOUT ROWID";
/// The single-row inventory of schema versions 1–9; migrated on open.
pub(super) const LEGACY: &str =
    "CREATE TABLE inventory (id INTEGER PRIMARY KEY CHECK(id=1), body TEXT NOT NULL)";
/// Non-object fields are stored as one row under `=field`; map entries never use that prefix.
const SCALAR: char = '=';

/// What the durable rows hold, per section: key hash to body hash. Hashes are keyed per
/// process, so stored device data cannot be chosen to make a changed entry look unchanged.
/// For typed commits it also records each section's generation and serialized size, so an
/// unchanged section is neither serialized nor compared again.
#[derive(Default)]
pub(super) struct Fingerprints {
    hasher: std::collections::hash_map::RandomState,
    sections: HashMap<String, HashMap<u64, u64>>,
    generations: HashMap<&'static str, (u64, usize)>,
    /// For stamped sections: the entries last written, by their stamps.
    stamps: HashMap<&'static str, Written>,
}
/// Multiplicative hashing for entry stamps, which are sequential numbers: it spreads them across
/// the table without SipHash's cost.
#[derive(Default, Clone, Copy)]
struct StampHasher(u64);
impl std::hash::Hasher for StampHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0.rotate_left(8) ^ u64::from(*byte)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = value.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}
/// A stamped section's written entries: for each entry stamp, its encoded size and the parity
/// of the commit that last found it. An entry whose stamp is known is unchanged, so neither
/// its key nor its value is hashed again. A table slot takes 16 bytes; debug builds also keep
/// the key's hash to check that forgotten rows take their stamps with them.
#[derive(Default)]
struct Written {
    entries: HashMap<u64, Seen, std::hash::BuildHasherDefault<StampHasher>>,
    /// Flips with every commit; entries not found by the current one are dropped after it.
    parity: bool,
}
#[derive(Clone, Copy)]
struct Seen {
    size: u32,
    parity: bool,
    #[cfg(debug_assertions)]
    key_hash: u64,
}

/// Rewrites the rows of one top-level field from its serialized text: entries of an object,
/// or one `=field` row otherwise. `None` removes the field.
fn field(
    txn: &Connection,
    fingerprints: &mut Fingerprints,
    name: &str,
    text: Option<&str>,
) -> Result<usize> {
    ensure!(
        !name.is_empty() && !name.starts_with(SCALAR),
        "invalid inventory field"
    );
    let Fingerprints {
        hasher, sections, ..
    } = fingerprints;
    let mut written = 0;
    let scalar = format!("{SCALAR}{name}");
    let Some(text) = text else {
        for section in [name, scalar.as_str()] {
            if sections.remove(section).is_some() {
                written +=
                    txn.execute("DELETE FROM inventory_entries WHERE section=?1", [section])?;
            }
        }
        return Ok(written);
    };
    let (section, entries) = if text.starts_with('{') {
        let entries: BTreeMap<Cow<str>, &RawValue> = serde_json::from_str(text)?;
        ensure!(
            !entries.contains_key(""),
            "inventory entries need non-empty keys"
        );
        (name.to_string(), entries)
    } else {
        let raw: &RawValue = serde_json::from_str(text)?;
        (scalar, BTreeMap::from([(Cow::Borrowed(""), raw)]))
    };
    let mut upsert = txn.prepare_cached("INSERT INTO inventory_entries(section,key,body) VALUES(?1,?2,?3) ON CONFLICT(section,key) DO UPDATE SET body=excluded.body")?;
    let mut delete =
        txn.prepare_cached("DELETE FROM inventory_entries WHERE section=?1 AND key=?2")?;
    let known = sections.entry(section.clone()).or_default();
    let mut keys = HashSet::with_capacity(entries.len());
    for (key, body) in &entries {
        let key: &str = key;
        let key_hash = hasher.hash_one(key);
        let body_hash = hasher.hash_one(body.get());
        keys.insert(key_hash);
        if known.insert(key_hash, body_hash) != Some(body_hash) {
            upsert.execute(params![section, key, body.get()])?;
            written += 1;
        }
    }
    if known.len() > keys.len() {
        known.retain(|key, _| keys.contains(key));
        let stored = txn
            .prepare_cached("SELECT key FROM inventory_entries WHERE section=?1")?
            .query_map([&section], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for key in stored {
            if !keys.contains(&hasher.hash_one(key.as_str())) {
                delete.execute(params![section, key])?;
                written += 1;
            }
        }
    }
    Ok(written)
}

/// Write `text` (a serialized inventory). Without fingerprints every row is replaced; with
/// them only changed, added and removed entries are written. Fingerprints describe the rows
/// afterwards; on error the caller must discard them with the rolled-back transaction.
pub(super) fn write(
    txn: &Connection,
    text: &str,
    fingerprints: &mut Option<Fingerprints>,
) -> Result<usize> {
    let full = fingerprints.is_none();
    let fingerprints = fingerprints.get_or_insert_with(Default::default);
    if full {
        txn.execute("DELETE FROM inventory_entries", [])?;
        fingerprints.sections.clear();
    }
    // Text carries no section generations or entry stamps.
    fingerprints.generations.clear();
    fingerprints.stamps.clear();
    let top: BTreeMap<Cow<str>, &RawValue> = serde_json::from_str(text)?;
    let mut written = 0;
    for (name, raw) in &top {
        written += field(txn, fingerprints, name, Some(raw.get()))?;
    }
    // A field skipped while empty disappears from the serialization: remove its rows.
    let gone = fingerprints
        .sections
        .keys()
        .map(|s| s.strip_prefix(SCALAR).unwrap_or(s).to_owned())
        .filter(|s| !top.contains_key(s.as_str()))
        .collect::<HashSet<_>>();
    for name in gone {
        written += field(txn, fingerprints, &name, None)?;
    }
    Ok(written)
}

/// Every top-level inventory field, as serialized. Sections are copy-on-write maps whose
/// generation tells whether they changed; the small remaining fields are written each time.
#[cfg(test)]
const SECTIONS: [&str; 20] = [
    "networks",
    "topology",
    "resources",
    "removed_resources",
    "descriptors",
    "profile_assignments",
    "device_setup",
    "reportings",
    "state",
    "groups",
    "removed_groups",
    "group_intents",
    "bindings",
    "binding_intents",
    "scenes",
    "scene_intents",
    "replacements",
    "managed_credentials",
    "bridge_requests",
    "ota_schedules",
];
#[cfg(test)]
const SCALARS: [&str; 3] = ["catalog_revision", "revoked_principals", "browser_password"];

/// Writes a stamped map section entry by entry: an entry whose stamp matches the one last
/// written is neither encoded nor compared; others are encoded alone (the same text the whole
/// section's serialization holds for them) and written when their hash differs. Returns the
/// size the whole section's serialization would have, for the inventory limit.
fn stamped<K, V>(
    txn: &Connection,
    fingerprints: &mut Fingerprints,
    name: &'static str,
    map: &crate::section::Stamped<K, V>,
    written: &mut usize,
) -> Result<usize>
where
    K: Ord + std::fmt::Display,
    V: serde::Serialize,
{
    if map.is_empty() {
        // An empty map is stored as no rows, like a field skipped while empty.
        fingerprints.stamps.remove(name);
        *written += field(txn, fingerprints, name, None)?;
        return Ok(0);
    }
    let Fingerprints {
        hasher,
        sections,
        stamps,
        ..
    } = fingerprints;
    let known = sections.entry(name.to_string()).or_default();
    let cache = stamps.entry(name).or_default();
    cache.parity = !cache.parity;
    let parity = cache.parity;
    let mut upsert = txn.prepare_cached("INSERT INTO inventory_entries(section,key,body) VALUES(?1,?2,?3) ON CONFLICT(section,key) DO UPDATE SET body=excluded.body")?;
    // Braces and separating commas of the whole object.
    let mut size = 2 + map.len() - 1;
    for (key, stamp, value) in map.stamped() {
        if let Some(seen) = cache.entries.get_mut(&stamp) {
            // Every path that forgets a section's rows forgets its stamps too.
            #[cfg(debug_assertions)]
            debug_assert!(known.contains_key(&seen.key_hash));
            seen.parity = parity;
            size += seen.size as usize;
            continue;
        }
        // The row key is the entry's text as the whole section's JSON object names it.
        let key = key.to_string();
        ensure!(!key.is_empty(), "inventory entries need non-empty keys");
        let key_hash = hasher.hash_one(key.as_str());
        let body = serde_json::to_string(value)?;
        let entry = serde_json::to_string(&key)?.len() + 1 + body.len();
        size += entry;
        let body_hash = hasher.hash_one(body.as_str());
        if known.insert(key_hash, body_hash) != Some(body_hash) {
            upsert.execute(params![name, key, body])?;
            *written += 1;
        }
        cache.entries.insert(
            stamp,
            Seen {
                size: u32::try_from(entry).context("stored record exceeds its byte limit")?,
                parity,
                #[cfg(debug_assertions)]
                key_hash,
            },
        );
    }
    // Stamps not found this time belong to entries since changed or removed.
    cache.entries.retain(|_, seen| seen.parity == parity);
    // A commit that restamped most entries held old and new stamps at once; give the table
    // back its usual size.
    if cache.entries.capacity() > 2 * cache.entries.len() + 64 {
        cache.entries.shrink_to_fit();
    }
    // `known` now holds every current key, plus those removed since the last write.
    if known.len() > map.len() {
        let keys = map
            .keys()
            .map(|key| hasher.hash_one(key.to_string().as_str()))
            .collect::<HashSet<_>>();
        known.retain(|key, _| keys.contains(key));
        let mut delete =
            txn.prepare_cached("DELETE FROM inventory_entries WHERE section=?1 AND key=?2")?;
        let stored = txn
            .prepare_cached("SELECT key FROM inventory_entries WHERE section=?1")?
            .query_map([name], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for key in stored {
            if !keys.contains(&hasher.hash_one(key.as_str())) {
                delete.execute(params![name, key])?;
                *written += 1;
            }
        }
    }
    // A scalar row under the same name cannot coexist with entries.
    let scalar = format!("{SCALAR}{name}");
    if sections.remove(&scalar).is_some() {
        *written += txn.execute("DELETE FROM inventory_entries WHERE section=?1", [&scalar])?;
    }
    Ok(size)
}

/// Write a typed inventory, serializing only sections changed since the last write (all of
/// them without fingerprints). `limit` bounds the whole serialized inventory.
pub(super) fn write_inventory(
    txn: &Connection,
    inventory: &crate::model::Inventory,
    limit: usize,
    fingerprints: &mut Option<Fingerprints>,
) -> Result<usize> {
    let full = fingerprints.is_none();
    let fingerprints = fingerprints.get_or_insert_with(Default::default);
    if full {
        txn.execute("DELETE FROM inventory_entries", [])?;
        fingerprints.sections.clear();
        fingerprints.generations.clear();
        fingerprints.stamps.clear();
    }
    let mut total = 2;
    let mut written = 0;
    macro_rules! section {
        ($name:literal, $field:ident) => {{
            let value = &inventory.$field;
            match fingerprints.generations.get($name) {
                Some(&(generation, size)) if generation == value.generation() => total += size,
                _ => {
                    // An empty map is stored as no rows, like a field skipped while empty.
                    let text = (!value.is_empty())
                        .then(|| super::encode(&**value, limit))
                        .transpose()?;
                    let size = text.as_ref().map_or(0, |t| t.len() + $name.len() + 4);
                    ensure!(
                        total + size <= limit,
                        "stored record exceeds its byte limit"
                    );
                    total += size;
                    written += field(txn, fingerprints, $name, text.as_deref())?;
                    fingerprints
                        .generations
                        .insert($name, (value.generation(), size));
                }
            }
        }};
    }
    // Sections whose entries change one at a time (observations, binding outcomes): encode only
    // the entries stamped since the last write.
    macro_rules! stamped_section {
        ($name:literal, $field:ident) => {{
            let value = &inventory.$field;
            match fingerprints.generations.get($name) {
                Some(&(generation, size)) if generation == value.generation() => total += size,
                _ => {
                    let size = stamped(txn, fingerprints, $name, value, &mut written)?;
                    ensure!(
                        total + size <= limit,
                        "stored record exceeds its byte limit"
                    );
                    total += size;
                    fingerprints
                        .generations
                        .insert($name, (value.generation(), size));
                }
            }
        }};
    }
    section!("networks", networks);
    stamped_section!("topology", topology);
    stamped_section!("resources", resources);
    stamped_section!("removed_resources", removed_resources);
    stamped_section!("descriptors", descriptors);
    section!("profile_assignments", profile_assignments);
    stamped_section!("device_setup", device_setup);
    stamped_section!("reportings", reportings);
    // Observations change with every report: encode only entries stamped since the last write.
    stamped_section!("state", state);
    stamped_section!("groups", groups);
    section!("removed_groups", removed_groups);
    section!("group_intents", group_intents);
    stamped_section!("bindings", bindings);
    section!("binding_intents", binding_intents);
    stamped_section!("scenes", scenes);
    section!("scene_intents", scene_intents);
    section!("replacements", replacements);
    section!("managed_credentials", managed_credentials);
    section!("bridge_requests", bridge_requests);
    section!("ota_schedules", ota_schedules);
    let scalars = [
        (
            "catalog_revision",
            Some(serde_json::to_string(&inventory.catalog_revision)?),
        ),
        (
            "revoked_principals",
            Some(serde_json::to_string(&inventory.revoked_principals)?),
        ),
        (
            "browser_password",
            inventory
                .browser_password
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        ),
    ];
    for (name, text) in scalars {
        let size = text.as_ref().map_or(0, |t| t.len() + name.len() + 4);
        ensure!(
            total + size <= limit,
            "stored record exceeds its byte limit"
        );
        total += size;
        written += field(txn, fingerprints, name, text.as_deref())?;
    }
    Ok(written)
}

/// The stored inventory as one JSON document, or `None` before the first commit. Bounded by
/// `limit` bytes. Also returns fingerprints of the rows as read; a legacy single-row inventory
/// has none, so the first commit after its migration rewrites every row.
pub(super) fn read(
    conn: &Connection,
    limit: usize,
) -> Result<Option<(String, Option<Fingerprints>)>> {
    let legacy: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='inventory')",
        [],
        |r| r.get(0),
    )?;
    if legacy {
        let body: Option<String> = conn
            .query_row("SELECT body FROM inventory WHERE id=1", [], |r| r.get(0))
            .optional()?;
        if let Some(body) = &body {
            ensure!(
                body.len() <= limit,
                "stored record exceeds selected storage profile"
            );
        }
        return Ok(body.map(|b| (b, None)));
    }
    let bytes: i64 = conn.query_row(
        "SELECT coalesce(sum(length(CAST(section AS BLOB))+length(CAST(key AS BLOB))+length(CAST(body AS BLOB))+8),0) FROM inventory_entries",
        [],
        |r| r.get(0),
    )?;
    if bytes as u64 > limit as u64 {
        bail!("stored record exceeds selected storage profile");
    }
    if bytes == 0 {
        return Ok(None);
    }
    let mut fingerprints = Fingerprints::default();
    let mut text = String::with_capacity(bytes as usize + 2);
    text.push('{');
    let mut statement =
        conn.prepare("SELECT section,key,body FROM inventory_entries ORDER BY section,key")?;
    let mut rows = statement.query([])?;
    let mut current: Option<String> = None;
    while let Some(row) = rows.next()? {
        let section: String = row.get(0)?;
        let key: String = row.get(1)?;
        let body = row.get_ref(2)?.as_str()?;
        if current.as_deref() != Some(section.as_str()) {
            if current.as_deref().is_some_and(|s| !s.starts_with(SCALAR)) {
                text.push('}');
            }
            if current.is_some() {
                text.push(',');
            }
            match section.strip_prefix(SCALAR) {
                Some(field) => {
                    ensure!(key.is_empty(), "invalid stored inventory field");
                    text.push_str(&serde_json::to_string(field)?);
                    text.push(':');
                }
                None => {
                    ensure!(!section.is_empty(), "invalid stored inventory section");
                    text.push_str(&serde_json::to_string(&section)?);
                    text.push_str(":{");
                }
            }
            current = Some(section.clone());
        } else if section.starts_with(SCALAR) {
            bail!("invalid stored inventory field");
        } else {
            text.push(',');
        }
        let fingerprint = fingerprints.sections.entry(section.clone()).or_default();
        let hasher = &fingerprints.hasher;
        fingerprint.insert(hasher.hash_one(key.as_str()), hasher.hash_one(body));
        if !section.starts_with(SCALAR) {
            ensure!(!key.is_empty(), "invalid stored inventory key");
            text.push_str(&serde_json::to_string(&key)?);
            text.push(':');
        }
        text.push_str(body);
    }
    if current.as_deref().is_some_and(|s| !s.starts_with(SCALAR)) {
        text.push('}');
    }
    text.push('}');
    Ok(Some((text, Some(fingerprints))))
}

/// Split a legacy single-row inventory into entry rows, inside the migration transaction.
pub(super) fn migrate(txn: &Connection) -> Result<()> {
    let body: Option<String> = txn
        .query_row("SELECT body FROM inventory WHERE id=1", [], |r| r.get(0))
        .optional()?;
    txn.execute_batch(TABLE)?;
    if let Some(body) = body {
        write(txn, &body, &mut None).context("split legacy inventory")?;
    }
    txn.execute_batch("DROP TABLE inventory")?;
    Ok(())
}

/// One stored map entry, for durable-boundary checks inside storage transactions.
pub(super) fn entry(conn: &Connection, section: &str, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT body FROM inventory_entries WHERE section=?1 AND key=?2",
            [section, key],
            |r| r.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Inventory;

    fn database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(TABLE).unwrap();
        conn
    }
    fn stored(conn: &Connection) -> Inventory {
        serde_json::from_str(&read(conn, usize::MAX).unwrap().unwrap().0).unwrap()
    }
    fn sample() -> Inventory {
        let mut inventory = Inventory {
            catalog_revision: "r1".into(),
            ..Default::default()
        };
        for index in 0..3 {
            inventory.state.insert(
                format!("component-{index}/on_off"),
                crate::model::Observation {
                    value: serde_json::json!(index % 2 == 0),
                    quality: "known".into(),
                    observed_at: None,
                    source: "zigbee.report".into(),
                    revision: 1,
                    stale: false,
                },
            );
        }
        inventory
            .revoked_principals
            .insert("retired \"quoted\" principal".into());
        inventory
    }

    #[test]
    fn entries_round_trip_and_only_changes_are_written() {
        let conn = database();
        assert!(read(&conn, usize::MAX).unwrap().is_none());
        let mut inventory = sample();
        let mut fingerprints = None;
        let text = serde_json::to_string(&inventory).unwrap();
        let first = write(&conn, &text, &mut fingerprints).unwrap();
        assert!(first >= 5, "{first}");
        assert_eq!(
            serde_json::to_string(&stored(&conn)).unwrap(),
            text,
            "rows reassemble the same document"
        );
        // Unchanged: nothing written.
        assert_eq!(write(&conn, &text, &mut fingerprints).unwrap(), 0);
        // One changed value, one removed entry, one added entry, one changed scalar.
        inventory.state.get_mut("component-0/on_off").unwrap().value = serde_json::json!(false);
        inventory.state.remove("component-1/on_off");
        let copied = inventory.state["component-2/on_off"].clone();
        inventory.state.insert("component-9/level".into(), copied);
        inventory.catalog_revision = "r2".into();
        let text = serde_json::to_string(&inventory).unwrap();
        assert_eq!(write(&conn, &text, &mut fingerprints).unwrap(), 4);
        assert_eq!(serde_json::to_string(&stored(&conn)).unwrap(), text);
        // Fingerprints rebuilt from the rows recognise them as current.
        let mut reread = read(&conn, usize::MAX).unwrap().unwrap().1;
        assert!(reread.is_some());
        assert_eq!(write(&conn, &text, &mut reread).unwrap(), 0);
        // A field skipped while empty removes its rows.
        inventory.state.clear();
        let text = serde_json::to_string(&inventory).unwrap();
        write(&conn, &text, &mut fingerprints).unwrap();
        assert!(stored(&conn).state.is_empty());
    }

    fn rows(conn: &Connection) -> Vec<(String, String, String)> {
        conn.prepare("SELECT section,key,body FROM inventory_entries ORDER BY section,key")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn stamped_observation_and_binding_writes_match_a_full_rewrite_through_mixed_mutations() {
        let binding = |id: u64, round: u64| crate::bindings::Binding {
            id: uuid::Uuid::from_u128(u128::from(id)),
            network_id: uuid::Uuid::nil(),
            revision: round.to_string(),
            source: uuid::Uuid::from_u128(u128::from(id) + 1000),
            cluster: 6,
            destination: crate::model::Target {
                kind: "component".into(),
                id: uuid::Uuid::from_u128(u128::from(id) + 2000).to_string(),
            },
            observed_revision: None,
            status: "active".into(),
            removed_at: None,
            origin: None,
            removing: false,
        };
        let observation = |value: u64| crate::model::Observation {
            value: serde_json::json!(value),
            quality: "known".into(),
            observed_at: None,
            source: "zigbee.report".into(),
            revision: value,
            stale: false,
        };
        let conn = database();
        let mut fingerprints = None;
        let mut inventory = sample();
        write_inventory(&conn, &inventory, usize::MAX, &mut fingerprints).unwrap();
        // A fixed linear congruential sequence keeps the mutation mix reproducible.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            seed >> 33
        };
        for round in 0..400u64 {
            let keys = inventory.state.keys().cloned().collect::<Vec<_>>();
            let pick = |n: u64| keys.get(n as usize % keys.len().max(1)).cloned();
            match next() % 9 {
                0 | 1 => {
                    inventory.state.insert(
                        format!("component-{}/level", next() % 40),
                        observation(round),
                    );
                }
                2 => {
                    if let Some(key) = pick(next()) {
                        inventory.state.insert(key, observation(round));
                    }
                }
                3 => {
                    if let Some(key) = pick(next()) {
                        inventory.state.remove(&key);
                    }
                }
                4 => {
                    let cut = next() % 40;
                    inventory
                        .state
                        .retain(|key, _| !key.starts_with(&format!("component-{cut}/")));
                }
                5 => {
                    if let Some(key) = pick(next()) {
                        inventory.state.get_mut(&key).unwrap().value = serde_json::json!(round);
                    }
                }
                6 => inventory
                    .state
                    .values_mut()
                    .for_each(|o| o.stale = !o.stale),
                7 if round % 97 == 0 => inventory.state.clear(),
                _ => {
                    // A candidate is changed and written, then dropped: the live inventory,
                    // with its older stamps, must bring the rows back.
                    let mut candidate = inventory.clone();
                    if let Some(key) = pick(next()) {
                        candidate.state.insert(key, observation(round + 1000));
                    }
                    candidate
                        .state
                        .insert("component-99/level".into(), observation(round));
                    candidate
                        .bindings
                        .insert(uuid::Uuid::from_u128(99), binding(99, round + 1000));
                    write_inventory(&conn, &candidate, usize::MAX, &mut fingerprints).unwrap();
                }
            }
            // Bindings change the same ways: added, replaced, edited in place, removed.
            let ids = inventory.bindings.keys().copied().collect::<Vec<_>>();
            let chosen = ids.get(next() as usize % ids.len().max(1)).copied();
            match next() % 7 {
                0 | 1 => {
                    let id = next() % 30;
                    inventory
                        .bindings
                        .insert(uuid::Uuid::from_u128(u128::from(id)), binding(id, round));
                }
                2 => {
                    if let Some(id) = chosen {
                        inventory.bindings.get_mut(&id).unwrap().status = format!("s{round}");
                    }
                }
                3 => {
                    if let Some(id) = chosen {
                        inventory.bindings.remove(&id);
                    }
                }
                4 => {
                    let cut = next() % 30;
                    inventory
                        .bindings
                        .retain(|id, _| id.as_u128() % 30 != u128::from(cut));
                }
                5 => inventory
                    .bindings
                    .values_mut()
                    .for_each(|b| b.observed_revision = Some(round.to_string())),
                _ if round % 89 == 0 => inventory.bindings.clear(),
                _ => {}
            }
            if round % 3 == 0 {
                write_inventory(&conn, &inventory, usize::MAX, &mut fingerprints).unwrap();
                let fresh = database();
                write_inventory(&fresh, &inventory, usize::MAX, &mut None).unwrap();
                assert_eq!(rows(&conn), rows(&fresh), "round {round}");
                let stored = stored(&conn);
                assert_eq!(
                    serde_json::to_string(&stored.state).unwrap(),
                    serde_json::to_string(&inventory.state).unwrap()
                );
                assert_eq!(
                    serde_json::to_string(&stored.bindings).unwrap(),
                    serde_json::to_string(&inventory.bindings).unwrap()
                );
            }
            // A restart rebuilds fingerprints from the rows, without stamps.
            if round % 50 == 49 {
                fingerprints = read(&conn, usize::MAX).unwrap().unwrap().1;
            }
        }
    }

    #[test]
    fn written_stamps_follow_the_section_and_shrink_after_a_full_restamp() {
        let conn = database();
        let mut inventory = sample();
        for index in 0..2000 {
            inventory.state.insert(
                format!("component-{index}/level"),
                crate::model::Observation {
                    value: serde_json::json!(index),
                    quality: "known".into(),
                    observed_at: None,
                    source: "zigbee.report".into(),
                    revision: 1,
                    stale: false,
                },
            );
        }
        let mut fingerprints = None;
        write_inventory(&conn, &inventory, usize::MAX, &mut fingerprints).unwrap();
        let tracked = |fingerprints: &Option<Fingerprints>| {
            let written = &fingerprints.as_ref().unwrap().stamps["state"];
            (written.entries.len(), written.entries.capacity())
        };
        let (entries, capacity) = tracked(&fingerprints);
        assert_eq!(entries, inventory.state.len());
        // Every entry restamped: old and new stamps meet during the commit, then the old
        // ones go and the table returns to the size the entries need.
        inventory.state.values_mut().for_each(|o| o.stale = true);
        assert_eq!(
            write_inventory(&conn, &inventory, usize::MAX, &mut fingerprints).unwrap(),
            inventory.state.len()
        );
        assert_eq!(tracked(&fingerprints), (entries, capacity));
        // Restamped without a change: nothing is written, every stamp is replaced.
        inventory.state.values_mut().for_each(|_| {});
        assert_eq!(
            write_inventory(&conn, &inventory, usize::MAX, &mut fingerprints).unwrap(),
            0
        );
        assert_eq!(tracked(&fingerprints).0, entries);
        // One removed entry leaves the tracked stamps and its row.
        let first = inventory.state.keys().next().unwrap().clone();
        inventory.state.remove(&first);
        assert_eq!(
            write_inventory(&conn, &inventory, usize::MAX, &mut fingerprints).unwrap(),
            1
        );
        assert_eq!(tracked(&fingerprints).0, entries - 1);
        assert_eq!(
            serde_json::to_string(&stored(&conn).state).unwrap(),
            serde_json::to_string(&inventory.state).unwrap()
        );
    }

    #[test]
    fn typed_writes_cover_every_field_and_skip_unchanged_sections() {
        let inventory = sample();
        // Every field the inventory serializes is written by the typed writer.
        let mut keys: std::collections::BTreeSet<String> =
            serde_json::to_value(Inventory::default())
                .unwrap()
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
        keys.extend([
            "device_setup".into(),
            "reportings".into(),
            "replacements".into(),
            "browser_password".into(),
            "ota_schedules".into(),
        ]);
        let listed: std::collections::BTreeSet<String> = SECTIONS
            .iter()
            .chain(SCALARS.iter())
            .map(|s| s.to_string())
            .collect();
        assert_eq!(keys, listed);
        let conn = database();
        let mut fingerprints = None;
        write_inventory(&conn, &inventory, usize::MAX, &mut fingerprints).unwrap();
        assert_eq!(
            serde_json::to_string(&stored(&conn)).unwrap(),
            serde_json::to_string(&inventory).unwrap()
        );
        // A cheap clone shares every section; nothing changed, nothing is written.
        let mut candidate = inventory.clone();
        assert_eq!(
            write_inventory(&conn, &candidate, usize::MAX, &mut fingerprints).unwrap(),
            0
        );
        candidate.state.clear();
        candidate.catalog_revision = "r9".into();
        assert_eq!(
            write_inventory(&conn, &candidate, usize::MAX, &mut fingerprints).unwrap(),
            4
        );
        assert_eq!(
            serde_json::to_string(&stored(&conn)).unwrap(),
            serde_json::to_string(&candidate).unwrap()
        );
        assert!(write_inventory(&conn, &inventory, 10, &mut None).is_err());
    }

    #[test]
    fn legacy_rows_migrate_and_bounds_and_layout_fail_closed() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(LEGACY).unwrap();
        let text = serde_json::to_string(&sample()).unwrap();
        conn.execute("INSERT INTO inventory VALUES(1,?1)", [&text])
            .unwrap();
        let (legacy, fingerprints) = read(&conn, usize::MAX).unwrap().unwrap();
        assert_eq!(legacy, text);
        assert!(fingerprints.is_none());
        assert!(read(&conn, 10).is_err());
        migrate(&conn).unwrap();
        assert_eq!(serde_json::to_string(&stored(&conn)).unwrap(), text);
        assert!(read(&conn, 10).is_err());
        conn.execute(
            "INSERT INTO inventory_entries VALUES('=catalog_revision','extra','\"x\"')",
            [],
        )
        .unwrap();
        assert!(read(&conn, usize::MAX).is_err());
    }

    #[test]
    fn a_failed_transaction_leaves_rows_unchanged() {
        let mut conn = database();
        let mut inventory = sample();
        let mut fingerprints = None;
        write(
            &conn,
            &serde_json::to_string(&inventory).unwrap(),
            &mut fingerprints,
        )
        .unwrap();
        inventory.catalog_revision = "r2".into();
        {
            let txn = conn.transaction().unwrap();
            write(
                &txn,
                &serde_json::to_string(&inventory).unwrap(),
                &mut fingerprints,
            )
            .unwrap();
            // Dropped without commit: rolled back.
        }
        assert_eq!(stored(&conn).catalog_revision, "r1");
    }
}
