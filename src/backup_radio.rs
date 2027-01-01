//! Security capture is a separate stopped-session operation, never a generic radio command.
use crate::{
    config::NetworkConfig, coordinator_backup::Backup, model::CoordinatorIdentity, radio::*,
};
use age::secrecy::{ExposeSecret, ExposeSecretMut, SecretBox};
use anyhow::{Result, ensure};
use std::io::Write;
use tokio::{net::TcpStream, time::Instant};
pub const CHUNK: usize = 1024;
/// Owned temporary plaintext is bounded and erased on release.
pub struct SecretBytes(SecretBox<Vec<u8>>);
impl Default for SecretBytes {
    fn default() -> Self {
        Self(SecretBox::new(Box::new(Vec::new())))
    }
}
impl SecretBytes {
    /// Parse borrowed secret bytes without duplicating the complete plaintext buffer.
    pub fn parse(&self) -> Result<Backup> {
        Backup::from_bytes(self.bytes())
    }
    pub fn bytes(&self) -> &[u8] {
        self.0.expose_secret()
    }
}
impl Write for SecretBytes {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if b.len() > crate::coordinator_backup::LIMIT.saturating_sub(self.bytes().len()) {
            return Err(std::io::Error::other("coordinator backup byte limit"));
        }
        self.0.expose_secret_mut().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
pub fn supported(backend: &str) -> bool {
    backend == "emulator"
}
/// Managed recovery: emulator security protocol, native Ember with a measured counter bound,
/// Z-Stack, deCONZ and ESPZB network parameters, or the host stack's own record.
pub fn restore_supported(backend: &str) -> bool {
    supported(backend)
        || cfg!(feature = "radio-ezsp") && matches!(backend, "ezsp" | "ember")
        || cfg!(feature = "radio-znp") && backend == "znp"
        || parameters(backend)
        || host_stack(backend)
}
/// Radios whose network lives in parameters their serial protocol reads and writes (deCONZ,
/// ESPZB): a capture takes the network off the air, and a restore writes the parameters and
/// forms the network again; neither holds device tables.
pub fn parameters(backend: &str) -> bool {
    cfg!(feature = "radio-deconz") && backend == "deconz"
        || cfg!(feature = "radio-espzb") && backend == "espzb"
}
/// The host stack holds the whole network on the host: its record is captured and restored
/// without a firmware writer, and its reservation bounds every counter it used.
pub fn host_stack(backend: &str) -> bool {
    cfg!(feature = "radio-zhs") && backend == "zhs"
}
/// Deletes the host-stack record of `network` from this host, its bytes overwritten first,
/// once the network lives on a radio that holds it itself: started again, the record would
/// continue from the counters it had when the network moved away. Absence is success.
pub async fn retire_host_record(network: uuid::Uuid) -> Result<()> {
    #[cfg(feature = "radio-zhs")]
    tokio::task::spawn_blocking(move || {
        crate::backends::zhs_state::remove(&crate::backends::zhs_state::path(network)?)
    })
    .await??;
    #[cfg(not(feature = "radio-zhs"))]
    let _ = network;
    Ok(())
}
/// Restore writers that run the network under its own key before their readback, so a failed
/// attempt may have transmitted: EmberZNet forms the network and its readback starts it again,
/// deCONZ connects it and ESPZB forms it. Z-Stack forms only a temporary network under a
/// random key and reads its written state back without starting it, and the host stack writes
/// its record on the host, so neither transmits under the network key while it restores.
pub fn transmits_while_restoring(backend: &str) -> bool {
    native(backend) || parameters(backend)
}
/// The outgoing counters a restore writer's completed independent readback found, attached to
/// its error when the readback differed from the record: the network frame counter and the
/// highest APS counter (the global one and every link key's), with the instant before the
/// readback began reading. deCONZ and ESPZB captures take the network off the air and give
/// their own capture rule's bound; an EmberZNet capture leaves the network running.
#[derive(Clone, Copy, Debug)]
pub struct Readback {
    pub counters: crate::backup_native_ember::CounterBound,
    pub at: Instant,
}
impl std::fmt::Display for Readback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the readback found NWK counter {} and APS counter {}",
            self.counters.network, self.counters.aps
        )
    }
}
impl Readback {
    /// The counters `actual`, a writer's readback taken from `at` on, shows: its network frame
    /// counter, and for APS the highest of `aps` and every link key's transmit counter.
    pub fn of(actual: &Backup, aps: u32, at: Instant) -> Self {
        let network = actual.network_key.frame_counter;
        let aps = actual
            .devices
            .iter()
            .filter_map(|d| d.link_key.as_ref().map(|k| k.tx_counter))
            .fold(aps, u32::max);
        Self {
            counters: crate::backup_native_ember::CounterBound { network, aps },
            at,
        }
    }
}
/// Backends whose live snapshot can be restored onto another radio of the same family and
/// whose occupied radio can be erased: the main and backup radios of a failover.
pub fn failover_supported(backend: &str) -> bool {
    cfg!(feature = "radio-ezsp") && native(backend)
}
pub fn native(backend: &str) -> bool {
    matches!(backend, "ezsp" | "ember")
}
pub fn checkpoint_supported(backend: &str) -> bool {
    export_supported(backend)
}
/// Backends whose running network can be captured over its owning session (`network.backup`
/// while ready, automatic refresh): the emulator, EmberZNet and the host stack. The others are
/// captured once stopped.
pub fn live_capture_supported(backend: &str) -> bool {
    supported(backend) || cfg!(feature = "radio-ezsp") && native(backend) || host_stack(backend)
}
pub fn export_supported(backend: &str) -> bool {
    supported(backend)
        || cfg!(feature = "radio-ezsp") && matches!(backend, "ezsp" | "ember")
        || cfg!(feature = "radio-znp") && backend == "znp"
        || parameters(backend)
        || host_stack(backend)
}
/// A captured checkpoint can drive recovery only on a backend with a restore writer, and a
/// native Ember snapshot only with a measured outgoing-counter bound.
pub fn restorable(backend: &str, native: Option<&crate::backup_native_ember::Extra>) -> bool {
    restore_supported(backend) && native.is_none_or(|n| n.counter_bound.is_some())
}
/// Evidence bounding outgoing counters a native source used before its stopped capture.
#[derive(Clone, Copy)]
pub enum CounterEvidence {
    /// Read on the owning link immediately before it was released for capture.
    Closing { network: u32, aps: u32, at: Instant },
    /// Bound of the current restorable checkpoint. No owner session has started since:
    /// every start invalidates it, and stopped captures leave networking uninitialized.
    Prior(crate::backup_native_ember::CounterBound),
}
/// Read before invalidation; carried into the next stopped capture of the same source.
pub async fn prior_evidence(
    store: &crate::storage::Store,
    network: uuid::Uuid,
) -> Option<CounterEvidence> {
    match store
        .recovery(crate::recovery::Change::Read {
            network,
            previous: false,
        })
        .await
    {
        Ok(crate::recovery::Outcome::Checkpoint(Some(c))) if c.metadata.restorable => c
            .native
            .as_ref()
            .and_then(|n| n.counter_bound)
            .map(CounterEvidence::Prior),
        _ => None,
    }
}
/// A capture stopped before reading because its measured request latency would carry it past
/// its deadline; callers report it as an elapsed deadline without waiting for it.
#[derive(Debug)]
pub struct DeadlineProjected;
impl std::fmt::Display for DeadlineProjected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("coordinator capture would exceed its deadline")
    }
}
impl std::error::Error for DeadlineProjected {}
pub struct ExportCapture {
    pub security: Backup,
    pub firmware: String,
    pub native: Option<crate::backup_native_ember::Extra>,
}
pub async fn export(
    config: &NetworkConfig,
    expected: &CoordinatorIdentity,
    deadline: Instant,
    evidence: Option<CounterEvidence>,
) -> Result<ExportCapture> {
    #[cfg(feature = "radio-ezsp")]
    if matches!(config.backend.as_str(), "ezsp" | "ember") {
        let (security, firmware, native) =
            crate::backends::ezsp_backup::capture_stopped(config, expected, deadline, evidence)
                .await?;
        return Ok(ExportCapture {
            security,
            firmware,
            native: Some(native),
        });
    }
    #[cfg(feature = "radio-znp")]
    if config.backend == "znp" {
        let (security, firmware) =
            crate::backends::znp_backup::capture_stopped(config, expected, deadline).await?;
        return Ok(ExportCapture {
            security,
            firmware,
            native: None,
        });
    }
    let _ = evidence;
    let (security, firmware) = capture(config, expected, deadline).await?;
    Ok(ExportCapture {
        security,
        firmware,
        native: None,
    })
}
pub async fn capture(
    config: &NetworkConfig,
    expected: &CoordinatorIdentity,
    deadline: Instant,
) -> Result<(Backup, String)> {
    #[cfg(feature = "radio-znp")]
    if config.backend == "znp" {
        return crate::backends::znp_backup::capture_stopped(config, expected, deadline).await;
    }
    #[cfg(feature = "radio-zhs")]
    if config.backend == "zhs" {
        return crate::backends::zhs_backup::capture_stopped(config, expected, deadline).await;
    }
    #[cfg(feature = "radio-deconz")]
    if config.backend == "deconz" {
        return crate::backends::deconz_backup::capture_stopped(config, expected, deadline).await;
    }
    #[cfg(feature = "radio-espzb")]
    if config.backend == "espzb" {
        return crate::backends::espzb_backup::capture_stopped(config, expected, deadline).await;
    }
    ensure!(
        supported(&config.backend),
        "backend security export unavailable"
    );
    tokio::time::timeout_at(deadline, async {
        let address = config
            .transport
            .strip_prefix("tcp:")
            .ok_or_else(|| anyhow::anyhow!("unsupported emulator transport"))?;
        let mut stream = TcpStream::connect(address).await?;
        stream.set_nodelay(true)?;
        write_frame(
            &mut stream,
            &Request::Hello {
                network_id: config.id,
            },
        )
        .await?;
        let Reply::Hello {
            network_id,
            identity,
            firmware,
            security_backup,
            ..
        } = read_frame(&mut stream).await?
        else {
            anyhow::bail!("invalid backup handshake")
        };
        ensure!(
            security_backup
                && network_id == config.id
                && &identity == expected
                && !firmware.is_empty()
                && firmware.len() <= 128
                && !firmware.chars().any(char::is_control),
            "backup coordinator identity changed"
        );
        let mut content = SecretBytes::default();
        let mut expected_total = None;
        loop {
            let offset = content.bytes().len();
            write_frame(&mut stream, &Request::Backup { offset }).await?;
            let Reply::Backup {
                offset: received,
                total,
                bytes,
            } = read_frame(&mut stream).await?
            else {
                anyhow::bail!("invalid backup response")
            };
            ensure!(
                received == offset
                    && (1..=crate::coordinator_backup::LIMIT).contains(&total)
                    && expected_total.is_none_or(|n| n == total)
                    && !bytes.is_empty()
                    && bytes.len() <= CHUNK
                    && offset
                        .checked_add(bytes.len())
                        .is_some_and(|end| end <= total),
                "invalid backup page"
            );
            expected_total = Some(total);
            content.write_all(&bytes)?;
            if content.bytes().len() == total {
                break;
            }
        }
        let backup = Backup::from_bytes(content.bytes())?;
        ensure!(
            &backup.identity() == expected,
            "backup contents disagree with coordinator identity"
        );
        Ok((backup, firmware))
    })
    .await
    .map_err(|_| anyhow::anyhow!("coordinator backup deadline elapsed"))?
}

/// Read-only coordinator evidence, checked again by the exclusive restore session.
#[derive(Clone)]
pub struct Inspection {
    pub revision: uuid::Uuid,
    pub network_id: Option<uuid::Uuid>,
    pub coordinator_ieee: String,
    pub identity: Option<CoordinatorIdentity>,
    pub firmware: String,
    pub security_restore: bool,
    /// Host stack: the radio co-processor address the network held on this host accepts (its
    /// coordinator address unless it was moved to another radio). `coordinator_ieee` is then
    /// the answering radio's own address. None for radios that hold their network themselves.
    pub radio: Option<String>,
}
async fn connect(config: &NetworkConfig) -> Result<TcpStream> {
    ensure!(
        supported(&config.backend),
        "backend security management unavailable"
    );
    let address = config
        .transport
        .strip_prefix("tcp:")
        .ok_or_else(|| anyhow::anyhow!("unsupported emulator transport"))?;
    let stream = TcpStream::connect(address).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}
pub async fn inspect(config: &NetworkConfig, deadline: Instant) -> Result<Inspection> {
    #[cfg(feature = "radio-znp")]
    if config.backend == "znp" {
        let found = crate::backends::znp_restore::inspect(config, deadline).await?;
        // Like native Ember, the radio carries no zeesm network UUID.
        return Ok(Inspection {
            revision: uuid::Uuid::new_v4(),
            network_id: found.identity.as_ref().map(|_| config.id),
            coordinator_ieee: found.coordinator_ieee,
            identity: found.identity,
            firmware: found.firmware,
            security_restore: found.restorable,
            radio: None,
        });
    }
    #[cfg(feature = "radio-zhs")]
    if config.backend == "zhs" {
        return crate::backends::zhs_backup::inspect(config, deadline).await;
    }
    #[cfg(feature = "radio-deconz")]
    if config.backend == "deconz" {
        let found = crate::backends::deconz_backup::inspect(config, deadline).await?;
        return Ok(Inspection {
            revision: uuid::Uuid::new_v4(),
            network_id: found.identity.as_ref().map(|_| config.id),
            coordinator_ieee: found.coordinator_ieee,
            identity: found.identity,
            firmware: found.firmware,
            security_restore: found.restorable,
            radio: None,
        });
    }
    #[cfg(feature = "radio-espzb")]
    if config.backend == "espzb" {
        let found = crate::backends::espzb_backup::inspect(config, deadline).await?;
        return Ok(Inspection {
            revision: uuid::Uuid::new_v4(),
            network_id: found.identity.as_ref().map(|_| config.id),
            coordinator_ieee: found.coordinator_ieee,
            identity: found.identity,
            firmware: found.firmware,
            security_restore: found.restorable,
            radio: None,
        });
    }
    #[cfg(feature = "radio-ezsp")]
    if native(&config.backend) {
        let (coordinator_ieee, firmware, identity) =
            crate::backends::ezsp_backup::inspect(config, deadline).await?;
        // Native radios carry no zeesm network UUID; occupied state is matched by identity.
        return Ok(Inspection {
            revision: uuid::Uuid::new_v4(),
            network_id: identity.as_ref().map(|_| config.id),
            coordinator_ieee,
            identity,
            firmware,
            security_restore: true,
            radio: None,
        });
    }
    tokio::time::timeout_at(deadline, async {
        let mut stream = connect(config).await?;
        write_frame(&mut stream, &Request::Inspect).await?;
        let Reply::RadioState {
            revision,
            network_id,
            coordinator_ieee,
            identity,
            firmware,
            security_restore,
        } = read_frame(&mut stream).await?
        else {
            anyhow::bail!("invalid coordinator state response")
        };
        ensure!(
            !revision.is_nil()
                && crate::topology::ieee(&coordinator_ieee)
                && !firmware.is_empty()
                && firmware.len() <= 128
                && !firmware.chars().any(char::is_control)
                && network_id.is_none() == identity.is_none()
                && network_id.is_none_or(|id| !id.is_nil())
                && identity
                    .as_ref()
                    .is_none_or(|id| id.coordinator_ieee == coordinator_ieee
                        && crate::topology::ieee(&id.extended_pan_id)
                        && id.pan_id != 65535),
            "invalid coordinator state evidence"
        );
        Ok(Inspection {
            revision,
            network_id,
            coordinator_ieee,
            identity,
            firmware,
            security_restore,
            radio: None,
        })
    })
    .await
    .map_err(|_| anyhow::anyhow!("coordinator inspection deadline elapsed"))?
}
/// The sizes of the tables a Z-Stack restore writes into, read without writing anything, for
/// the review of a restore, move or import onto it. Other radio types' writers check their own
/// tables: none is reported for them.
pub async fn table_capacity(
    config: &NetworkConfig,
    deadline: Instant,
) -> Result<Option<crate::coordinator_migration::TableCapacity>> {
    #[cfg(feature = "radio-znp")]
    if config.backend == "znp" {
        return crate::backends::znp_restore::capacity(config, deadline).await;
    }
    let _ = (config, deadline);
    Ok(None)
}
/// Gives a blank radio the network's coordinator address before a restore writes it, where
/// the radio can take another address and give it up again: Z-Stack's EXTADDR NV item,
/// EmberZNet's restored-EUI64 stack token. The host stack writes its coordinator address
/// itself; other radios cannot change theirs.
pub async fn adopt_address(
    config: &NetworkConfig,
    ieee: crate::coordinator_backup::Hex<8>,
    deadline: Instant,
) -> Result<()> {
    #[cfg(feature = "radio-znp")]
    if config.backend == "znp" {
        crate::backends::znp_restore::adopt_address(config, ieee, deadline).await?;
        return Ok(());
    }
    #[cfg(feature = "radio-ezsp")]
    if native(&config.backend) {
        crate::backends::ezsp_backup::adopt_address(config, ieee, false, deadline).await?;
        return Ok(());
    }
    #[cfg(feature = "radio-deconz")]
    if config.backend == "deconz" {
        crate::backends::deconz_backup::adopt_address(config, ieee, deadline).await?;
        return Ok(());
    }
    #[cfg(feature = "radio-espzb")]
    if config.backend == "espzb" {
        crate::backends::espzb_backup::adopt_address(config, ieee, deadline).await?;
        return Ok(());
    }
    if host_stack(&config.backend) {
        return Ok(());
    }
    let _ = (ieee, deadline);
    anyhow::bail!("this coordinator type cannot take another address")
}
/// Caller owns admission, recovery intent and source/target exclusion before this mutates a radio.
/// Return only after a fresh independent security readback verifies restored keys and counters.
pub async fn restore(
    config: &NetworkConfig,
    observed: &Inspection,
    backup: &Backup,
    deadline: Instant,
) -> Result<Backup> {
    restore_checked(
        config,
        observed,
        backup,
        deadline,
        uuid::Uuid::new_v4(),
        || async { Ok(()) },
    )
    .await
}
/// `operation`: the restore's operation, which a Z-Stack writer's temporary network follows
/// from ([`crate::backends::znp_restore::temporary_identity`]).
pub(crate) async fn restore_checked<F, Fut>(
    config: &NetworkConfig,
    observed: &Inspection,
    backup: &Backup,
    deadline: Instant,
    operation: uuid::Uuid,
    authorize: F,
) -> Result<Backup>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    use sha2::{Digest, Sha256};
    backup.validate()?;
    // The host stack's record keeps its coordinator address on the radio the caller chose.
    #[cfg(feature = "radio-zhs")]
    if config.backend == "zhs" {
        return crate::backends::zhs_backup::restore(config, observed, backup, deadline, authorize)
            .await;
    }
    ensure!(
        observed.security_restore
            && observed.coordinator_ieee == backup.identity().coordinator_ieee,
        "incompatible restore coordinator"
    );
    #[cfg(feature = "radio-znp")]
    if config.backend == "znp" {
        return tokio::time::timeout_at(
            deadline,
            crate::backends::znp_restore::write(config, backup, deadline, operation, authorize),
        )
        .await
        .map_err(|_| anyhow::anyhow!("coordinator restore deadline elapsed"))?;
    }
    #[cfg(not(feature = "radio-znp"))]
    let _ = operation;
    #[cfg(feature = "radio-deconz")]
    if config.backend == "deconz" {
        return crate::backends::deconz_backup::write(config, backup, deadline, authorize).await;
    }
    #[cfg(feature = "radio-espzb")]
    if config.backend == "espzb" {
        return crate::backends::espzb_backup::write(config, backup, deadline, authorize).await;
    }
    tokio::time::timeout_at(deadline, async {
        let mut content = SecretBytes::default();
        serde_json::to_writer(&mut content, backup)?;
        let mut stream = connect(config).await?;
        write_frame(&mut stream, &Request::Inspect).await?;
        let Reply::RadioState { revision, network_id, coordinator_ieee, identity, firmware, security_restore } = read_frame(&mut stream).await?
        else { anyhow::bail!("restore inspection failed") };
        ensure!(security_restore && revision == observed.revision && network_id == observed.network_id
            && coordinator_ieee == observed.coordinator_ieee && identity == observed.identity
            && firmware == observed.firmware, "coordinator state changed before restore");
        write_frame(&mut stream, &Request::RestoreBegin {
            network_id: config.id, expected_network: observed.network_id, expected_revision: observed.revision,
            coordinator_ieee: observed.coordinator_ieee.clone(), length: content.bytes().len(),
            sha256: hex::encode(Sha256::digest(content.bytes())),
        }).await?;
        ensure!(matches!(read_frame(&mut stream).await?, Reply::RestoreStatus { offset: 0, committed: false }),
            "restore reservation failed");
        let mut offset = 0;
        for chunk in content.bytes().chunks(CHUNK) {
            write_frame(&mut stream, &Request::RestoreChunk { offset, bytes: chunk.to_vec() }).await?;
            offset += chunk.len();
            ensure!(matches!(read_frame(&mut stream).await?, Reply::RestoreStatus { offset: got, committed: false } if got == offset),
                "restore page acknowledgement mismatch");
        }
        authorize().await?;
        write_frame(&mut stream, &Request::RestoreCommit).await?;
        ensure!(matches!(read_frame(&mut stream).await?, Reply::RestoreStatus { offset: got, committed: true } if got == offset),
            "restore commitment unconfirmed");
        drop(stream);
        let (actual, firmware) = capture(config, &backup.identity(), deadline).await?;
        ensure!(firmware == observed.firmware && restored_matches(backup, &actual), "restored coordinator readback mismatch");
        Ok(actual)
    }).await.map_err(|_| anyhow::anyhow!("coordinator restore deadline elapsed"))?
}

pub fn restored_matches(expected: &Backup, actual: &Backup) -> bool {
    if expected.identity() != actual.identity()
        || expected.channel != actual.channel
        || expected.channel_mask != actual.channel_mask
        || expected.security_level != actual.security_level
        || expected.nwk_update_id != actual.nwk_update_id
        || expected.network_key.sequence_number != actual.network_key.sequence_number
        || !expected.network_key.key.same(&actual.network_key.key)
        || actual.network_key.frame_counter < expected.network_key.frame_counter
        || expected.devices.len() != actual.devices.len()
    {
        return false;
    }
    let devices: std::collections::BTreeMap<_, _> =
        actual.devices.iter().map(|d| (d.ieee_address, d)).collect();
    fn same_optional(
        a: Option<&crate::coordinator_backup::Key>,
        b: Option<&crate::coordinator_backup::Key>,
    ) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        }
    }
    let host_stack = match (&expected.stack_specific.zhs, &actual.stack_specific.zhs) {
        #[cfg(feature = "radio-zhs")]
        (Some(e), Some(a)) => crate::backends::zhs_backup::extension_matches(e, a),
        #[cfg(not(feature = "radio-zhs"))]
        (Some(_), Some(_)) => false,
        (None, None) => true,
        _ => false,
    };
    if !host_stack
        || expected.stack_specific.zstack.is_some() != actual.stack_specific.zstack.is_some()
        || expected.stack_specific.ezsp.is_some() != actual.stack_specific.ezsp.is_some()
        || !same_optional(
            expected
                .stack_specific
                .zstack
                .as_ref()
                .and_then(|v| v.tclk_seed.as_ref()),
            actual
                .stack_specific
                .zstack
                .as_ref()
                .and_then(|v| v.tclk_seed.as_ref()),
        )
        || !same_optional(
            expected
                .stack_specific
                .ezsp
                .as_ref()
                .and_then(|v| v.hashed_tclk.as_ref()),
            actual
                .stack_specific
                .ezsp
                .as_ref()
                .and_then(|v| v.hashed_tclk.as_ref()),
        )
    {
        return false;
    }
    expected.devices.iter().all(|device| {
        devices.get(&device.ieee_address).is_some_and(|a| {
            a.is_child == device.is_child
                && a.nwk_address == device.nwk_address
                && match (&device.link_key, &a.link_key) {
                    (Some(k), Some(v)) => {
                        k.key.same(&v.key)
                            && v.tx_counter >= k.tx_counter
                            && v.rx_counter >= k.rx_counter
                    }
                    (None, None) => true,
                    _ => false,
                }
        })
    })
}
