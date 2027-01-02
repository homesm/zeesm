//! XBee creation is a separate exclusive management session, never implicit attach.
//! Parameters follow the pinned zigpy-xbee formation sequence and are queued, so nothing
//! changes on the radio until the final immediate write applies and stores them together.
//! XBee firmware exposes `NK` as write-only: the key is confirmed by the write status only.
use super::{aps::deadline, xbee_link::Link};
use crate::{config::NetworkConfig, coordinator_backup::Hex, formation::Plan};
use anyhow::{Result, ensure};
use tokio::time::Instant;
/// ZigBee Alliance 09 well-known trust-center link key used by Zigbee 3.0 joining.
const TC_LINK_KEY: &[u8; 16] = b"ZigBeeAlliance09";
pub struct Session {
    link: Link,
    pub ieee: Hex<8>,
    pub firmware: String,
    pub blank: bool,
    expires: Instant,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.link.close();
    }
}
impl Session {
    pub async fn open(config: &NetworkConfig, expires: Instant) -> Result<Self> {
        ensure!(config.backend == "xbee", "unsupported creation backend");
        let mode = config
            .xbee
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing XBee API mode"))?
            .api_mode;
        tokio::time::timeout_at(expires, async {
            let link = Link::open_management(crate::transport::connect(config).await?, mode == 2);
            let mut s = Self {
                link,
                ieee: Hex([0; 8]),
                firmware: String::new(),
                blank: false,
                expires,
            };
            ensure!(
                s.value(*b"AP", 1).await? == [mode],
                "XBee API mode differs from configuration"
            );
            let version = s.value(*b"VR", 2).await?;
            s.firmware = format!("xbee/0x{:02x}{:02x}", version[0], version[1]);
            let mut ieee = s.value(*b"SH", 4).await?;
            ieee.extend(s.value(*b"SL", 4).await?);
            s.ieee = Hex(ieee.try_into().unwrap());
            ensure!(s.ieee.valid_identity(), "invalid coordinator IEEE");
            // The initial PAN ID must be selectable; otherwise the plan's PAN cannot be kept.
            s.value(*b"II", 2).await?;
            s.blank = s.classify().await?;
            Ok(s)
        })
        .await?
    }
    fn deadline(&self) -> Instant {
        self.expires.min(deadline())
    }
    async fn value(&self, command: [u8; 2], length: usize) -> Result<Vec<u8>> {
        let v = self.link.at(command, &[], self.deadline()).await?;
        ensure!(
            v.len() == length,
            "invalid XBee {} response length",
            String::from_utf8_lossy(&command)
        );
        Ok(v)
    }
    /// Association indication 0xFF means the radio is still initializing or scanning.
    async fn settled(&self) -> Result<u8> {
        loop {
            ensure!(Instant::now() < self.expires, "creation deadline elapsed");
            let state = self.value(*b"AI", 1).await?[0];
            if state != 0xff {
                return Ok(state);
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    /// The network this radio runs as coordinator, read as attach reads it: associated, at
    /// network address 0.
    pub async fn held(&self) -> Result<Option<crate::formation::Held>> {
        if self.blank || self.settled().await? != 0 || self.value(*b"MY", 2).await? != [0, 0] {
            return Ok(None);
        }
        let channel = self.value(*b"CH", 1).await?[0];
        let extended = u64::from_be_bytes(self.value(*b"OP", 8).await?.try_into().unwrap());
        let pan = u16::from_be_bytes(self.value(*b"OI", 2).await?.try_into().unwrap());
        Ok(crate::formation::held(
            u64::from_be_bytes(self.ieee.0),
            extended,
            pan,
            channel,
        ))
    }
    /// Only a router-role radio that is not in any network is blank. A coordinator role keeps
    /// its stored network even while it is not currently operating.
    async fn classify(&self) -> Result<bool> {
        Ok(self.settled().await? != 0 && self.value(*b"CE", 1).await? == [0])
    }
    /// Erases the network the radio holds, after the user confirmed it. The radio becomes a
    /// router restricted to an unused random extended PAN, then leaves its network (`NR 0`),
    /// so it cannot join a neighbouring network that happens to permit joining.
    pub async fn erase(&mut self) -> Result<()> {
        tokio::time::timeout_at(self.expires, async {
            let unused = rand::random_range(1..u64::MAX).to_be_bytes();
            for (command, value) in [(*b"ID", unused.to_vec()), (*b"CE", vec![0])] {
                self.link.queued(command, &value, self.deadline()).await?;
            }
            self.link.at(*b"WR", &[], self.deadline()).await?;
            self.link.at(*b"NR", &[0], self.deadline()).await?;
            ensure!(
                self.classify().await?,
                "XBee coordinator still holds a network after erasing"
            );
            self.blank = true;
            Ok(())
        })
        .await
        .map_err(|_| anyhow::anyhow!("XBee erase deadline elapsed"))?
    }
    pub async fn create_or_verify<F, Fut>(&self, plan: &Plan, check: F) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        plan.validate()?;
        check().await?;
        if self.blank {
            ensure!(
                self.settled().await? != 0 && self.value(*b"CE", 1).await? == [0],
                "coordinator is no longer blank"
            );
            for (command, value) in [
                (*b"ID", plan.extended_pan_id.0.to_vec()),
                (*b"II", plan.pan_id.to_be_bytes().to_vec()),
                (*b"ZS", vec![2]),
                (*b"SC", (1u16 << (plan.channel - 11)).to_be_bytes().to_vec()),
                (*b"EE", vec![1]),
                (*b"EO", vec![2]),
                (*b"KY", TC_LINK_KEY.to_vec()),
                (*b"NJ", vec![0]),
                (*b"CE", vec![1]),
            ] {
                check().await?;
                self.link.queued(command, &value, self.deadline()).await?;
            }
            check().await?;
            self.link
                .queued(*b"NK", plan.network_key.bytes(), self.deadline())
                .await?;
            check().await?;
            // The immediate write applies the queue and stores it; the coordinator then forms.
            self.link.at(*b"WR", &[], self.deadline()).await?;
        }
        ensure!(self.settled().await? == 0, "coordinator did not form");
        check().await?;
        ensure!(
            self.value(*b"CE", 1).await? == [1]
                && self.value(*b"MY", 2).await? == [0, 0]
                && self.value(*b"OP", 8).await? == plan.extended_pan_id.0
                && self.value(*b"OI", 2).await? == plan.pan_id.to_be_bytes()
                && self.value(*b"CH", 1).await? == [plan.channel]
                && self.value(*b"ZS", 1).await? == [2]
                && self.value(*b"EE", 1).await? == [1]
                && self.value(*b"EO", 1).await?[0] & 2 == 2
                && self.value(*b"NJ", 1).await? == [0],
            "formed network identity differs from plan"
        );
        let mut ieee = self.value(*b"SH", 4).await?;
        ieee.extend(self.value(*b"SL", 4).await?);
        ensure!(ieee == self.ieee.0, "coordinator identity changed");
        Ok(())
    }
}

/// Each XBee request must finish within five seconds, so `ED` runs at most about 2.2 s.
pub const MAX_SCAN_DURATION: u8 = 3;
/// `ED` energy detect: one byte per channel 11–26, the magnitude of the strongest signal in
/// -dBm. Firmware without the command refuses it with an AT status.
pub async fn energy(
    link: &Link,
    duration: u8,
    deadline: Instant,
) -> Result<Vec<(u8, crate::channel_scan::Reading)>> {
    let values = link
        .at(*b"ED", &[duration.min(MAX_SCAN_DURATION)], deadline)
        .await?;
    ensure!(
        !values.is_empty() && values.len() <= 16,
        "invalid XBee energy detect response"
    );
    Ok((11u8..)
        .zip(values)
        .map(|(c, v)| {
            (
                c,
                crate::channel_scan::Reading::Rssi(-(i16::from(v).min(128)) as i8),
            )
        })
        .collect())
}
/// Energy detect on an exclusive management connection while the network is stopped.
pub async fn energy_scan(
    config: &NetworkConfig,
    duration: u8,
    deadline: Instant,
) -> Result<Vec<(u8, crate::channel_scan::Reading)>> {
    let mode = config
        .xbee
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing XBee API mode"))?
        .api_mode;
    tokio::time::timeout_at(deadline, async {
        let link = Link::open_management(crate::transport::connect(config).await?, mode == 2);
        let result = energy(&link, duration, deadline).await;
        link.close();
        result
    })
    .await?
}
