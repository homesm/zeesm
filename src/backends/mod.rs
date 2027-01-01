#[cfg(feature = "radio-ezsp")]
pub mod ash_link;
#[cfg(feature = "radio-ezsp")]
pub mod ash_wire;
mod bindings;
#[cfg(feature = "radio-deconz")]
pub mod deconz_backup;
#[cfg(feature = "radio-deconz")]
pub mod deconz_formation;
#[cfg(feature = "radio-deconz")]
pub mod deconz_link;
#[cfg(feature = "radio-deconz")]
pub mod deconz_wire;
mod discovery;
mod generic;
#[cfg(feature = "green-power")]
pub mod green_power;
mod groups;
pub mod indication;
mod interview;
pub mod pairing;
pub mod protocol;
mod reconcile;
mod reporting;
mod scene_fields;
mod scenes;
pub mod status_names;
mod topology;
/// The Touchlink procedure the Inter-PAN drivers share.
#[cfg(any(
    feature = "radio-znp",
    feature = "radio-ezsp",
    feature = "radio-espzb",
    feature = "radio-zhs"
))]
pub(crate) mod touchlink;
#[cfg(feature = "radio-xbee")]
pub mod xbee;
#[cfg(feature = "radio-xbee")]
pub mod xbee_formation;
#[cfg(feature = "radio-xbee")]
pub mod xbee_link;
#[cfg(feature = "radio-xbee")]
pub mod xbee_session;
#[cfg(feature = "radio-xbee")]
pub mod xbee_wire;
pub mod zcl;
#[cfg(feature = "radio-znp")]
pub mod znp;
#[cfg(feature = "radio-znp")]
pub mod znp_backup;
#[cfg(feature = "radio-znp")]
pub mod znp_formation;
#[cfg(feature = "radio-znp")]
pub mod znp_link;
#[cfg(feature = "radio-znp")]
pub mod znp_restore;
#[cfg(feature = "radio-znp")]
pub mod znp_session;
#[cfg(feature = "radio-znp")]
pub mod znp_touchlink;
#[cfg(feature = "radio-znp")]
pub mod znp_wire;
pub fn available() -> Vec<&'static str> {
    std::iter::once("emulator")
        .chain(cfg!(feature = "radio-znp").then_some("znp"))
        .chain(cfg!(feature = "radio-xbee").then_some("xbee"))
        .chain(cfg!(feature = "radio-deconz").then_some("deconz"))
        .chain(cfg!(feature = "radio-ezsp").then_some("ezsp"))
        .chain(cfg!(feature = "radio-ezsp").then_some("ember"))
        .chain(cfg!(feature = "radio-espzb").then_some("espzb"))
        .chain(cfg!(feature = "radio-zhs").then_some("zhs"))
        .collect()
}

#[cfg(any(
    feature = "radio-xbee",
    feature = "radio-deconz",
    feature = "radio-ezsp",
    feature = "radio-espzb",
    feature = "radio-zhs"
))]
pub mod aps;
#[cfg(any(
    feature = "radio-xbee",
    feature = "radio-deconz",
    feature = "radio-ezsp",
    feature = "radio-espzb",
    feature = "radio-zhs"
))]
mod channel;
#[cfg(any(
    feature = "radio-znp",
    feature = "radio-xbee",
    feature = "radio-deconz",
    feature = "radio-ezsp",
    feature = "radio-espzb",
    feature = "radio-zhs"
))]
pub(crate) mod dispatch;
#[cfg(any(
    feature = "radio-znp",
    feature = "radio-xbee",
    feature = "radio-deconz",
    feature = "radio-ezsp",
    feature = "radio-espzb",
    feature = "radio-zhs"
))]
pub(crate) mod interview_jobs;
/// The interview queue the Z-Stack and EmberZNet frame observers share.
#[cfg(any(feature = "radio-znp", feature = "radio-ezsp"))]
pub(crate) mod interview_queue;
#[cfg(any(
    feature = "radio-znp",
    feature = "radio-xbee",
    feature = "radio-deconz",
    feature = "radio-ezsp",
    feature = "radio-espzb",
    feature = "radio-zhs"
))]
pub mod replies;
#[cfg(any(
    feature = "radio-xbee",
    feature = "radio-deconz",
    feature = "radio-ezsp",
    feature = "radio-espzb",
    feature = "radio-zhs",
    feature = "radio-znp"
))]
mod turns;

#[cfg(feature = "radio-deconz")]
pub mod deconz;
#[cfg(feature = "radio-deconz")]
pub mod deconz_session;

#[cfg(feature = "radio-ezsp")]
pub mod ezsp;
#[cfg(feature = "radio-ezsp")]
pub mod ezsp_link;
#[cfg(feature = "radio-ezsp")]
pub mod ezsp_scan;
#[cfg(feature = "radio-ezsp")]
pub mod ezsp_session;
#[cfg(feature = "radio-ezsp")]
pub mod ezsp_touchlink;

#[cfg(feature = "radio-espzb")]
pub mod espzb;
#[cfg(feature = "radio-espzb")]
pub mod espzb_link;
#[cfg(feature = "radio-espzb")]
pub mod espzb_session;
#[cfg(feature = "radio-espzb")]
pub mod espzb_touchlink;
#[cfg(feature = "radio-espzb")]
pub mod espzb_wire;

#[cfg(feature = "radio-espzb")]
pub mod espzb_backup;
#[cfg(feature = "radio-espzb")]
pub mod espzb_formation;

#[cfg(feature = "radio-ezsp")]
pub mod ezsp_backup;
#[cfg(feature = "radio-zhs")]
pub mod green_power_proxy;
#[cfg(feature = "radio-zhs")]
pub mod zhs;
#[cfg(feature = "radio-zhs")]
pub mod zhs_backup;
#[cfg(feature = "radio-zhs")]
pub mod zhs_formation;
#[cfg(feature = "radio-zhs")]
pub mod zhs_scan;
#[cfg(feature = "radio-zhs")]
pub mod zhs_session;
#[cfg(feature = "radio-zhs")]
pub mod zhs_state;
#[cfg(feature = "radio-zhs")]
pub mod zhs_touchlink;
