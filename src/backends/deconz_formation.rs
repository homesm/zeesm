//! deCONZ creation is a separate exclusive management session, never implicit attach.
//! Parameter writes follow the pinned zigpy-deconz formation sequence; the PAN ID is the
//! final write, so an interrupted attempt stays positively blank until it is complete.
use super::{deconz_link::Link, deconz_session::deadline, deconz_wire::Frame};
use crate::{config::NetworkConfig, coordinator_backup::Hex, formation::Plan};
use anyhow::{Result, ensure};
use tokio::time::Instant;
pub(super) const OFFLINE: u8 = 0;
pub(super) const CONNECTED: u8 = 2;
/// ZigBee Alliance 09 well-known trust-center link key used by Zigbee 3.0 joining.
pub(super) const TC_LINK_KEY: &[u8; 16] = b"ZigBeeAlliance09";
/// Home Automation endpoint 1 required by attach: index 0, profile 0x0104, device 0x0005.
pub(super) const ENDPOINT: [u8; 9] = [0, 1, 4, 1, 5, 0, 0, 0, 0];
/// The serial protocol's status for a parameter the firmware does not support.
const UNSUPPORTED: u8 = 4;
pub struct Session {
    link: Link,
    pub ieee: Hex<8>,
    pub firmware: String,
    pub blank: bool,
    /// ConBee III firmware selects its own security mode and rejects writing it.
    fixed_security_mode: bool,
    expires: Instant,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.link.close();
    }
}
impl Session {
    pub async fn open(config: &NetworkConfig, expires: Instant) -> Result<Self> {
        ensure!(config.backend == "deconz", "unsupported creation backend");
        tokio::time::timeout_at(expires, async {
            let link = Link::open(crate::transport::connect(config).await?);
            let mut s = Self {
                link,
                ieee: Hex([0; 8]),
                firmware: String::new(),
                blank: false,
                fixed_security_mode: false,
                expires,
            };
            let version = u16::from_le_bytes(s.value(0x22, 2).await?.try_into().unwrap());
            ensure!(
                version >= 0x010b,
                "deCONZ protocol 0x010b or newer is required"
            );
            let firmware = s.command(0x0d, vec![0; 4]).await?;
            ensure!(firmware.len() == 4, "invalid deCONZ firmware response");
            let firmware = u32::from_le_bytes(firmware.try_into().unwrap());
            s.firmware = format!("deconz/0x{firmware:08x}/0x{version:04x}");
            s.fixed_security_mode = (firmware >> 8) & 0xff == 0x09;
            let mut ieee = s.value(0x01, 8).await?;
            ieee.reverse();
            s.ieee = Hex(ieee.try_into().unwrap());
            ensure!(s.ieee.valid_identity(), "invalid coordinator IEEE");
            s.blank = s.classify().await?;
            // The key read must be recognized before writes are authorized; its value is unused.
            let key = age::secrecy::zeroize::Zeroizing::new(
                s.link.parameter(0x18, &[0], s.deadline()).await?,
            );
            ensure!(
                key.len() == 17 && key[0] == 0,
                "deCONZ independent security readback is unavailable"
            );
            Ok(s)
        })
        .await?
    }
    fn deadline(&self) -> Instant {
        self.expires.min(deadline())
    }
    /// ConBee III firmware chooses its own security mode; reading it says nothing.
    pub(super) fn fixed_security_mode(&self) -> bool {
        self.fixed_security_mode
    }
    /// A parameter read with an argument (an index or an address).
    pub(super) async fn indexed(&self, id: u8, argument: &[u8]) -> Result<Vec<u8>> {
        self.link.parameter(id, argument, self.deadline()).await
    }
    /// A parameter read that older firmware may not support: `None` when the firmware answers
    /// that it does not.
    pub(super) async fn optional(&self, id: u8) -> Result<Option<Vec<u8>>> {
        let reply = self
            .link
            .request(Frame::request(0x0a, &[id]), self.deadline())
            .await?;
        if reply.status == UNSUPPORTED {
            return Ok(None);
        }
        ensure!(reply.status == 0, "deCONZ parameter rejected");
        let data = reply.data()?;
        ensure!(data.first() == Some(&id), "deCONZ parameter mismatch");
        Ok(Some(data[1..].to_vec()))
    }
    /// Changes the network state and waits until the firmware reports it settled there.
    pub(super) async fn change_state(&self, target: u8) -> Result<()> {
        if self.settled().await? == target {
            return Ok(());
        }
        self.command(0x08, vec![target]).await?;
        while self.state().await? != target {
            ensure!(
                Instant::now() < self.expires,
                "coordinator did not change its network state"
            );
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        Ok(())
    }
    pub(super) async fn value(&self, id: u8, length: usize) -> Result<Vec<u8>> {
        let v = self.link.parameter(id, &[], self.deadline()).await?;
        ensure!(
            v.len() == length,
            "invalid deCONZ parameter response length"
        );
        Ok(v)
    }
    pub(super) async fn set(&self, id: u8, value: &[u8]) -> Result<()> {
        self.link.set_parameter(id, value, self.deadline()).await
    }
    async fn command(&self, command: u8, payload: Vec<u8>) -> Result<Vec<u8>> {
        let reply = self
            .link
            .request(
                Frame {
                    command,
                    sequence: 0,
                    status: 0,
                    payload,
                },
                self.deadline(),
            )
            .await?;
        ensure!(reply.status == 0, "deCONZ command rejected");
        Ok(reply.payload)
    }
    async fn state(&self) -> Result<u8> {
        let flags = self.command(7, vec![0; 3]).await?;
        Ok(flags.first().copied().unwrap_or(0xff) & 3)
    }
    /// Joining and leaving are transitions; classify only a settled offline/connected state.
    pub(super) async fn settled(&self) -> Result<u8> {
        loop {
            ensure!(Instant::now() < self.expires, "creation deadline elapsed");
            let state = self.state().await?;
            if matches!(state, OFFLINE | CONNECTED) {
                return Ok(state);
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    async fn matches(&self, plan: &Plan) -> Result<bool> {
        let mut ext = plan.extended_pan_id.0;
        ext.reverse();
        Ok(self.value(0x05, 2).await? == plan.pan_id.to_le_bytes()
            && self.value(0x0b, 8).await? == ext
            && self.value(0x0a, 4).await? == (1u32 << plan.channel).to_le_bytes())
    }
    /// The network this radio holds as the designated coordinator at network address 0, read
    /// as attach reads it. A stopped capture leaves that network offline with its parameters
    /// kept, as attach finds it before connecting it again; offline firmware may stop
    /// reporting the current channel, and then the one-channel mask zeesm writes names it.
    pub async fn held(&self) -> Result<Option<crate::formation::Held>> {
        if self.blank || self.value(0x09, 1).await? != [1] || self.value(0x07, 2).await? != [0, 0] {
            return Ok(None);
        }
        let connected = self.settled().await? == CONNECTED;
        let extended = u64::from_le_bytes(self.value(0x08, 8).await?.try_into().unwrap());
        let pan = u16::from_le_bytes(self.value(0x05, 2).await?.try_into().unwrap());
        let mut channel = self.value(0x1c, 1).await?[0];
        if !connected && !(11..=26).contains(&channel) {
            let mask = u32::from_le_bytes(self.value(0x0a, 4).await?.try_into().unwrap());
            if mask.count_ones() == 1 {
                channel = mask.trailing_zeros() as u8;
            }
        }
        Ok(crate::formation::held(
            u64::from_be_bytes(self.ieee.0),
            extended,
            pan,
            channel,
        ))
    }
    /// Only an offline radio whose stored identity cannot describe a formed network is blank;
    /// a connected or otherwise configured radio is never overwritten without confirmation.
    async fn classify(&self) -> Result<bool> {
        let state = self.settled().await?;
        let pan = self.value(0x05, 2).await?;
        let address = self.value(0x07, 2).await?;
        let extended = self.value(0x0b, 8).await?;
        Ok(state == OFFLINE && (pan == [0xff; 2] || address == [0xff; 2] || extended == [0xff; 8]))
    }
    /// Erases the network the radio holds, after the user confirmed it: leave the network and
    /// write the reset identity zigpy-deconz uses. Succeeds only when the radio is then blank.
    pub async fn erase(&mut self) -> Result<()> {
        tokio::time::timeout_at(self.expires, async {
            self.change_state(OFFLINE).await?;
            let mut key = age::secrecy::zeroize::Zeroizing::new(vec![0]);
            key.extend([0xff; 16]);
            for (id, data) in [
                (0x05, vec![0xff; 2]),
                (0x0b, vec![0xff; 8]),
                (0x07, vec![0xff; 2]),
                (0x0a, vec![0; 4]),
                (0x18, key.to_vec()),
            ] {
                self.set(id, &data).await?;
            }
            ensure!(
                self.classify().await?,
                "deCONZ coordinator still holds a network after erasing"
            );
            self.blank = true;
            Ok(())
        })
        .await
        .map_err(|_| anyhow::anyhow!("deCONZ erase deadline elapsed"))?
    }
    pub async fn create_or_verify<F, Fut>(&self, plan: &Plan, check: F) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        plan.validate()?;
        check().await?;
        let mut ieee = self.ieee.0;
        ieee.reverse();
        let mut ext = plan.extended_pan_id.0;
        ext.reverse();
        if self.blank {
            ensure!(
                self.settled().await? == OFFLINE,
                "coordinator is no longer blank"
            );
            let mut link_key = ieee.to_vec();
            link_key.extend(TC_LINK_KEY);
            let mut writes = vec![
                (0x09, vec![1]),
                (0x07, vec![0, 0]),
                (0x0a, (1u32 << plan.channel).to_le_bytes().to_vec()),
                (0x15, vec![1]),
                (0x0b, ext.to_vec()),
                (0x24, vec![0]),
                (0x0e, ieee.to_vec()),
                (0x19, link_key),
            ];
            if !self.fixed_security_mode {
                writes.push((0x10, vec![3]));
            }
            for (id, data) in writes {
                check().await?;
                self.set(id, &data).await?;
            }
            check().await?;
            let mut key = age::secrecy::zeroize::Zeroizing::new(vec![0]);
            key.extend(plan.network_key.bytes());
            self.set(0x18, &key).await?;
            check().await?;
            if self
                .link
                .parameter(0x13, &[0], self.deadline())
                .await
                .ok()
                .is_none_or(|e| e.len() < 4 || e[..4] != ENDPOINT[..4])
            {
                self.set(0x13, &ENDPOINT).await?;
            }
            check().await?;
            ensure!(
                self.settled().await? == OFFLINE,
                "coordinator became occupied before formation"
            );
            self.set(0x05, &plan.pan_id.to_le_bytes()).await?;
        }
        // A resumed attempt whose identity writes completed only needs to join its network.
        if self.settled().await? == OFFLINE {
            ensure!(
                self.matches(plan).await?,
                "offline coordinator differs from plan"
            );
            check().await?;
            self.command(0x08, vec![CONNECTED]).await?;
            while self.state().await? != CONNECTED {
                ensure!(Instant::now() < self.expires, "coordinator did not form");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
        check().await?;
        let endpoint = self.link.parameter(0x13, &[0], self.deadline()).await?;
        ensure!(
            self.state().await? == CONNECTED
                && self.value(0x01, 8).await? == ieee
                && self.value(0x09, 1).await? == [1]
                && self.value(0x07, 2).await? == [0, 0]
                && self.value(0x05, 2).await? == plan.pan_id.to_le_bytes()
                && self.value(0x0b, 8).await? == ext
                && self.value(0x08, 8).await? == ext
                && self.value(0x1c, 1).await? == [plan.channel]
                && self.value(0x0e, 8).await? == ieee
                && endpoint.len() >= 4
                && endpoint[..4] == ENDPOINT[..4]
                && (self.fixed_security_mode || self.value(0x10, 1).await? == [3]),
            "formed network identity differs from plan"
        );
        let key = age::secrecy::zeroize::Zeroizing::new(
            self.link.parameter(0x18, &[0], self.deadline()).await?,
        );
        use subtle::ConstantTimeEq;
        ensure!(
            key.len() == 17 && key[0] == 0 && bool::from(key[1..].ct_eq(plan.network_key.bytes())),
            "formed network security differs from plan"
        );
        self.set(0x21, &[0]).await?;
        Ok(())
    }
}
