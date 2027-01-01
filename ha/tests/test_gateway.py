"""Cross-language E2E against zeesm and the independent coordinator process."""
import asyncio
from contextlib import suppress
from dataclasses import replace
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import unittest
from types import SimpleNamespace
from uuid import uuid4
from datetime import datetime, timedelta, timezone

import aiohttp
from jsonschema import Draft202012Validator, FormatChecker, ValidationError

from zeesm_zha import Gateway, RemoteError
from zeesm_zha.client import endpoint

ROOT = Path(__file__).resolve().parents[2]
NETWORK = "fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"


def port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class GatewayTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="zeesm-ha-")
        self.path = Path(self.directory.name)
        self.api_port, self.radio_port = port(), port()
        self.token = secrets.token_hex(32)
        (self.path / "token").write_text(self.token)
        (self.path / "token").chmod(0o600)
        self.config = self.path / "config.toml"
        self.config.write_text(
            f'schema_version=1\ndata_dir={json.dumps(str(self.path / "data"))}\n'
            f'[api]\nunix_socket=""\nlisten="127.0.0.1:{self.api_port}"\n'
            f'token_file={json.dumps(str(self.path / "token"))}\n'
            f'[[networks]]\nid="{NETWORK}"\nname="Remote fixture"\n'
            f'backend="emulator"\ntransport="tcp:127.0.0.1:{self.radio_port}"\nmode="attach"\n'
            '[zha]\nenabled=true\n'
        )
        self.emulator = self.spawn("zeesm-emulator", "--listen", f"127.0.0.1:{self.radio_port}", "--standard-capabilities", "--drop-first-toggle-reply")
        self.daemon = None
        self.client = aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=5))
        self.gateways, self.tasks = [], []
        await self.restart()
        self.resources = (await self.http("resources"))["items"]
        for r in self.resources:
            await self.execute({"kind": "resource", "id": r["id"]}, "device.settings", {"ha_exposure": "zha"}, r["revision"])

    def spawn(self, binary, *args):
        return subprocess.Popen([str(ROOT / "target/debug" / binary), *args], stdout=subprocess.DEVNULL,
                                env={**os.environ, "RUST_LOG": "error"})

    async def http(self, path, method="GET", body=None):
        async with self.client.request(method, f"http://127.0.0.1:{self.api_port}/api/v1/{path}",
            headers={"Authorization": f"Bearer {self.token}"}, json=body) as response:
            self.assertLess(response.status, 300, await response.text())
            return await response.json()

    async def execute(self, target, action, arguments, revision=None):
        body = {"request_id": str(uuid4()), "admit_before": (datetime.now(timezone.utc) + timedelta(seconds=30)).isoformat(timespec="milliseconds").replace("+00:00", "Z"),
                "target": target, "action": action, "arguments": arguments, "timeout_ms": 2000}
        if revision:
            body["expected_revision"] = revision
        result = await self.http("operations", "POST", body)
        for _ in range(50):
            result = await self.http(f"operations/{result['operation_id']}")
            if result["status"] not in ("queued", "running"):
                return result
            await asyncio.sleep(.05)
        self.fail("operation did not complete")

    async def restart(self):
        if self.daemon:
            self.daemon.kill()
            self.daemon.wait()
        self.daemon = self.spawn("zeesm", "serve", "--config", str(self.config))
        for _ in range(100):
            try:
                if (await self.http("health"))["networks"][0]["state"] == "ready":
                    return
            except (aiohttp.ClientError, OSError):
                pass
            await asyncio.sleep(.05)
        self.fail("daemon did not become ready")

    def gateway(self, **kwargs):
        gateway = Gateway(self.client, f"ws://127.0.0.1:{self.api_port}/api/v1/zha/ws", self.token, **kwargs)
        self.gateways.append(gateway)
        return gateway

    async def wait(self, condition):
        async with asyncio.timeout(8):
            while not condition():
                await asyncio.sleep(.025)

    async def asyncTearDown(self):
        for gateway in self.gateways:
            await gateway.close()
        for task in self.tasks:
            task.cancel()
            with suppress(asyncio.CancelledError):
                await task
        await self.client.close()
        for process in (self.daemon, self.emulator):
            if process:
                process.kill()
                process.wait()
        self.directory.cleanup()

    async def test_entity_facades_control_readback_and_identity_map(self):
        resource = next(r for r in self.resources if len(r["components"]) == 7)
        gateway = self.gateway(identity_map={f"{resource['id']}/output:on": "existing-zha-switch-id"})
        await gateway.connect()
        self.assertEqual(len(gateway.entities), 8)
        switch = next(e for e in gateway.entities.values() if e.PLATFORM == "switch")
        self.assertEqual(switch.state.unique_id, "existing-zha-switch-id")
        self.assertTrue(switch.state.available)
        baseline = switch.state
        received = []
        unsubscribe = switch.subscribe_state(lambda event: received.append(event.state_diff))
        self.assertEqual(replace(baseline, **received[0]), baseline)
        result = await switch.async_turn_on()
        self.assertEqual(result["status"], "succeeded")
        await self.wait(lambda: switch.state.is_on is True)
        self.assertTrue(any(diff.get("is_on") is True for diff in received))
        level = next(e for e in gateway.entities.values() if e.PLATFORM == "number")
        await level.async_set_native_value(127.0)
        await self.wait(lambda: level.state.native_value == 127)
        with self.assertRaises(ValueError):
            await level.async_set_native_value(127.5)
        await switch.async_update()
        ids = list(gateway.entities)
        await gateway.disconnect()
        self.assertFalse(switch.state.available)
        await gateway.connect()
        self.assertEqual(ids, list(gateway.entities))
        self.assertIs(switch, gateway.entities[switch.descriptor["id"]])
        self.assertTrue(switch.state.available)
        unsubscribe()

    async def test_wire_projection_matches_independent_json_schema(self):
        schema = await self.http("schema")
        gateway = self.gateway()
        await gateway.connect()
        def validator(name):
            return Draft202012Validator({"$ref":f"#/components/schemas/{name}", "components":schema["components"]}, format_checker=FormatChecker())
        for resource in gateway.resources.values():
            validator("ZhaProjection").validate(resource["zha"])
        validator("ZhaHello").validate({"rpc_major":1,"entity_schema":1})
        with self.assertRaises(ValidationError):
            validator("ZhaHello").validate({"rpc_major":2,"entity_schema":1})
        with self.assertRaises(RemoteError) as caught:
            await gateway.rpc("zha.hello", {"rpc_major":2,"entity_schema":1})
        self.assertEqual(caught.exception.code,"incompatible_version")

    async def test_reconnect_restores_entities_after_daemon_restart(self):
        gateway = self.gateway()
        self.tasks.append(asyncio.create_task(gateway.run()))
        await self.wait(lambda: gateway.connected)
        switch = next(e for e in gateway.entities.values() if e.PLATFORM == "switch")
        await switch.async_turn_on()
        old_epoch = gateway.cursor["epoch"]
        await self.restart()
        await self.wait(lambda: gateway.connected and gateway.cursor["epoch"] != old_epoch)
        self.assertIs(switch, gateway.entities[switch.descriptor["id"]])
        self.assertTrue(switch.state.is_on)
        await switch.async_turn_off()
        await self.wait(lambda: switch.state.is_on is False)

    async def test_uncertain_toggle_is_not_replayed(self):
        gateway = self.gateway()
        await gateway.connect()
        switch = next(e for e in gateway.entities.values() if e.PLATFORM == "switch")
        with self.assertRaises(RemoteError) as caught:
            await gateway.command(switch.descriptor["component_id"], "switch.toggle", {}, timeout_ms=200)
        self.assertEqual(caught.exception.code, "unknown")
        self.assertIsNotNone(caught.exception.operation_id)
        await gateway.disconnect()
        await gateway.connect()
        await self.wait(lambda: gateway.networks[NETWORK]["state"] == "ready")
        await switch.async_update()
        await self.wait(lambda: switch.state.is_on is True)
        diagnostics = await self.execute({"kind": "network", "id": NETWORK}, "diagnostics.scan", {})
        self.assertEqual(diagnostics["result"]["actuations"], 1)

    async def test_exposure_changes_remove_and_restore_only_presentation(self):
        gateway = self.gateway()
        await gateway.connect()
        switch = next(e for e in gateway.entities.values() if e.PLATFORM == "switch")
        resource = await self.http(f"resources/{switch.resource_id}")
        await self.execute({"kind": "resource", "id": switch.resource_id}, "device.settings", {"ha_exposure": "none"}, resource["revision"])
        await self.wait(lambda: switch.descriptor["id"] not in gateway.entities)
        self.assertFalse(switch.state.available)
        resource = await self.http(f"resources/{switch.resource_id}")
        self.assertEqual(resource["components"][0]["id"], self.resources[[r["id"] for r in self.resources].index(resource["id"])]["components"][0]["id"])
        await self.execute({"kind": "resource", "id": switch.resource_id}, "device.settings", {"ha_exposure": "zha"}, resource["revision"])
        await self.wait(lambda: switch.descriptor["id"] in gateway.entities)
        self.assertEqual(gateway.entities[switch.descriptor["id"]].state.unique_id, switch.state.unique_id)

    @unittest.skipUnless(os.environ.get("HA_CORE_ROOT"), "requires the pinned HA source checkout")
    async def test_unmodified_ha_entity_wrappers_consume_facades(self):
        from ha_wrapper_contract import load_wrappers
        classes = load_wrappers(os.environ["HA_CORE_ROOT"])
        gateway = self.gateway()
        await gateway.connect()
        wrappers = []
        for entity in gateway.entities.values():
            data = SimpleNamespace(entity=entity, is_group_entity=False,
                device_proxy=SimpleNamespace(device_info=gateway.devices[entity.resource_id].device_info))
            wrapper = classes[entity.PLATFORM](data)
            entity.subscribe_state(wrapper._handle_zha_entity_state_changed)
            self.assertEqual(wrapper._attr_unique_id, entity.state.unique_id)
            self.assertTrue(wrapper.available)
            self.assertEqual(wrapper.device_info["model"], gateway.resources[entity.resource_id]["model"])
            wrappers.append(wrapper)
        switch = next(w for w in wrappers if w.entity_data.entity.PLATFORM == "switch")
        await switch.async_turn_on()
        await self.wait(lambda: switch.is_on is True)
        number = next(w for w in wrappers if w.entity_data.entity.PLATFORM == "number")
        await number.async_set_native_value(81)
        await self.wait(lambda: number.native_value == 81)
        self.assertEqual(number._attr_native_max_value, 254)
        await gateway.disconnect()
        self.assertTrue(all(not w.available for w in wrappers))


class EndpointTests(unittest.TestCase):
    def test_credentials_and_unverified_remote_transports_rejected(self):
        for value in ("ws://192.0.2.1/api/v1/zha/ws", "wss://user:secret@example.com/api/v1/zha/ws", "wss://example.com/api/v1/zha/ws?token=secret", "https://example.com/api/v1/zha/ws"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                endpoint(value)
        self.assertEqual(endpoint("wss://gateway.example/api/v1/zha/ws").scheme, "wss")


if __name__ == "__main__":
    unittest.main()
