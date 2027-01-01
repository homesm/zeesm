//! zhs energy scan with the network stopped: an exclusive connection to the radio
//! co-processor that measures each channel and leaves the radio reset. Nothing on the host's
//! network state is read or written, so no frame counter is used.
use super::zhs::{Setup, connect};
use crate::channel_scan::Reading;
use anyhow::{Context, Result, bail};
use tokio::time::{Duration, Instant};
use zigbee_host_stack::{rcp, spinel};

/// How long the radio may take beyond the scan period to report a channel.
const MARGIN: Duration = Duration::from_secs(2);

pub async fn stopped(
    config: &crate::config::NetworkConfig,
    duration: u8,
    deadline: Instant,
) -> Result<Vec<(u8, Reading)>> {
    tokio::time::timeout_at(deadline, async {
        let (mut reader, mut writer) = connect(config).await?;
        let mut driver = rcp::Driver::default();
        let mut setup = Setup {
            reader: &mut reader,
            writer: &mut writer,
            driver: &mut driver,
            buffer: [0; 512],
            events: vec![],
        };
        setup.reset().await?;
        setup.identify().await?;
        // OpenThread radio co-processors scan only with the radio enabled.
        setup.set(spinel::PROP_PHY_ENABLED, &[1]).await?;
        let period = super::zhs_session::scan_period(duration);
        let mut readings = Vec::with_capacity(16);
        for channel in 11..=26 {
            let rssi = measure(&mut setup, channel, period).await?;
            readings.push((channel, Reading::Rssi(rssi)));
        }
        // Leave the radio as a reset leaves it: receiver off.
        setup.reset().await?;
        Ok(readings)
    })
    .await
    .context("energy scan deadline elapsed")?
}

/// One channel: the scan mask, the period and the energy state, then the radio's result.
async fn measure(setup: &mut Setup<'_>, channel: u8, period: u16) -> Result<i8> {
    setup.set(spinel::PROP_MAC_SCAN_MASK, &[channel]).await?;
    setup
        .set(spinel::PROP_MAC_SCAN_PERIOD, &period.to_le_bytes())
        .await?;
    setup
        .set(spinel::PROP_MAC_SCAN_STATE, &[spinel::SCAN_STATE_ENERGY])
        .await?;
    let until = Instant::now() + Duration::from_millis(u64::from(period)) + MARGIN;
    loop {
        // The result can arrive with the answer to the state request.
        let mut result = None;
        for event in setup.events.drain(..) {
            if let rcp::Event::Property {
                tid: 0,
                property: spinel::PROP_MAC_ENERGY_SCAN_RESULT,
                value,
            } = event
                && let Some((scanned, rssi)) = spinel::energy_scan_result(&value)
                && scanned == channel
            {
                result = Some(rssi);
            }
        }
        if let Some(rssi) = result {
            return Ok(rssi);
        }
        if !setup.receive_until(until).await? {
            bail!("the radio co-processor reported no energy for channel {channel}");
        }
    }
}
