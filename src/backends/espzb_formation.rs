//! ESPZB creation is a separate exclusive management session, never implicit attach.
use super::{aps::deadline, espzb_link::Link};
use crate::{config::NetworkConfig, coordinator_backup::Hex, formation::Plan};
use anyhow::{Result, ensure};
use tokio::time::Instant;
pub struct Session {
    link: Link,
    pub ieee: Hex<8>,
    pub firmware: String,
    pub blank: bool,
    /// The stack had not been started (after a reboot) until this session started it.
    pub(super) started_here: bool,
    expires: Instant,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.link.close();
    }
}
impl Session {
    /// A session that may write a network: the NCP sets key sequences and reads its key back.
    pub async fn open(config: &NetworkConfig, expires: Instant) -> Result<Self> {
        Self::connect(config, expires, true).await
    }
    /// `writable` requires what creation and restore write with (key-sequence control and an
    /// independent key readback); a read-only session classifies any 1.x NCP.
    pub(super) async fn connect(
        config: &NetworkConfig,
        expires: Instant,
        writable: bool,
    ) -> Result<Self> {
        ensure!(config.backend == "espzb", "unsupported creation backend");
        tokio::time::timeout_at(expires, async {
            let link = Link::open(crate::transport::connect(config).await?).await?;
            ensure!(
                !writable || link.info.capabilities & (1 << 7) != 0,
                "ESPZB key-sequence control is unavailable"
            );
            let firmware = format!(
                "espzb/{}.{}/{}.{}.{}",
                link.info.major,
                link.info.minor,
                link.info.firmware[0],
                link.info.firmware[1],
                link.info.firmware[2]
            );
            let mut s = Self {
                link,
                ieee: Hex([0; 8]),
                firmware,
                blank: false,
                started_here: false,
                expires,
            };
            s.get(0, vec![]).await?;
            let state = s.get(2, vec![]).await?;
            s.started_here = state.first() == Some(&16);
            if s.started_here {
                s.get(
                    0x100,
                    vec![1, 4, 1, 5, 0, 0, 0, 5, 0, 0, 4, 0, 5, 0, 6, 0, 2, 4],
                )
                .await?;
            }
            s.get(1, vec![0]).await?;
            let state = s.settled().await?;
            ensure!(
                state.len() == 2
                    && ((state[0] == 0 && state[1] == 1) || (state[0] == 2 && state[1] == 0)),
                "coordinator state is not safely classified"
            );
            s.blank = state[0] == 0;
            let mut ieee = s.get(0x1f, vec![]).await?;
            ieee.reverse();
            s.ieee = Hex(ieee
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid coordinator identity"))?);
            ensure!(s.ieee.valid_identity(), "invalid coordinator IEEE");
            if writable {
                // A factory-new radio has no active key yet. NOT_FOUND proves the
                // command is recognized; an unsupported/error response cannot authorize writes.
                let key = s
                    .link
                    .request(0xe20, vec![], s.expires.min(deadline()))
                    .await?;
                ensure!(
                    (s.blank && key.data.as_slice() == [7])
                        || (key.data.len() == 22 && key.data.first() == Some(&0)),
                    "ESPZB independent security readback is unavailable"
                );
            }
            Ok(s)
        })
        .await?
    }
    /// The NCP's capability bits (EXT_GET_INFO).
    pub(super) fn capabilities(&self) -> u32 {
        self.link.info.capabilities
    }
    /// One request that must succeed; the reply without its status byte.
    pub(super) async fn get(&self, id: u16, data: Vec<u8>) -> Result<Vec<u8>> {
        self.link
            .successful(id, data, self.expires.min(deadline()))
            .await
    }
    /// The network this radio runs as coordinator, read as attach reads it; an occupied radio
    /// is connected (its state was classified at open).
    pub async fn held(&self) -> Result<Option<crate::formation::Held>> {
        if self.blank
            || self.get(0x1b, vec![]).await? != [0]
            || self.get(0x1d, vec![]).await? != [0, 0]
        {
            return Ok(None);
        }
        let extended = u64::from_le_bytes(
            self.get(0xd, vec![])
                .await?
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid ESPZB extended PAN"))?,
        );
        let pan = u16::from_le_bytes(
            self.get(0xb, vec![])
                .await?
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid ESPZB PAN"))?,
        );
        let channel = *self
            .get(0x13, vec![])
            .await?
            .first()
            .ok_or_else(|| anyhow::anyhow!("missing ESPZB channel"))?;
        Ok(crate::formation::held(
            u64::from_be_bytes(self.ieee.0),
            extended,
            pan,
            channel,
        ))
    }
    pub(super) async fn settled(&self) -> Result<Vec<u8>> {
        loop {
            ensure!(Instant::now() < self.expires, "creation deadline elapsed");
            let state = self.get(2, vec![]).await?;
            if matches!(state.first(), Some(0 | 2)) {
                return Ok(state);
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
    /// Erases another network after the user confirmed it. NETWORK_LEAVE resets the stack to
    /// factory-new, keeping only the outgoing frame counter; the radio must then report itself
    /// offline and factory-new, and its long address is read again.
    pub async fn erase(&mut self) -> Result<()> {
        tokio::time::timeout_at(self.expires, async {
            self.get(7, vec![]).await?;
            // The leave completes asynchronously: connected or leaving states are transitional.
            loop {
                let state = self.get(2, vec![]).await?;
                if state == [0, 1] {
                    break;
                }
                ensure!(
                    state.first() != Some(&0),
                    "coordinator is offline but not factory-new after erasing"
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            // The configured key may stay in RAM until the next PRIMARY_KEY_SET; formation
            // replaces it and readback verifies the planned key.
            let mut ieee = self.get(0x1f, vec![]).await?;
            ieee.reverse();
            self.ieee = Hex(ieee
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid coordinator identity"))?);
            ensure!(self.ieee.valid_identity(), "invalid coordinator IEEE");
            self.blank = true;
            Ok(())
        })
        .await?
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
                self.get(2, vec![]).await? == [0, 1],
                "coordinator is no longer blank"
            );
            let mut ext = plan.extended_pan_id.0;
            ext.reverse();
            let mut ieee = self.ieee.0;
            ieee.reverse();
            for (id, data) in [
                (0xc, plan.pan_id.to_le_bytes().to_vec()),
                (0xe, ext.to_vec()),
                (0x10, (1u32 << plan.channel).to_le_bytes().to_vec()),
                (0x12, vec![0; 4]),
                (0x26, ieee.to_vec()),
                (0xe21, vec![0]),
                (0xe13, vec![0, 1, 0]),
            ] {
                check().await?;
                self.get(id, data).await?;
            }
            check().await?;
            self.get(0x18, plan.network_key.bytes().to_vec()).await?;
            check().await?;
            ensure!(
                self.get(2, vec![]).await? == [0, 1],
                "coordinator became occupied before formation"
            );
            self.get(4, vec![0, 32, 0, 0, 0, 0, 0]).await?;
        }
        ensure!(self.settled().await? == [2, 0], "coordinator did not form");
        check().await?;
        let mut expected_ieee = self.ieee.0;
        expected_ieee.reverse();
        let mut ext = plan.extended_pan_id.0;
        ext.reverse();
        ensure!(
            self.get(0x1f, vec![]).await? == expected_ieee
                && self.get(0x1b, vec![]).await? == [0]
                && self.get(0x1d, vec![]).await? == [0, 0]
                && self.get(0xb, vec![]).await? == plan.pan_id.to_le_bytes()
                && self.get(0xd, vec![]).await? == ext
                && self.get(0x13, vec![]).await? == [plan.channel]
                && self.get(0x25, vec![]).await? == expected_ieee,
            "formed network identity differs from plan"
        );
        let key = age::secrecy::zeroize::Zeroizing::new(self.get(0xe20, vec![]).await?);
        use subtle::ConstantTimeEq;
        ensure!(
            key.len() == 21
                && bool::from(key[..16].ct_eq(plan.network_key.bytes()))
                && key[16] == 0,
            "formed network security differs from plan"
        );
        self.get(5, vec![0]).await?;
        Ok(())
    }
}
