//! Native blank-radio writer. Caller supplies durable intent and the checkpoint's established
//! outgoing counter bound. Managed recovery reaches it only through `backup_radio`.
use super::{Session, address, number, word};
use crate::{
    backup_native_ember::{Extra, Native},
    config::NetworkConfig,
    coordinator_backup::Backup,
};
use age::secrecy::zeroize::Zeroizing;
use anyhow::{Context, Result, ensure};
use tokio::time::Instant;

/// Established by the source-specific recovery procedure, never guessed from an old snapshot.
pub type CounterFloor = crate::backup_native_ember::CounterBound;
/// EmberZNet's stored outgoing counters: NVM3KEY_STACK_NONCE_COUNTER and
/// NVM3KEY_STACK_APS_FRAME_COUNTER.
const NONCE_TOKEN: u32 = 0x1e563;
const APS_TOKEN: u32 = 0x1e123;
/// Both tokens count blocks of 2^12 frames: EmberZNet 8.0.2 resumed its NWK counter at
/// 0x3ce1b001 and reported 0x3ce1b000 as its link keys' outgoing counter after 0x3ce1b was
/// stored in each (SLZB-Ultima3 EFR32MG24, 2026-10-17).
const COUNTER_BLOCK: u32 = 12;
/// Outgoing counters of the restored link keys, for readback diagnostics.
fn link_tx(backup: &Backup) -> Vec<u32> {
    backup
        .devices
        .iter()
        .filter_map(|d| d.link_key.as_ref().map(|k| k.tx_counter))
        .collect()
}
/// NOT_JOINED, the status networkInit answers on an NCP without a network and getChildData
/// for an empty child slot: EmberStatus 0x93 on EZSP 13, sl_status 0x0017 on EZSP 14 and
/// later (as bellows aea9248 names them in `EmberStatus` and `sl_Status`, and
/// zigbee-herdsman's Ember adapter 4320ae9 accepts it from networkInit). 0x90 and 0x0015 are
/// NETWORK_UP.
const fn not_joined(version: u8) -> u32 {
    if version == 13 { 0x93 } else { 0x17 }
}

impl Session {
    pub(super) async fn token(
        &mut self,
        token: u32,
        index: u32,
        length: usize,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let mut request = token.to_le_bytes().to_vec();
        request.extend(index.to_le_bytes());
        let mut r = self.successful(0x102, request).await?;
        ensure!(
            r.len() == length + 4 && number(&r) as usize == length,
            "unsupported Ember token layout"
        );
        r.drain(..4);
        Ok(r)
    }
    pub(super) async fn set_token(&mut self, token: u32, index: u32, data: &[u8]) -> Result<()> {
        let mut request = token.to_le_bytes().to_vec();
        request.extend(index.to_le_bytes());
        request.extend((data.len() as u32).to_le_bytes());
        request.extend(data);
        ensure!(
            self.successful(0x103, request).await?.is_empty(),
            "invalid Ember token acknowledgement"
        );
        Ok(())
    }
    /// Outgoing counter `id` of a radio without a network, and whether only its stored token
    /// holds it. EmberZNet 8.0 and later answer `getValue` for either outgoing counter with
    /// SL_STATUS_INVALID_PARAMETER; their counter is the NVM3 token the stack resumes from after
    /// a reset (NVM3KEY_STACK_NONCE_COUNTER 0x1E563 and NVM3KEY_STACK_APS_FRAME_COUNTER
    /// 0x1E123, as bellows aea9248 and zigbee-herdsman 4320ae9 name them), read as the counter
    /// it resumes at.
    async fn stored_counter(&mut self, id: u8) -> Result<(u64, bool)> {
        let response = self.request(0xaa, vec![id]).await?;
        let mut bytes = response.as_slice();
        let status = self.link.status(&mut bytes)?;
        if status == 0x21 && self.link.version >= 14 {
            let token = if id == 0x23 { NONCE_TOKEN } else { APS_TOKEN };
            let stored = u64::from(number(&self.token(token, 0, 4).await?));
            return Ok((stored << COUNTER_BLOCK, true));
        }
        ensure!(
            status == 0,
            "Ember value {id:#04x} rejected with status {status:#x}"
        );
        ensure!(
            bytes.len() == 5 && bytes[0] == 4,
            "invalid Ember value field"
        );
        Ok((u64::from(number(&bytes[1..])), false))
    }
    async fn counter(&mut self, id: u8, value: u32) -> Result<()> {
        let mut body = vec![id, 4];
        body.extend(value.to_le_bytes());
        ensure!(
            self.successful(0xab, body).await?.is_empty(),
            "invalid Ember counter acknowledgement"
        );
        Ok(())
    }
    async fn blank(
        &mut self,
        source: &Native,
        floor: CounterFloor,
        firmware_change: bool,
    ) -> Result<[bool; 2]> {
        ensure!(
            firmware_change
                || self.link.version == source.extra.protocol
                    && self.link.stack_version == source.extra.stack_version,
            "Ember restore firmware mismatch"
        );
        ensure!(
            address(&self.request(0x26, vec![]).await?)? == source.coordinator.coordinator_ieee,
            "Ember restore IEEE mismatch"
        );
        // NO_NETWORK before networkInit is not evidence that persistent storage is blank.
        let r = self.request(0x17, vec![0, 0]).await?;
        let mut bytes = r.as_slice();
        let status = self.link.status(&mut bytes)?;
        ensure!(
            bytes.is_empty() && status == not_joined(self.link.version),
            "Ember target already has a network or blank state is unproven"
        );
        ensure!(
            self.request(0x18, vec![]).await?.as_slice() == [0],
            "Ember target is not stopped"
        );
        ensure!(
            self.config(0x0d).await? == u16::from(source.coordinator.security_level),
            "Ember security level mismatch"
        );
        let keys = self.config(0x1e).await?;
        let children = self.config(0x11).await?;
        // The same firmware takes every entry back at its own slot; other firmware takes them
        // at consecutive slots, as long as its tables hold them all.
        ensure!(
            keys <= 256
                && children <= 256
                && if firmware_change {
                    source.extra.link_metadata.len() <= usize::from(keys)
                        && source.extra.children.len() <= usize::from(children)
                } else {
                    source
                        .extra
                        .link_metadata
                        .iter()
                        .all(|k| u16::from(k.index) < keys)
                        && source
                            .extra
                            .children
                            .iter()
                            .all(|c| u16::from(c.index) < children)
                },
            "Ember target table capacity insufficient"
        );
        let (network, network_stored) = self.stored_counter(0x23).await?;
        let (aps, aps_stored) = self.stored_counter(0x24).await?;
        ensure!(
            network <= u64::from(floor.network) && aps <= u64::from(floor.aps),
            "Ember target outgoing counters exceed the restore floor"
        );
        self.unsupported_tables().await?;
        for index in 0..keys {
            let r = self.request(0x10f, vec![index as u8]).await?;
            let code = if self.link.version == 13 {
                ensure!(r.len() == 40, "invalid Ember key-table evidence");
                number(&r[36..])
            } else {
                ensure!(r.len() == 50, "invalid Ember key-table evidence");
                number(&r)
            };
            ensure!(code == 0x2d, "Ember target contains retained link keys");
        }
        for index in 0..children {
            let r = self.request(0x4a, vec![index as u8]).await?;
            let mut p = r.as_slice();
            ensure!(
                self.link.status(&mut p)? == not_joined(self.link.version),
                "Ember target contains retained children"
            );
        }
        Ok([network_stored, aps_stored])
    }
}

/// Returns fresh security readback after a reset and successful network initialization.
/// Authority must cover the stopped source, exclusive target and a durably pinned restore intent.
/// Once `authorize` succeeds, an error can represent a partially written target; never retry blindly.
pub async fn write<F, Fut>(
    config: &NetworkConfig,
    source: &Native,
    floor: CounterFloor,
    firmware_change: bool,
    deadline: Instant,
    authorize: F,
) -> Result<(Backup, Extra)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    source.validate()?;
    ensure!(
        matches!(config.backend.as_str(), "ezsp" | "ember"),
        "Ember backend selection required"
    );
    // An alternate network key is never written: see `Extra::alternate_dropped`.
    ensure!(
        floor.network > source.coordinator.network_key.frame_counter
            && floor.network < u32::MAX
            && floor.aps > source.extra.aps_frame_counter
            && floor.aps < u32::MAX
            && source
                .coordinator
                .devices
                .iter()
                .filter_map(|d| d.link_key.as_ref())
                .all(|k| floor.aps > k.tx_counter),
        "Ember restore requires established outgoing counter headroom"
    );
    tokio::time::timeout_at(deadline, async {
        let mut s = Session::open(config, deadline).await?;
        let stored = s.blank(source, floor, firmware_change).await?;
        // Key and child slots on the target: their own on the same firmware, consecutive
        // ones on other firmware (checked to fit by `blank`).
        let slot = |position: usize, index: u8| {
            if firmware_change {
                position as u8
            } else {
                index
            }
        };
        // Check token interface/layout before changing security state. Contents are checked again after formation.
        s.token(0x1e125, 0, 8).await?;
        for (position, c) in source.extra.children.iter().enumerate() {
            s.token(0x10580, slot(position, c.index).into(), 11).await?;
        }
        authorize().await?;
        // Zigbee PRO stack profile and the source's security level; NCPs default to profile
        // 0 and formation persists the configured profile.
        for (id, value) in [
            (0x0c, 2u16),
            (0x0d, u16::from(source.coordinator.security_level)),
        ] {
            let mut body = vec![id];
            body.extend(value.to_le_bytes());
            ensure!(
                s.successful(0x53, body).await?.is_empty(),
                "invalid Ember configuration acknowledgement"
            );
        }
        s.counter(0x23, floor.network).await?;
        s.counter(0x24, floor.aps).await?;
        // EmberZNet 8.0 applies those writes to the running counters only and resumes from the
        // stored ones after a reset, so a counter it keeps in its token gets the floor there too.
        for ((token, value), stored) in [(NONCE_TOKEN, floor.network), (APS_TOKEN, floor.aps)]
            .into_iter()
            .zip(stored)
        {
            if stored {
                let block = value.div_ceil(1 << COUNTER_BLOCK);
                s.set_token(token, 0, &block.to_le_bytes()).await?;
            }
        }
        // Preserve keys and outgoing counters. Incoming filters are ephemeral SDK state rebuilt after reset.
        let flags = 0x1b40 | (source.extra.security_flags & 0x84);
        let mut initial = flags.to_le_bytes().to_vec();
        initial.extend(source.extra.trust_center_key.bytes());
        initial.extend(source.coordinator.network_key.key.bytes());
        initial.push(source.coordinator.network_key.sequence_number);
        initial.extend(source.coordinator.coordinator_ieee.0.iter().rev());
        ensure!(
            s.successful(0x68, initial).await?.is_empty(),
            "invalid Ember initial security acknowledgement"
        );
        // After the initial security state, which clears it on EmberZNet 8.0 (zigbee-herdsman
        // 4320ae9 sets it in this order too).
        let mut extended = vec![0x0a, 2];
        extended.extend(source.extra.extended_security_flags.to_le_bytes());
        ensure!(
            s.successful(0xab, extended).await?.is_empty(),
            "invalid Ember extended security acknowledgement"
        );
        for (position, meta) in source.extra.link_metadata.iter().enumerate() {
            let key = source
                .coordinator
                .devices
                .iter()
                .find(|d| d.ieee_address == meta.ieee)
                .and_then(|d| d.link_key.as_ref())
                .ok_or_else(|| anyhow::anyhow!("missing Ember link key"))?;
            let mut body = vec![slot(position, meta.index)];
            body.extend(meta.ieee.0.iter().rev());
            body.extend(key.key.bytes());
            let reply = s.request(0x10e, body).await?;
            ensure!(
                reply.len() == 4 && number(&reply) == 0,
                "Ember link-key import rejected"
            );
        }
        let b = &source.coordinator;
        let mut parameters: Vec<u8> = b.extended_pan_id.0.iter().rev().copied().collect();
        parameters.extend(b.pan_id.0.iter().rev());
        parameters.extend([0, b.channel, 0, 0, 0, b.nwk_update_id]);
        parameters.extend(
            b.channel_mask
                .iter()
                .fold(0u32, |mask, c| mask | (1 << c))
                .to_le_bytes(),
        );
        ensure!(
            s.successful(0x1e, parameters).await?.is_empty(),
            "Ember formation acknowledgement invalid"
        );
        loop {
            if s.request(0x18, vec![]).await?.as_slice() == [2] {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        // The network-management token holds the channel mask, manager and update ID. Formation
        // ignores the update ID, and EmberZNet 8.0 stores every 2.4 GHz channel (0x07FFF800)
        // whatever mask it was given; both are written back once the layout is confirmed.
        let mut token = s.token(0x1e125, 0, 8).await?;
        let stored = number(&token);
        ensure!(
            word(&token[4..]) == 0 && stored & !0x07ff_f800 == 0 && stored & (1 << b.channel) != 0,
            "Ember network-management token mismatch: channels {stored:#010x}, manager {:#06x}",
            word(&token[4..])
        );
        let channels = b.channel_mask.iter().fold(0u32, |m, c| m | (1 << c));
        if stored != channels || token[6] != b.nwk_update_id {
            token[..4].copy_from_slice(&channels.to_le_bytes());
            token[6] = b.nwk_update_id;
            s.set_token(0x1e125, 0, &token).await?;
        }
        for (position, c) in source.extra.children.iter().enumerate() {
            let index = slot(position, c.index);
            let mut body = vec![index];
            body.extend(c.ieee.0.iter().rev());
            body.push(c.node_type);
            body.extend(c.address.to_le_bytes());
            body.extend([0; 7]);
            ensure!(
                s.successful(0xac, body).await?.is_empty(),
                "Ember child write rejected"
            );
            let mut token = s.token(0x10580, index.into(), 11).await?;
            ensure!(
                token[..8].iter().copied().rev().eq(c.ieee.0) && word(&token[8..]) == c.address,
                "Ember child token mismatch"
            );
            if token[10] != 0x80 {
                token[10] = 0x80;
                s.set_token(0x10580, index.into(), &token).await?;
            }
        }
        s.link.close_wait(deadline).await?;
        drop(s);
        // The readback starts the network again; its counters are read no earlier than this.
        let read_at = Instant::now();
        let (actual, _, extra) = super::capture(config, &b.identity(), deadline).await?;
        let readback = || crate::backup_radio::Readback::of(&actual, extra.aps_frame_counter, read_at);
        if firmware_change {
            if let Some(part) = crate::backup_native_ember::other_firmware_difference(
                &source.coordinator,
                &source.extra,
                floor,
                &actual,
                &extra,
            ) {
                tracing::warn!(
                    part,
                    network = actual.network_key.frame_counter,
                    aps = extra.aps_frame_counter,
                    link_tx = ?link_tx(&actual),
                    floor_network = floor.network,
                    floor_aps = floor.aps,
                    extended = format_args!("{:#06x}", extra.extended_security_flags),
                    written_extended = format_args!("{:#06x}", source.extra.extended_security_flags),
                    "Ember restore onto other firmware read back differently"
                );
                return Err(
                    anyhow::anyhow!("Ember restored security readback mismatch: {part}")
                        .context(readback()),
                );
            }
        } else if !matches(source, floor, &actual, &extra) {
            return Err(anyhow::anyhow!("Ember restored security readback mismatch")
                .context(readback()));
        }
        Ok((actual, extra))
    })
    .await
    .map_err(|_| anyhow::anyhow!("Ember restore deadline elapsed"))?
}

/// How long stopping a radio after a failed restore attempt may take; it runs after the
/// attempt, whose own deadline the failure may have used up.
pub const STOP_WINDOW: std::time::Duration = std::time::Duration::from_secs(20);

/// Stops the network a restore attempt may have left running, by resetting the NCP (EmberZNet
/// waits for networkInit after a reset), and returns exclusive limits above every outgoing
/// counter the radio used, by the measured rule: the higher of the counters it resumes from
/// after the reset and `base` (the attempt's floor, or the higher counters it read back) plus
/// one counter per started millisecond from `since` until the reset and 1,024 queued frames.
pub async fn stopped(
    config: &NetworkConfig,
    base: CounterFloor,
    since: Instant,
    deadline: Instant,
) -> Result<CounterFloor> {
    tokio::time::timeout_at(deadline, async {
        let mut s = Session::open(config, deadline).await?;
        // The reset completed before the first reply; later instants only widen the bound.
        let reset_at = Instant::now();
        ensure!(
            s.request(0x18, vec![]).await?.as_slice() == [0],
            "Ember radio did not stop after reset"
        );
        let (network, _) = s.stored_counter(0x23).await?;
        let (aps, _) = s.stored_counter(0x24).await?;
        s.link.close_wait(deadline).await?;
        let resumed =
            |value: u64| u32::try_from(value).context("Ember counter past the end of its range");
        super::measured_bound(
            crate::backup_radio::CounterEvidence::Closing {
                network: base.network,
                aps: base.aps,
                at: since,
            },
            reset_at,
            resumed(network)?,
            resumed(aps)?,
        )
        .context("the counters an Ember restore attempt used reach the end of their range")
    })
    .await
    .map_err(|_| anyhow::anyhow!("stopping the Ember radio after a restore attempt timed out"))?
}

pub fn matches(source: &Native, floor: CounterFloor, b: &Backup, e: &Extra) -> bool {
    crate::backup_native_ember::restored_by(&source.coordinator, &source.extra, floor, b, e)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_blank_ncp_answers_not_joined_in_both_status_widths() {
        // EmberStatus NOT_JOINED, then sl_status NOT_JOINED; never NETWORK_UP (0x90, 0x15).
        assert_eq!(super::not_joined(13), 0x93);
        for version in [14, 16, 17, 18, 19] {
            assert_eq!(super::not_joined(version), 0x17);
        }
    }
}
