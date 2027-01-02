//! Pairing-window admission: where a `network.permit_join` window opens and, with
//! `install_code`, which device's install-code key the trust center receives first. Without
//! `via` the whole network opens; `"coordinator"` opens only the coordinator; a device ID
//! opens only that router. Closing (`seconds` 0) always closes the whole network.
use super::*;

/// What the radio receives, and the router's IEEE address for a router window.
pub(super) struct Admitted {
    pub arguments: Value,
    pub router: Option<String>,
}

/// The window's length within Zigbee's limit, checked before the action's schema so that a
/// longer window is refused with its own reason.
pub(super) fn seconds(arguments: &Value) -> ApiResult<u64> {
    arguments["seconds"]
        .as_u64()
        .filter(|s| *s <= MAX_PAIRING_SECONDS)
        .ok_or_else(|| {
            ApiError::invalid(format!(
                "A pairing window lasts 0 to {MAX_PAIRING_SECONDS} seconds, the longest Zigbee allows (0 closes it); open a new window when it ends."
            ))
        })
}

impl Actor {
    pub(super) fn admit_pairing(&self, n: &Network, arguments: &Value) -> ApiResult<Admitted> {
        let seconds = seconds(arguments)?;
        let via = arguments.get("via");
        let install = arguments.get("install_code");
        let expected = 1 + usize::from(via.is_some()) + usize::from(install.is_some());
        if arguments.as_object().map_or(0, |a| a.len()) != expected {
            return Err(ApiError::invalid(
                "pairing takes only seconds, via and install_code",
            ));
        }
        let code = match install {
            None => None,
            Some(_) if seconds == 0 => {
                return Err(ApiError::invalid("Closing pairing takes no install code."));
            }
            Some(install) => Some(install_code(n, install)?),
        };
        let mut admitted = self.admit_window(n, seconds, via)?;
        if let Some(code) = code {
            admitted.arguments["install_code"] = code;
        }
        Ok(admitted)
    }
    fn admit_window(&self, n: &Network, seconds: u64, via: Option<&Value>) -> ApiResult<Admitted> {
        let network = Admitted {
            arguments: json!({"seconds":seconds,"scope":"network"}),
            router: None,
        };
        let Some(via) = via.filter(|_| seconds > 0) else {
            return Ok(network);
        };
        // A window still open elsewhere closes on every router before this one opens.
        let open = n
            .permit_join_until
            .as_deref()
            .and_then(|until| DateTime::parse_from_rfc3339(until).ok())
            .is_some_and(|until| until > Utc::now());
        if via == "coordinator" {
            return Ok(Admitted {
                arguments: json!({"seconds":seconds,"scope":"coordinator","replace":open}),
                router: None,
            });
        }
        let Some(id) = via.as_str().and_then(|v| v.parse::<Uuid>().ok()) else {
            return Err(ApiError::invalid(
                "via must be a device ID or \"coordinator\"",
            ));
        };
        if !n
            .capabilities
            .as_ref()
            .is_some_and(|c| c.permit_join_via_router)
        {
            return Err(ApiError::new(
                422,
                "unsupported_action",
                "This coordinator cannot open pairing through a single device. Open pairing on the whole network instead.",
            ));
        }
        let Some(router) = self.inventory.resources.get(&id) else {
            let message = if self.inventory.removed_resources.contains_key(&id) {
                "The selected device was removed. Choose a device that is still in this network."
            } else {
                "The selected device is unknown. Choose a device of this network."
            };
            return Err(ApiError::invalid(message));
        };
        if router.network_id != n.id {
            return Err(ApiError::invalid(
                "The selected device belongs to another network.",
            ));
        }
        if crate::topology::battery_powered(router) {
            return Err(ApiError::invalid(
                "The selected device runs on batteries and cannot let other devices join. Choose a mains-powered device such as a plug or a light.",
            ));
        }
        let Some(ieee) = router
            .external_ids
            .ieee()
            .filter(|ieee| crate::topology::ieee(ieee))
        else {
            return Err(ApiError::invalid(
                "The selected device has no network address yet.",
            ));
        };
        let role = self
            .inventory
            .topology
            .get(&n.id)
            .and_then(|map| crate::topology::role(map, ieee));
        if role == Some(crate::topology::END_DEVICE) {
            return Err(ApiError::invalid(
                "The last network map shows the selected device as an end device, which cannot let other devices join. Choose a device that the map shows as a router.",
            ));
        }
        let same =
            n.permit_join_scope == Some(PairingScope::Router) && n.permit_join_via == Some(id);
        let replace = open && !same;
        Ok(Admitted {
            arguments: json!({"seconds":seconds,"scope":"router","via":id,"replace":replace}),
            router: Some(ieee.into()),
        })
    }
}

/// Read an install code for this coordinator and return the copy its radio receives. The
/// code is untrusted text; refusals never repeat it.
fn install_code(n: &Network, install: &Value) -> ApiResult<Value> {
    let Some(support) = n.capabilities.as_ref().and_then(|c| c.install_codes) else {
        return Err(ApiError::new(
            422,
            "unsupported_action",
            crate::install_code::UNSUPPORTED,
        ));
    };
    let Some(text) = install["code"].as_str() else {
        return Err(ApiError::invalid("install_code needs the code as text"));
    };
    let code =
        crate::install_code::parse(text, install["ieee"].as_str()).map_err(ApiError::invalid)?;
    let refusal = match code.size() {
        Some(size) if size < 16 && !support.short_codes => Some(crate::install_code::LONG_ONLY),
        None if !support.link_keys => Some(crate::install_code::NO_LINK_KEYS),
        _ => None,
    };
    if let Some(message) = refusal {
        return Err(ApiError::new(422, "unsupported_action", message));
    }
    Ok(code.wire())
}
