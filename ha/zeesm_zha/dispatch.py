"""Translate declared HA management calls; reject unsupported radio operations."""
from homeassistant.exceptions import HomeAssistantError, ServiceValidationError
from ..helpers import get_zha_data

SUPPORTED = {"zha/devices", "zha/device", "zha/groups", "zha/group", "zha/devices/permit"}


def proxy(hass):
    data = get_zha_data(hass)
    if data.config_entry and "zeesm_remote" in data.config_entry.data:
        return data.gateway_proxy
    return None


def device_info(gateway_proxy, device):
    refs = gateway_proxy.ha_entity_refs.get(device.device.ieee, ())
    return {**device.device_info, "active_coordinator": False,
            "available": device.remote.resource["availability"] == "online",
            "entities": [{"entity_id": ref.ha_entity_id, "name": device.device_info["name"]} for ref in refs],
            "neighbors": [], "routes": [], "lqi": None, "rssi": None,
            "zeesm_resource_id": device.remote.resource["id"]}


async def permit(gateway_proxy, data):
    if any(data.get(key) is not None for key in ("ieee", "source_ieee", "install_code", "qr_code")):
        raise HomeAssistantError("zeesm: targeted/install-code pairing is not supported by this gateway contract")
    network = gateway_proxy.config_entry.data["zeesm_remote"]["network_id"]
    return await gateway_proxy.gateway.execute({"kind":"network","id":network}, "network.permit_join", {"seconds":data["duration"]}, manage=True)


async def websocket(hass, connection, msg):
    gateway_proxy = proxy(hass)
    if gateway_proxy is None:
        return False
    try:
        kind = msg["type"]
        if kind == "zha/devices":
            result = [device_info(gateway_proxy, d) for d in gateway_proxy.device_proxies.values()]
        elif kind == "zha/device":
            device = gateway_proxy.device_proxies.get(msg["ieee"])
            if device is None:
                connection.send_error(msg["id"], "not_found", "ZHA device not found")
                return True
            result = device_info(gateway_proxy, device)
        elif kind in ("zha/groups", "zha/group"):
            # Canonical membership is retained in the result for recovery diagnostics.
            groups = [{"group_id": g["zigbee_group_id"], "name": g["name"], "members": g["members"], "zeesm_group": g}
                      for g in gateway_proxy.gateway.groups.values()]
            result = groups if kind == "zha/groups" else next((g for g in groups if g["group_id"] == msg["group_id"]), None)
        elif kind == "zha/devices/permit":
            await permit(gateway_proxy, msg)
            result = None
        else:
            connection.send_error(msg["id"], "not_supported", "This ZHA management operation has no declared zeesm mapping")
            return True
        connection.send_result(msg["id"], result)
    except (HomeAssistantError, KeyError, ValueError) as error:
        connection.send_error(msg["id"], "zeesm_error", str(error))
    return True


async def service(call):
    gateway_proxy = proxy(call.hass)
    if gateway_proxy is None:
        return False
    if call.service == "permit":
        await permit(gateway_proxy, call.data)
        return True
    raise ServiceValidationError("This ZHA service has no declared zeesm mapping")
