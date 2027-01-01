"""Bindings to the pinned HA integration; imported only by patched HA."""

import asyncio
import aiohttp
from collections import defaultdict
from contextlib import suppress
from types import SimpleNamespace

from zigpy.types import EUI64

from homeassistant.const import EVENT_HOMEASSISTANT_STOP, Platform
from homeassistant.exceptions import ConfigEntryNotReady, HomeAssistantError
from homeassistant.helpers.aiohttp_client import async_get_clientsession
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers.dispatcher import async_dispatcher_send

from ..helpers import EntityData, EntityReference, SIGNAL_ADD_ENTITIES, SIGNAL_REMOVE_ENTITY, get_zha_data
from .client import Gateway, RemoteError

PLATFORMS = (Platform.SWITCH, Platform.SENSOR, Platform.BINARY_SENSOR, Platform.NUMBER)


class HAGateway(Gateway):
    async def execute(self, *args, **kwargs):
        try:
            return await super().execute(*args, **kwargs)
        except RemoteError as error:
            raise HomeAssistantError(f"zeesm: {error.code}; operation={error.operation_id or 'not received'}") from error


class DeviceProxy:
    def __init__(self, gateway_proxy, remote):
        self.gateway_proxy = gateway_proxy
        self.remote = remote
        self.device = SimpleNamespace(ieee=EUI64.convert(remote.ieee))

    @property
    def device_info(self):
        return self.remote.device_info


class GatewayProxy:
    def __init__(self, hass, config_entry, gateway):
        self.hass, self.config_entry, self.gateway = hass, config_entry, gateway
        self.device_proxies = {}
        self.ha_entity_refs = defaultdict(list)
        self.task = None
        self._unsub = gateway.subscribe(self._event)
        self._loaded = False

    def register_entity_reference(self, ha_entity_id, entity_data, remove_future):
        self.ha_entity_refs[entity_data.device_proxy.device.ieee].append(EntityReference(ha_entity_id, entity_data, remove_future))

    def remove_entity_reference(self, entity):
        ieee = entity.entity_data.device_proxy.device.ieee
        self.ha_entity_refs[ieee] = [ref for ref in self.ha_entity_refs[ieee] if ref.ha_entity_id != entity.entity_id]

    def _add(self, entity):
        device = self.gateway.devices[entity.resource_id]
        ieee = EUI64.convert(device.ieee)
        proxy = self.device_proxies.get(ieee)
        if proxy is None:
            proxy = self.device_proxies[ieee] = DeviceProxy(self, device)
        else:
            proxy.remote = device
        info = proxy.device_info
        dr.async_get(self.hass).async_get_or_create(config_entry_id=self.config_entry.entry_id,
            connections={(dr.CONNECTION_ZIGBEE, device.ieee)}, identifiers={("zha", device.ieee)},
            name=info["name"], manufacturer=info["manufacturer"], model=info["model"])
        get_zha_data(self.hass).platforms[Platform(entity.PLATFORM)].append(EntityData(entity=entity, device_proxy=proxy))
        if self._loaded:
            async_dispatcher_send(self.hass, SIGNAL_ADD_ENTITIES)

    def _event(self, kind, value):
        if kind == "entity_added":
            self._add(value)
        elif kind == "entity_removed":
            async_dispatcher_send(self.hass, f"{SIGNAL_REMOVE_ENTITY}_{value.PLATFORM}_{value.state.unique_id}")
        elif kind == "device_event":
            self.hass.bus.async_fire("zha_event", {"zeesm_event": value})

    async def shutdown(self, *_):
        self._unsub()
        await self.gateway.close()
        if self.task:
            self.task.cancel()
            with suppress(asyncio.CancelledError):
                await self.task


async def async_setup_remote(hass, config_entry):
    from .. import websocket_api
    remote = {**config_entry.data["zeesm_remote"], **config_entry.options.get("zeesm_remote", {})}
    gateway = HAGateway(async_get_clientsession(hass), remote["url"], remote["token"],
        networks=[remote["network_id"]], identity_map=remote.get("identity_map", {}))
    try:
        await gateway.connect()
    except (RemoteError, aiohttp.ClientError, OSError, ValueError, TimeoutError) as error:
        await gateway.close()
        raise ConfigEntryNotReady("zeesm remote gateway could not be synchronized") from error
    data = get_zha_data(hass)
    data.config_entry = config_entry
    proxy = data.gateway_proxy = GatewayProxy(hass, config_entry, gateway)
    config_entry.async_on_unload(proxy.shutdown)
    config_entry.async_on_unload(hass.bus.async_listen_once(EVENT_HOMEASSISTANT_STOP, proxy.shutdown))
    async def reload_entry(hass, entry):
        await hass.config_entries.async_reload(entry.entry_id)
    config_entry.async_on_unload(config_entry.add_update_listener(reload_entry))
    for entity in gateway.entities.values():
        proxy._add(entity)
    websocket_api.async_load_api(hass)
    await hass.config_entries.async_forward_entry_setups(config_entry, PLATFORMS)
    proxy._loaded = True
    async_dispatcher_send(hass, SIGNAL_ADD_ENTITIES)
    proxy.task = config_entry.async_create_background_task(hass, gateway.run(), "zeesm-zha-remote")
    return True


async def async_unload_remote(hass, config_entry):
    data = get_zha_data(hass)
    if not await hass.config_entries.async_unload_platforms(config_entry, PLATFORMS):
        return False
    if data.gateway_proxy:
        await data.gateway_proxy.shutdown()
    data.gateway_proxy = data.config_entry = None
    for platform in PLATFORMS:
        data.platforms.pop(platform, None)
    return True
