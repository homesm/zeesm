//! zhs network creation: the host owns the network state, so forming a network writes the
//! durable state after the RCP identity is verified. Existing state is never replaced.
use super::zhs_state;
use crate::{config::NetworkConfig, coordinator_backup::Hex, formation::Plan};
use anyhow::{Context, Result, ensure};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::Instant,
};
use zigbee_host_stack::{Network, State, rcp, security, spinel};

pub struct Session {
    pub ieee: Hex<8>,
    pub firmware: String,
    pub blank: bool,
    network: uuid::Uuid,
    expires: Instant,
}
impl Session {
    pub async fn open(config: &NetworkConfig, expires: Instant) -> Result<Self> {
        ensure!(config.backend == "zhs", "unsupported creation backend");
        tokio::time::timeout_at(expires, async {
            let stream = crate::transport::connect(config).await?;
            let (mut reader, mut writer) = tokio::io::split(stream);
            let mut driver = rcp::Driver::default();
            let mut buffer = [0u8; 512];
            let mut events = vec![];
            let mut get = async |property: u32| -> Result<Vec<u8>> {
                let (tid, bytes) = driver.get(property);
                writer.write_all(&bytes).await?;
                loop {
                    for event in events.drain(..) {
                        if let rcp::Event::Property { tid: t, value, .. } = event
                            && t == tid
                        {
                            return Ok(value);
                        }
                    }
                    let read = reader.read(&mut buffer).await?;
                    ensure!(read > 0, "radio co-processor closed the connection");
                    driver.receive(&buffer[..read], &mut events);
                }
            };
            let version = get(spinel::PROP_PROTOCOL_VERSION).await?;
            ensure!(
                spinel::get_uint(&version).is_some_and(|(major, _)| major == 4),
                "unsupported Spinel protocol version"
            );
            let firmware = get(spinel::PROP_NCP_VERSION).await?;
            let firmware: String =
                String::from_utf8_lossy(firmware.split(|b| *b == 0).next().unwrap_or_default())
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(64)
                    .collect();
            let address = get(spinel::PROP_HWADDR).await?;
            let ieee = Hex(address
                .get(..8)
                .context("invalid RCP address")?
                .try_into()?);
            ensure!(ieee.valid_identity(), "invalid RCP address");
            let path = zhs_state::path(config.id)?;
            let blank = tokio::task::spawn_blocking(move || zhs_state::read(&path, usize::MAX))
                .await??
                .is_none();
            Ok(Self {
                ieee,
                firmware: format!(
                    "zhs/{}",
                    if firmware.is_empty() {
                        "rcp"
                    } else {
                        &firmware
                    }
                ),
                blank,
                network: config.id,
                expires,
            })
        })
        .await?
    }
    /// The network the host holds for this network record, read from its state file.
    pub async fn held(&self) -> Result<Option<crate::formation::Held>> {
        let path = zhs_state::path(self.network)?;
        let record =
            tokio::task::spawn_blocking(move || zhs_state::read(&path, usize::MAX)).await??;
        Ok(record.and_then(|r| {
            let n = &r.state.network;
            crate::formation::held(n.ieee, n.extended_pan_id, n.pan_id, n.channel)
        }))
    }
    /// Erases the host-held network state after the user confirmed it; the radio co-processor
    /// keeps no network of its own. Succeeds only when the state is absent afterwards.
    pub async fn erase(&mut self) -> Result<()> {
        ensure!(Instant::now() < self.expires, "creation deadline elapsed");
        let path = zhs_state::path(self.network)?;
        let blank = tokio::task::spawn_blocking(move || -> Result<bool> {
            zhs_state::remove(&path)?;
            Ok(zhs_state::read(&path, usize::MAX)?.is_none())
        })
        .await??;
        ensure!(blank, "network state remains after erasing");
        self.blank = true;
        Ok(())
    }
    /// Write the plan as the network's initial state, or verify an existing state matches it.
    pub async fn create_or_verify<F, Fut>(&self, plan: &Plan, check: F) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        plan.validate()?;
        ensure!(Instant::now() < self.expires, "creation deadline elapsed");
        check().await?;
        let path = zhs_state::path(self.network)?;
        let network = Network {
            ieee: u64::from_be_bytes(self.ieee.0),
            channel: plan.channel,
            pan_id: plan.pan_id,
            extended_pan_id: u64::from_be_bytes(plan.extended_pan_id.0),
            network_key: *plan.network_key.bytes(),
            key_sequence: 0,
            tc_link_key: security::DEFAULT_TC_LINK_KEY,
            update_id: 0,
        };
        let expected = network.clone();
        let blank = self.blank;
        tokio::task::spawn_blocking(move || -> Result<()> {
            if zhs_state::read(&path, usize::MAX)?.is_none() {
                ensure!(blank, "network state appeared during creation");
                zhs_state::write(
                    &path,
                    &zhs_state::Record {
                        state: State {
                            network,
                            counter_reserved: 0,
                            aps_next: 0,
                            devices: vec![],
                            unaddressed: vec![],
                            incoming: Default::default(),
                            aps_incoming: Default::default(),
                            channel_change: None,
                            pan_change: None,
                            key_update: None,
                            previous_key: None,
                            running: false,
                        },
                        radio: None,
                    },
                )?;
            }
            let stored = zhs_state::read(&path, usize::MAX)?
                .context("network state was not written")?
                .state;
            use subtle::ConstantTimeEq;
            ensure!(
                stored.network.ieee == expected.ieee
                    && stored.network.channel == expected.channel
                    && stored.network.pan_id == expected.pan_id
                    && stored.network.extended_pan_id == expected.extended_pan_id
                    && bool::from(stored.network.network_key.ct_eq(&expected.network_key)),
                "stored network differs from the creation plan"
            );
            Ok(())
        })
        .await??;
        check().await?;
        Ok(())
    }
}
