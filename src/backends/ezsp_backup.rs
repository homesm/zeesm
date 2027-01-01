//! Bounded on-demand Ember security capture on an exclusive or borrowed live link.
use super::ezsp_link::Link;
use crate::{
    backup_native_ember::{Alternate, Child, Extra, LinkMetadata},
    config::NetworkConfig,
    coordinator_backup::*,
    model::CoordinatorIdentity,
};
use age::secrecy::zeroize::Zeroizing;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use tokio::time::{Duration, Instant};
/// IS_AUTHENTICATION_TOKEN in a key table entry's metadata bitmask (value as documented by
/// zigbee-herdsman at 4320ae94, MIT; no code copied).
const AUTHENTICATION_TOKEN: u16 = 0x0200;
struct Session {
    background: bool,
    link: Link,
    deadline: Instant,
    batch_at: Instant,
    requests: u16,
}
impl Drop for Session {
    fn drop(&mut self) {
        if !self.background {
            self.link.close();
        }
    }
}
impl Session {
    async fn open(config: &NetworkConfig, deadline: Instant) -> Result<Self> {
        let link = Link::open(crate::transport::connect(config).await?).await?;
        let mut session = Self {
            background: false,
            link,
            deadline,
            batch_at: Instant::now(),
            requests: 0,
        };
        session.successful(0xab, vec![4, 1, 0]).await?;
        session.successful(0x55, vec![4, 0x40]).await?;
        // Zigbee PRO stack profile and standard security level are runtime configuration
        // that NCPs reset to defaults; networkInit refuses a PRO network without them.
        for body in [vec![0x0c, 2, 0], vec![0x0d, 5, 0]] {
            session.successful(0x53, body).await?;
        }
        session
            .successful(2, super::ezsp_session::HOST_ENDPOINT.to_vec())
            .await?;
        Ok(session)
    }
    async fn request(&mut self, id: u16, body: Vec<u8>) -> Result<Zeroizing<Vec<u8>>> {
        if self.background {
            loop {
                match self
                    .link
                    .background_secret_request(id, body.clone(), self.deadline)
                    .await
                {
                    Err(e) if e.is::<super::ezsp_link::BackgroundBusy>() => {
                        tokio::time::sleep_until(
                            (Instant::now() + Duration::from_millis(100)).min(self.deadline),
                        )
                        .await
                    }
                    result => return result,
                }
                ensure!(
                    Instant::now() < self.deadline,
                    "Ember snapshot deadline elapsed"
                );
            }
        }
        // Respect the shared link's 256 sequence numbers and five-second quarantine.
        if self.requests == 200 {
            tokio::time::sleep_until(self.batch_at + Duration::from_secs(5)).await;
            self.batch_at = Instant::now();
            self.requests = 0;
        }
        self.requests += 1;
        self.link.secret_request(id, body, self.deadline).await
    }
    async fn successful(&mut self, id: u16, body: Vec<u8>) -> Result<Zeroizing<Vec<u8>>> {
        let mut response = self.request(id, body).await?;
        let mut bytes = response.as_slice();
        let status = self.link.status(&mut bytes)?;
        ensure!(
            status == 0,
            "Ember capture command {id:04x} rejected with status {status:#x}"
        );
        let width = response.len() - bytes.len();
        response.copy_within(width.., 0);
        let length = response.len() - width;
        use age::secrecy::zeroize::Zeroize;
        response[length..].zeroize();
        response.truncate(length);
        Ok(response)
    }
    async fn config(&mut self, id: u8) -> Result<u16> {
        let r = self.successful(0x52, vec![id]).await?;
        ensure!(r.len() == 2, "invalid Ember configuration field");
        Ok(word(&r))
    }
    async fn value(&mut self, id: u8, length: usize) -> Result<Zeroizing<Vec<u8>>> {
        let mut r = self
            .successful(0xaa, vec![id])
            .await
            .with_context(|| format!("Ember value {id:#04x}"))?;
        ensure!(
            r.len() == length + 1 && r[0] as usize == length,
            "invalid Ember value field"
        );
        r.remove(0);
        Ok(r)
    }
    /// Outgoing APS frame counter. Firmware that does not report it (EmberZNet 8.0 answers
    /// `getValue` with SL_STATUS_INVALID_PARAMETER) is given the NWK counter instead, as ZHA
    /// does. APS-secured frames almost always travel NWK-secured too, so the NWK counter is
    /// at least the APS counter except after many joins with little other traffic.
    async fn aps_counter(&mut self, network: u32) -> Result<u32> {
        let response = self.request(0xaa, vec![0x24]).await?;
        let mut bytes = response.as_slice();
        let status = self.link.status(&mut bytes)?;
        if status == 0x21 && self.link.version >= 14 {
            tracing::debug!(
                "Ember firmware does not report the APS counter; using the NWK counter"
            );
            return Ok(network);
        }
        ensure!(
            status == 0,
            "Ember value 0x24 rejected with status {status:#x}"
        );
        ensure!(
            bytes.len() == 5 && bytes[0] == 4,
            "invalid Ember value field"
        );
        Ok(number(&bytes[1..]))
    }
    async fn export_key(&mut self, kind: u8, index: u8) -> Result<Key> {
        let mut context = vec![0; 18];
        context[0] = kind;
        context[1] = index;
        let r = self.request(0x114, context).await?;
        let (status, bytes) = if self.link.version == 13 {
            ensure!(r.len() == 20, "truncated Ember key");
            (number(&r[16..]), &r[..16])
        } else {
            ensure!(
                r.len() == 38
                    && r[20] == kind
                    && r[21] == index
                    && r[22..24] == [0, 0]
                    && r[32] == 0,
                "invalid Ember exported context"
            );
            (number(&r), &r[4..20])
        };
        ensure!(status == 0, "Ember key cannot be exported");
        Key::from_bytes(bytes)
    }
    async fn network_info(&mut self) -> Result<(u8, Option<u8>, u32)> {
        let r = self.request(0x116, vec![]).await?;
        ensure!(
            r.len() == 12 && number(&r) == 0 && r[4] == 1 && r[5] <= 1,
            "invalid Ember network-key information"
        );
        Ok((r[6], (r[5] == 1).then_some(r[7]), number(&r[8..])))
    }
    async fn unsupported_tables(&mut self) -> Result<()> {
        // Transient link keys authorize an unfinished join, not an established
        // device. They expire and are deliberately excluded from durable backups.
        // Preserve persistent Green Power state by refusing unsupported occupied tables.
        for (config, command) in [(0x41, 0xc8), (0x42, 0xdd)] {
            let capacity = self.config(config).await?;
            ensure!(capacity <= 256, "Green Power table capacity exceeds bound");
            for index in 0..capacity {
                let r = self.successful(command, vec![index as u8]).await?;
                ensure!(
                    !r.is_empty() && r[0] == 0xff,
                    "occupied Green Power table requires native security support"
                );
            }
        }
        Ok(())
    }
    async fn sweep(&mut self, expected: &CoordinatorIdentity) -> Result<(Backup, Extra)> {
        ensure!(
            self.request(0x18, vec![]).await?.as_slice() == [2],
            "Ember network unavailable during capture"
        );
        let p = self.successful(0x28, vec![]).await?;
        ensure!(
            p.len() == 21 && p[0] == 1 && self.request(0x27, vec![]).await?.as_slice() == [0, 0],
            "Ember capture requires coordinator role"
        );
        self.collect(expected, &p).await
    }
    async fn collect(
        &mut self,
        expected: &CoordinatorIdentity,
        p: &[u8],
    ) -> Result<(Backup, Extra)> {
        let ieee = self.request(0x26, vec![]).await?;
        ensure!(ieee.len() == 8, "invalid Ember IEEE response");
        let mut backup = Backup {
            metadata: Metadata {
                format: "zigpy/open-coordinator-backup".into(),
                version: 1,
                source: format!("zeesm@{}", env!("CARGO_PKG_VERSION")),
                internal: None,
            },
            stack_specific: StackSpecific::default(),
            coordinator_ieee: address(&ieee)?,
            extended_pan_id: address(&p[1..9])?,
            pan_id: Hex(word(&p[9..]).to_be_bytes()),
            channel: p[12],
            channel_mask: (11..=26)
                .filter(|c| number(&p[17..]) & (1 << c) != 0)
                .collect(),
            security_level: self.config(0x0d).await?.try_into()?,
            nwk_update_id: p[16],
            network_key: NetworkKey {
                key: self.export_key(1, 0).await?,
                sequence_number: 0,
                frame_counter: 0,
            },
            devices: vec![],
        };
        ensure!(
            &backup.identity() == expected,
            "Ember backup coordinator identity changed"
        );
        let current = self.successful(0x69, vec![]).await?;
        ensure!(
            current.len() == 10 && address(&current[2..])? == backup.coordinator_ieee,
            "invalid Ember trust-center state"
        );
        let flags = word(&current);
        let root = self.export_key(2, 0).await?;
        backup.stack_specific.ezsp = Some(Ezsp {
            hashed_tclk: if flags & 0x84 == 0x84 {
                Some(Key::from_bytes(root.bytes())?)
            } else {
                None
            },
        });
        let (sequence, alternate, counter) = self.network_info().await?;
        backup.network_key.sequence_number = sequence;
        backup.network_key.frame_counter = counter;
        let alternate_network_key = match alternate {
            Some(sequence) => Some(Alternate {
                key: self.export_key(1, 1).await?,
                sequence,
            }),
            None => None,
        };
        let mut extra = Extra {
            protocol: self.link.version,
            stack_version: self.link.stack_version,
            security_flags: flags,
            extended_security_flags: word(&self.value(0x0a, 2).await?),
            trust_center_key: root,
            aps_frame_counter: self.aps_counter(counter).await?,
            alternate_network_key,
            key_table_capacity: self.config(0x1e).await?,
            child_table_capacity: self.config(0x11).await?,
            link_metadata: vec![],
            children: vec![],
            counter_bound: None,
            authentication_tokens: vec![],
            converted: false,
        };
        ensure!(
            extra.key_table_capacity <= 256 && extra.child_table_capacity <= 256,
            "Ember security tables exceed indexed capacity"
        );
        self.unsupported_tables().await?;
        let mut devices = BTreeMap::<Hex<8>, Device>::new();
        for index in 0..extra.key_table_capacity {
            let r = self.request(0x10f, vec![index as u8]).await?;
            let (status, context, key, meta) = if self.link.version == 13 {
                ensure!(r.len() == 40, "invalid legacy Ember link-key response");
                let mut context = [0; 18];
                context[0] = 4;
                context[1] = index as u8;
                context[4..12].copy_from_slice(&r[..8]);
                (number(&r[36..]), context, &r[8..24], &r[24..36])
            } else {
                ensure!(r.len() == 50, "invalid Ember link-key response");
                (number(&r), r[4..22].try_into()?, &r[22..38], &r[38..50])
            };
            if status == 0x2d {
                continue;
            }
            ensure!(status == 0, "Ember link-key export failed");
            let ieee = address(&context[4..12])?;
            let flags = word(meta);
            // A Zigbee 4.0 device's authentication token shares the key table but is not a
            // link key. EZSP has no import for it, and a device obtains its token only once,
            // at join (Zigbee PRO 2023, section 2.4.3.4.2), so it is left out and the device
            // recorded: a restore cannot give it back.
            if flags & AUTHENTICATION_TOKEN != 0 {
                ensure!(
                    ieee.valid_identity() && !extra.authentication_tokens.contains(&ieee),
                    "duplicate Ember authentication token"
                );
                extra.authentication_tokens.push(ieee);
                continue;
            }
            ensure!(
                !devices.contains_key(&ieee),
                "duplicate Ember security identity"
            );
            ensure!(word(&meta[10..]) == 0, "unexpected permanent-key lifetime");
            extra.link_metadata.push(LinkMetadata {
                index: index as u8,
                ieee,
                context: Hex(context),
                flags,
            });
            devices.insert(
                ieee,
                Device {
                    ieee_address: ieee,
                    nwk_address: None,
                    is_child: false,
                    link_key: Some(LinkKey {
                        key: Key::from_bytes(key)?,
                        rx_counter: number(&meta[6..]),
                        tx_counter: number(&meta[2..]),
                    }),
                },
            );
        }
        for index in 0..extra.child_table_capacity {
            let r = self.request(0x4a, vec![index as u8]).await?;
            let mut data = r.as_slice();
            let status = self.link.status(&mut data)?;
            if status == if self.link.version == 13 { 0x93 } else { 0x17 } {
                continue;
            }
            ensure!(
                status == 0 && data.len() == 18,
                "invalid Ember child response"
            );
            let ieee = address(&data[..8])?;
            let child = Child {
                index: index as u8,
                ieee,
                node_type: data[8],
                address: word(&data[9..]),
                phy: data[11],
                power: data[12] as i8,
                timeout: data[13],
                remaining_timeout: number(&data[14..]),
            };
            let device = devices.entry(ieee).or_insert_with(|| Device {
                ieee_address: ieee,
                nwk_address: None,
                is_child: false,
                link_key: None,
            });
            ensure!(!device.is_child, "duplicate Ember child");
            device.is_child = true;
            device.nwk_address = Some(Hex(child.address.to_be_bytes()));
            extra.children.push(child);
        }
        backup.devices = devices.into_values().collect();
        backup.validate()?;
        extra.validate(&backup)?;
        Ok((backup, extra))
    }
}
fn word(p: &[u8]) -> u16 {
    u16::from_le_bytes([p[0], p[1]])
}
fn number(p: &[u8]) -> u32 {
    u32::from_le_bytes(p[..4].try_into().unwrap())
}
fn address(p: &[u8]) -> Result<Hex<8>> {
    let mut bytes = <[u8; 8]>::try_from(p).context("invalid Ember address width")?;
    bytes.reverse();
    let a = Hex(bytes);
    ensure!(a.valid_identity(), "invalid Ember address");
    Ok(a)
}
pub async fn capture(
    config: &NetworkConfig,
    expected: &CoordinatorIdentity,
    deadline: Instant,
) -> Result<(Backup, String, Extra)> {
    tokio::time::timeout_at(deadline, async {
        let mut s = Session::open(config, deadline).await?;
        s.successful(0x17, vec![0, 0]).await?;
        while s.request(0x18, vec![]).await?.as_slice() != [2] {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (before, first) = s.sweep(expected).await?;
        let (after, second) = s.sweep(expected).await?;
        ensure!(
            crate::backup_radio::restored_matches(&before, &after) && first.preserved_by(&second),
            "Ember security state changed during capture"
        );
        s.link.close_wait(deadline).await?;
        Ok((
            after,
            format!("EZSP/{}/{:04x}", s.link.version, s.link.stack_version),
            second,
        ))
    })
    .await
    .context("Ember security capture deadline elapsed")?
}

/// Read-only target evidence: reset, IEEE and the persisted node token. Networking is never
/// initialized, so inspecting an occupied radio does not start its mesh or use counters.
pub async fn inspect(
    config: &NetworkConfig,
    deadline: Instant,
) -> Result<(String, String, Option<CoordinatorIdentity>)> {
    tokio::time::timeout_at(deadline, async {
        let mut s = Session::open(config, deadline).await?;
        ensure!(
            s.request(0x18, vec![]).await?.as_slice() == [0],
            "Ember target did not stop after reset"
        );
        let ieee = address(&s.request(0x26, vec![]).await?)?;
        let node = s.token(0x1ee64, 0, 16).await?;
        // SDK default node data: PAN 0xFFFF and unknown node type mean no persisted network.
        let identity = if node[..2] == [0xff, 0xff] && node[5] == 0 {
            None
        } else {
            ensure!(
                node[4] == 2 && node[5] == 1 && node[6..8] == [0, 0],
                "unsupported Ember persisted network role"
            );
            let mut extended = <[u8; 8]>::try_from(&node[8..16])?;
            extended.reverse();
            Some(CoordinatorIdentity {
                coordinator_ieee: ieee.external(),
                extended_pan_id: Hex(extended).external(),
                pan_id: u16::from_le_bytes([node[0], node[1]]),
            })
        };
        s.link.close_wait(deadline).await?;
        Ok((
            ieee.external(),
            format!("EZSP/{}/{:04x}", s.link.version, s.link.stack_version),
            identity,
        ))
    })
    .await
    .context("Ember inspection deadline elapsed")?
}

/// NVM3 key of the restored-EUI64 stack token (Zigbee domain 0x10000 | creator 0xE12A): blank
/// (all 0xFF) by default; an NCP built with the Token Interface component boots with an
/// address written there instead of its own. Unlike the manufacturing token it can be
/// rewritten, so the address is given back by clearing it.
const RESTORED_EUI64: u32 = 0x1e12a;
/// The radio answered that it cannot take the address: its one-time manufacturing token
/// already holds another address or has an unsupported layout. Any other adoption error,
/// such as a lost link or an elapsed deadline, leaves the outcome open and is worth retrying.
#[derive(Debug)]
pub struct AddressRefused(pub &'static str);
impl std::fmt::Display for AddressRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for AddressRefused {}
/// How a radio was given another address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adoption {
    /// The radio already answered with it.
    Already,
    /// The rewritable restored-EUI64 stack token.
    Restored,
    /// The one-time custom EUI64 manufacturing token; permanent.
    Manufacturing,
}
async fn answers(config: &NetworkConfig, ieee: Hex<8>, deadline: Instant) -> Result<bool> {
    // A new session resets the NCP, which boots with any written address.
    let mut s = Session::open(config, deadline).await?;
    let current = address(&s.request(0x26, vec![]).await?)? == ieee;
    s.link.close_wait(deadline).await?;
    Ok(current)
}
/// Gives a radio the coordinator address `ieee`: through the restored-EUI64 stack token where
/// the firmware has it, otherwise, when `permanent` allows it, through the custom EUI64
/// manufacturing token, which EmberZNet lets the host write once per chip. Either applies from
/// the reset of the next session. Refuses a manufacturing token already holding another
/// address, and firmware without the stack token when the permanent token is not allowed.
pub async fn adopt_address(
    config: &NetworkConfig,
    ieee: Hex<8>,
    permanent: bool,
    deadline: Instant,
) -> Result<Adoption> {
    tokio::time::timeout_at(deadline, async {
        let mut s = Session::open(config, deadline).await?;
        if address(&s.request(0x26, vec![]).await?)? == ieee {
            s.link.close_wait(deadline).await?;
            return Ok(Adoption::Already);
        }
        // Only a definite refusal status selects the permanent fallback: firmware without the
        // token interface answers getTokenData with a non-success status. A lost link or an
        // elapsed deadline aborts, so the switch is retried instead of burning the token.
        let mut request = RESTORED_EUI64.to_le_bytes().to_vec();
        request.extend(0u32.to_le_bytes());
        let reply = s.request(0x102, request).await?;
        let mut bytes = reply.as_slice();
        if s.link.status(&mut bytes)? == 0 {
            ensure!(
                bytes.len() == 12 && number(bytes) == 8,
                "unsupported Ember restored address token layout"
            );
            let little: Vec<u8> = ieee.0.iter().rev().copied().collect();
            s.set_token(RESTORED_EUI64, 0, &little).await?;
            s.link.close_wait(deadline).await?;
            drop(s);
            ensure!(
                answers(config, ieee, deadline).await?,
                "the radio did not take the restored address"
            );
            return Ok(Adoption::Restored);
        }
        if !permanent {
            return Err(
                AddressRefused("the radio's firmware has no rewritable address token").into(),
            );
        }
        // getMfgToken(MFG_CUSTOM_EUI_64): length, then the little-endian address.
        let token = s.request(0x0b, vec![0x0c]).await?;
        if token.len() != 9 || token[0] != 8 {
            return Err(AddressRefused("unsupported Ember custom address token").into());
        }
        if token[1..].iter().any(|b| *b != 0xff) {
            return Err(
                AddressRefused("the radio's one-time custom address is already written").into(),
            );
        }
        let mut body = vec![0x0c, 8];
        body.extend(ieee.0.iter().rev());
        s.successful(0x0c, body).await?;
        s.link.close_wait(deadline).await?;
        drop(s);
        ensure!(
            answers(config, ieee, deadline).await?,
            "the radio did not take the written address"
        );
        Ok(Adoption::Manufacturing)
    })
    .await
    .context("Ember address deadline elapsed")?
}

/// Gives a radio its own address back by clearing a restored-EUI64 stack token. Returns false
/// when the token is blank or absent; a manufacturing token cannot be cleared.
pub async fn release_address(config: &NetworkConfig, deadline: Instant) -> Result<bool> {
    tokio::time::timeout_at(deadline, async {
        let mut s = Session::open(config, deadline).await?;
        let written = match s.token(RESTORED_EUI64, 0, 8).await {
            Ok(token) => token.iter().any(|b| *b != 0xff),
            Err(_) => false,
        };
        if written {
            s.set_token(RESTORED_EUI64, 0, &[0xff; 8]).await?;
        }
        s.link.close_wait(deadline).await?;
        Ok(written)
    })
    .await
    .context("Ember address deadline elapsed")?
}

#[path = "ezsp_formation.rs"]
pub mod formation;
#[path = "ezsp_restore.rs"]
pub mod restore;

/// Capture persistent state with the NCP reset and networking left uninitialized.
/// No checkpoint is returned if firmware cannot expose its stopped counters and tables.
pub async fn capture_stopped(
    config: &NetworkConfig,
    expected: &CoordinatorIdentity,
    deadline: Instant,
    evidence: Option<crate::backup_radio::CounterEvidence>,
) -> Result<(Backup, String, Extra)> {
    tokio::time::timeout_at(deadline, async {
        let mut s = Session::open(config, deadline).await?;
        // The reset completed before the first reply; later instants only widen the bound.
        let mut reset_at = Instant::now();
        ensure!(
            s.request(0x18, vec![]).await?.as_slice() == [0],
            "Ember source did not stop after reset"
        );
        // Read the persisted network from tokens, without networkInit.
        let node = s.token(0x1ee64, 0, 16).await?;
        let management = s.token(0x1e125, 0, 8).await?;
        ensure!(
            node[4] == 2 && node[5] == 1 && node[6..8] == [0, 0] && management[4..6] == [0, 0],
            "unsupported Ember persisted network role"
        );
        let mut parameters = vec![1];
        parameters.extend(&node[8..16]);
        parameters.extend(&node[..2]);
        parameters.extend([node[2], node[3], 0, 0, 0, management[6]]);
        parameters.extend(&management[..4]);
        let response = s.request(0x69, vec![]).await?;
        let mut status = response.as_slice();
        let joined_only = s.link.version >= 14 && s.link.status(&mut status)? == 0x17;
        let (((before, first), (mut after, mut second)), network_counter, aps_counter) =
            if joined_only {
                // EmberZNet 8.0 reports its security state and counters only while networking
                // runs (approved by the user): start it briefly, capture as a live snapshot
                // does, read the counters last, then reset so networking is stopped again.
                // The bound's window runs until that reset, covering frames sent meanwhile.
                s.successful(0x17, vec![0, 0]).await?;
                while s.request(0x18, vec![]).await?.as_slice() != [2] {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                let first = s.sweep(expected).await?;
                let second = s.sweep(expected).await?;
                let (_, _, network) = s.network_info().await?;
                let aps = s.aps_counter(network).await?;
                s.link.close_wait(deadline).await?;
                drop(s);
                s = Session::open(config, deadline).await?;
                reset_at = Instant::now();
                ((first, second), network, aps)
            } else {
                let captured = (
                    s.collect(expected, &parameters).await?,
                    s.collect(expected, &parameters).await?,
                );
                let network = number(&s.value(0x23, 4).await?);
                let aps = s.aps_counter(network).await?;
                (captured, network, aps)
            };
        ensure!(
            network_counter >= after.network_key.frame_counter
                && aps_counter >= second.aps_frame_counter
                && crate::backup_radio::restored_matches(&before, &after)
                && first.preserved_by(&second)
                && s.request(0x18, vec![]).await?.as_slice() == [0],
            "Ember stopped security state changed or counters regressed"
        );
        after.network_key.frame_counter = network_counter;
        second.aps_frame_counter = aps_counter;
        let link_tx = after
            .devices
            .iter()
            .filter_map(|d| d.link_key.as_ref().map(|k| k.tx_counter))
            .max()
            .unwrap_or(0);
        second.counter_bound = evidence
            .and_then(|e| measured_bound(e, reset_at, network_counter, aps_counter.max(link_tx)));
        s.link.close_wait(deadline).await?;
        Ok((
            after,
            format!("EZSP/{}/{:04x}", s.link.version, s.link.stack_version),
            second,
        ))
    })
    .await
    .context("Ember stopped capture deadline elapsed")?
}

/// Counters a secured 2.4 GHz frame can consume per elapsed millisecond. A minimal
/// NWK-secured frame occupies at least 44 bytes (1.4 ms at 250 kbit/s) plus a 0.64 ms
/// long inter-frame space, so firmware cannot transmit more than about 490 per second.
pub(crate) const COUNTERS_PER_MS: u64 = 1;
/// Frames secured but not yet transmitted when the reset discards them. EZSP packet
/// buffer counts are 8-bit; this allowance exceeds the largest configurable pool.
pub(crate) const QUEUED_ALLOWANCE: u64 = 1024;

/// Exclusive bound on outgoing counters used before the stopped capture. Every counter
/// consumed between the closing read and the reset needed airtime or a queued buffer;
/// counters persisted across the reset are covered by the post-reset readings.
/// A prior bound is carried forward: networking stayed uninitialized since it was
/// established, and readings after this reset cover counters the firmware advanced at boot.
pub(crate) fn measured_bound(
    evidence: crate::backup_radio::CounterEvidence,
    reset_at: Instant,
    network_after: u32,
    aps_after: u32,
) -> Option<crate::backup_native_ember::CounterBound> {
    use crate::backup_radio::CounterEvidence;
    let (network, aps, margin) = match evidence {
        CounterEvidence::Closing { network, aps, at } => {
            let window = u64::try_from(reset_at.checked_duration_since(at)?.as_micros())
                .ok()?
                .div_ceil(1000);
            let margin = window
                .checked_mul(COUNTERS_PER_MS)?
                .checked_add(QUEUED_ALLOWANCE)?;
            (network, aps, margin)
        }
        // Prior bounds are exclusive; one less keeps the shared `+ 1` below exact.
        CounterEvidence::Prior(b) => (b.network.checked_sub(1)?, b.aps.checked_sub(1)?, 0),
    };
    let bound = |before: u32, after: u32| {
        u64::from(before)
            .checked_add(margin)?
            .max(u64::from(after))
            .checked_add(1)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v < u32::MAX)
    };
    Some(crate::backup_native_ember::CounterBound {
        network: bound(network, network_after)?,
        aps: bound(aps, aps_after)?,
    })
}

/// Reads outgoing counters on the owning link immediately before a graceful close.
pub async fn closing_counters(
    link: Link,
    deadline: Instant,
) -> Result<crate::backup_radio::CounterEvidence> {
    // Counters observed by these replies were current no earlier than this instant.
    let at = Instant::now();
    let mut s = Session {
        link,
        deadline,
        batch_at: at,
        requests: 0,
        background: true,
    };
    let (_, _, network) = s.network_info().await?;
    let aps = s.aps_counter(network).await?;
    Ok(crate::backup_radio::CounterEvidence::Closing { network, aps, at })
}

/// Read-only capture on the owning live link; never reset, initialize or close it.
pub async fn capture_live(
    link: Link,
    expected: &CoordinatorIdentity,
    deadline: Instant,
) -> Result<crate::backup_radio::ExportCapture> {
    tokio::time::timeout_at(deadline, async {
        let mut s = Session {
            link,
            deadline,
            batch_at: Instant::now(),
            requests: 0,
            background: true,
        };
        let (before, first) = s.sweep(expected).await?;
        let (after, second) = s.sweep(expected).await?;
        ensure!(
            crate::backup_radio::restored_matches(&before, &after) && first.preserved_by(&second),
            "Ember state changed during live capture"
        );
        ensure!(
            s.request(0x18, vec![]).await?.as_slice() == [2],
            "Ember network stopped during capture"
        );
        Ok(crate::backup_radio::ExportCapture {
            security: after,
            firmware: format!("EZSP/{}/{:04x}", s.link.version, s.link.stack_version),
            native: Some(second),
        })
    })
    .await
    .context("Ember live capture deadline elapsed")?
}

#[cfg(test)]
mod tests {
    use super::measured_bound;
    use crate::{backup_native_ember::CounterBound, backup_radio::CounterEvidence};
    use tokio::time::{Duration, Instant};

    #[test]
    fn measured_bound_covers_airtime_window_queue_and_post_reset_readings() {
        let at = Instant::now();
        let closing = CounterEvidence::Closing {
            network: 5000,
            aps: 700,
            at,
        };
        // 250 ms window: one counter per started millisecond plus the queued-frame allowance.
        let b = measured_bound(closing, at + Duration::from_micros(249_001), 5001, 701).unwrap();
        assert_eq!(
            b,
            CounterBound {
                network: 5000 + 250 + 1024 + 1,
                aps: 700 + 250 + 1024 + 1
            }
        );
        // A firmware jump at reset dominates the airtime estimate.
        let b = measured_bound(closing, at + Duration::from_millis(1), 90_000, 701).unwrap();
        assert_eq!(b.network, 90_001);
        // A reading taken after the reset is not evidence about the earlier traffic.
        assert!(measured_bound(closing, at - Duration::from_millis(1), 0, 0).is_none());
        // Bounds at the counter limit cannot be written as a restore floor.
        let high = CounterEvidence::Closing {
            network: u32::MAX - 10,
            aps: 0,
            at,
        };
        assert!(measured_bound(high, at, 0, 0).is_none());
    }

    #[test]
    fn prior_bound_is_carried_without_additional_margin() {
        let prior = CounterEvidence::Prior(CounterBound {
            network: 7000,
            aps: 900,
        });
        let at = Instant::now();
        assert_eq!(
            measured_bound(prior, at, 6000, 800).unwrap(),
            CounterBound {
                network: 7000,
                aps: 900
            }
        );
        assert_eq!(
            measured_bound(prior, at, 8000, 800).unwrap(),
            CounterBound {
                network: 8001,
                aps: 900
            }
        );
        assert!(
            measured_bound(
                CounterEvidence::Prior(CounterBound { network: 0, aps: 1 }),
                at,
                0,
                0
            )
            .is_none()
        );
    }
}
