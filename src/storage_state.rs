//! Incremental current observations overlay the last atomically committed full inventory.
use super::*;
use crate::model::Observation;
use anyhow::bail;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Cursor, Write},
};

pub(super) const ROW_LIMIT: usize = 12 * 1024;
#[derive(Serialize, Deserialize)]
struct Record(
    serde_json::Value,
    String,
    Option<String>,
    String,
    String,
    bool,
);
fn valid(path: &str, observation: &Observation) -> bool {
    path.split_once('/').is_some_and(|(id, property)| {
        id.parse::<uuid::Uuid>()
            .is_ok_and(|value| value.to_string() == id)
            && !property.is_empty()
            && property.len() <= 128
            && !property.contains('/')
    }) && matches!(&*observation.quality, "known" | "unknown" | "unavailable")
        && !observation.source.is_empty()
        && observation.source.len() <= 128
        && crate::app::scheduling::value_cost(&observation.value) <= 16 * 1024
}
struct Bounded(Vec<u8>);
impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > ROW_LIMIT - self.0.len() {
            return Err(std::io::Error::other("observation row exceeds budget"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn encode(path: &str, value: &Observation) -> Result<Vec<u8>> {
    if !valid(path, value) {
        bail!("invalid stored observation");
    }
    let mut output = Bounded(Vec::new());
    // A fixed tuple avoids repeated field names without changing public JSON or timestamp strings.
    ciborium::into_writer(
        &(
            &value.value,
            &*value.quality,
            value.observed_at.map(|t| t.to_string()),
            &*value.source,
            crate::model::revision_text(value.revision),
            value.stale,
        ),
        &mut output,
    )?;
    Ok(output.0)
}
fn decode(path: &str, bytes: &[u8]) -> Result<Observation> {
    if bytes.len() > ROW_LIMIT {
        bail!("observation row exceeds budget");
    }
    inspect(bytes)?;
    let mut input = Cursor::new(bytes);
    let Record(value, quality, observed_at, source, revision, stale) =
        ciborium::from_reader(&mut input)?;
    // A stored reading always has a revision; its time and revision must parse.
    let result = (!revision.is_empty())
        .then(|| Observation::from_stored(value, quality, observed_at, source, revision, stale))
        .flatten();
    let Some(result) = result else {
        bail!("invalid stored observation");
    };
    if input.position() != bytes.len() as u64 || !valid(path, &result) {
        bail!("invalid stored observation");
    }
    Ok(result)
}
/// Reject oversized container hints, deep nesting and unsupported representations
/// before the general decoder can allocate from a corrupt record's length fields.
fn inspect(mut bytes: &[u8]) -> Result<()> {
    fn item(bytes: &mut &[u8], depth: usize, nodes: &mut usize) -> Result<()> {
        if depth > 32 || *nodes == 1024 {
            bail!("observation structure exceeds budget");
        }
        *nodes += 1;
        let (head, rest) = bytes
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("truncated observation"))?;
        *bytes = rest;
        let additional = head & 31;
        let argument = match additional {
            0..=23 => additional as u64,
            24..=27 => {
                let width = 1 << (additional - 24);
                if bytes.len() < width {
                    bail!("truncated observation argument");
                }
                let value = bytes[..width]
                    .iter()
                    .fold(0u64, |n, byte| n << 8 | *byte as u64);
                *bytes = &bytes[width..];
                value
            }
            _ => bail!("indefinite observation representation"),
        };
        match head >> 5 {
            0 | 1 => {}
            3 => {
                if argument > bytes.len() as u64 {
                    bail!("truncated observation text");
                }
                *bytes = &bytes[argument as usize..];
            }
            4 | 5 => {
                let count = argument
                    .checked_mul(if head >> 5 == 5 { 2 } else { 1 })
                    .ok_or_else(|| anyhow::anyhow!("observation container overflow"))?;
                if count > bytes.len() as u64 || count > (1024 - *nodes) as u64 {
                    bail!("observation container exceeds budget");
                }
                for _ in 0..count {
                    item(bytes, depth + 1, nodes)?;
                }
            }
            7 if matches!(additional, 20..=22 | 25..=27) => {}
            _ => bail!("unsupported observation representation"),
        }
        Ok(())
    }
    item(&mut bytes, 0, &mut 0)?;
    if !bytes.is_empty() {
        bail!("trailing observation data");
    }
    Ok(())
}
pub(super) fn load(
    conn: &Connection,
    budget: &Budget,
    inventory: &mut Inventory,
) -> Result<(i64, i64)> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='observation_deltas')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok((0, 0));
    }
    let stats = conn.query_row("SELECT count(*),coalesce(sum(length(body)+length(CAST(path AS BLOB))),0) FROM observation_deltas", [], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?;
    if stats.0 > budget.state_count || stats.1 > budget.operation_bytes {
        bail!("observation retention exceeds selected resource profile");
    }
    let oversized: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM observation_deltas WHERE length(body)>?1 OR length(CAST(path AS BLOB))>165 OR typeof(body)!='blob')", [ROW_LIMIT as i64], |row| row.get(0))?;
    if oversized {
        bail!("invalid observation row representation");
    }
    let components = inventory
        .resources
        .values()
        .flat_map(|r| r.components.iter().map(|c| (c.id.to_string(), c)))
        .collect::<BTreeMap<_, _>>();
    let mut query = conn.prepare("SELECT path,body FROM observation_deltas")?;
    let rows = query.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
    })?;
    for row in rows {
        let (path, bytes) = row?;
        if !path.split_once('/').is_some_and(|(id, property)| {
            components.get(id).is_some_and(|c| {
                c.capabilities
                    .iter()
                    .any(|cap| cap["properties"].get(property).is_some())
            })
        }) {
            bail!("observation does not belong to an active component property");
        }
        let value = decode(&path, &bytes)?;
        inventory.state.insert(path, value);
    }
    Ok(stats)
}
pub(super) fn write(
    conn: &mut Connection,
    budget: &Budget,
    stats: &mut (i64, i64),
    values: Vec<(String, Observation)>,
) -> Result<()> {
    if values.len() > 1024 {
        bail!("observation checkpoint exceeds batch bound");
    }
    guard_wal(conn, budget)?;
    let transaction = conn.transaction()?;
    let mut next = *stats;
    {
        let mut find = transaction.prepare_cached(
            "SELECT length(body)+length(CAST(path AS BLOB)) FROM observation_deltas WHERE path=?1",
        )?;
        let mut upsert = transaction.prepare_cached("INSERT INTO observation_deltas(path,body) VALUES(?1,?2) ON CONFLICT(path) DO UPDATE SET body=excluded.body")?;
        for (path, value) in values {
            let body = encode(&path, &value)?;
            inspect(&body)?;
            let old: Option<i64> = find.query_row([&path], |row| row.get(0)).optional()?;
            if old.is_none() {
                next.0 += 1;
            }
            next.1 =
                next.1.saturating_sub(old.unwrap_or(0)) + path.len() as i64 + body.len() as i64;
            if next.0 > budget.state_count || next.1 > budget.operation_bytes {
                bail!("observation retention quota reached");
            }
            upsert.execute(params![path, body])?;
        }
    }
    transaction.commit()?;
    *stats = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_batch_quota_failure_rolls_back_rows_and_accounting() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Connection::open_in_memory().unwrap();
        schema::create(&mut conn).unwrap();
        let budget = Budget {
            state_count: 1,
            operation_count: 100,
            operation_bytes: 4096,
            wal_bytes: 4096,
            wal_path: dir.path().join("unused-wal"),
        };
        let mut stats = (0, 0);
        let path = format!("{}/temperature", uuid::Uuid::new_v4());
        let second = format!("{}/on", uuid::Uuid::new_v4());
        let observation = Observation {
            value: serde_json::json!(12.125),
            quality: "known".into(),
            observed_at: Some(crate::model::Stamp::now()),
            source: "zigbee.report".into(),
            revision: 42,
            stale: false,
        };
        assert!(
            write(
                &mut conn,
                &budget,
                &mut stats,
                vec![
                    (path.clone(), observation.clone()),
                    (second, observation.clone())
                ]
            )
            .is_err()
        );
        assert_eq!(stats, (0, 0));
        assert_eq!(
            conn.query_row("SELECT count(*) FROM observation_deltas", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        write(
            &mut conn,
            &budget,
            &mut stats,
            vec![(path.clone(), observation.clone())],
        )
        .unwrap();
        let bytes: Vec<u8> = conn
            .query_row("SELECT body FROM observation_deltas", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stats, (1, (path.len() + bytes.len()) as i64));
        assert_eq!(
            serde_json::to_value(decode(&path, &bytes).unwrap()).unwrap(),
            serde_json::to_value(&observation).unwrap()
        );
        let mut newer = observation;
        newer.value = serde_json::Value::Null;
        newer.quality = "unknown".into();
        newer.revision = 43;
        write(&mut conn, &budget, &mut stats, vec![(path.clone(), newer)]).unwrap();
        assert_eq!(stats.0, 1);
        let actual: i64 = conn
            .query_row(
                "SELECT sum(length(body)+length(CAST(path AS BLOB))) FROM observation_deltas",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stats.1, actual);
        conn.execute_batch("CREATE TRIGGER reject_fold BEFORE DELETE ON observation_deltas BEGIN SELECT RAISE(ABORT,'reject fold'); END").unwrap();
        let mut operations = (0, 0);
        let before = stats;
        assert!(
            super::super::write(
                &mut conn,
                &budget,
                &mut operations,
                &mut stats,
                &mut None,
                vec![],
                Some((&Inventory::default(), None))
            )
            .is_err()
        );
        assert_eq!(stats, before);
        assert_eq!(
            conn.query_row("SELECT count(*) FROM inventory_entries", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        conn.execute_batch("DROP TRIGGER reject_fold").unwrap();
        super::super::write(
            &mut conn,
            &budget,
            &mut operations,
            &mut stats,
            &mut None,
            vec![],
            Some((&Inventory::default(), None)),
        )
        .unwrap();
        assert_eq!(stats, (0, 0));
        assert_eq!(
            conn.query_row("SELECT count(*) FROM observation_deltas", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
