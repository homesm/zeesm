//! Explicit blank-radio formation with a durable private plan before radio writes.
use crate::{
    backup_radio::SecretBytes,
    config::NetworkConfig,
    coordinator_backup::{Hex, Key},
    model::*,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const LIMIT: usize = 4096;
/// Starts a network over: the coordinator's copy of it is erased and a fresh one created.
pub const RESET: &str = "network.reset";
/// Operations that pin a creation plan: a creation, and a reset, which creates afresh.
pub const ACTIONS: [&str; 2] = ["network.create", RESET];
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub channel: u8,
    pub pan_id: Option<u16>,
    pub extended_pan_id: Option<String>,
    /// The user confirmed erasing the other network this coordinator holds.
    #[serde(default)]
    pub erase_existing: bool,
    /// The user confirmed giving up this network's coordinator network for a fresh one; its
    /// devices must pair again. The radio must be blank, or with `erase_existing` the network it
    /// holds is erased first, as the user also confirmed.
    #[serde(default)]
    pub replace_network: bool,
}
impl Options {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (11..=26).contains(&self.channel) && self.pan_id != Some(65535),
            "invalid formation options"
        );
        if let Some(s) = &self.extended_pan_id {
            ensure!(s.len() == 18 && s.starts_with("0x"), "invalid extended PAN");
            let v = u64::from_str_radix(&s[2..], 16)?;
            ensure!(v != 0 && v != u64::MAX, "invalid extended PAN");
        }
        Ok(())
    }
    #[cfg(any(
        feature = "radio-espzb",
        feature = "radio-zhs",
        feature = "radio-ezsp",
        feature = "radio-znp",
        feature = "radio-deconz",
        feature = "radio-xbee"
    ))]
    fn matches(&self, p: &Plan) -> bool {
        self.channel == p.channel
            && self.pan_id.is_none_or(|v| v == p.pan_id)
            && self
                .extended_pan_id
                .as_ref()
                .is_none_or(|v| v.eq_ignore_ascii_case(&p.extended_pan_id.external()))
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub channel: u8,
    pub pan_id: u16,
    pub extended_pan_id: Hex<8>,
    pub network_key: Key,
}
impl Plan {
    pub fn new(o: &Options) -> Result<Self> {
        o.validate()?;
        let pan = o.pan_id.unwrap_or_else(|| rand::random_range(1..65535));
        let ext = if let Some(s) = &o.extended_pan_id {
            u64::from_str_radix(&s[2..], 16)?
        } else {
            rand::random_range(1..u64::MAX)
        };
        Ok(Self {
            channel: o.channel,
            pan_id: pan,
            extended_pan_id: Hex(ext.to_be_bytes()),
            network_key: Key::generate(),
        })
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (11..=26).contains(&self.channel)
                && self.pan_id != 65535
                && self.extended_pan_id.valid_identity(),
            "invalid private formation plan"
        );
        Ok(())
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub network_id: Uuid,
    pub operation_id: Uuid,
    pub coordinator_id: Uuid,
    pub backend: String,
    pub fingerprint: String,
    pub firmware: String,
    pub coordinator_ieee: Hex<8>,
    pub sha256: String,
    pub created_at: String,
    pub completed: bool,
}
impl Intent {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.network_id.is_nil()
                && !self.operation_id.is_nil()
                && !self.coordinator_id.is_nil()
                && ["espzb", "zhs", "ezsp", "ember", "znp", "deconz", "xbee"]
                    .contains(&self.backend.as_str())
                && self.coordinator_ieee.valid_identity()
                && self.firmware.len() <= 128
                && !self.firmware.is_empty()
                && !self.firmware.chars().any(char::is_control)
                && crate::recovery::digest_valid(&self.fingerprint)
                && crate::recovery::digest_valid(&self.sha256)
                && self.created_at.len() <= 64
                && chrono::DateTime::parse_from_rfc3339(&self.created_at).is_ok(),
            "invalid formation metadata"
        );
        Ok(())
    }
}
pub struct Record {
    pub intent: Intent,
    pub plan: Plan,
}
impl Record {
    pub fn encode(&mut self) -> Result<SecretBytes> {
        use sha2::{Digest, Sha256};
        self.plan.validate()?;
        let mut b = SecretBytes::default();
        serde_json::to_writer(&mut b, &self.plan)?;
        ensure!(b.bytes().len() <= LIMIT, "formation plan exceeds limit");
        self.intent.sha256 = hex::encode(Sha256::digest(b.bytes()));
        self.intent.validate()?;
        Ok(b)
    }
    pub fn identity(&self) -> CoordinatorIdentity {
        CoordinatorIdentity {
            coordinator_ieee: self.intent.coordinator_ieee.external(),
            extended_pan_id: self.plan.extended_pan_id.external(),
            pan_id: self.plan.pan_id,
        }
    }
}
/// The Zigbee network a coordinator holds, read from it without writing.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    pub identity: CoordinatorIdentity,
    pub channel: u8,
}
impl Held {
    /// Whether the radio holds the network `expected` names. A host-stack network that moved
    /// to another PAN identifier after a conflict keeps its coordinator and extended PAN ID.
    pub fn is(&self, backend: &str, expected: &CoordinatorIdentity) -> bool {
        self.identity == *expected
            || backend == "zhs"
                && self.identity.coordinator_ieee == expected.coordinator_ieee
                && self.identity.extended_pan_id == expected.extended_pan_id
    }
}
/// The coordinator network that values read from a radio describe: valid addresses, a PAN
/// identifier other than the broadcast one and a 2.4 GHz channel; none when they describe no
/// usable network, which attach and reset then refuse as unreadable.
#[cfg(any(
    feature = "radio-espzb",
    feature = "radio-zhs",
    feature = "radio-ezsp",
    feature = "radio-znp",
    feature = "radio-deconz",
    feature = "radio-xbee"
))]
pub(crate) fn held(ieee: u64, extended_pan_id: u64, pan_id: u16, channel: u8) -> Option<Held> {
    (![0, u64::MAX].contains(&ieee)
        && ![0, u64::MAX].contains(&extended_pan_id)
        && pan_id != u16::MAX
        && (11..=26).contains(&channel))
    .then(|| Held {
        identity: CoordinatorIdentity {
            coordinator_ieee: format!("0x{ieee:016x}"),
            extended_pan_id: format!("0x{extended_pan_id:016x}"),
            pan_id,
        },
        channel,
    })
}
pub enum Change {
    Read(Uuid),
    Begin {
        expected: i64,
        record: Box<Record>,
        operation: Box<Operation>,
        /// The receipt of the unresolved restore a fresh network replaces, ended: its pending
        /// intent is removed with the plan's pinning.
        ends_restore: Option<Box<Operation>>,
    },
    Finish {
        network: Uuid,
        operation: Box<Operation>,
        reconciliation: Option<Box<Operation>>,
        inventory: Box<Inventory>,
    },
}
impl Change {
    pub fn read_only(&self) -> bool {
        matches!(self, Self::Read(_))
    }
}
pub enum Outcome {
    Record(Option<Box<Record>>),
    Finished(Box<Inventory>),
}
pub struct Snapshot {
    pub network: Network,
    pub config: NetworkConfig,
    pub pending: Option<Intent>,
    pub deadline: tokio::time::Instant,
}
pub enum Control {
    Snapshot {
        id: Uuid,
        expected: i64,
        reply: tokio::sync::oneshot::Sender<Snapshot>,
    },
    Check {
        id: Uuid,
        expected: i64,
    },
    Begin {
        id: Uuid,
        expected: i64,
        record: Box<Record>,
        /// A fresh network replaces this record's old one once the radio proved blank.
        replace: bool,
        /// `network.reset`: whether the coordinator's network was erased (it may have been
        /// blank already); the private coordinator snapshots go with the old network.
        reset: Option<bool>,
        reply: tokio::sync::oneshot::Sender<Box<Record>>,
    },
    Finish {
        id: Uuid,
        expected: i64,
    },
}
impl Control {
    pub fn cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + if matches!(self, Self::Begin { .. }) {
                2 * LIMIT
            } else {
                0
            }
    }
}
pub fn supported(backend: &str) -> bool {
    (backend == "espzb" && cfg!(feature = "radio-espzb"))
        || (backend == "zhs" && cfg!(feature = "radio-zhs"))
        || (matches!(backend, "ezsp" | "ember") && cfg!(feature = "radio-ezsp"))
        || (backend == "znp" && cfg!(feature = "radio-znp"))
        || (backend == "deconz" && cfg!(feature = "radio-deconz"))
        || (backend == "xbee" && cfg!(feature = "radio-xbee"))
}
/// Whether `network.attach` can read the network a radio of this backend holds. The host stack
/// keeps its networks on this gateway, so its radio co-processor never holds one to take over.
pub fn attach_supported(backend: &str) -> bool {
    supported(backend) && backend != "zhs"
}
/// Whether creation reads the network key back; XBee firmware exposes `NK` as write-only.
pub fn key_readback(backend: &str) -> bool {
    backend != "xbee"
}
fn fail(code: &str, message: &str) -> ApiError {
    ApiError::new(409, code, message)
}
/// The coordinator inspected and, if blank, formed by a creation operation.
#[cfg(any(
    feature = "radio-espzb",
    feature = "radio-zhs",
    feature = "radio-ezsp",
    feature = "radio-znp",
    feature = "radio-deconz",
    feature = "radio-xbee"
))]
pub(crate) enum Radio {
    #[cfg(feature = "radio-espzb")]
    Espzb(crate::backends::espzb_formation::Session),
    #[cfg(feature = "radio-zhs")]
    Zhs(crate::backends::zhs_formation::Session),
    #[cfg(feature = "radio-znp")]
    Znp(Box<crate::backends::znp_formation::Session>),
    #[cfg(feature = "radio-deconz")]
    Deconz(crate::backends::deconz_formation::Session),
    #[cfg(feature = "radio-xbee")]
    Xbee(crate::backends::xbee_formation::Session),
    #[cfg(feature = "radio-ezsp")]
    Ember {
        inspection: crate::backends::ezsp_backup::formation::Inspection,
        config: Box<NetworkConfig>,
        expires: tokio::time::Instant,
    },
}
#[cfg(any(
    feature = "radio-espzb",
    feature = "radio-zhs",
    feature = "radio-ezsp",
    feature = "radio-znp",
    feature = "radio-deconz",
    feature = "radio-xbee"
))]
impl Radio {
    pub(crate) async fn open(
        config: &NetworkConfig,
        expires: tokio::time::Instant,
    ) -> Result<Self> {
        #[cfg(feature = "radio-znp")]
        if config.backend == "znp" {
            return Ok(Self::Znp(Box::new(
                crate::backends::znp_formation::Session::open(config, expires).await?,
            )));
        }
        #[cfg(feature = "radio-ezsp")]
        if matches!(config.backend.as_str(), "ezsp" | "ember") {
            return Ok(Self::Ember {
                inspection: crate::backends::ezsp_backup::formation::inspect(config, expires)
                    .await?,
                config: Box::new(config.clone()),
                expires,
            });
        }
        #[cfg(feature = "radio-zhs")]
        if config.backend == "zhs" {
            return Ok(Self::Zhs(
                crate::backends::zhs_formation::Session::open(config, expires).await?,
            ));
        }
        #[cfg(feature = "radio-deconz")]
        if config.backend == "deconz" {
            return Ok(Self::Deconz(
                crate::backends::deconz_formation::Session::open(config, expires).await?,
            ));
        }
        #[cfg(feature = "radio-xbee")]
        if config.backend == "xbee" {
            return Ok(Self::Xbee(
                crate::backends::xbee_formation::Session::open(config, expires).await?,
            ));
        }
        #[cfg(feature = "radio-espzb")]
        if config.backend == "espzb" {
            return Ok(Self::Espzb(
                crate::backends::espzb_formation::Session::open(config, expires).await?,
            ));
        }
        #[allow(unreachable_code)]
        Err(anyhow::anyhow!("unsupported creation backend"))
    }
    pub(crate) fn ieee(&self) -> Hex<8> {
        match self {
            #[cfg(feature = "radio-espzb")]
            Self::Espzb(s) => s.ieee,
            #[cfg(feature = "radio-zhs")]
            Self::Zhs(s) => s.ieee,
            #[cfg(feature = "radio-znp")]
            Self::Znp(s) => s.ieee,
            #[cfg(feature = "radio-deconz")]
            Self::Deconz(s) => s.ieee,
            #[cfg(feature = "radio-xbee")]
            Self::Xbee(s) => s.ieee,
            #[cfg(feature = "radio-ezsp")]
            Self::Ember { inspection, .. } => inspection.ieee,
        }
    }
    pub(crate) fn firmware(&self) -> &str {
        match self {
            #[cfg(feature = "radio-espzb")]
            Self::Espzb(s) => &s.firmware,
            #[cfg(feature = "radio-zhs")]
            Self::Zhs(s) => &s.firmware,
            #[cfg(feature = "radio-znp")]
            Self::Znp(s) => &s.firmware,
            #[cfg(feature = "radio-deconz")]
            Self::Deconz(s) => &s.firmware,
            #[cfg(feature = "radio-xbee")]
            Self::Xbee(s) => &s.firmware,
            #[cfg(feature = "radio-ezsp")]
            Self::Ember { inspection, .. } => &inspection.firmware,
        }
    }
    pub(crate) fn blank(&self) -> bool {
        match self {
            #[cfg(feature = "radio-espzb")]
            Self::Espzb(s) => s.blank,
            #[cfg(feature = "radio-zhs")]
            Self::Zhs(s) => s.blank,
            #[cfg(feature = "radio-znp")]
            Self::Znp(s) => s.blank,
            #[cfg(feature = "radio-deconz")]
            Self::Deconz(s) => s.blank,
            #[cfg(feature = "radio-xbee")]
            Self::Xbee(s) => s.blank,
            #[cfg(feature = "radio-ezsp")]
            Self::Ember { inspection, .. } => inspection.blank,
        }
    }
    /// The network an occupied radio runs as its coordinator, read without writing; none when
    /// the radio is blank or holds a network it does not run as coordinator.
    pub(crate) async fn held(&self) -> Result<Option<Held>> {
        if self.blank() {
            return Ok(None);
        }
        match self {
            #[cfg(feature = "radio-espzb")]
            Self::Espzb(s) => s.held().await,
            #[cfg(feature = "radio-zhs")]
            Self::Zhs(s) => s.held().await,
            #[cfg(feature = "radio-znp")]
            Self::Znp(s) => s.held().await,
            #[cfg(feature = "radio-deconz")]
            Self::Deconz(s) => s.held().await,
            #[cfg(feature = "radio-xbee")]
            Self::Xbee(s) => s.held().await,
            #[cfg(feature = "radio-ezsp")]
            Self::Ember { inspection, .. } => Ok(inspection.held.clone()),
        }
    }
    /// Erases another network the coordinator holds, after the user confirmed it; the radio
    /// must classify as blank afterwards. Backends without a verified erase refuse.
    async fn erase(&mut self) -> Result<()> {
        match self {
            #[cfg(feature = "radio-espzb")]
            Self::Espzb(s) => s.erase().await,
            #[cfg(feature = "radio-zhs")]
            Self::Zhs(s) => s.erase().await,
            #[cfg(feature = "radio-znp")]
            Self::Znp(s) => s.erase().await,
            #[cfg(feature = "radio-deconz")]
            Self::Deconz(s) => s.erase().await,
            #[cfg(feature = "radio-xbee")]
            Self::Xbee(s) => s.erase().await,
            #[cfg(feature = "radio-ezsp")]
            Self::Ember {
                inspection,
                config,
                expires,
            } => {
                crate::backends::ezsp_backup::formation::erase(config, *expires).await?;
                *inspection =
                    crate::backends::ezsp_backup::formation::inspect(config, *expires).await?;
                anyhow::ensure!(inspection.blank, "coordinator still holds a network");
                Ok(())
            }
            #[allow(unreachable_patterns)]
            _ => Err(anyhow::anyhow!(
                "erasing this coordinator type is not available"
            )),
        }
    }
    async fn create_or_verify<F, Fut>(&mut self, plan: &Plan, check: F) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        match self {
            #[cfg(feature = "radio-espzb")]
            Self::Espzb(s) => s.create_or_verify(plan, check).await,
            #[cfg(feature = "radio-zhs")]
            Self::Zhs(s) => s.create_or_verify(plan, check).await,
            #[cfg(feature = "radio-znp")]
            Self::Znp(s) => s.create_or_verify(plan, check).await,
            #[cfg(feature = "radio-deconz")]
            Self::Deconz(s) => s.create_or_verify(plan, check).await,
            #[cfg(feature = "radio-xbee")]
            Self::Xbee(s) => s.create_or_verify(plan, check).await,
            #[cfg(feature = "radio-ezsp")]
            Self::Ember {
                inspection,
                config,
                expires,
            } => {
                crate::backends::ezsp_backup::formation::create_or_verify(
                    config,
                    plan,
                    inspection.ieee,
                    inspection.blank,
                    *expires,
                    check,
                )
                .await
            }
        }
    }
}
#[cfg(any(
    feature = "radio-espzb",
    feature = "radio-zhs",
    feature = "radio-ezsp",
    feature = "radio-znp",
    feature = "radio-deconz",
    feature = "radio-xbee"
))]
async fn control(app: &crate::app::App, c: Control) -> ApiResult<serde_json::Value> {
    app.call(
        "admin",
        crate::app::Action::ConfigurationControl(crate::configuration_apply::Command::Formation(c)),
    )
    .await
}
#[cfg(any(
    feature = "radio-espzb",
    feature = "radio-zhs",
    feature = "radio-ezsp",
    feature = "radio-znp",
    feature = "radio-deconz",
    feature = "radio-xbee"
))]
pub(crate) async fn execute(
    app: &crate::app::App,
    id: Uuid,
    expected: i64,
    options: Options,
    reset: bool,
) -> ApiResult<()> {
    options
        .validate()
        .map_err(|_| ApiError::invalid("Invalid network creation options."))?;
    if reset && !options.replace_network {
        return Err(ApiError::invalid("Invalid network reset options."));
    }
    let (reply, receive) = tokio::sync::oneshot::channel();
    control(
        app,
        Control::Snapshot {
            id,
            expected,
            reply,
        },
    )
    .await?;
    let snapshot = receive.await.map_err(|_| ApiError::unavailable())?;
    let mut radio = Radio::open(&snapshot.config, snapshot.deadline)
        .await
        .map_err(|error| {
            tracing::warn!(network=%id, %error, "coordinator inspection failed");
            fail(
                "coordinator_inspection_failed",
                "Could not inspect coordinator; no creation writes were attempted.",
            )
        })?;
    // A reset erases only the network this record names; a pending creation is resumed with
    // `network.create`, never by a reset.
    let erased = if reset {
        let expected_identity =
            snapshot
                .network
                .coordinator_identity
                .as_ref()
                .ok_or_else(|| {
                    fail(
                        "identity_required",
                        "This network holds no Zigbee network to reset.",
                    )
                })?;
        if snapshot.pending.is_some() {
            return Err(fail(
                "creation_unresolved",
                "Reconcile network creation before resetting this network.",
            ));
        }
        let held = radio.held().await.map_err(|error| {
            tracing::warn!(network=%id, error=%format!("{error:#}"), "coordinator network read failed");
            fail(
                "coordinator_inspection_failed",
                "Could not read the network the coordinator holds; nothing was erased.",
            )
        })?;
        match held {
            None if radio.blank() => Some(false),
            None => {
                return Err(fail(
                    "coordinator_network_unreadable",
                    "The coordinator holds a network it does not run, so zeesm cannot confirm it is this one; nothing was erased.",
                ));
            }
            Some(held) if !held.is(&snapshot.config.backend, expected_identity) => {
                return Err(fail(
                    "coordinator_identity_mismatch",
                    "The coordinator holds a different Zigbee network than this one; nothing was erased.",
                ));
            }
            Some(_) => {
                control(app, Control::Check { id, expected }).await?;
                radio.erase().await.map_err(|error| {
                    tracing::warn!(network=%id, error=%format!("{error:#}"), "coordinator erase failed");
                    fail(
                        "coordinator_erase_failed",
                        "The network could not be erased from the coordinator; nothing else changed.",
                    )
                })?;
                tracing::info!(network=%id, "erased the network from its coordinator for a reset");
                Some(true)
            }
        }
    } else {
        None
    };
    let record = if let Some(pending) = snapshot.pending {
        let Outcome::Record(Some(record)) = app
            .artifacts
            .store
            .formation(Change::Read(snapshot.network.id))
            .await?
        else {
            return Err(ApiError::unavailable());
        };
        if record.intent.sha256 != pending.sha256 || !options.matches(&record.plan) {
            return Err(fail(
                "creation_plan_changed",
                "Resume creation with the original channel and identifiers.",
            ));
        }
        record
    } else {
        if !radio.blank() {
            if !options.erase_existing {
                return Err(fail(
                    "coordinator_not_blank",
                    "This coordinator still holds another Zigbee network. Confirm erasing that network from the coordinator to create this one.",
                ));
            }
            // Only with explicit confirmation, and while creation authority still holds.
            control(app, Control::Check { id, expected }).await?;
            radio.erase().await.map_err(|error| {
                tracing::warn!(network=%id, error=%format!("{error:#}"), "coordinator erase failed");
                fail(
                    "coordinator_erase_failed",
                    "The other network could not be erased from the coordinator; nothing was created.",
                )
            })?;
            tracing::info!(network=%id, "erased another network from the coordinator before creation");
        }
        let mut record = Box::new(Record {
            intent: Intent {
                network_id: snapshot.network.id,
                operation_id: id,
                coordinator_id: snapshot
                    .network
                    .coordinator_id
                    .ok_or_else(ApiError::unavailable)?,
                backend: snapshot.config.backend.clone(),
                fingerprint: crate::coordinator_recovery::fingerprint(
                    &snapshot.config,
                    snapshot.network.coordinator_id.unwrap(),
                ),
                firmware: radio.firmware().to_owned(),
                coordinator_ieee: radio.ieee(),
                sha256: String::new(),
                created_at: now(),
                completed: false,
            },
            plan: Plan::new(&options)
                .map_err(|_| ApiError::invalid("Invalid network creation options."))?,
        });
        record.encode().map_err(|_| ApiError::unavailable())?;
        let (reply, receive) = tokio::sync::oneshot::channel();
        control(
            app,
            Control::Begin {
                id,
                expected,
                record,
                replace: options.replace_network,
                reset: erased,
                reply,
            },
        )
        .await?;
        receive.await.map_err(|_| ApiError::unavailable())?
    };
    if record.intent.fingerprint
        != crate::coordinator_recovery::fingerprint(&snapshot.config, record.intent.coordinator_id)
        || record.intent.coordinator_ieee != radio.ieee()
        || record.intent.firmware != radio.firmware()
    {
        return Err(fail(
            "creation_target_changed",
            "The pending creation belongs to a different coordinator or firmware.",
        ));
    }
    radio.create_or_verify(&record.plan,||async{control(app,Control::Check{id,expected}).await.map(|_|()).map_err(|_|anyhow::anyhow!("creation authority expired"))}).await.map_err(|error|{tracing::warn!(network=%id, error=%format!("{error:#}"), "network creation unresolved");fail("creation_unresolved","Creation or independent security readback did not complete; retry the retained plan.")})?;
    control(app, Control::Finish { id, expected }).await?;
    Ok(())
}
/// Erases the network the coordinator `config` holds, with the creation session's own erase, so
/// that it classifies as blank afterwards. The caller established which network that is and
/// that the network's state is kept elsewhere.
#[cfg(any(
    feature = "radio-espzb",
    feature = "radio-zhs",
    feature = "radio-ezsp",
    feature = "radio-znp",
    feature = "radio-deconz",
    feature = "radio-xbee"
))]
pub(crate) async fn erase(config: &NetworkConfig, expires: tokio::time::Instant) -> Result<()> {
    let mut radio = Radio::open(config, expires).await?;
    if !radio.blank() {
        radio.erase().await?;
    }
    Ok(())
}
#[cfg(not(any(
    feature = "radio-espzb",
    feature = "radio-zhs",
    feature = "radio-ezsp",
    feature = "radio-znp",
    feature = "radio-deconz",
    feature = "radio-xbee"
)))]
pub(crate) async fn erase(_: &NetworkConfig, _: tokio::time::Instant) -> Result<()> {
    anyhow::bail!("no coordinator type that can be erased is compiled")
}
#[cfg(not(any(
    feature = "radio-espzb",
    feature = "radio-zhs",
    feature = "radio-ezsp",
    feature = "radio-znp",
    feature = "radio-deconz",
    feature = "radio-xbee"
)))]
pub(crate) async fn execute(
    _: &crate::app::App,
    _: Uuid,
    _: i64,
    _: Options,
    _: bool,
) -> ApiResult<()> {
    Err(fail(
        "formation_unavailable",
        "No formation backend is compiled.",
    ))
}
