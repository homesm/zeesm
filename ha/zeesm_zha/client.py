"""Authenticated RPC, atomic snapshots and reconnect without actuation replay."""

import asyncio
from collections import OrderedDict
from contextlib import suppress
from datetime import datetime, timedelta, timezone
import ipaddress
import json
import random
from uuid import UUID, uuid4

import aiohttp
from yarl import URL

from .model import Device, Entity


class RemoteError(Exception):
    def __init__(self, code: str, message: str, operation_id: str | None = None):
        super().__init__(message)
        self.code = code
        self.operation_id = operation_id


def endpoint(value: str) -> URL:
    url = URL(value)
    if url.scheme not in ("ws", "wss") or not url.host or url.user or url.password or url.query or url.fragment:
        raise ValueError("explicit ws/wss endpoint without credentials or query required")
    if url.path != "/api/v1/zha/ws":
        raise ValueError("ZHA endpoint path must be /api/v1/zha/ws")
    if url.scheme == "ws":
        try:
            local = ipaddress.ip_address(url.host).is_loopback
        except ValueError:
            local = url.host == "localhost"
        if not local:
            raise ValueError("remote connections require wss with certificate verification")
    return url


def decode(text):
    def reject(_):
        raise ValueError("non-finite JSON number")
    value = json.loads(text, parse_constant=reject)
    if not isinstance(value, dict) or value.get("jsonrpc") != "2.0":
        raise ValueError("invalid RPC envelope")
    return value


class Gateway:
    """Use HA's shared ClientSession. No radio, database or background polling."""

    def __init__(self, session: aiohttp.ClientSession, url: str, token: str, *,
                 networks=(), identity_map=None):
        self.session, self.url = session, endpoint(url)
        self._token = token
        self.filter = {"networks": [str(UUID(n)) for n in networks]}
        self.identity_map = dict(identity_map or {})
        if len(self.identity_map) > 32768 or len(set(self.identity_map.values())) != len(self.identity_map):
            raise ValueError("identity map is oversized or has duplicate unique IDs")
        if any(not isinstance(v, str) or not 1 <= len(v) <= 256 for v in self.identity_map.values()):
            raise ValueError("invalid registry unique ID")
        self.resources, self.networks, self.observations = {}, {}, {}
        self.groups, self.bindings, self.scenes = {}, {}, {}
        self.devices, self.entities = {}, {}
        self.cursor = None
        self.connected = False
        self._ws = self._reader = self._consumer = None
        self._events = asyncio.Queue(maxsize=8)
        self._pending, self._waiters = {}, {}
        self._operations = OrderedDict()
        self._listeners = []
        self._staging = None
        self._ready = asyncio.Event()
        self._closed = False
        self._device_limit = 1000
        self._by_path = {}
        self._commands = 0

    def subscribe(self, callback):
        if len(self._listeners) >= 64:
            raise ValueError("gateway listener budget exhausted")
        self._listeners.append(callback)
        return lambda: self._listeners.remove(callback) if callback in self._listeners else None

    def _emit(self, kind, value):
        for callback in tuple(self._listeners):
            callback(kind, value)

    async def rpc(self, method, params, timeout=5):
        if self._ws is None or self._ws.closed:
            raise RemoteError("disconnected", "remote gateway is unavailable")
        if len(self._pending) >= 32:
            raise RemoteError("resource_limit", "32 in-flight RPC requests allowed")
        request_id = str(uuid4())
        body = json.dumps({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}, allow_nan=False)
        if len(body.encode()) > 262144:
            raise ValueError("RPC message budget exceeded")
        future = asyncio.get_running_loop().create_future()
        self._pending[request_id] = future
        try:
            async with asyncio.timeout(timeout):
                await self._ws.send_str(body)
                return await future
        except TimeoutError as exc:
            raise RemoteError("unknown", "RPC timed out; an admitted command is not replayed") from exc
        finally:
            self._pending.pop(request_id, None)

    async def _read(self):
        try:
            async for message in self._ws:
                if message.type != aiohttp.WSMsgType.TEXT:
                    raise RemoteError("disconnected", "remote gateway connection ended")
                value = decode(message.data)
                if "id" in value:
                    future = self._pending.get(value["id"])
                    if future and not future.done():
                        if "error" in value:
                            error = value["error"]
                            future.set_exception(RemoteError(error.get("data", {}).get("code", "rpc_error"), error["message"]))
                        else:
                            future.set_result(value["result"])
                else:
                    # Yield to the consumer even when many frames arrived in one read.
                    # This remains bounded and disconnects a persistently slow consumer.
                    await asyncio.wait_for(self._events.put(value), timeout=2)
        finally:
            for future in tuple(self._pending.values()):
                if not future.done():
                    future.set_exception(RemoteError("unknown", "connection lost; command outcome may be uncertain"))
            if self._events.full():
                while not self._events.empty():
                    self._events.get_nowait()
            self._events.put_nowait(None)

    async def connect(self):
        if self._ws is not None:
            raise RuntimeError("gateway already connected")
        self._ready.clear()
        self._staging = None
        self._events = asyncio.Queue(maxsize=8)
        try:
            self._ws = await self.session.ws_connect(self.url, protocols=("zeesm.zha.v1",),
                headers={"Authorization": f"Bearer {self._token}"}, max_msg_size=262144,
                heartbeat=30, autoclose=True, autoping=True)
            if self._ws.protocol != "zeesm.zha.v1":
                raise RemoteError("incompatible_version", "ZHA WebSocket subprotocol missing")
            self._reader = asyncio.create_task(self._read())
            hello = await self.rpc("zha.hello", {"rpc_major": 1, "entity_schema": 1})
            if hello["rpc_major"] != 1 or hello["entity_schema"] != 1:
                raise RemoteError("incompatible_version", "unsupported ZHA RPC/entity schema")
            self._device_limit = min(1000, int(hello["server"]["limits"]["devices"]))
            self._consumer = asyncio.create_task(self._consume())
            params = {"filter": self.filter}
            if self.cursor is not None:
                params["after"] = self.cursor
            await self.rpc("zha.subscribe", params)
            ready = asyncio.create_task(self._ready.wait())
            try:
                done, _ = await asyncio.wait((ready, self._consumer), timeout=12, return_when=asyncio.FIRST_COMPLETED)
                if self._consumer in done:
                    await self._consumer
                if not ready.done():
                    raise RemoteError("snapshot_timeout", "gateway synchronization exceeded its budget")
            finally:
                ready.cancel()
                with suppress(asyncio.CancelledError):
                    await ready
        except BaseException:
            await self.disconnect()
            raise

    async def run(self):
        delay = 1.0
        while not self._closed:
            try:
                if self._ws is None:
                    await self.connect()
                delay = 1.0
                await self._consumer
            except (aiohttp.ClientError, OSError, TimeoutError, RemoteError, ValueError, KeyError, TypeError):
                pass
            finally:
                await self.disconnect()
            if not self._closed:
                await asyncio.sleep(random.uniform(delay / 2, delay))
                delay = min(30.0, delay * 2)

    async def disconnect(self):
        self.connected = False
        for entity in self.entities.values():
            entity.update(self.resources.get(entity.resource_id), self.observations.get(entity.descriptor["state_path"]), False)
        self._emit("availability", False)
        for task in (self._consumer, self._reader):
            if task:
                task.cancel()
        for task in (self._consumer, self._reader):
            if task:
                with suppress(asyncio.CancelledError, Exception):
                    await task
        if self._ws:
            await self._ws.close()
        self._ws = self._reader = self._consumer = None
        self._staging = None
        for future in self._waiters.values():
            if not future.done():
                future.set_exception(RemoteError("unknown", "gateway disconnected after command admission"))
        self._operations.clear()

    async def close(self):
        self._closed = True
        await self.disconnect()

    def _bound(self, data):
        if len(data["resources"]) > self._device_limit or len(data["state"]) > 131072:
            raise ValueError("remote inventory exceeds local budget")
        if any(len(data[k]) > n for k, n in (("networks", 4), ("groups", 4096), ("bindings", 8192), ("scenes", 4096))):
            raise ValueError("remote management inventory exceeds local budget")

    def _reconcile(self):
        desired = {}
        for rid, resource in self.resources.items():
            device = self.devices.get(rid)
            if device is None:
                device = self.devices[rid] = Device(resource)
            device.resource = resource
            for descriptor in resource["zha"]["entities"]:
                if not resource["zha"]["exposed"]:
                    continue
                eid = descriptor["id"]
                if eid in desired:
                    raise ValueError("duplicate entity identity")
                key = f"{rid}/{descriptor['role']}"
                entity = self.entities.get(eid)
                if entity is None:
                    entity = Entity(self, resource, descriptor, self.identity_map.get(key, descriptor["unique_id"]))
                    desired[eid] = entity
                    self._emit("entity_added", entity)
                else:
                    if entity.PLATFORM != descriptor["domain"] or entity.descriptor["state_path"] != descriptor["state_path"]:
                        raise ValueError("entity identity changed incompatibly")
                    entity.descriptor = descriptor
                    desired[eid] = entity
                entity.update(resource, self.observations.get(descriptor["state_path"]), self.connected)
                if len(desired) > 32768:
                    raise ValueError("entity budget exceeded")
        for eid, entity in self.entities.items():
            if eid not in desired:
                entity.update(None, None, False)
                self._emit("entity_removed", entity)
        self.entities = desired
        self._by_path = {e.descriptor["state_path"]: e for e in desired.values()}
        self.devices = {rid: d for rid, d in self.devices.items() if rid in self.resources}

    def _advance(self, at):
        UUID(at["epoch"])
        if not isinstance(at["seq"], str) or not at["seq"].isdigit() or len(at["seq"]) > 20:
            raise ValueError("invalid event cursor")
        if self.cursor and (at["epoch"] != self.cursor["epoch"] or int(at["seq"]) < int(self.cursor["seq"])):
            raise ValueError("event cursor is out of order")
        self.cursor = at

    async def _consume(self):
        try:
            await self._consume_messages()
        finally:
            self.connected = False
            for entity in self.entities.values():
                entity.update(None, None, False)
            for future in self._waiters.values():
                if not future.done():
                    future.set_exception(RemoteError("unknown", "event stream lost after command admission"))

    async def _consume_messages(self):
        while (message := await self._events.get()) is not None:
            method, params = message["method"], message["params"]
            if method == "zha.gap":
                self.cursor = None
                self._staging = None
                self.connected = False
                self._reconcile()
            elif method == "zha.snapshot.begin":
                self._staging = {k: {} for k in ("networks", "resources", "state", "groups", "bindings", "scenes")}
                self._snapshot_at = params["at"]
            elif method == "zha.snapshot.page":
                if self._staging is None or params["data"]["at"] != self._snapshot_at:
                    raise ValueError("snapshot barrier mismatch")
                for collection, values in self._staging.items():
                    page = params["data"][collection]
                    if collection == "state":
                        values.update(page)
                    else:
                        for item in page:
                            if item["id"] in values:
                                raise ValueError("duplicate snapshot identity")
                            values[item["id"]] = item
                self._bound(self._staging)
            elif method == "zha.snapshot.end":
                if self._staging is None or params["at"] != self._snapshot_at:
                    raise ValueError("snapshot end mismatch")
                self.cursor = None
                self._advance(params["at"])
                self.resources, self.networks, self.observations = (self._staging[k] for k in ("resources", "networks", "state"))
                self.groups, self.bindings, self.scenes = (self._staging[k] for k in ("groups", "bindings", "scenes"))
                self._staging = None
                self.connected = True
                self._reconcile()
            elif method == "zha.change":
                change = params["change"]
                self._advance(change["cursor"])
                kind, data = change["kind"], change["data"]
                if kind == "resource.upsert":
                    self.resources[data["id"]] = data
                    valid = {c["id"] for r in self.resources.values() for c in r["components"]}
                    self.observations = {p: v for p, v in self.observations.items() if p.split("/", 1)[0] in valid}
                    self._reconcile()
                elif kind == "resource.removed":
                    self.resources.pop(change["target"]["id"], None)
                    self._reconcile()
                elif kind == "state":
                    for item in data["changes"]:
                        self.observations[item["path"]] = item["observation"]
                        if entity := self._by_path.get(item["path"]):
                            entity.update(self.resources.get(entity.resource_id), self.observations[entity.descriptor["state_path"]], self.connected)
                elif kind == "network":
                    self.networks[data["id"]] = data
                elif kind in ("group.upsert", "binding.upsert", "scene.upsert"):
                    getattr(self, {"group": "groups", "binding": "bindings", "scene": "scenes"}[kind.split(".")[0]])[data["id"]] = data
                elif kind in ("group.removed", "binding.removed", "scene.removed"):
                    getattr(self, {"group": "groups", "binding": "bindings", "scene": "scenes"}[kind.split(".")[0]]).pop(change["target"]["id"], None)
                elif kind == "operation":
                    oid = data["operation_id"]
                    self._operations[oid] = data
                    while len(self._operations) > 128:
                        self._operations.popitem(last=False)
                    if data["status"] not in ("queued", "running") and (waiter := self._waiters.get(oid)) and not waiter.done():
                        waiter.set_result(data)
                elif kind == "event":
                    self._emit("device_event", change)
                self._bound({"resources": self.resources, "networks": self.networks, "state": self.observations, "groups": self.groups, "bindings": self.bindings, "scenes": self.scenes})
            elif method == "zha.checkpoint":
                self._advance(params["at"])
                was_connected = self.connected
                self.connected = True
                if not was_connected:
                    self._reconcile()
                self._ready.set()
            else:
                raise ValueError("unknown ZHA notification")
        raise RemoteError("disconnected", "ZHA stream closed")

    async def command(self, component: str, action: str, arguments: dict, *, timeout_ms=30000):
        return await self.execute({"kind":"component","id":component}, action, arguments, timeout_ms=timeout_ms)

    async def execute(self, target: dict, action: str, arguments: dict, *, timeout_ms=30000, manage=False, expected_revision=None):
        if not self.connected or self._commands >= 32:
            raise RemoteError("unavailable", "gateway not ready or command budget exhausted")
        self._commands += 1
        try:
            return await self._command(target, action, arguments, timeout_ms, manage, expected_revision)
        finally:
            self._commands -= 1

    async def _command(self, target, action, arguments, timeout_ms, manage, expected_revision):
        request = {"request_id": str(uuid4()), "admit_before": (datetime.now(timezone.utc) + timedelta(seconds=30)).isoformat(timespec="milliseconds").replace("+00:00", "Z"),
                   "target": target, "action": action, "arguments": arguments, "timeout_ms": timeout_ms}
        if expected_revision is not None:
            request["expected_revision"] = expected_revision
        accepted = await self.rpc("zha.manage" if manage else "zha.command", request)
        oid = accepted["operation_id"]
        current = self._operations.get(oid, accepted)
        if current["status"] in ("queued", "running"):
            future = asyncio.get_running_loop().create_future()
            self._waiters[oid] = future
            try:
                async with asyncio.timeout(timeout_ms / 1000 + 5):
                    current = await future
            except TimeoutError as exc:
                raise RemoteError("unknown", "command outcome timed out; inspect its operation", oid) from exc
            finally:
                self._waiters.pop(oid, None)
        if current["status"] != "succeeded":
            raise RemoteError(current["status"], "remote command did not complete successfully", oid)
        return current
