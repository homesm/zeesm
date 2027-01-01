"""Explicit remote gateway setup; credentials remain in HA config storage."""
import aiohttp
import probatio
from uuid import UUID

from homeassistant.config_entries import OptionsFlow
from homeassistant.helpers.aiohttp_client import async_get_clientsession
from homeassistant.helpers.selector import TextSelector, TextSelectorConfig, TextSelectorType

from .client import Gateway, RemoteError


def schema(defaults=None):
    defaults = defaults or {}
    return probatio.Schema({
        probatio.Required("url", default=defaults.get("url", "wss://gateway.example/api/v1/zha/ws")): str,
        probatio.Required("network_id", default=defaults.get("network_id", "")): str,
        probatio.Required("token"): TextSelector(TextSelectorConfig(type=TextSelectorType.PASSWORD)),
    })


async def check(hass, settings):
    network = str(UUID(settings["network_id"]))
    gateway = Gateway(async_get_clientsession(hass), settings["url"], settings["token"], networks=[network])
    try:
        await gateway.connect()
        if network not in gateway.networks:
            raise ValueError("network outside credential grants")
        return gateway.networks[network]["name"]
    finally:
        await gateway.close()


async def async_step_zeesm(flow, user_input=None):
    if flow.hass.config_entries.async_entries("zha", include_ignore=False):
        return flow.async_abort(reason="already_configured")
    errors = {}
    if user_input is not None:
        try:
            name = await check(flow.hass, user_input)
        except (RemoteError, aiohttp.ClientError, OSError, ValueError, TimeoutError):
            errors["base"] = "cannot_connect"
        else:
            await flow.async_set_unique_id(f"zeesm:{UUID(user_input['network_id'])}")
            flow._abort_if_unique_id_configured()
            return flow.async_create_entry(title=f"zeesm: {name}", data={"zeesm_remote": user_input})
    return flow.async_show_form(step_id="zeesm", data_schema=schema(), errors=errors)


class RemoteOptionsFlow(OptionsFlow):
    def __init__(self, entry):
        super().__init__()
        self._entry = entry

    async def async_step_init(self, user_input=None):
        settings = {**self._entry.data["zeesm_remote"], **self._entry.options.get("zeesm_remote", {})}
        errors = {}
        if user_input is not None:
            try:
                if UUID(user_input["network_id"]) != UUID(settings["network_id"]):
                    raise ValueError("network migration requires explicit identity reconciliation")
                await check(self.hass, user_input)
            except (RemoteError, aiohttp.ClientError, OSError, ValueError, TimeoutError):
                errors["base"] = "cannot_connect"
            else:
                return self.async_create_entry(title="", data={"zeesm_remote": {**settings, **user_input}})
        return self.async_show_form(step_id="init", data_schema=schema(settings), errors=errors)
