//! ZNP (Z-Stack 3) creation is a separate exclusive management session, never implicit attach.
//! The radio is classified without starting it: Z-Stack's configured and on-a-network markers
//! must be absent and the device must not be running as a coordinator before anything is
//! written. Formation writes the planned identity and key into NV memory and runs BDB network
//! formation; identity and key are then verified through independent reads.
//!
//! NV item identifiers and the formation sequence are protocol facts of Z-Stack as documented
//! by zigpy-znp (GPL-3.0, commit 34098a5, zigpy_znp/api.py `write_network_info`,
//! `start_network`) and Texas Instruments' Z-Stack MT documentation; the implementation here
//! is original.
use super::{
    znp_link::{Link, Restart},
    znp_session::deadline,
    znp_wire::{self as wire, Frame, SYS, ZDO},
};
use crate::{config::NetworkConfig, coordinator_backup::Hex, formation::Plan};
use anyhow::{Context, Result, bail, ensure};
use tokio::time::{Duration, Instant};

const APP_CNF: u8 = 0x0f;
pub(super) const NV_STARTUP_OPTION: u16 = 0x0003;
pub(super) const NV_EXTENDED_PAN_ID: u16 = 0x002d;
const NV_ACTIVE_KEY_INFO: u16 = 0x003a;
pub(super) const NV_APS_USE_EXT_PANID: u16 = 0x0047;
const NV_BDB_NODE_ON_NETWORK: u16 = 0x0055;
const NV_ZIGPY_MIGRATION: u16 = 0x005f;
const NV_CONFIGURED_ZSTACK3: u16 = 0x0060;
pub(super) const NV_PRECFGKEY: u16 = 0x0062;
const NV_PRECFGKEYS_ENABLE: u16 = 0x0063;
pub(super) const NV_PANID: u16 = 0x0083;
pub(super) const NV_CHANLIST: u16 = 0x0084;
const NV_LOGICAL_TYPE: u16 = 0x0087;
const NV_CONFIGURED_ZSTACK1: u16 = 0x0f00;
/// Z-Stack's "configured" marker value.
const CONFIGURED: u8 = 0x55;
/// ZDO device state of a started coordinator.
const STARTED_AS_COORDINATOR: u8 = 9;
/// Interval between reads of the saved network information after formation.
const SAVE_POLL: Duration = Duration::from_millis(500);
/// How long a soft reset waits for SYS_RESET_IND, within the session's own deadline. A
/// CC2674P10 (Z-Stack 3.x.0 build 20260310) behind the SLZB-Ultima3's TCP bridge indicated its
/// restart 8.75 s and 11.3 s after the request with the clear-state startup option pending
/// (2026-10-15); this bound leaves more than twice the longest.
const RESET_WAIT: Duration = Duration::from_secs(30);

pub struct Session {
    link: Link,
    config: NetworkConfig,
    pub ieee: Hex<8>,
    pub firmware: String,
    pub blank: bool,
    /// SYS version product: 1 is Z-Stack 3.x.0, 2 is Z-Stack 3.0.x.
    pub product: u8,
    expires: Instant,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.link.close();
    }
}

async fn connect(config: &NetworkConfig) -> Result<(Link, String, u8)> {
    let link = Link::open(crate::transport::connect(config).await?);
    let ping = link.request(SYS, 1, vec![], deadline()).await?;
    ensure!(
        ping.payload.len() == 2 && wire::u16_at(&ping.payload, 0)? & 0x18 == 0x18,
        "coordinator lacks AF/ZDO capabilities"
    );
    let v = link.request(SYS, 2, vec![], deadline()).await?.payload;
    ensure!(v.len() >= 5, "invalid coordinator firmware response");
    // Product 1 and later are Z-Stack 3; Z-Stack 1.2 stores formation state differently.
    ensure!(v[1] >= 1, "ZNP creation requires Z-Stack 3");
    Ok((link, super::znp::firmware_identity(&v), v[1]))
}

impl Session {
    pub async fn open(config: &NetworkConfig, expires: Instant) -> Result<Self> {
        ensure!(config.backend == "znp", "unsupported creation backend");
        tokio::time::timeout_at(expires, async {
            let (link, firmware, product) = connect(config).await?;
            let address = link.request(SYS, 4, vec![], deadline()).await?;
            let mut ieee: [u8; 8] = address
                .payload
                .as_slice()
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid coordinator identity"))?;
            ieee.reverse();
            let ieee = Hex(ieee);
            ensure!(ieee.valid_identity(), "invalid coordinator IEEE");
            let mut s = Self {
                link,
                config: config.clone(),
                ieee,
                firmware,
                blank: false,
                product,
                expires,
            };
            let running = s.state().await? == STARTED_AS_COORDINATOR;
            let configured = s.nv_byte(NV_CONFIGURED_ZSTACK3).await? == Some(CONFIGURED);
            let on_network = s
                .nv_byte(NV_BDB_NODE_ON_NETWORK)
                .await?
                .is_some_and(|v| v != 0);
            s.blank = !running && !configured && !on_network;
            // An occupied radio must be a formed coordinator; anything else is ambiguous.
            ensure!(
                s.blank || running || configured,
                "coordinator state is not safely classified"
            );
            Ok(s)
        })
        .await?
    }
    pub(super) async fn request(
        &self,
        subsystem: u8,
        command: u8,
        payload: Vec<u8>,
    ) -> Result<Frame> {
        self.link
            .request(subsystem, command, payload, self.expires.min(deadline()))
            .await
    }
    /// SREQ whose response is a single status byte that must be success.
    pub(super) async fn ok(&self, subsystem: u8, command: u8, payload: Vec<u8>) -> Result<()> {
        let r = self.request(subsystem, command, payload).await?;
        ensure!(
            r.payload.first() == Some(&0),
            "MT command {subsystem:02x}/{command:02x} failed with status {:?}",
            r.payload.first()
        );
        Ok(())
    }
    pub(super) async fn state(&self) -> Result<u8> {
        let info = self.request(ZDO, 0x50, vec![]).await?;
        ensure!(info.payload.len() == 24, "invalid network information");
        Ok(info.payload[2])
    }
    async fn nv_length(&self, id: u16) -> Result<u16> {
        let r = self.request(SYS, 0x13, id.to_le_bytes().to_vec()).await?;
        wire::u16_at(&r.payload, 0)
    }
    pub(super) async fn nv_read(&self, id: u16) -> Result<Option<Vec<u8>>> {
        if self.nv_length(id).await? == 0 {
            return Ok(None);
        }
        let mut body = id.to_le_bytes().to_vec();
        body.push(0);
        let r = self.request(SYS, 0x08, body).await?.payload;
        ensure!(
            r.len() >= 2 && r[0] == 0 && r.len() == 2 + r[1] as usize,
            "NV read failed"
        );
        Ok(Some(r[2..].to_vec()))
    }
    async fn nv_byte(&self, id: u16) -> Result<Option<u8>> {
        Ok(self.nv_read(id).await?.and_then(|v| v.first().copied()))
    }
    async fn nv_delete(&self, id: u16) -> Result<()> {
        let length = self.nv_length(id).await?;
        if length > 0 {
            let mut body = id.to_le_bytes().to_vec();
            body.extend(length.to_le_bytes());
            self.ok(SYS, 0x12, body).await?;
        }
        Ok(())
    }
    /// Writes a complete item, recreating it when its stored length differs.
    pub(super) async fn nv_write(&self, id: u16, value: &[u8]) -> Result<()> {
        let length = self.nv_length(id).await?;
        if usize::from(length) != value.len() {
            self.nv_delete(id).await?;
            let mut body = id.to_le_bytes().to_vec();
            body.extend((value.len() as u16).to_le_bytes());
            body.push(value.len() as u8);
            body.extend(value);
            let r = self.request(SYS, 0x07, body).await?;
            // NV_ITEM_UNINIT (0x09) reports a newly created item.
            ensure!(
                matches!(r.payload.first(), Some(0 | 9)),
                "NV item creation failed"
            );
        }
        let mut body = id.to_le_bytes().to_vec();
        body.extend(0u16.to_le_bytes());
        body.extend((value.len() as u16).to_le_bytes());
        body.extend(value);
        self.ok(SYS, 0x1d, body).await
    }
    /// Removes Z-Stack's formation markers and restarts with state and configuration cleared.
    /// Z-Stack keeps the clear-state option pending after the restart, so every later reset
    /// clears again until the formation that follows clears the option; every formation this
    /// session ran on hardware started that way. The one step that writes an item a reset must
    /// keep before a formation, [`super::znp_restore::adopt_address`], clears the option itself.
    async fn clear(&mut self) -> Result<()> {
        for id in [
            NV_CONFIGURED_ZSTACK1,
            NV_CONFIGURED_ZSTACK3,
            NV_ZIGPY_MIGRATION,
            NV_BDB_NODE_ON_NETWORK,
        ] {
            self.nv_delete(id).await?;
        }
        self.nv_write(NV_STARTUP_OPTION, &[0x03]).await?;
        self.reset().await
    }
    /// The network an occupied radio holds as coordinator, from its network information base;
    /// none when the information base describes another role.
    pub async fn held(&self) -> Result<Option<crate::formation::Held>> {
        if self.blank {
            return Ok(None);
        }
        let raw = self
            .nv_read(super::znp_backup::NV_NIB)
            .await?
            .context("occupied coordinator has no network information")?;
        let nib = super::znp_backup::nib(&raw)?;
        if nib.device_address != 0 {
            return Ok(None);
        }
        let mut extended = nib.extended_pan_id;
        extended.reverse();
        Ok(crate::formation::held(
            u64::from_be_bytes(self.ieee.0),
            u64::from_be_bytes(extended),
            nib.pan_id,
            nib.channel,
        ))
    }
    /// Erases the network an occupied radio holds, after the user confirmed it. Succeeds only
    /// when the radio then classifies as blank.
    pub async fn erase(&mut self) -> Result<()> {
        let expires = self.expires;
        tokio::time::timeout_at(expires, async {
            self.clear().await?;
            let running = self.state().await? == STARTED_AS_COORDINATOR;
            let configured = self.nv_byte(NV_CONFIGURED_ZSTACK3).await? == Some(CONFIGURED);
            let on_network = self
                .nv_byte(NV_BDB_NODE_ON_NETWORK)
                .await?
                .is_some_and(|v| v != 0);
            ensure!(
                !running && !configured && !on_network,
                "ZNP coordinator still holds a network after erasing"
            );
            self.blank = true;
            Ok(())
        })
        .await
        .map_err(|_| anyhow::anyhow!("ZNP erase deadline elapsed"))?
    }
    /// Reopens the link after it closed (the transport closed during a reset, or a request
    /// went unanswered), retrying until the session's deadline.
    async fn reconnect(&mut self) -> Result<()> {
        self.link.close();
        loop {
            ensure!(
                Instant::now() < self.expires,
                "coordinator link did not reopen"
            );
            if let Ok((link, firmware, _)) = connect(&self.config).await {
                ensure!(firmware == self.firmware, "coordinator firmware changed");
                self.link = link;
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    /// Soft reset. The link stays open and waits, bounded, for the coordinator's
    /// SYS_RESET_IND; only a transport that closes meanwhile (a USB device re-enumerating, a
    /// bridge ending the session) is reopened.
    pub(super) async fn reset(&mut self) -> Result<()> {
        let until = self.expires.min(Instant::now() + RESET_WAIT);
        match self
            .link
            .reset(until)
            .await
            .context("coordinator did not return after reset")?
        {
            Restart::Indicated(_) => Ok(()),
            Restart::Closed => self
                .reconnect()
                .await
                .context("coordinator did not return after reset"),
        }
    }
    pub(super) fn link(&self) -> &Link {
        &self.link
    }
    pub async fn create_or_verify<F, Fut>(&mut self, plan: &Plan, check: F) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        plan.validate()?;
        check().await?;
        let expires = self.expires;
        tokio::time::timeout_at(expires, async {
            if self.blank {
                ensure!(
                    self.state().await? != STARTED_AS_COORDINATOR,
                    "coordinator is no longer blank"
                );
                self.clear().await.context("reset before formation")?;
                check().await?;
                let mut ext = plan.extended_pan_id.0;
                ext.reverse();
                let mask = (1u32 << plan.channel).to_le_bytes();
                for (id, value) in [
                    (NV_PANID, plan.pan_id.to_le_bytes().to_vec()),
                    (NV_APS_USE_EXT_PANID, ext.to_vec()),
                    (NV_EXTENDED_PAN_ID, ext.to_vec()),
                    (NV_PRECFGKEYS_ENABLE, vec![0]),
                    (NV_CHANLIST, mask.to_vec()),
                    (NV_LOGICAL_TYPE, vec![0]),
                ] {
                    self.nv_write(id, &value).await?;
                }
                check().await?;
                self.nv_write(NV_PRECFGKEY, plan.network_key.bytes())
                    .await?;
                let mut primary = vec![1];
                primary.extend(mask);
                self.ok(APP_CNF, 0x08, primary).await?;
                self.ok(APP_CNF, 0x08, vec![0, 0, 0, 0, 0]).await?;
                check().await?;
                // BDB network formation; the coordinator reports its started state.
                // Some Z-Stack builds answer the commissioning request only after formation
                // progresses, past the MT response deadline; the started state is the evidence.
                if let Err(error) = self.ok(APP_CNF, 0x05, vec![0x04]).await {
                    tracing::debug!(%error, "BDB formation request unanswered; polling state");
                    self.reconnect().await?;
                }
                while self.state().await? != STARTED_AS_COORDINATOR {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
            check().await?;
            self.verify(plan).await?;
            self.persisted(plan).await?;
            // Mark the verified configuration so Z-Stack keeps it across restarts.
            if self.nv_byte(NV_CONFIGURED_ZSTACK3).await? != Some(CONFIGURED) {
                self.nv_write(NV_CONFIGURED_ZSTACK3, &[CONFIGURED]).await?;
            }
            Ok(())
        })
        .await
        .map_err(|_| anyhow::anyhow!("ZNP creation deadline elapsed"))?
    }
    /// Waits until the network information base in NV memory holds the formed network. Z-Stack
    /// reports the started coordinator before it saves the information base: on a CC2674P10
    /// (Z-Stack 3.x.0, rev 20260311) NV still held PAN ID 0xffff and channel 0 up to 1.7 s
    /// after the started state was reported, and the formed network 3.3 s after it (hardware
    /// captures, 2026-10-12). Start and backup read the
    /// saved network, and a restart before the save would lose it.
    async fn persisted(&self, plan: &Plan) -> Result<()> {
        let mut ext = plan.extended_pan_id.0;
        ext.reverse();
        let started = Instant::now();
        loop {
            let raw = self
                .nv_read(super::znp_backup::NV_NIB)
                .await?
                .context("formed coordinator has no network information")?;
            let nib = super::znp_backup::nib(&raw)?;
            if nib.pan_id == plan.pan_id
                && nib.extended_pan_id == ext
                && nib.channel == plan.channel
            {
                tracing::debug!(
                    waited_ms = started.elapsed().as_millis() as u64,
                    "Z-Stack saved the formed network"
                );
                return Ok(());
            }
            ensure!(
                Instant::now() + SAVE_POLL < self.expires,
                "Z-Stack did not save the formed network to NV memory before the creation deadline"
            );
            tokio::time::sleep(SAVE_POLL).await;
        }
    }
    async fn verify(&self, plan: &Plan) -> Result<()> {
        let info = self.request(ZDO, 0x50, vec![]).await?.payload;
        ensure!(
            info.len() == 24 && info[2] == STARTED_AS_COORDINATOR,
            "coordinator did not form"
        );
        let mut ext = plan.extended_pan_id.0;
        ext.reverse();
        ensure!(
            wire::u16_at(&info, 0)? == 0
                && wire::u16_at(&info, 3)? == plan.pan_id
                && info[7..15] == ext
                && info[23] == plan.channel,
            "formed network identity differs from plan"
        );
        let Some(mut key) = self.nv_read(NV_ACTIVE_KEY_INFO).await? else {
            bail!("network key readback unavailable");
        };
        use subtle::ConstantTimeEq;
        let matches = key.len() >= 17 && bool::from(key[1..17].ct_eq(plan.network_key.bytes()));
        age::secrecy::zeroize::Zeroize::zeroize(&mut key);
        ensure!(matches, "formed network security differs from plan");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::znp_wire::{AREQ, Deframer};
    use tokio::io::{AsyncWriteExt, DuplexStream};

    /// A session on an in-memory link that expires at `expires`, and the coordinator's end.
    fn session(expires: Instant) -> (Session, DuplexStream) {
        let (host, coordinator) = tokio::io::duplex(4096);
        let config = serde_json::from_value(serde_json::json!({
            "id": "0d6f2a4e-5b1c-4e3d-9a8f-7c6b5a4d3e2f", "name": "Reset fixture",
            "backend": "znp", "transport": "tcp:127.0.0.1:9", "mode": "attach"
        }))
        .unwrap();
        let session = Session {
            link: Link::open(host),
            config,
            ieee: Hex([0x00, 0x12, 0x4b, 0x00, 0x12, 0x34, 0x56, 0x78]),
            firmware: "ZNP/2.1/2.7.1/20260310".into(),
            blank: true,
            product: 1,
            expires,
        };
        (session, coordinator)
    }
    /// Reads the host's soft reset request (SYS_RESET_REQ, type 1) at the coordinator's end.
    async fn reset_requested(coordinator: &mut DuplexStream) {
        let frame = Deframer::new().read(coordinator).await.unwrap();
        assert_eq!(
            (frame.kind, frame.subsystem, frame.command, frame.payload),
            (AREQ, SYS, 0, vec![1])
        );
    }

    /// The CC2674P10 indicated its restart up to 11.3 s after the request; a coordinator that
    /// indicates 12 s after it completes the reset on the open link.
    #[tokio::test(start_paused = true)]
    async fn a_reset_completes_when_the_coordinator_indicates_after_twelve_seconds() {
        let started = Instant::now();
        let (mut session, mut coordinator) = session(started + Duration::from_secs(120));
        let (reset, ()) = tokio::join!(session.reset(), async {
            reset_requested(&mut coordinator).await;
            tokio::time::sleep(Duration::from_secs(12)).await;
            let indication = wire::encode(AREQ, SYS, 0x80, &[0, 2, 1, 2, 7, 1]).unwrap();
            coordinator.write_all(&indication).await.unwrap();
        });
        reset.unwrap_or_else(|e| panic!("{e:#}"));
        let waited = started.elapsed();
        assert!(
            (Duration::from_secs(12)..Duration::from_secs(13)).contains(&waited),
            "{waited:?}"
        );
        assert!(*session.link().health().borrow(), "the link stays open");
    }

    /// A coordinator that never indicates its restart fails the reset at the bound, or at the
    /// session's expiry when that comes first.
    #[tokio::test(start_paused = true)]
    async fn a_reset_without_an_indication_fails_at_the_bound() {
        for (expiry, bound) in [(120, 30), (5, 5)] {
            let started = Instant::now();
            let (mut session, mut coordinator) = session(started + Duration::from_secs(expiry));
            let (reset, ()) = tokio::join!(session.reset(), reset_requested(&mut coordinator));
            assert!(reset.is_err(), "a reset without an indication completed");
            let waited = started.elapsed();
            assert!(
                (Duration::from_secs(bound)..Duration::from_secs(bound + 1)).contains(&waited),
                "expiry {expiry} s: {waited:?}"
            );
            assert!(!*session.link().health().borrow(), "the link stayed open");
        }
    }
}
