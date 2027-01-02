#!/usr/bin/env python3
"""Create an exact-source HA patch without changing the reference checkout."""
import argparse
import ast
import difflib
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

COMMIT = "4d4dc48acb1f4f8f36b4b66fdb75e3fb0adceb52"
PREFIX = "homeassistant/components/zha/"
ROOT = Path(__file__).resolve().parent


def sha(data):
    return hashlib.sha256(data).hexdigest()


def insert_functions(text, selected, statement):
    tree = ast.parse(text)
    lines = text.splitlines(keepends=True)
    inserts = []
    for node in ast.walk(tree):
        if isinstance(node, ast.AsyncFunctionDef) and selected(node):
            first = node.body[0]
            index = first.end_lineno if isinstance(first, ast.Expr) and isinstance(first.value, ast.Constant) and isinstance(first.value.value, str) else first.lineno - 1
            inserts.append((index, statement))
    if not inserts:
        raise ValueError("pinned API insertion point missing")
    for index, value in sorted(inserts, reverse=True):
        lines.insert(index, value)
    return "".join(lines)


def build(core, output):
    actual = subprocess.check_output(["git", "-C", str(core), "rev-parse", "HEAD"], text=True).strip()
    if actual != COMMIT:
        raise ValueError("unsupported HA commit; a reviewed compatibility bundle is required")
    names = ["__init__.py", "config_flow.py", "websocket_api.py", "services.py", "strings.json"]
    originals = {}
    for name in names:
        path = PREFIX + name
        committed = subprocess.check_output(["git", "-C", str(core), "show", f"HEAD:{path}"]).decode()
        if (core / path).read_text(encoding="utf8") != committed:
            raise ValueError(f"reference source differs from pinned commit: {name}")
        originals[path] = committed
    changed = dict(originals)
    path = PREFIX + "__init__.py"
    changed[path] = insert_functions(changed[path], lambda n: n.name == "async_setup_entry",
        '    if "zeesm_remote" in config_entry.data:\n        from .remote.adapter import async_setup_remote\n        return await async_setup_remote(hass, config_entry)\n')
    changed[path] = insert_functions(changed[path], lambda n: n.name == "async_unload_entry",
        '    if "zeesm_remote" in config_entry.data:\n        from .remote.adapter import async_unload_remote\n        return await async_unload_remote(hass, config_entry)\n')
    changed[path] = insert_functions(changed[path], lambda n: n.name == "async_migrate_entry",
        '    if "zeesm_remote" in config_entry.data:\n        return True\n')
    path = PREFIX + "config_flow.py"
    needle = '        return await self.async_step_choose_serial_port(user_input)\n'
    # Restrict substitution to this exact entry point rather than another radio step.
    start = changed[path].index('    async def async_step_user(')
    position = changed[path].index(needle, start)
    changed[path] = changed[path][:position] + changed[path][position:].replace(needle,
        '        return self.async_show_menu(step_id="user", menu_options=["choose_serial_port", "zeesm"])\n\n'
        '    async def async_step_zeesm(self, user_input=None):\n        from .remote.flow import async_step_zeesm\n        return await async_step_zeesm(self, user_input)\n', 1)
    needle = '        return ZhaOptionsFlowHandler(config_entry)'
    if changed[path].count(needle) != 1:
        raise ValueError("options flow insertion point changed")
    changed[path] = changed[path].replace(needle,
        '        if "zeesm_remote" in config_entry.data:\n            from .remote.flow import RemoteOptionsFlow\n            return RemoteOptionsFlow(config_entry)\n' + needle)
    path = PREFIX + "websocket_api.py"
    changed[path] = insert_functions(changed[path], lambda n: n.name.startswith("websocket_"),
        '    from .remote.dispatch import websocket as remote_websocket\n    if await remote_websocket(hass, connection, msg):\n        return\n')
    path = PREFIX + "services.py"
    service_names = {"_permit", "_remove", "_set_zigbee_cluster_attributes", "_issue_zigbee_cluster_command", "_issue_zigbee_group_command", "_warning_device_squawk", "_warning_device_warn"}
    changed[path] = insert_functions(changed[path], lambda n: n.name in service_names,
        '    from .remote.dispatch import service as remote_service\n    if await remote_service(service):\n        return\n')
    path = PREFIX + "strings.json"
    strings = json.loads(changed[path])
    strings["config"]["step"]["user"] = {"title":"Zigbee gateway", "menu_options":{"choose_serial_port":"Local coordinator", "zeesm":"Remote zeesm gateway"}}
    labels = {"url":"Gateway WebSocket URL", "network_id":"zeesm network UUID", "token":"Scoped API token"}
    strings["config"]["step"]["zeesm"] = {"title":"Connect to zeesm", "description":"Connect to an existing Zigbee network managed by zeesm.", "data":labels}
    strings.setdefault("options", {}).setdefault("step", {}).setdefault("init", {}).setdefault("data", {}).update(labels)
    changed[path] = json.dumps(strings, ensure_ascii=False, indent=2) + "\n"
    for file in sorted((ROOT / "zeesm_zha").glob("*.py")):
        changed[PREFIX + "remote/" + file.name] = file.read_text(encoding="utf8")
    patch = "".join("".join(difflib.unified_diff(originals.get(path, "").splitlines(keepends=True), body.splitlines(keepends=True),
        fromfile="a/" + path if path in originals else "/dev/null", tofile="b/" + path)) for path, body in sorted(changed.items()))
    for path, body in changed.items():
        if path.endswith(".py"):
            ast.parse(body, filename=path)
    # Apply to a disposable normalized source copy and compare every resulting byte.
    with tempfile.TemporaryDirectory(prefix="zeesm-ha-patch-") as temp:
        temp = Path(temp)
        for path, body in originals.items():
            file = temp / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(body, encoding="utf8", newline="\n")
        subprocess.run(["git", "apply", "--check", "-"], cwd=temp, input=patch.encode(), check=True)
        subprocess.run(["git", "apply", "-"], cwd=temp, input=patch.encode(), check=True)
        for path, body in changed.items():
            if (temp / path).read_text(encoding="utf8") != body:
                raise ValueError(f"patch verification failed: {path}")
    output.mkdir(parents=True, exist_ok=True)
    (output / "zeesm-zha.patch").write_text(patch, encoding="utf8", newline="\n")
    manifest = {"ha_commit":COMMIT, "zha_requirement":"zha==2.3.0", "rpc_major":1, "entity_schema":1,
        "patch_sha256":sha(patch.encode()), "source_sha256":{p:sha(v.encode()) for p,v in originals.items()},
        "result_sha256":{p:sha(v.encode()) for p,v in changed.items()}, "real_ha_verified":False,
        "entity_domains":["switch","sensor","binary_sensor","number"],
        "validation":["exact upstream source", "Python AST", "patch apply and byte comparison", "cross-language daemon/emulator E2E"]}
    manifest["comparison_sources"] = {PREFIX + p:sha((core / (PREFIX+p)).read_text(encoding="utf8").encode()) for p in ("entity.py","switch.py","sensor.py","binary_sensor.py","number.py")}
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    api_source = originals[PREFIX + "websocket_api.py"]
    routes = sorted({n.value for n in ast.walk(ast.parse(api_source)) if isinstance(n,ast.Constant) and isinstance(n.value,str) and n.value.startswith("zha/")})
    comparison = {"ha_commit":COMMIT, "routes":[{"method":r,"status":"mapped" if r in {"zha/devices","zha/device","zha/devices/permit"} else "partial" if r in {"zha/groups","zha/group"} else "explicit_not_supported"} for r in routes]}
    (output / "api-comparison.json").write_text(json.dumps(comparison, indent=2) + "\n")
    print(f"Verified patch for {COMMIT}; {len(changed)} files; {len(routes)} HA API routes classified.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--core", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    build(args.core.resolve(), args.output.resolve())
