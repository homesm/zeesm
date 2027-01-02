//! Ember creation is a separate exclusive management session, never implicit attach. The
//! radio is classified from its persisted node token without initializing networking, so
//! inspecting an occupied radio never starts its mesh; only a positively blank radio is formed.
use super::{Session, address};
use crate::{config::NetworkConfig, coordinator_backup::Hex, formation::Plan};
use anyhow::{Context, Result, ensure};
use tokio::time::{Duration, Instant};

/// Initial security for a new network, as Silicon Labs host stacks form one: well-known global
/// trust-center link key behavior with a hashed (random) trust-center key, required encrypted
/// key transport, the coordinator as trust center and fresh frame counters left untouched.
const SECURITY_FLAGS: u16 = 0x0100 // have preconfigured key
    | 0x0800 // require encrypted key
    | 0x0004 // trust center global link key
    | 0x0200 // have network key
    | 0x1000 // no frame counter reset
    | 0x0040 // have trust center EUI64
    | 0x0084; // trust center uses hashed link key
const STACK_PROFILE: u8 = 0x0c;
const SECURITY_LEVEL: u8 = 0x0d;
/// Transmit power used at formation; the managed transmit-power setting applies afterwards.
const FORMATION_POWER_DBM: u8 = 8;

pub struct Inspection {
    pub ieee: Hex<8>,
    pub firmware: String,
    pub blank: bool,
    /// The persisted network of an occupied radio that is its coordinator.
    pub held: Option<crate::formation::Held>,
}

/// The radio's address, whether it is blank, and the network it persisted as coordinator,
/// all read from its tokens without initializing networking.
async fn classify(s: &mut Session) -> Result<(Hex<8>, bool, Option<crate::formation::Held>)> {
    ensure!(
        s.request(0x18, vec![]).await?.as_slice() == [0],
        "Ember coordinator did not stop after reset"
    );
    let ieee = address(&s.request(0x26, vec![]).await?)?;
    let node = s.token(0x1ee64, 0, 16).await?;
    // SDK default node data: PAN 0xFFFF and an unknown node type mean no persisted network.
    let blank = node[..2] == [0xff, 0xff] && node[5] == 0;
    tracing::debug!(node = %hex::encode(&node[..8]), blank, "Ember persisted node data");
    if blank {
        return Ok((ieee, blank, None));
    }
    ensure!(
        node[4] == 2 && node[5] == 1,
        "unsupported Ember persisted network role (node data {})",
        hex::encode(&node[..8])
    );
    // Node data: PAN identifier, transmit power, channel, stack profile, node type, network
    // address, then the extended PAN ID, all little-endian.
    let held = if node[6..8] == [0, 0] {
        let mut extended = <[u8; 8]>::try_from(&node[8..16])?;
        extended.reverse();
        crate::formation::held(
            u64::from_be_bytes(ieee.0),
            u64::from_be_bytes(extended),
            u16::from_le_bytes([node[0], node[1]]),
            node[3],
        )
    } else {
        None
    };
    Ok((ieee, blank, held))
}

pub async fn inspect(config: &NetworkConfig, expires: Instant) -> Result<Inspection> {
    ensure!(
        matches!(config.backend.as_str(), "ezsp" | "ember"),
        "unsupported creation backend"
    );
    tokio::time::timeout_at(expires, async {
        let mut s = Session::open(config, expires).await?;
        let (ieee, blank, held) = classify(&mut s).await?;
        let firmware = format!("EZSP/{}/{:04x}", s.link.version, s.link.stack_version);
        tracing::debug!(%firmware, version = ?crate::firmware_label::label(&firmware), blank, "Ember creation inspection");
        s.link.close_wait(expires).await?;
        Ok(Inspection {
            ieee,
            firmware,
            blank,
            held,
        })
    })
    .await
    .map_err(|_| anyhow::anyhow!("Ember inspection deadline elapsed"))?
}

/// Erases the network an occupied radio holds, after the user confirmed it: factory-resets
/// network tokens (EZSP 13 and later), clears the key table, then leaves any network that
/// still starts. Succeeds only when a fresh inspection proves the radio blank.
pub async fn erase(config: &NetworkConfig, expires: Instant) -> Result<()> {
    ensure!(
        matches!(config.backend.as_str(), "ezsp" | "ember"),
        "unsupported erase backend"
    );
    tokio::time::timeout_at(expires, async {
        let mut s = Session::open(config, expires).await?;
        if s.link.version >= 13 {
            // tokenFactoryReset(excludeOutgoingFrameCounter=false, excludeBootCounter=false)
            s.request(0x77, vec![0, 0])
                .await
                .context("token factory reset")?;
        }
        s.successful(0xb1, vec![])
            .await
            .context("clear key table")?;
        s.link.close_wait(expires).await?;
        drop(s);
        // A network that survives the token reset still starts; leave it.
        let mut s = Session::open(config, expires).await?;
        let r = s.request(0x17, vec![0, 0]).await?;
        let mut bytes = r.as_slice();
        if s.link.status(&mut bytes)? == 0 {
            while s.request(0x18, vec![]).await?.as_slice() != [2] {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let options = if s.link.version >= 14 {
                vec![0]
            } else {
                vec![]
            };
            s.successful(0x20, options).await.context("leave network")?;
            while s.request(0x18, vec![]).await?.as_slice() != [0] {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        s.link.close_wait(expires).await?;
        drop(s);
        let mut s = Session::open(config, expires).await?;
        let (_, blank, _) = classify(&mut s).await?;
        s.link.close_wait(expires).await?;
        ensure!(
            blank,
            "Ember coordinator still holds a network after erasing"
        );
        Ok(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("Ember erase deadline elapsed"))?
}

/// Forms the planned network on a still-blank radio, or verifies an occupied radio against the
/// retained plan, then checks identity and security through an independent capture.
pub async fn create_or_verify<F, Fut>(
    config: &NetworkConfig,
    plan: &Plan,
    ieee: Hex<8>,
    blank: bool,
    expires: Instant,
    check: F,
) -> Result<()>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    plan.validate()?;
    check().await?;
    tokio::time::timeout_at(expires, async {
        if blank {
            let mut s = Session::open(config, expires).await?;
            let (current, still_blank, _) = classify(&mut s).await?;
            ensure!(current == ieee, "Ember coordinator changed");
            ensure!(still_blank, "Ember coordinator is no longer blank");
            check().await?;
            // Zigbee PRO stack profile and standard security level. These are runtime
            // configuration values; formation persists them into the network.
            for (id, value) in [(STACK_PROFILE, 2u16), (SECURITY_LEVEL, 5)] {
                let mut body = vec![id];
                body.extend(value.to_le_bytes());
                ensure!(
                    s.successful(0x53, body)
                        .await
                        .context("set stack configuration")?
                        .is_empty(),
                    "invalid Ember configuration acknowledgement"
                );
            }
            let mut initial = SECURITY_FLAGS.to_le_bytes().to_vec();
            initial.extend(crate::coordinator_backup::Key::generate().bytes());
            initial.extend(plan.network_key.bytes());
            initial.push(0);
            initial.extend(ieee.0.iter().rev());
            ensure!(
                s.successful(0x68, initial)
                    .await
                    .context("set initial security state")?
                    .is_empty(),
                "invalid Ember initial security acknowledgement"
            );
            check().await?;
            let mut parameters: Vec<u8> = plan.extended_pan_id.0.iter().rev().copied().collect();
            parameters.extend(plan.pan_id.to_le_bytes());
            parameters.extend([FORMATION_POWER_DBM, plan.channel, 0, 0, 0, 0]);
            parameters.extend((1u32 << plan.channel).to_le_bytes());
            ensure!(
                s.successful(0x1e, parameters)
                    .await
                    .context("form network")?
                    .is_empty(),
                "Ember formation acknowledgement invalid"
            );
            while s.request(0x18, vec![]).await?.as_slice() != [2] {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            s.link.close_wait(expires).await?;
        }
        check().await?;
        verify(config, plan, ieee, expires)
            .await
            .context("independent formation readback")
    })
    .await
    .map_err(|_| anyhow::anyhow!("Ember creation deadline elapsed"))?
}

/// Reads the formed network back on a fresh session: coordinator role and address, IEEE,
/// identity, channel, trust center and network key. Outgoing counters and device tables are
/// backup state, which some firmware (EmberZNet 8.0 for the APS counter) does not report.
async fn verify(config: &NetworkConfig, plan: &Plan, ieee: Hex<8>, expires: Instant) -> Result<()> {
    let mut s = Session::open(config, expires).await?;
    s.successful(0x17, vec![0, 0])
        .await
        .context("network init")?;
    while s.request(0x18, vec![]).await?.as_slice() != [2] {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let p = s.successful(0x28, vec![]).await?;
    ensure!(
        p.len() == 21 && p[0] == 1 && s.request(0x27, vec![]).await?.as_slice() == [0, 0],
        "formed network is not a coordinator at address 0x0000"
    );
    ensure!(
        address(&s.request(0x26, vec![]).await?)? == ieee,
        "coordinator IEEE changed"
    );
    ensure!(
        address(&p[1..9])? == plan.extended_pan_id
            && super::word(&p[9..]) == plan.pan_id
            && p[12] == plan.channel,
        "formed network identity differs from plan"
    );
    let current = s.successful(0x69, vec![]).await?;
    ensure!(
        current.len() == 10 && address(&current[2..])? == ieee,
        "trust center is not this coordinator"
    );
    ensure!(
        s.export_key(1, 0).await?.same(&plan.network_key),
        "formed network key differs from plan"
    );
    s.link.close_wait(expires).await?;
    Ok(())
}
