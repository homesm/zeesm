//! `network.attach`: take over the Zigbee network a stopped network's coordinator already holds.
//! The radio is read through the exclusive management session creation uses, without writing to
//! it; the network then records the coordinator's identity, channel and firmware.
use crate::{config::NetworkConfig, formation::Held, model::*};
use tokio::sync::oneshot;
use uuid::Uuid;

pub const ACTION: &str = "network.attach";

pub struct Snapshot {
    pub network: Network,
    pub config: NetworkConfig,
    pub deadline: tokio::time::Instant,
}
/// What the coordinator answered: its own address and firmware, and the network it runs as
/// coordinator (none when it is blank).
pub struct Found {
    pub coordinator_ieee: String,
    pub firmware: String,
    pub held: Option<Held>,
}
pub enum Control {
    Snapshot {
        id: Uuid,
        expected: i64,
        reply: oneshot::Sender<Snapshot>,
    },
    Finish {
        id: Uuid,
        expected: i64,
        check_only: bool,
        found: Box<Found>,
    },
}
impl Control {
    pub fn cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + match self {
                Self::Finish { found, .. } => {
                    std::mem::size_of::<Found>()
                        + found.coordinator_ieee.len()
                        + found.firmware.len()
                        + 64
                }
                Self::Snapshot { .. } => 0,
            }
    }
}
/// The operation result: what the coordinator holds and whether this network took it over.
pub fn result(network: Uuid, found: &Found, adopted: bool) -> serde_json::Value {
    serde_json::json!({
        "network_id": network,
        "coordinator_ieee": found.coordinator_ieee,
        "firmware": found.firmware,
        "network": found.held.as_ref().map(|h| serde_json::json!({
            "pan_id": h.identity.pan_id,
            "extended_pan_id": h.identity.extended_pan_id,
            "channel": h.channel,
        })),
        "adopted": adopted,
    })
}
#[cfg(any(
    feature = "radio-espzb",
    feature = "radio-zhs",
    feature = "radio-ezsp",
    feature = "radio-znp",
    feature = "radio-deconz",
    feature = "radio-xbee"
))]
fn fail(code: &str, message: &str) -> ApiError {
    ApiError::new(409, code, message)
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
        crate::app::Action::ConfigurationControl(crate::configuration_apply::Command::Attach(c)),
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
    check_only: bool,
) -> ApiResult<()> {
    let (reply, receive) = oneshot::channel();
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
    let inspection_failed = |error: anyhow::Error| {
        tracing::warn!(network=%snapshot.network.id, error=%format!("{error:#}"), "coordinator inspection failed");
        fail(
            "coordinator_inspection_failed",
            "Could not read the coordinator; nothing was changed.",
        )
    };
    let radio = crate::formation::Radio::open(&snapshot.config, snapshot.deadline)
        .await
        .map_err(inspection_failed)?;
    let held = radio.held().await.map_err(inspection_failed)?;
    if held.is_none() && !radio.blank() {
        return Err(fail(
            "coordinator_network_unreadable",
            "The coordinator holds a network it does not run as coordinator, so there is nothing to take over; nothing was changed.",
        ));
    }
    if held.is_none() && !check_only {
        return Err(fail(
            "coordinator_blank",
            "The coordinator holds no Zigbee network. Create one on it, or restore a backup.",
        ));
    }
    let found = Box::new(Found {
        coordinator_ieee: radio.ieee().external(),
        firmware: radio.firmware().to_owned(),
        held,
    });
    drop(radio);
    control(
        app,
        Control::Finish {
            id,
            expected,
            check_only,
            found,
        },
    )
    .await?;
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
pub(crate) async fn execute(_: &crate::app::App, _: Uuid, _: i64, _: bool) -> ApiResult<()> {
    Err(ApiError::new(
        422,
        "attach_unavailable",
        "No radio driver that can take over a network is compiled.",
    ))
}
