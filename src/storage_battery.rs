//! Daily battery samples for the battery planner: one row per device and UTC day, at most
//! `HISTORY` rows per device and the gateway's device capacity times `HISTORY` in total.
//! A row holds the device UUID as 16 bytes, the day number and the level in half-percent
//! units. Telemetry history: rows are pruned on write and never restored from archives.
use super::*;
use crate::battery::{Estimate, HISTORY, Pending, Sample};
use anyhow::bail;
use uuid::Uuid;

pub(super) const TABLE: &str = "CREATE TABLE battery_samples (resource BLOB NOT NULL, day INTEGER NOT NULL, level INTEGER NOT NULL, PRIMARY KEY(resource, day)) WITHOUT ROWID";
/// Devices estimated per storage job, so admissions and checkpoints run between chunks.
pub(super) const CHUNK: usize = 32;

pub(super) enum Request {
    /// First readings of a day; a device's existing sample for that day is kept.
    Record(Vec<Pending>),
    /// Delete every sample of these devices.
    Forget(Vec<Uuid>),
    /// Estimate each device from its stored history, in request order.
    Estimate { resources: Vec<Uuid>, today: i32 },
}
pub(super) enum Reply {
    /// Samples not stored because the total history quota is full.
    Recorded(usize),
    Forgotten,
    Estimates(Vec<Estimate>),
}
impl Request {
    pub(super) fn read_only(&self) -> bool {
        matches!(self, Self::Estimate { .. })
    }
}
/// Total rows retained: the history of every device the gateway holds.
pub(super) fn limit() -> i64 {
    crate::config::DEVICE_LIMIT as i64 * HISTORY as i64
}
/// Delete malformed rows and rows of devices that are no longer in the inventory (a
/// removal interrupted before its history was deleted), then count the rest.
pub(super) fn load(
    conn: &Connection,
    inventory: &Inventory,
    saved: &std::collections::HashSet<Uuid>,
) -> Result<i64> {
    conn.execute(
        "DELETE FROM battery_samples WHERE typeof(resource)!='blob' OR length(resource)!=16 OR typeof(day)!='integer' OR typeof(level)!='integer' OR level NOT BETWEEN 0 AND 200",
        [],
    )?;
    let mut orphans = vec![];
    {
        // One index seek per stored device instead of a scan of every row.
        let mut next = conn.prepare(
            "SELECT resource FROM battery_samples WHERE resource>?1 ORDER BY resource LIMIT 1",
        )?;
        let mut last: Vec<u8> = vec![];
        while let Some(resource) = next_device(&mut next, &last)? {
            let id = Uuid::from_slice(&resource)?;
            if !inventory.resources.contains_key(&id) && !saved.contains(&id) {
                orphans.push(resource.clone());
            }
            last = resource;
        }
    }
    for resource in orphans {
        conn.execute("DELETE FROM battery_samples WHERE resource=?1", [&resource])?;
    }
    let sql = "SELECT count(*) FROM battery_samples";
    Ok(conn.query_row(sql, [], |row| row.get(0))?)
}
fn next_device(statement: &mut rusqlite::Statement<'_>, after: &[u8]) -> Result<Option<Vec<u8>>> {
    let found = statement.query_row([after], |row| row.get(0));
    Ok(found.optional()?)
}
pub(super) fn apply(
    conn: &mut Connection,
    limit: i64,
    count: &mut i64,
    request: Request,
) -> Result<Reply> {
    match request {
        Request::Record(samples) => record(conn, limit, count, samples),
        Request::Forget(resources) => forget(conn, count, resources),
        Request::Estimate { resources, today } => estimates(conn, resources, today),
    }
}
/// Insert each first reading of a day and prune that device to its newest `HISTORY` days.
/// A device below `HISTORY` rows adds one; it is skipped when the total quota is full,
/// which only rows left by devices removed while storage was failing can cause.
fn record(
    conn: &mut Connection,
    limit: i64,
    count: &mut i64,
    samples: Vec<Pending>,
) -> Result<Reply> {
    if samples.len() > 2 * 1000 {
        bail!("battery sample batch exceeds its bound");
    }
    let transaction = conn.transaction()?;
    let mut next = *count;
    let mut skipped = 0;
    {
        let mut held =
            transaction.prepare_cached("SELECT count(*) FROM battery_samples WHERE resource=?1")?;
        let mut insert = transaction.prepare_cached(
            "INSERT OR IGNORE INTO battery_samples(resource,day,level) VALUES(?1,?2,?3)",
        )?;
        let mut prune = transaction.prepare_cached(
            "DELETE FROM battery_samples WHERE resource=?1 AND day<=(SELECT day FROM battery_samples WHERE resource=?1 ORDER BY day DESC LIMIT 1 OFFSET ?2)",
        )?;
        for sample in samples {
            if sample.level > 200 {
                bail!("invalid battery level");
            }
            let resource = sample.resource.as_bytes().as_slice();
            let rows: i64 = held.query_row([resource], |row| row.get(0))?;
            if rows < HISTORY as i64 && next >= limit {
                skipped += 1;
                continue;
            }
            if insert.execute(params![resource, sample.day, sample.level])? == 0 {
                continue;
            }
            let pruned = prune.execute(params![resource, HISTORY as i64])?;
            next += 1 - pruned as i64;
        }
    }
    transaction.commit()?;
    *count = next;
    Ok(Reply::Recorded(skipped))
}
fn forget(conn: &mut Connection, count: &mut i64, resources: Vec<Uuid>) -> Result<Reply> {
    let transaction = conn.transaction()?;
    let mut removed = 0;
    {
        let mut delete =
            transaction.prepare_cached("DELETE FROM battery_samples WHERE resource=?1")?;
        for id in resources {
            removed += delete.execute([id.as_bytes().as_slice()])? as i64;
        }
    }
    transaction.commit()?;
    *count -= removed;
    Ok(Reply::Forgotten)
}
fn estimates(conn: &Connection, resources: Vec<Uuid>, today: i32) -> Result<Reply> {
    if resources.len() > CHUNK {
        bail!("battery estimate batch exceeds its bound");
    }
    let mut query = conn.prepare_cached(
        "SELECT day,level FROM battery_samples WHERE resource=?1 ORDER BY day DESC LIMIT ?2",
    )?;
    let mut samples = Vec::with_capacity(HISTORY);
    let mut estimates = Vec::with_capacity(resources.len());
    for id in resources {
        samples.clear();
        let mut rows = query.query(params![id.as_bytes().as_slice(), HISTORY as i64])?;
        while let Some(row) = rows.next()? {
            let level: i64 = row.get(1)?;
            // Rows are checked at startup; skip anything written differently since.
            if let Ok(level) = u8::try_from(level)
                && level <= 200
            {
                let day = row.get(0)?;
                samples.push(Sample { day, level });
            }
        }
        samples.reverse();
        estimates.push(crate::battery::estimate(&samples, today));
    }
    Ok(Reply::Estimates(estimates))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        schema::create(&mut conn).unwrap();
        conn
    }
    fn pending(resource: Uuid, day: i32, level: u8) -> Pending {
        Pending {
            resource,
            day,
            level,
        }
    }
    fn run(resource: Uuid, days: std::ops::Range<i32>, level: u8) -> Vec<Pending> {
        days.map(|day| pending(resource, day, level)).collect()
    }
    fn stored(conn: &Connection, resource: Uuid) -> Vec<(i32, u8)> {
        let sql = "SELECT day,level FROM battery_samples WHERE resource=?1 ORDER BY day";
        let mut query = conn.prepare(sql).unwrap();
        let key = [resource.as_bytes().as_slice()];
        let rows = query.query_map(key, |row| Ok((row.get(0)?, row.get(1)?)));
        rows.unwrap().map(Result::unwrap).collect()
    }
    fn total(conn: &Connection) -> i64 {
        let sql = "SELECT count(*) FROM battery_samples";
        conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }
    fn resource(id: Uuid) -> crate::model::Resource {
        crate::model::Resource {
            ha_exposure: Default::default(),
            interview: Default::default(),
            custom_name: false,
            left_at: None,
            availability_settings: None,
            joined_at: None,
            id,
            network_id: Uuid::nil(),
            revision: "1".into(),
            name: "sensor".into(),
            external_ids: Default::default(),
            components: vec![],
            availability: "online".into(),
            manufacturer: String::new(),
            model: String::new(),
            profile_id: String::new(),
        }
    }

    #[test]
    fn one_sample_per_device_and_day_keeps_the_first_reading() {
        let mut conn = database();
        let mut count = 0;
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        let batch = vec![
            pending(first, 20_000, 110),
            pending(first, 20_000, 80),
            pending(second, 20_000, 190),
        ];
        apply(&mut conn, 1000, &mut count, Request::Record(batch)).unwrap();
        let later = vec![pending(first, 20_000, 60), pending(first, 20_001, 100)];
        let reply = apply(&mut conn, 1000, &mut count, Request::Record(later)).unwrap();
        assert!(matches!(reply, Reply::Recorded(0)));
        assert_eq!(stored(&conn, first), [(20_000, 110), (20_001, 100)]);
        assert_eq!(stored(&conn, second), [(20_000, 190)]);
        assert_eq!((count, total(&conn)), (3, 3));
        // A failed batch commits nothing, not even its valid samples.
        let batch = vec![pending(first, 20_002, 100), pending(first, 20_003, 201)];
        let failed = apply(&mut conn, 1000, &mut count, Request::Record(batch));
        assert!(failed.is_err());
        assert_eq!((count, total(&conn)), (3, 3));
    }

    #[test]
    fn history_is_pruned_per_device_and_bounded_in_total() {
        let mut conn = database();
        let mut count = 0;
        let first = Uuid::new_v4();
        let days = Request::Record(run(first, 20_000..20_095, 150));
        apply(&mut conn, 100, &mut count, days).unwrap();
        let kept = stored(&conn, first);
        assert_eq!(kept.len(), HISTORY);
        assert_eq!(kept[0].0, 20_005, "the oldest days are pruned");
        assert_eq!(count, 90);
        // The total quota stops a new device from growing the history...
        let second = Uuid::new_v4();
        let days = Request::Record(run(second, 20_000..20_020, 150));
        let reply = apply(&mut conn, 100, &mut count, days).unwrap();
        assert!(matches!(reply, Reply::Recorded(10)));
        assert_eq!(stored(&conn, second).len(), 10);
        // ...but a full device still replaces its oldest day.
        let newer = Request::Record(vec![pending(first, 20_095, 140)]);
        apply(&mut conn, 100, &mut count, newer).unwrap();
        let kept = stored(&conn, first);
        assert_eq!((kept.len(), kept[0].0), (HISTORY, 20_006));
        assert_eq!(kept.last(), Some(&(20_095, 140)));
        assert_eq!((count, total(&conn)), (100, 100));
        assert_eq!(limit(), 90_000);
    }

    #[test]
    fn forgotten_devices_and_orphans_lose_their_samples() {
        let mut conn = database();
        let mut count = 0;
        let (kept, forgotten, orphan) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let saved = Uuid::new_v4();
        let mut batch = run(kept, 20_000..20_003, 120);
        batch.extend(run(forgotten, 20_000..20_003, 120));
        batch.extend(run(orphan, 20_000..20_003, 120));
        batch.extend(run(saved, 20_000..20_003, 120));
        apply(&mut conn, 1000, &mut count, Request::Record(batch)).unwrap();
        let forget = Request::Forget(vec![forgotten]);
        apply(&mut conn, 1000, &mut count, forget).unwrap();
        assert!(stored(&conn, forgotten).is_empty());
        assert_eq!((count, total(&conn)), (9, 9));
        // Startup removes rows of devices outside the inventory and malformed rows.
        let malformed = "INSERT INTO battery_samples VALUES(x'00',1,1),('text',1,1)";
        conn.execute_batch(malformed).unwrap();
        let bad = Uuid::new_v4();
        let high = "INSERT INTO battery_samples VALUES(?1,20000,250)";
        conn.execute(high, [bad.as_bytes().as_slice()]).unwrap();
        let mut inventory = Inventory::default();
        inventory.resources.insert(kept, resource(kept));
        inventory.resources.insert(bad, resource(bad));
        // A saved network's devices are outside the loaded inventory and keep their history.
        let saved_devices = std::collections::HashSet::from([saved]);
        assert_eq!(load(&conn, &inventory, &saved_devices).unwrap(), 6);
        assert_eq!(stored(&conn, kept).len(), 3);
        assert_eq!(stored(&conn, saved).len(), 3);
        assert!(stored(&conn, orphan).is_empty());
        assert!(stored(&conn, bad).is_empty());
    }

    #[test]
    fn estimates_read_each_device_history_in_day_order() {
        let mut conn = database();
        let mut count = 0;
        let (draining, fresh) = (Uuid::new_v4(), Uuid::new_v4());
        // Written newest first: one percentage point a day from 100 % to 71 %.
        let batch = (0..30)
            .rev()
            .map(|day| pending(draining, 20_000 + day, 200 - 2 * day as u8))
            .collect();
        apply(&mut conn, 1000, &mut count, Request::Record(batch)).unwrap();
        let request = Request::Estimate {
            resources: vec![draining, fresh],
            today: 20_029,
        };
        assert!(request.read_only());
        let reply = apply(&mut conn, 1000, &mut count, request).unwrap();
        let Reply::Estimates(values) = reply else {
            panic!("estimate reply expected");
        };
        assert_eq!(values.len(), 2);
        assert_eq!((values[0].samples, values[0].days_left), (30, Some(61)));
        assert_eq!(values[1], Estimate::default());
        let oversized = Request::Estimate {
            resources: vec![fresh; CHUNK + 1],
            today: 20_029,
        };
        assert!(apply(&mut conn, 1000, &mut count, oversized).is_err());
    }

    #[test]
    fn the_previous_schema_gains_battery_history_when_opened() {
        let mut conn = database();
        schema::mark(&mut conn).unwrap();
        let previous = "DROP TABLE battery_samples; PRAGMA user_version=10";
        conn.execute_batch(previous).unwrap();
        let file_limit = Budget::FILE_LIMIT as u64;
        assert!(!schema::inspect(&conn, file_limit, false).unwrap());
        schema::mark(&mut conn).unwrap();
        let version = conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0));
        assert_eq!(version.unwrap(), schema::VERSION);
        assert_eq!(total(&conn), 0);
        // A current-version database without the table is incomplete.
        conn.execute_batch("DROP TABLE battery_samples").unwrap();
        assert!(schema::inspect(&conn, file_limit, false).is_err());
    }
}
