//! Pairing windows, shared by the native backends. A window opens on the coordinator
//! itself (its own association permit), on every router through a broadcast
//! Mgmt_Permit_Joining_req to 0xFFFC, or on one router through a unicast request that the
//! router answers with a status byte. Closing always closes the whole network. Backends
//! supply the coordinator's own window and, where the firmware needs it, the trust-center
//! policy that accepts devices which routers report while the window is open. A window
//! opened with an install code first gives the trust center that one device's key.
use super::protocol::{Failure, NetworkSession, ZdoRequest};
use crate::{
    install_code::InstallCode,
    model::PairingScope,
    radio::{Command, Event},
};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant};

/// Mgmt_Permit_Joining_req.
pub const CLUSTER: u16 = 0x0036;
/// All routers and the coordinator.
pub const ROUTERS: u16 = 0xfffc;
/// Before one router opens, a close broadcast replacing an open window is relayed through
/// the mesh; each hop adds at most 64 ms of broadcast jitter (nwkcMaxBroadcastJitter).
const RELAY: Duration = Duration::from_secs(1);

/// PermitDuration, then TC_Significance 1: the request also applies to the trust center's
/// authentication policy where the receiver is the trust center.
pub fn payload(seconds: u8) -> Vec<u8> {
    vec![seconds, 1]
}

/// One admitted pairing request, as the application hands it to the radio.
#[derive(Debug, PartialEq, Eq)]
pub struct Window {
    pub seconds: u8,
    pub scope: PairingScope,
    /// The router resource ID, echoed in the result.
    pub via: Option<String>,
    /// Another window is open: close it on every router before this one opens.
    pub replace: bool,
    /// The device whose install-code key the trust center receives before the window opens.
    pub install_code: Option<InstallCode>,
}
impl Window {
    pub fn parse(arguments: &Value) -> Result<Self, Failure> {
        let seconds = arguments["seconds"]
            .as_u64()
            .filter(|s| *s <= 254)
            .ok_or_else(|| Failure::rejected("pairing lasts 0..254 seconds"))?
            as u8;
        let scope = match (seconds, arguments["scope"].as_str()) {
            (0, _) | (_, None | Some("network")) => PairingScope::Network,
            (_, Some("coordinator")) => PairingScope::Coordinator,
            (_, Some("router")) => PairingScope::Router,
            _ => return Err(Failure::rejected("unknown pairing scope")),
        };
        let via = (scope == PairingScope::Router)
            .then(|| arguments["via"].as_str().map(String::from))
            .flatten();
        if scope == PairingScope::Router && via.is_none() {
            return Err(Failure::rejected("router pairing requires the router ID"));
        }
        let install_code = match arguments.get("install_code") {
            Some(code) if seconds > 0 => {
                let invalid = || Failure::rejected("invalid install code");
                Some(InstallCode::from_wire(code).ok_or_else(invalid)?)
            }
            _ => None,
        };
        Ok(Self {
            seconds,
            scope,
            via,
            replace: seconds > 0 && arguments["replace"] == true,
            install_code,
        })
    }
    pub fn result(&self) -> Value {
        let until = (self.seconds > 0).then(|| {
            (chrono::Utc::now() + chrono::Duration::seconds(self.seconds.into())).to_rfc3339()
        });
        let mut value = json!({"permit_join_until":until,"scope":self.scope});
        if let Some(via) = &self.via {
            value["via"] = json!(via);
        }
        // Only the device's address: results are stored and returned.
        if let Some(code) = &self.install_code {
            value["install_code"] = json!({"ieee":code.ieee_text()});
        }
        value
    }
}

pub trait Pairing: NetworkSession {
    /// Open (`seconds` > 0) or close the coordinator's own association window.
    fn local_window(
        &self,
        seconds: u8,
        expires: Instant,
    ) -> impl std::future::Future<Output = Result<(), Failure>> + Send;
    /// Make the trust center accept (`seconds` > 0) or refuse new devices that routers
    /// report. Called before a window opens and after it closes; firmware that decides by
    /// itself needs nothing.
    fn trust_center(
        &self,
        _seconds: u8,
        _expires: Instant,
    ) -> impl std::future::Future<Output = Result<(), Failure>> + Send {
        async { Ok(()) }
    }
    /// Open (`seconds` > 0) or close Green Power commissioning: the sink accepts GPD
    /// commissioning while open, and the broadcast that tells every proxy to forward it goes
    /// out from the backend's commissioning task. Backends without a Green Power sink need
    /// nothing.
    fn green_power(&self, _seconds: u8) {}
    /// Give the trust center the link key for one device's install code, before its window
    /// opens. Admission sends install codes only to backends whose capabilities report
    /// support, so the default refuses.
    fn install_code(
        &self,
        _code: &InstallCode,
        _expires: Instant,
    ) -> impl std::future::Future<Output = Result<(), Failure>> + Send {
        async { Err(Failure::rejected(crate::install_code::UNSUPPORTED)) }
    }
}

/// The first radio write makes the outcome non-replayable.
async fn transmitted<T: Pairing>(
    session: &T,
    command: &Command,
    sent: &mut bool,
) -> Result<(), Failure> {
    if !*sent {
        *sent = true;
        session
            .events()
            .send(Event::Transmitted {
                id: command.id,
                network: session.network_id(),
            })
            .await
            .map_err(Failure::unknown)?;
    }
    Ok(())
}

/// Execute `network.permit_join` on a native session.
pub async fn permit_join<T: Pairing>(session: &T, command: &Command) -> Result<Value, Failure> {
    let window = Window::parse(&command.request.arguments)?;
    let (seconds, expires) = (window.seconds, command.deadline);
    let router = match window.scope {
        PairingScope::Router => {
            let ieee = command
                .ieee
                .as_deref()
                .ok_or_else(|| Failure::rejected("missing router address"))?;
            Some(session.device(ieee)?.0)
        }
        _ => None,
    };
    let mut sent = false;
    if seconds > 0 {
        if let Some(code) = &window.install_code {
            session.install_code(code, expires).await?;
            transmitted(session, command, &mut sent).await?;
        }
        session.trust_center(seconds, expires).await?;
        transmitted(session, command, &mut sent).await?;
    }
    if window.replace && window.scope != PairingScope::Network {
        session
            .zdo_broadcast(ROUTERS, CLUSTER, payload(0), expires)
            .await?;
        transmitted(session, command, &mut sent).await?;
    }
    match router {
        None => {
            session.local_window(seconds, expires).await?;
            transmitted(session, command, &mut sent).await?;
            if window.scope == PairingScope::Network {
                session
                    .zdo_broadcast(ROUTERS, CLUSTER, payload(seconds), expires)
                    .await?;
            }
        }
        Some(address) => {
            // Only the chosen router opens; the coordinator's own window stays closed.
            session.local_window(0, expires).await?;
            transmitted(session, command, &mut sent).await?;
            if window.replace {
                tokio::time::sleep_until((Instant::now() + RELAY).min(expires)).await;
            }
            let reply = session
                .zdo_request(
                    ZdoRequest {
                        ieee: None,
                        address,
                        cluster: CLUSTER,
                        payload: payload(seconds),
                    },
                    expires,
                )
                .await?;
            if reply != [0] {
                return Err(Failure::unknown("invalid permit-joining response"));
            }
        }
    }
    if seconds == 0 {
        session.trust_center(0, expires).await?;
    }
    // Green Power commissioning follows every window, whatever its scope: a GPD is
    // commissioned only by pressing it while the sink accepts. The Zigbee window is already
    // open or closed and its outcome does not wait for the proxies' broadcast, which the
    // backend's commissioning task sends and logs if it is refused or unconfirmed.
    session.green_power(seconds);
    Ok(window.result())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_code_windows_name_only_the_device_address() {
        let hex = "83fed3407a939723a5c639b26916d505c3b5";
        let code = json!({"ieee":"0x00124b00aabbccdd","code":hex});
        let arguments = json!({"seconds":60,"scope":"network","install_code":code});
        let window = Window::parse(&arguments).unwrap();
        let parsed = window.install_code.as_ref().unwrap();
        assert_eq!(parsed.ieee, 0x0012_4b00_aabb_ccdd);
        assert!(!format!("{window:?}").contains("83fed340"));
        let result = window.result();
        let named = json!({"ieee":"0x00124b00aabbccdd"});
        assert_eq!(result["install_code"], named);
        assert!(!result.to_string().contains("83fed340"));
        // A changed CRC is refused; closing ignores the code.
        let mut bad = arguments.clone();
        bad["install_code"]["code"] = json!("83fed3407a939723a5c639b26916d505c3b4");
        assert!(Window::parse(&bad).is_err());
        bad["seconds"] = json!(0);
        assert_eq!(Window::parse(&bad).unwrap().install_code, None);
    }

    #[test]
    fn closing_always_applies_to_the_whole_network() {
        let arguments = json!({"seconds":0,"scope":"router","via":"x","replace":true});
        let window = Window::parse(&arguments).unwrap();
        assert_eq!(window.scope, PairingScope::Network);
        assert_eq!(window.via, None);
        assert!(!window.replace);
        let result = window.result();
        assert!(result["permit_join_until"].is_null());
        assert_eq!(result["scope"], "network");
        assert!(result.get("via").is_none());
    }

    #[test]
    fn router_windows_name_their_router_and_reject_missing_ones() {
        let arguments = json!({"seconds":60,"scope":"router","via":"r"});
        let window = Window::parse(&arguments).unwrap();
        assert_eq!(window.scope, PairingScope::Router);
        let result = window.result();
        assert_eq!(result["scope"], "router");
        assert_eq!(result["via"], "r");
        assert!(result["permit_join_until"].is_string());
        assert!(Window::parse(&json!({"seconds":60,"scope":"router"})).is_err());
        assert!(Window::parse(&json!({"seconds":255})).is_err());
        assert!(Window::parse(&json!({"seconds":60,"scope":"everywhere"})).is_err());
        let network = Window::parse(&json!({"seconds":60})).unwrap();
        assert_eq!(network.scope, PairingScope::Network);
        assert_eq!(payload(60), vec![60, 1]);
    }
}
