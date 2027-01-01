"""Bounded device/entity facades. Zigbee interpretation remains in the daemon."""

from dataclasses import dataclass, fields, replace
from types import SimpleNamespace
from typing import Any, Callable


@dataclass(frozen=True, slots=True)
class EntityState:
    unique_id: str
    available: bool = False
    primary: bool = False
    fallback_name: str | None = None
    entity_category: str | None = None
    entity_registry_enabled_default: bool = True
    translation_key: str | None = None
    translation_placeholders: dict | None = None
    device_class: str | None = None
    state_class: str | None = None
    unit: str | None = None
    suggested_display_precision: int | None = None
    is_on: bool | None = None
    native_value: float | None = None
    mode: str = "slider"
    native_min_value: float = 0
    native_max_value: float = 254
    native_step: float = 1
    native_unit_of_measurement: str | None = None
    extra_state_attribute_names: tuple = ()

    @property
    def extra_state_attributes(self):
        return {}


class Entity:
    """Presentation object consumed by HA's existing ZHA entity wrappers."""

    icon = None
    entity_description = None

    def __init__(self, gateway, resource: dict, descriptor: dict, unique_id: str):
        self.gateway = gateway
        self.resource_id = resource["id"]
        self.descriptor = descriptor
        self.PLATFORM = descriptor["domain"]
        self.identifiers = SimpleNamespace(unique_id=unique_id)
        self.device_class = descriptor["device_class"]
        self._listeners: list[Callable] = []
        self.state = EntityState(
            unique_id=unique_id,
            fallback_name=descriptor["role"].replace(":", " "),
            device_class=self.device_class,
            state_class="measurement" if self.PLATFORM == "sensor" else None,
            unit=descriptor["unit"],
            native_unit_of_measurement=descriptor["unit"],
        )

    def update(self, resource: dict | None, observation: dict | None, connected: bool):
        observation = observation or {}
        available = bool(connected and resource and resource["availability"] == "online"
                         and resource["zha"]["exposed"] and not observation.get("stale", True))
        value = observation.get("value") if observation.get("quality") == "known" else None
        if self.PLATFORM in ("switch", "binary_sensor"):
            if value is not None and not isinstance(value, bool):
                raise ValueError("invalid boolean observation")
            next_state = replace(self.state, available=available, is_on=value)
        else:
            if value is not None and (isinstance(value, bool) or not isinstance(value, (int, float))):
                raise ValueError("invalid numeric observation")
            next_state = replace(self.state, available=available, native_value=value)
        diff = {f.name: getattr(next_state, f.name) for f in fields(next_state)
                if getattr(self.state, f.name) != getattr(next_state, f.name)}
        self.state = next_state
        if diff:
            event = SimpleNamespace(state_diff=diff)
            for callback in tuple(self._listeners):
                callback(event)

    def subscribe_state(self, callback: Callable):
        if len(self._listeners) >= 64:
            raise ValueError("entity listener budget exhausted")
        self._listeners.append(callback)
        callback(SimpleNamespace(state_diff={f.name: getattr(self.state, f.name) for f in fields(self.state)}))

        def unsubscribe():
            if callback in self._listeners:
                self._listeners.remove(callback)
        return unsubscribe

    def disable(self):
        """HA disabling presentation does not disable a shared physical device."""

    async def async_update(self):
        return await self.gateway.command(self.descriptor["component_id"], "device.read", {})

    async def async_turn_on(self):
        return await self.gateway.command(self.descriptor["component_id"], "switch.set", {"on": True})

    async def async_turn_off(self):
        return await self.gateway.command(self.descriptor["component_id"], "switch.set", {"on": False})

    async def async_set_native_value(self, value: float):
        if isinstance(value, bool) or not 0 <= value <= 254 or int(value) != value:
            raise ValueError("level must be an integer from 0 through 254")
        return await self.gateway.command(self.descriptor["component_id"], "level.set", {"level": int(value)})


class Device:
    def __init__(self, resource: dict):
        self.resource = resource
        raw = resource["external_ids"]["ieee"].removeprefix("0x")
        if len(raw) != 16:
            raise ValueError("invalid IEEE address")
        int(raw, 16)
        self.ieee = ":".join(raw[i:i + 2] for i in range(0, 16, 2))

    @property
    def device_info(self):
        return {"ieee": self.ieee, "name": self.resource["name"],
                "manufacturer": self.resource["manufacturer"], "model": self.resource["model"]}
