"""Execute pinned, unmodified HA entity classes with small host-service doubles.

This checks the facade boundary; it is not a running Home Assistant integration.
"""
import ast
import dataclasses
from functools import cached_property
import hashlib
import json
import logging
from pathlib import Path


def load_wrappers(core):
    root = Path(__file__).resolve().parents[1]
    manifest = json.loads((root / "bundles/4d4dc48/manifest.json").read_text())

    class Entity:
        _attr_name = None
        def __init__(self, *args, **kwargs):
            self.writes = 0
        @property
        def name(self):
            return self._attr_name
        def async_write_ha_state(self):
            self.writes += 1

    class LogMixin:
        def debug(self, *_):
            pass

    scope = {"__name__":"ha_contract", "dataclasses":dataclasses, "cached_property":cached_property,
             "callback":lambda f:f, "override":lambda f:f,
             "convert_zha_error_to_ha_error":lambda *a,**kw: lambda f:f,
             "Entity":Entity, "LogMixin":LogMixin, "_LOGGER":logging.getLogger("ha_contract"),
             "DeviceInfo":dict, "CONNECTION_ZIGBEE":"zigbee", "DOMAIN":"zha",
             "ATTR_MANUFACTURER":"manufacturer", "ATTR_MODEL":"model", "ATTR_NAME":"name",
             "UNDEFINED":object(), "EntityCategory":lambda x:x, "SensorDeviceClass":lambda x:x,
             "SensorStateClass":lambda x:x, "BinarySensorDeviceClass":lambda x:x,
             "NumberMode":lambda x:x, "NumberDeviceClass":lambda x:x}
    for name in ("RestoreEntity", "SwitchEntity", "SensorEntity", "BinarySensorEntity", "RestoreNumber"):
        scope[name] = type(name, (Entity,), {})
    for filename, name in (("entity.py","ZHAEntity"), ("switch.py","Switch"), ("sensor.py","Sensor"),
                           ("binary_sensor.py","BinarySensor"), ("number.py","ZhaNumber")):
        path = "homeassistant/components/zha/" + filename
        source = (Path(core) / path).read_bytes()
        if hashlib.sha256(source.replace(b"\r\n",b"\n")).hexdigest() != manifest["comparison_sources"][path]:
            raise ValueError("HA wrapper source does not match the pinned bundle")
        tree = ast.parse(source)
        definition = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == name)
        module = ast.Module(body=[ast.ImportFrom(module="__future__", names=[ast.alias(name="annotations")],level=0), definition],type_ignores=[])
        ast.fix_missing_locations(module)
        exec(compile(module,path,"exec"),scope)
    return {"switch":scope["Switch"], "sensor":scope["Sensor"], "binary_sensor":scope["BinarySensor"], "number":scope["ZhaNumber"]}
