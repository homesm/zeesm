#!/usr/bin/env python3
"""Independent OpenAPI/JSON Schema validation against real daemon HTTP responses.

Requires openapi-spec-validator==0.7.2 and jsonschema==4.25.1.
Run after cargo build --all-features: python tools/validate_contract.py
"""
import datetime
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid

from jsonschema import Draft202012Validator, FormatChecker
from openapi_spec_validator import validate


def port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def main():
    root = Path(__file__).resolve().parents[1]
    network = "fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"
    processes = []
    with tempfile.TemporaryDirectory(prefix="zeesm-contract-") as directory:
        directory = Path(directory)
        token = secrets.token_hex(32)
        (directory / "token").write_text(token)
        (directory / "token").chmod(0o600)
        api_port, radio_port = port(), port()
        (directory / "config.toml").write_text(
            f'schema_version=1\ndata_dir={json.dumps(str(directory / "data"))}\n'
            f'[api]\nunix_socket=""\nlisten="127.0.0.1:{api_port}"\n'
            f'token_file={json.dumps(str(directory / "token"))}\n'
            f'[[networks]]\nid="{network}"\nname="Contract fixture"\n'
            f'backend="emulator"\ntransport="tcp:127.0.0.1:{radio_port}"\nmode="attach"\ntransmit_power_dbm=-8\n'
        )
        def http(path, method="GET", body=None):
            request = urllib.request.Request(
                f"http://127.0.0.1:{api_port}/api/v1/{path}",
                data=json.dumps(body).encode() if body is not None else None,
                headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
                method=method,
            )
            try:
                with urllib.request.urlopen(request, timeout=5) as response:
                    return response.status, json.load(response)
            except urllib.error.HTTPError as error:
                return error.code, json.load(error)
        try:
            for binary, args in [
                ("zeesm-emulator", ["--listen", f"127.0.0.1:{radio_port}", "--color-capabilities", "25", "--standard-capabilities"]),
                ("zeesm", ["serve", "--config", str(directory / "config.toml")]),
            ]:
                processes.append(subprocess.Popen(
                    [str(root / "target/debug" / binary), *args],
                    stdout=subprocess.DEVNULL, env={**os.environ, "RUST_LOG": "error"},
                ))
            for _ in range(100):
                try:
                    status, health = http("health")
                    if status == 200 and health["networks"][0]["state"] == "ready":
                        break
                except (OSError, KeyError):
                    pass
                time.sleep(0.05)
            else:
                raise RuntimeError("fixture did not become ready")
            _, document = http("schema")
            validate(document)
            for schema in document["components"]["schemas"].values():
                Draft202012Validator.check_schema(schema)
            def validator(name):
                return Draft202012Validator({
                    "$ref": f"#/components/schemas/{name}",
                    "components": document["components"],
                }, format_checker=FormatChecker())
            _, resources = http("resources")
            validator("Page").validate(resources)
            for resource in resources["items"]:
                validator("Resource").validate(resource)
                for component in resource["components"]:
                    validator("Component").validate(component)
                    _, actions = http(f"actions?target_kind=component&target_id={component['id']}")
                    validator("ActionList").validate(actions)
            resource = next(r for r in resources["items"] if any(c["key"] == "output" for c in r["components"]))
            for item in resources["items"]:
                _, diagnostic = http(f"resources/{item['id']}/interview")
                validator("Interview").validate(diagnostic)
                _, signal = http(f"resources/{item['id']}/signal")
                validator("DeviceSignal").validate(signal)
            component = next(c["id"] for c in resource["components"] if c["key"] == "output")
            def operation(action, args):
                return {"request_id": str(uuid.uuid4()), "admit_before": (
                    datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)
                ).isoformat(), "target": {"kind": "component", "id": component},
                    "action": action, "arguments": args, "timeout_ms": 2000}
            checks = 0
            # Lightweight local snapshots have a typed receipt and keep the radio ready.
            _, current_network = http('networks/'+network)
            snapshot = operation('network.backup', {})
            snapshot.update(target={'kind':'network','id':network}, expected_revision=current_network['revision'], timeout_ms=30000)
            validator('OperationRequest').validate(snapshot)
            code, receipt = http('operations', 'POST', snapshot)
            assert code == 202, receipt
            for _ in range(100):
                time.sleep(.1)
                _, outcome = http('operations/'+receipt['operation_id'])
                if outcome['status'] not in ('queued','running'):break
            assert outcome['status']=='succeeded', outcome
            validator('Operation').validate(outcome)
            validator('CoordinatorSnapshotResult').validate(outcome['result'])
            assert outcome['result']['source_state']=='ready' and outcome['result']['retained'] is True
            assert http('networks/'+network)[1]['state']=='ready'
            malformed = json.loads(json.dumps(outcome))
            del malformed['result']['captured_at']
            assert not validator('Operation').is_valid(malformed)
            checks += 1
            scan = operation("network.map.scan", {})
            scan['target'] = {'kind':'network','id':network}
            validator('OperationRequest').validate(scan)
            code, receipt = http('operations','POST',scan)
            assert code == 202, receipt
            for _ in range(50):
                time.sleep(.1)
                _, outcome = http('operations/'+receipt['operation_id'])
                if outcome['status'] not in ('queued','running'):
                    break
            assert outcome['status'] == 'succeeded', outcome
            validator('Operation').validate(outcome)
            code, topology = http('networks/'+network+'/topology')
            assert code == 200, topology
            validator('TopologyPage').validate(topology)
            assert any(v['kind']=='node' for v in topology['items'])
            assert any(v['kind']=='neighbors' for v in topology['items'])
            code, checkup = http('networks/'+network+'/checkup')
            assert code == 200, checkup
            validator('NetworkCheckup').validate(checkup)
            assert checkup['scope'] == 'network' and checkup['map_completed_at'], checkup
            code, traffic = http('networks/'+network+'/traffic')
            assert code == 200, traffic
            validator('NetworkTraffic').validate(traffic)
            assert traffic['enabled'] is False and traffic['memory_bytes'] == 0, traffic
            checks += 4
            code, catalogs = http("catalogs")
            assert code == 200 and catalogs == {"revision": "0", "active": None, "previous": None, "items": [], "next_cursor": None}
            catalog_list_schema = document["paths"]["/api/v1/catalogs"]["get"]["responses"]["200"]["content"]["application/json"]["schema"]
            Draft202012Validator({**catalog_list_schema,"components":document["components"]}, format_checker=FormatChecker()).validate(catalogs)
            checks += 1
            _, service_actions = http("actions?target_kind=service&target_id=daemon")
            validator("ActionList").validate(service_actions)
            for action in ("catalog.activate", "catalog.rollback"):
                definition = next(item for item in service_actions["items"] if item["action"] == action)
                assert definition["revision"] == catalogs["revision"]
                request = operation(action, {"generation_id": str(uuid.uuid4())} if action == "catalog.activate" else {})
                request["target"] = {"kind": "service", "id": "daemon"}
                request["expected_revision"] = catalogs["revision"]
                validator("OperationRequest").validate(request)
                missing_revision = dict(request)
                del missing_revision["expected_revision"]
                assert not validator("OperationRequest").is_valid(missing_revision)
                code, error = http("operations", "POST", missing_revision)
                assert code == 428 and error["code"] == "revision_required", error
                validator("Error").validate(error)
                checks += 1
            _, configuration = http("configuration")
            validator("ConfigurationView").validate(configuration)
            validator("NetworkConfigurationOptions").validate(configuration["network_options"])
            network_draft = {"network": configuration["configuration"]["networks"][0], "base_revision": configuration["revision"]}
            validator("NetworkConfigurationDraft").validate(network_draft)
            code, network_review = http("configuration/networks/validate", "POST", network_draft)
            assert code == 200 and network_review["valid"] is True, network_review
            validator("ConfigurationReview").validate(network_review)
            checks += 1
            for artifact_id, valid in [(str(uuid.uuid4()),True),("invalid",False)]:
                request = operation("catalog.install", {"artifact_id":artifact_id,"target":"profiles/fixture.tar.zst"})
                request["target"] = {"kind":"service","id":"daemon"}
                request["expected_revision"] = configuration["revision"]
                assert validator("OperationRequest").is_valid(request) is valid
                code, error = http("operations","POST",request)
                assert code == (409 if valid else 422), error
                validator("Error").validate(error)
                if valid:
                    assert error["code"] == "catalog_repository_unconfigured"
                checks += 1
            processes[1].terminate()
            processes[1].wait(timeout=5)
            config_path = directory / "config.toml"
            config_path.write_text(config_path.read_text().replace("Contract fixture", "Second configuration"))
            processes[1] = subprocess.Popen(
                [str(root / "target/debug/zeesm"), "serve", "--config", str(config_path)],
                stdout=subprocess.DEVNULL, env={**os.environ, "RUST_LOG": "error"},
            )
            for _ in range(100):
                try:
                    code, current = http("configuration")
                    _, health = http("health")
                    if code == 200 and current["revision"] == "2" and health["networks"][0]["state"] == "ready":
                        break
                except OSError:
                    pass
                time.sleep(.05)
            else:
                raise RuntimeError("configuration restart did not become ready")
            code, previous = http("configuration/previous")
            assert code == 200 and previous == configuration
            validator("ConfigurationView").validate(previous)
            validator("ConfigurationView").validate(current)
            configuration = current
            checks += 1
            # Reconciliation can advance device revisions across process restart.
            # Subsequent management requests must use the freshly observed base.
            _, resources = http("resources")
            resource = next(r for r in resources["items"] if any(c["key"] == "output" for c in r["components"]))
            for source, valid in [(configuration["document"], True),
                                  ('unknown_secret="DO_NOT_ECHO"\n' + configuration["document"], False)]:
                request = {"document": source, "base_fingerprint": configuration["fingerprint"], "base_revision": configuration["revision"]}
                validator("ConfigurationRequest").validate(request)
                code, reviewed = http("configuration/validate", "POST", request)
                assert code == 200 and reviewed["valid"] is valid, reviewed
                validator("ConfigurationReview").validate(reviewed)
                assert "DO_NOT_ECHO" not in json.dumps(reviewed)
                checks += 1
                time.sleep(.08)
            _, available = http("actions?target_kind=service&target_id=daemon")
            validator("ActionList").validate(available)
            assert available["items"][0]["action"] == "configuration.apply"
            request = operation("configuration.apply", {"document": configuration["document"].replace("Second configuration", "Applied contract")})
            request["target"] = {"kind": "service", "id": "daemon"}
            request["expected_revision"] = configuration["revision"]
            validator("OperationRequest").validate(request)
            code, receipt = http("operations", "POST", request)
            assert code == 202, receipt
            validator("AcceptedOperation").validate(receipt)
            for _ in range(100):
                _, applied = http(f"operations/{receipt['operation_id']}")
                if applied["status"] not in ("queued", "running"):
                    break
                time.sleep(.02)
            assert applied["status"] == "succeeded", applied
            validator("Operation").validate(applied)
            assert http("operations", "POST", request)[1]["operation_id"] == receipt["operation_id"]
            checks += 1
            cases = [
                ("switch.set", {"on": True}, True),
                ("switch.set", {"on": False}, True),
                ("switch.set", {"on": "true"}, False),
                ("switch.set", {"on": 1}, False),
                ("switch.set", {"on": None}, False),
                ("switch.set", {}, False),
                ("switch.set", {"on": True, "extra": 1}, False),
                ("switch.toggle", {}, True),
                ("switch.toggle", {"on": True}, False),
                ("device.read", {}, True),
                ("level.set", {"level": 200.0, "transition_ms": 100.0}, True),
                ("level.set", {"level": -0.0}, True),
                ("level.set", {"level": 200.5}, False),
                ("level.set", {"level": 255.0}, False),
                ("level.set", {"level": True}, False),
                ("level.set", {"level": "200"}, False),
                ("level.set", {"level": 1e30}, False),
                ("level.set", {"level": 200, "transition_ms": 0.1}, False),
                ("color.xy.set", {"x": 0.5, "y": 0.25}, True),
                ("color.xy.set", {"x": 65279/65536, "y": 0, "transition_ms": 123}, True),
                ("color.xy.set", {"x": 1, "y": 0.3}, False),
                ("color.xy.set", {"x": 0.2, "y": -0.1}, False),
                ("color.xy.set", {"x": "0.5", "y": 0.3}, False),
                ("color.hs.set", {"hue": 180, "saturation": 50}, True),
                ("color.hs.set", {"hue": 361, "saturation": 50}, False),
                ("color.hs.set", {"hue": 180, "saturation": 101}, False),
                ("color.temperature.set", {"mired": 153}, True),
                ("color.temperature.set", {"mired": 500}, True),
                ("color.temperature.set", {"mired": 500.0}, True),
                ("color.temperature.set", {"mired": 250.5}, False),
                ("color.temperature.set", {"mired": 0}, False),
            ]
            for action, args, expected in cases:
                body = operation(action, args)
                if action.startswith("color."):
                    key = {"color.xy.set": "color_xy", "color.hs.set": "color_hs", "color.temperature.set": "color_temperature"}[action]
                    body["target"]["id"] = next(c["id"] for c in resource["components"] if c["key"] == key)
                elif action == "level.set":
                    body["target"]["id"] = next(c["id"] for c in resource["components"] if c["key"] == "level")
                assert validator("OperationRequest").is_valid(body) == expected, body
                code, response = http("operations", "POST", body)
                assert (code == 202) == expected, (body, response)
                validator("AcceptedOperation" if expected else "Error").validate(response)
                if expected:
                    for _ in range(100):
                        _, outcome = http(f"operations/{response['operation_id']}")
                        validator("Operation").validate(outcome)
                        if outcome["status"] not in ("queued", "running"):
                            assert outcome["status"] == "succeeded", outcome
                            break
                        time.sleep(0.02)
                    else:
                        raise AssertionError("operation remained pending")
                checks += 1
                time.sleep(0.15)
            for key, values, expected in [
                ("level", {"level": 200}, True),
                ("level", {"level": 200.0}, True),
                ("level", {"level": 200.5}, False),
                ("level", {"level": 255}, False),
                ("color_xy", {"color_x": 0.5, "color_y": 0.25}, True),
                ("color_xy", {"color_x": 0.5}, False),
                ("color_hs", {"hue": 180, "saturation": 50}, True),
                ("color_hs", {"hue": 180, "saturation": 101}, False),
                ("color_temperature", {"color_temperature_mired": 500}, True),
                ("color_temperature", {"color_temperature_mired": 500.0}, True),
                ("color_temperature", {"color_temperature_mired": 0}, False),
            ]:
                target = next(c["id"] for c in resource["components"] if c["key"] == key)
                body = operation("scene.store", {"name": "Typed scene", "execution": "host",
                    "values": [{"component_id": target, "values": values}]})
                body["target"] = {"kind": "network", "id": network}
                assert validator("OperationRequest").is_valid(body) == expected, body
                code, admitted = http("operations", "POST", body)
                assert (code == 202) == expected, admitted
                if expected:
                    for _ in range(100):
                        _, outcome = http(f"operations/{admitted['operation_id']}")
                        if outcome["status"] not in ("queued", "running"):
                            assert outcome["status"] == "succeeded", outcome
                            break
                        time.sleep(0.05)
                    else:
                        raise AssertionError("scene storage remained pending")
                    _, scene = http(f"scenes/{outcome['result']['scene_id']}")
                    validator("Scene").validate(scene)
                    assert scene["targets"][0]["values"] == values, scene
                checks += 1
                time.sleep(0.15)
            for timeout, expected in [(2000.0, True), (2000.5, False), (14400001.0, False),
                                      (0.0, False), (-1.0, False), ("2000", False), (True, False), (1e30, False)]:
                body = operation("switch.set", {"on": True})
                body["timeout_ms"] = timeout
                assert validator("OperationRequest").is_valid(body) == expected, body
                code, response = http("operations", "POST", body)
                assert (code == 202) == expected, (body, response)
                validator("AcceptedOperation" if expected else "Error").validate(response)
                if expected:
                    for _ in range(100):
                        _, outcome = http(f"operations/{response['operation_id']}")
                        if outcome["status"] not in ("queued", "running"):
                            assert outcome["status"] == "succeeded", outcome
                            break
                        time.sleep(0.05)
                    else:
                        raise AssertionError("whole-valued deadline operation remained pending")
                checks += 1
                time.sleep(0.15)
            interview = operation("device.interview", {})
            interview["target"] = {"kind": "resource", "id": resource["id"]}
            interview["expected_revision"] = resource["revision"]
            validator("OperationRequest").validate(interview)
            code, admitted = http("operations", "POST", interview)
            assert code == 202, admitted
            for _ in range(100):
                _, outcome = http(f"operations/{admitted['operation_id']}")
                validator("Operation").validate(outcome)
                validator("OperationProgress").validate(outcome["progress"])
                if outcome["status"] not in ("queued", "running"):
                    assert outcome["status"] == "succeeded", outcome
                    assert outcome["progress"]["stage"] == "complete", outcome
                    break
                time.sleep(0.02)
            else:
                raise AssertionError("interview remained pending")
            checks += 1
            body = operation("switch.set", {"on": True})
            body["expected_revision"] = resource["revision"]
            # The envelope has no other members: a stale confirmation_id is refused.
            stale = dict(body, confirmation_id=str(uuid.uuid4()))
            assert not validator("OperationRequest").is_valid(stale)
            code, error = http("operations", "POST", stale)
            assert code == 422, error
            validator("Error").validate(error)
            code, admitted = http("operations", "POST", body)
            assert code == 202, admitted
            _, confirmed = http(f"operations/{admitted['operation_id']}")
            validator("Operation").validate(confirmed)
            assert "confirmation" not in confirmed, confirmed
            _, state = http(f"resources/{resource['id']}/state")
            validator("Page").validate(state)
            for item in state["items"]:
                validator("Observation").validate(item["observation"])
            # Deletion is local, durable, and recoverable through the same contract.
            for _ in range(100):
                _, confirmed = http(f"operations/{admitted['operation_id']}")
                if confirmed["status"] not in ("queued", "running"):
                    break
                time.sleep(0.02)
            for action, args in [
                ("group.create", {"name": "Contract group", "zigbee_group_id": 71, "members": [component]}),
                ("binding.set", {"source": component, "cluster": 6, "destination": {"kind": "network", "id": network}}),
                ("scene.store", {"name": "Contract scene", "execution": "host", "values": [{"component_id": component, "values": {"on": True}}]}),
            ]:
                body = operation(action, args)
                body["target"] = {"kind": "network", "id": network}
                validator("OperationRequest").validate(body)
                code, admitted = http("operations", "POST", body)
                assert code == 202, admitted
                for _ in range(100):
                    _, outcome = http(f"operations/{admitted['operation_id']}")
                    validator("Operation").validate(outcome)
                    if outcome["status"] not in ("queued", "running"):
                        assert outcome["status"] == "succeeded", outcome
                        break
                    time.sleep(0.05)
                else:
                    raise AssertionError("management operation remained pending")
                checks += 1
            _, groups = http("groups")
            for kind, object_path, action in [
                ("resource", f"resources/{resource['id']}", "device.rename"),
                ("group", f"groups/{groups['items'][0]['id']}", "group.rename"),
            ]:
                _, before = http(object_path)
                body = operation(action, {"name": "Contract rename"})
                body["target"] = {"kind": kind, "id": before["id"]}
                body["expected_revision"] = before["revision"]
                validator("OperationRequest").validate(body)
                invalid = dict(body, arguments={"name": "Contract rename", "ha_exposure": "zha"})
                assert not validator("OperationRequest").is_valid(invalid)
                code, error = http("operations", "POST", invalid)
                assert code == 422, error
                validator("Error").validate(error)
                code, receipt = http("operations", "POST", body)
                assert code == 202, receipt
                _, outcome = http(f"operations/{receipt['operation_id']}")
                validator("Operation").validate(outcome)
                assert outcome["status"] == "succeeded", outcome
                _, after = http(object_path)
                assert after["id"] == before["id"] and after["name"] == "Contract rename"
                if kind == "group":
                    assert after["members"] == before["members"]
                    assert after["revision"] == after["observed_revision"]
                checks += 2
            device_scene = operation("scene.store", {"name": "Combined device scene", "execution": "device",
                "group_id": groups["items"][0]["id"], "zigbee_scene_id": 42, "values": [
                    {"component_id": component, "values": {"on": True}},
                    {"component_id": next(c["id"] for c in resource["components"] if c["key"] == "level"), "values": {"level": 201}},
                    {"component_id": next(c["id"] for c in resource["components"] if c["key"] == "color_xy"), "values": {"color_x": 0.5, "color_y": 0.25}},
                ]})
            device_scene["target"] = {"kind": "network", "id": network}
            scene_id = None
            for action in ["scene.store", "scene.recall", "scene.read"]:
                body = device_scene if action == "scene.store" else operation(action, {})
                if scene_id:
                    body["target"] = {"kind": "scene", "id": scene_id}
                validator("OperationRequest").validate(body)
                code, admitted = http("operations", "POST", body)
                assert code == 202, admitted
                for _ in range(100):
                    _, outcome = http(f"operations/{admitted['operation_id']}")
                    validator("Operation").validate(outcome)
                    if outcome["status"] not in ("queued", "running"):
                        assert outcome["status"] == "succeeded", outcome
                        assert len(outcome["result"]["members"]) == 3, outcome
                        scene_id = outcome["result"]["scene_id"]
                        break
                    time.sleep(0.05)
                else:
                    raise AssertionError("device scene remained pending")
                checks += 1
                time.sleep(0.15)
            for collection, schema_name in [
                ("networks", "Network"), ("resources", "Resource"), ("groups", "Group"),
                ("bindings", "Binding"), ("scenes", "Scene"), ("profiles", "ProfileSummary"),
                ("operations", "Operation"),
            ]:
                # Avoid exhausting the principal's request budget while inspecting every object.
                time.sleep(0.15)
                code, page = http(collection)
                assert code == 200, page
                validator(schema_name + "Page").validate(page)
                for item in page["items"]:
                    item_id = item.get("id", item.get("operation_id"))
                    code, single = http(f"{collection}/{item_id}")
                    assert code == 200, single
                    validator(schema_name).validate(single)
                    time.sleep(0.055)
            _, current = http(f"resources/{resource['id']}")
            removal = operation("device.forget", {"detach": True})
            removal["target"] = {"kind": "resource", "id": resource["id"]}
            removal["expected_revision"] = current["revision"]
            validator("OperationRequest").validate(removal)
            _, discovered = http(f"actions?target_kind=resource&target_id={resource['id']}")
            validator("ActionList").validate(discovered)
            assert next(item for item in discovered["items"] if item["action"] == "device.forget")["dangerous"] is True
            code, admitted = http("operations", "POST", removal)
            assert code == 202, admitted
            _, record = http(f"removed_devices/{resource['id']}")
            validator("RemovedResource").validate(record)
            restore = operation("device.restore_record", {})
            restore["target"] = removal["target"]
            restore["expected_revision"] = record["resource"]["revision"]
            validator("OperationRequest").validate(restore)
            code, admitted = http("operations", "POST", restore)
            assert code == 202, admitted
            _, restored = http(f"resources/{resource['id']}")
            validator("Resource").validate(restored)
            assert restored["components"] == resource["components"]
            assert restored["availability"] == "unavailable"
            checks += 2
            # Independently validate credential contracts and secret-free audit records.
            time.sleep(0.1)
            creation = {"request_id": str(uuid.uuid4()), "admit_before": (
                datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)
            ).isoformat(), "principal": "contract-reader", "scopes": ["read"]}
            validator("CredentialIssue").validate(creation)
            code, issued = http("credentials", "POST", creation)
            assert code == 200, issued
            validator("CredentialReceipt").validate(issued)
            code, repeated = http("credentials", "POST", creation)
            assert code == 200 and repeated["secret_available"] is False and "token" not in repeated
            validator("CredentialReceipt").validate(repeated)
            code, credentials = http("credentials")
            assert code == 200
            validator("CredentialList").validate(credentials)
            assert "token_hash" not in json.dumps(credentials) and issued["token"] not in json.dumps(credentials)
            change = {"request_id": str(uuid.uuid4()), "admit_before": creation["admit_before"], "expected_revision": "1"}
            validator("CredentialRotate").validate(change)
            code, rotated = http("credentials/contract-reader/rotate", "POST", change)
            assert code == 200
            validator("CredentialReceipt").validate(rotated)
            code, metadata = http("credentials/contract-reader")
            assert code == 200
            validator("Credential").validate(metadata)
            code, audit = http(f"operations/{rotated['operation_id']}")
            assert code == 200
            validator("Operation").validate(audit)
            for invalid in [dict(creation, principal="admin"), dict(creation, scopes=["read", "read"]), dict(creation, principal="bad/name")]:
                invalid["request_id"] = str(uuid.uuid4())
                assert not validator("CredentialIssue").is_valid(invalid)
                code, error = http("credentials", "POST", invalid)
                assert code == 422, error
                validator("Error").validate(error)
                checks += 1
            checks += 2
            # Artifact staging has its own binary bounds and never activates content.
            for kind in ["ota", "profile", "backup_import"]:
                time.sleep(0.15)
                payload = b"untrusted contract fixture" * 12000
                digest = hashlib.sha256(payload).hexdigest()
                request = urllib.request.Request(f"http://127.0.0.1:{api_port}/api/v1/artifacts",
                    data=payload, headers={"Authorization": f"Bearer {token}",
                    "Content-Type": "application/octet-stream", "X-Zeesm-Artifact-Kind": kind,
                    "X-Zeesm-Artifact-Length": str(len(payload)), "X-Zeesm-Artifact-Sha256": digest})
                with urllib.request.urlopen(request, timeout=5) as response:
                    assert response.status == 201
                    artifact = json.load(response)
                validator("Artifact").validate(artifact)
                assert artifact["sha256"] == digest and artifact["length"] == len(payload)
                for invalid in [dict(artifact, sha256="../path"), dict(artifact, length=0),
                                dict(artifact, principal="private-owner"),
                                dict(artifact, download_allowed=kind == "backup_import")]:
                    assert not validator("Artifact").is_valid(invalid)
                if kind == "ota":
                    assert not validator("Artifact").is_valid(dict(artifact, length=33554433))
                if kind == "profile":
                    assert not validator("Artifact").is_valid(dict(artifact, length=67108865))
                download_request = urllib.request.Request(
                    f"http://127.0.0.1:{api_port}/api/v1/artifacts/{artifact['artifact_id']}",
                    headers={"Authorization": f"Bearer {token}"})
                if kind == "backup_import":
                    code, error = http(f"artifacts/{artifact['artifact_id']}")
                    assert code == 403
                    validator("Error").validate(error)
                else:
                    with urllib.request.urlopen(download_request, timeout=5) as response:
                        assert response.status == 200 and response.read() == payload
                        assert response.headers["X-Zeesm-Artifact-Sha256"] == digest
                checks += 1
            print(f"OpenAPI 3.1 and {len(document['components']['schemas'])} schemas validated; "
                  f"{checks} independent admission cases and live responses passed.")
        finally:
            for process in reversed(processes):
                process.terminate()
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


if __name__ == "__main__":
    main()
