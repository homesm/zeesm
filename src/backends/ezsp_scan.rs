//! Ember energy scan: `startScan` with the energy scan type, then one
//! `energyScanResultHandler` per channel and a closing `scanCompleteHandler`.
//! The NCP leaves its operating channel while it samples the others.
use super::ezsp_link::Link;
use crate::channel_scan::{MASK, Reading};
use anyhow::{Context, Result, bail, ensure};
use tokio::time::Instant;

const START_SCAN: u16 = 0x1a;
const ENERGY_RESULT: u16 = 0x48;
const SCAN_COMPLETE: u16 = 0x1c;
/// Firmware occasionally finishes early; channels it skipped are scanned again.
const PASSES: usize = 3;

pub async fn energy(link: &Link, duration: u8, deadline: Instant) -> Result<Vec<(u8, Reading)>> {
    let mut readings = vec![];
    let mut missing = MASK;
    for _ in 0..PASSES {
        let mut frames = link.subscribe();
        let mut health = link.health();
        let mut request = vec![0];
        request.extend(missing.to_le_bytes());
        request.push(duration);
        link.successful(START_SCAN, request, deadline)
            .await
            .context("Ember refused the energy scan")?;
        // Bound each pass by its expected length so a silent NCP fails promptly.
        let expires = deadline.min(
            Instant::now()
                + std::time::Duration::from_millis(
                    crate::channel_scan::expected_ms(duration) + 5000,
                ),
        );
        tokio::time::timeout_at(expires, async {
            loop {
                tokio::select! {
                    frame = frames.recv() => {
                        let frame = frame.context("Ember callback stream lagged")?;
                        match frame.id {
                            ENERGY_RESULT => {
                                ensure!(frame.data.len() == 2, "invalid Ember energy result");
                                let channel = frame.data[0];
                                if (11..=26).contains(&channel) {
                                    readings.push((channel, Reading::Rssi(frame.data[1] as i8)));
                                    missing &= !(1 << channel);
                                }
                            }
                            SCAN_COMPLETE => {
                                let mut data = frame.data.get(1..).context("invalid Ember scan completion")?;
                                let status = link.status(&mut data)?;
                                ensure!(status == 0, "Ember energy scan ended with status {status:#x}");
                                return Ok(());
                            }
                            _ => {}
                        }
                    }
                    _ = health.changed() => if !*health.borrow() { bail!("EZSP link closed during the scan") },
                }
            }
        })
        .await
        .context("Ember energy scan deadline elapsed")??;
        if missing == 0 {
            break;
        }
    }
    ensure!(!readings.is_empty(), "Ember reported no energy readings");
    Ok(readings)
}

/// Exclusive connection with networking left uninitialized, so a stored network is not
/// started and no frame counters are used.
pub async fn stopped(
    config: &crate::config::NetworkConfig,
    duration: u8,
    deadline: Instant,
) -> Result<Vec<(u8, Reading)>> {
    tokio::time::timeout_at(deadline, async {
        let link = Link::open(crate::transport::connect(config).await?).await?;
        let result = energy(&link, duration, deadline).await;
        let _ = link.close_wait(deadline).await;
        result
    })
    .await
    .context("Ember energy scan deadline elapsed")?
}
