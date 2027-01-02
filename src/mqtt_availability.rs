//! Independent ownership ledger of retained device topics: availability, device and group state
//! while state is retained, and the bridge's health report while reports are on. Availability
//! must not count as HA discovery exposure.
use super::*;
/// Topics one plan may own: availability and state of every device, a light endpoint's state
/// and every group's state.
pub(super) const PLAN_LIMIT: usize = 8192;
fn ieee(value: &str) -> bool {
    value.len() == 18
        && value.starts_with("0x")
        && value[2..].bytes().all(|c| c.is_ascii_hexdigit())
}
fn base(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.contains(['+', '#', '\0'])
}
fn number(value: &str, max: u32) -> bool {
    !value.starts_with('0') && value.parse::<u32>().is_ok_and(|n| (1..=max).contains(&n))
}
/// `<base>/<ieee>/availability`, retained state: `<base>/<ieee>`, a light endpoint's
/// `<base>/<ieee>/<endpoint>` and a group's `<base>/<group-id>`, or `<base>/bridge/health`.
pub(super) fn valid(topic: &str) -> bool {
    let device = |prefix: &str| {
        prefix
            .rsplit_once('/')
            .is_some_and(|(b, d)| base(b) && ieee(d))
    };
    if let Some(prefix) = topic.strip_suffix("/availability") {
        return device(prefix);
    }
    let Some((rest, last)) = topic.rsplit_once('/') else {
        return false;
    };
    (ieee(last) && base(rest))
        || (number(last, 240) && device(rest))
        || (number(last, 65527) && base(rest))
        || (last == "health" && rest.strip_suffix("/bridge").is_some_and(base))
}
pub(super) fn table(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS mqtt_availability(network TEXT NOT NULL,topic TEXT NOT NULL,generation TEXT NOT NULL,stale INTEGER NOT NULL,PRIMARY KEY(network,topic))")?;
    Ok(())
}
pub(super) fn apply(conn: &mut Connection, request: Request) -> Result<Value> {
    table(conn)?;
    match request {
        Request::PlanAvailability { network, topics } => {
            if topics.len() > PLAN_LIMIT || topics.iter().any(|t| !valid(t)) {
                bail!("availability namespace or quota violated");
            }
            let tx = conn.transaction()?;
            let generation = Uuid::new_v4();
            let n = network.to_string();
            let g = generation.to_string();
            tx.execute(
                "UPDATE mqtt_availability SET stale=1,generation=?2 WHERE network=?1",
                params![n, g],
            )?;
            for topic in topics {
                tx.execute("INSERT INTO mqtt_availability(network,topic,generation,stale) VALUES(?1,?2,?3,0) ON CONFLICT(network,topic) DO UPDATE SET generation=excluded.generation,stale=0",params![n,topic,g])?;
            }
            let count: i64 = tx.query_row(
                "SELECT count(*) FROM mqtt_availability WHERE network=?1",
                [&n],
                |r| r.get(0),
            )?;
            if count > 4 * PLAN_LIMIT as i64 {
                bail!("availability cleanup quota reached");
            }
            let stale = {
                let mut q=tx.prepare("SELECT topic FROM mqtt_availability WHERE network=?1 AND stale=1 ORDER BY topic")?;
                q.query_map([&n], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            if stale.iter().any(|t| !valid(t)) {
                bail!("stored availability namespace violated");
            }
            tx.commit()?;
            Ok(json!({"generation":generation,"stale":stale}))
        }
        _ => unreachable!(),
    }
}
