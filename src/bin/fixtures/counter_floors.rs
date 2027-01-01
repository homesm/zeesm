//! Emulator-only replay floors survive switching away from and back to a key.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use zeesm::coordinator_backup::{Backup, Hex, Key};
const LIMIT: usize = 8_008;
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Floors(BTreeMap<String, [u32; 2]>);
fn network(key: &Key) -> String {
    format!("n/{}", hex::encode(Sha256::digest(key.bytes())))
}
fn device(ieee: Hex<8>, key: &Key) -> String {
    format!(
        "d/{}/{}",
        hex::encode(ieee.0),
        hex::encode(Sha256::digest(key.bytes()))
    )
}
fn lower_hex(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}
impl Floors {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.0.len() <= LIMIT
                && self.0.keys().all(|key| {
                    let suffix = if key.starts_with("n/") && key.len() == 66 {
                        Some(&key.as_bytes()[2..])
                    } else if key.starts_with("d/")
                        && key.len() == 83
                        && key.as_bytes()[18] == b'/'
                        && lower_hex(&key.as_bytes()[2..18])
                    {
                        Some(&key.as_bytes()[19..])
                    } else {
                        None
                    };
                    suffix.is_some_and(lower_hex)
                }),
            "invalid emulator counter history"
        );
        Ok(())
    }
    fn remember(&mut self, key: String, counters: [u32; 2]) -> Result<()> {
        if let Some(previous) = self.0.get_mut(&key) {
            previous[0] = previous[0].max(counters[0]);
            previous[1] = previous[1].max(counters[1]);
        } else {
            ensure!(
                self.0.len() < LIMIT,
                "emulator counter history exhausted; unsafe eviction refused"
            );
            self.0.insert(key, counters);
        }
        Ok(())
    }
    pub fn record(&mut self, backup: &Backup, reserved: u32) -> Result<()> {
        self.remember(
            network(&backup.network_key.key),
            [reserved.max(backup.network_key.frame_counter), 0],
        )?;
        for entry in &backup.devices {
            if let Some(k) = &entry.link_key {
                self.remember(
                    device(entry.ieee_address, &k.key),
                    [k.tx_counter, k.rx_counter],
                )?;
            }
        }
        Ok(())
    }
    pub fn advance(&self, backup: &mut Backup, margin: u32) -> Result<()> {
        let floor = self
            .0
            .get(&network(&backup.network_key.key))
            .copied()
            .unwrap_or_default();
        backup.network_key.frame_counter = backup
            .network_key
            .frame_counter
            .max(floor[0])
            .checked_add(margin)
            .ok_or_else(|| anyhow::anyhow!("restored network counter exhausted"))?;
        for entry in &mut backup.devices {
            if let Some(k) = &mut entry.link_key {
                let floor = self
                    .0
                    .get(&device(entry.ieee_address, &k.key))
                    .copied()
                    .unwrap_or_default();
                k.tx_counter = k
                    .tx_counter
                    .max(floor[0])
                    .checked_add(margin)
                    .ok_or_else(|| anyhow::anyhow!("restored link counter exhausted"))?;
                k.rx_counter = k.rx_counter.max(floor[1]);
            }
        }
        Ok(())
    }
}
