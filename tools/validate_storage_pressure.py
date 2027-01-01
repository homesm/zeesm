#!/usr/bin/env python3
"""Real ENOSPC E2E on a dedicated <=16 MiB /fault tmpfs; never fill a host disk.

docker run --rm --tmpfs /fault:rw,size=8m,mode=0700 ... python tools/validate_storage_pressure.py
"""
import datetime
import errno
import hashlib
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def main():
    root = Path(__file__).resolve().parents[1]
    fault = Path("/fault")
    mounts = Path("/proc/self/mountinfo").read_text().splitlines()
    if not any(line.split()[4] == "/fault" and " - tmpfs " in line for line in mounts):
        raise RuntimeError("requires a dedicated /fault tmpfs mount")
    filesystem = os.statvfs(fault)
    if not 0 < filesystem.f_blocks * filesystem.f_frsize <= 16 * 1024 * 1024:
        raise RuntimeError("/fault must be a tmpfs of at most 16 MiB")
    network = "fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"
    children = []
    with tempfile.TemporaryDirectory(prefix="zeesm-pressure-") as temp, tempfile.TemporaryDirectory(dir=fault) as data:
        temp, data = Path(temp), Path(data)
        token = secrets.token_hex(32)
        (temp / "token").write_text(token)
        (temp / "token").chmod(0o600)
        api, radio = port(), port()
        config = temp / "config.toml"
        config.write_text(f'schema_version=1\ndata_dir={json.dumps(str(data))}\n[api]\nunix_socket=""\n'
                          f'listen="127.0.0.1:{api}"\ntoken_file={json.dumps(str(temp / "token"))}\n'
                          f'[[networks]]\nid="{network}"\nname="Pressure fixture"\nbackend="emulator"\n'
                          f'transport="tcp:127.0.0.1:{radio}"\nmode="attach"\n')
        def start(binary, args):
            child = subprocess.Popen([str(root / "target/debug" / binary), *args],
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                     env={**os.environ, "RUST_LOG": "error"})
            children.append(child)
            return child
        def http(path, body=None):
            request = urllib.request.Request(f"http://127.0.0.1:{api}/api/v1/{path}",
                data=json.dumps(body).encode() if body is not None else None,
                headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"})
            try:
                with urllib.request.urlopen(request, timeout=5) as response:
                    return response.status, json.load(response)
            except urllib.error.HTTPError as error:
                return error.code, json.load(error)
        def ready():
            for _ in range(100):
                try:
                    status, body = http("health")
                    if status == 200 and body["networks"][0]["state"] == "ready":
                        return
                except (OSError, KeyError):
                    pass
                time.sleep(0.05)
            raise AssertionError("daemon did not become ready")
        def request(kind, target, action):
            return {"request_id": str(uuid.uuid4()), "admit_before": (
                datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=60)).isoformat(),
                "target": {"kind": kind, "id": target}, "action": action, "arguments": {}, "timeout_ms": 5000}
        def complete(operation):
            for _ in range(100):
                _, body = http(f"operations/{operation}")
                if body["status"] not in ("queued", "running"):
                    return body
                time.sleep(0.05)
            raise AssertionError("operation remained pending")
        def scan():
            code, admitted = http("operations", request("network", network, "diagnostics.scan"))
            assert code == 202, admitted
            return complete(admitted["operation_id"])["result"]["actuations"]
        def exhaust():
            with sqlite3.connect(data / "zeesm.sqlite", timeout=1) as connection:
                busy, _, _ = connection.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
                assert not busy
            filled = 0
            block = bytes(4096)
            with (data / "fixture-filler").open("wb", buffering=0) as output:
                while True:
                    try:
                        output.write(block)
                        filled += len(block)
                        assert filled <= 16 * 1024 * 1024
                    except OSError as error:
                        assert error.errno == errno.ENOSPC, error
                        break
            assert os.statvfs(data).f_bavail == 0
        def release():
            (data / "fixture-filler").unlink()
        try:
            emulator = start("zeesm-emulator", ["--listen", f"127.0.0.1:{radio}", "--delay-ms", "1000"])
            daemon = start("zeesm", ["serve", "--config", str(config)])
            ready()
            _, page = http("resources")
            resource = next(r for r in page["items"] if r["profile_id"] == "standard.on_off")
            target = resource["components"][0]["id"]
            body = request("component", target, "switch.toggle")
            exhaust()
            code, response = http("operations", body)
            assert code == 503, response
            assert http("health")[1]["storage"] == "unavailable"
            assert http("resources")[0] == 200
            assert not http("operations")[1]["items"]
            release()
            assert scan() == 0
            code, accepted = http("operations", body)
            assert code == 202, accepted
            assert complete(accepted["operation_id"])["status"] == "succeeded"
            assert http("health")[1]["storage"] == "ready"
            assert scan() == 1
            assert http("operations", body)[1]["operation_id"] == accepted["operation_id"]

            # Fill after durable transmission but before completion: keep uncertainty
            # across restart and never execute the accepted toggle a second time.
            uncertain = request("component", target, "switch.toggle")
            code, pending = http("operations", uncertain)
            assert code == 202, pending
            operation = pending["operation_id"]
            for _ in range(100):
                _, saved = http(f"operations/{operation}")
                if any(e["kind"] == "transmitted" for e in saved["evidence"]):
                    break
                time.sleep(0.01)
            else:
                raise AssertionError("operation was not transmitted")
            exhaust()
            time.sleep(1.3)
            assert http("health")[1]["storage"] == "unavailable"
            assert http(f"operations/{operation}")[1]["status"] != "succeeded"
            daemon.kill()
            daemon.wait(timeout=5)
            release()
            daemon = start("zeesm", ["serve", "--config", str(config)])
            ready()
            saved = http(f"operations/{operation}")[1]
            assert saved["status"] == "unknown", saved
            assert http("operations", uncertain)[1]["operation_id"] == operation
            assert http("operations", body)[1]["operation_id"] == accepted["operation_id"]
            assert scan() == 2
            print("Real tmpfs ENOSPC admission/recovery and post-transmission crash/no-replay checks passed.")

            def upload_artifact(payload):
                connection = HTTPConnection("127.0.0.1", api, timeout=10)
                connection.putrequest("POST", "/api/v1/artifacts")
                for name, value in {"Authorization": f"Bearer {token}",
                    "Content-Type": "application/octet-stream", "Content-Length": str(len(payload)),
                    "X-Zeesm-Artifact-Kind": "profile", "X-Zeesm-Artifact-Length": str(len(payload)),
                    "X-Zeesm-Artifact-Sha256": hashlib.sha256(payload).hexdigest()}.items():
                    connection.putheader(name, value)
                connection.endheaders()
                transport = connection.sock
                def send():
                    try:
                        for offset in range(0, len(payload), 65536):
                            transport.sendall(payload[offset:offset + 65536])
                    except OSError:
                        # Failure can stop reception before the request body finishes.
                        pass
                sender = threading.Thread(target=send, daemon=True)
                sender.start()
                try:
                    response = connection.getresponse()
                    return response.status, json.load(response)
                finally:
                    connection.close()
                    sender.join(timeout=10)
                    assert not sender.is_alive(), "artifact writer did not terminate"

            # Stream a valid declared artifact larger than this isolated tmpfs.
            # Concurrent response reading observes an early 503 during upload.
            code, failed = upload_artifact(bytes(10 * 1024 * 1024))
            assert code == 503, failed
            for _ in range(100):
                with sqlite3.connect(data / "zeesm.sqlite", timeout=1) as connection:
                    retained = connection.execute("SELECT count(*) FROM artifacts").fetchone()[0]
                if retained == 0 and not list((data / "artifacts").iterdir()):
                    break
                time.sleep(0.05)
            else:
                raise AssertionError("failed upload did not release its partial file and reservation")
            payload = b"storage recovered after artifact ENOSPC"
            code, artifact = upload_artifact(payload)
            assert code == 201, artifact
            download = urllib.request.Request(f"http://127.0.0.1:{api}/api/v1/artifacts/{artifact['artifact_id']}",
                headers={"Authorization": f"Bearer {token}"})
            with urllib.request.urlopen(download, timeout=5) as response:
                assert response.status == 200 and response.read() == payload
            assert scan() == 2
            assert http("health")[1]["storage"] == "ready"
            print("Real tmpfs ENOSPC artifact streaming, cleanup, quota recovery and subsequent download checks passed.")

            # Use a fresh database for high-rate observation checkpoints. Filling
            # the same isolated tmpfs must not partially commit or discard retries.
            daemon.kill()
            daemon.wait(timeout=5)
            emulator.kill()
            emulator.wait(timeout=5)
            old_data = data
            data = old_data / "telemetry"
            data.mkdir(mode=0o700)
            config.write_text(config.read_text().replace(json.dumps(str(old_data)), json.dumps(str(data))))
            start("zeesm-emulator", ["--listen", f"127.0.0.1:{radio}", "--devices", "50",
                                   "--workload", "twelve-properties", "--reports-per-second", "1000"])
            start("zeesm", ["serve", "--config", str(config)])
            ready()
            def observations():
                with sqlite3.connect(data / "zeesm.sqlite", timeout=1) as connection:
                    return connection.execute("SELECT path,body FROM observation_deltas ORDER BY path").fetchall()
            def inventory():
                with sqlite3.connect(data / "zeesm.sqlite", timeout=1) as connection:
                    return connection.execute("SELECT body FROM inventory WHERE id=1").fetchone()[0]
            for _ in range(150):
                if len(observations()) >= 500:
                    break
                time.sleep(0.1)
            else:
                raise AssertionError("telemetry did not checkpoint")
            initial = inventory()
            exhaust()
            for _ in range(100):
                if http("health")[1]["storage"] == "unavailable":
                    break
                time.sleep(0.1)
            else:
                raise AssertionError("telemetry ENOSPC was not reported")
            committed = observations()
            time.sleep(1.2)
            assert observations() == committed, "failed checkpoint partially committed"
            assert inventory() == initial, "telemetry rewrote full inventory"
            assert http("resources?limit=1")[0] == 200
            release()
            for _ in range(100):
                if http("health")[1]["storage"] == "ready" and observations() != committed:
                    break
                time.sleep(0.1)
            else:
                raise AssertionError("latest observations did not recover after ENOSPC")
            assert inventory() == initial
            print("Real tmpfs ENOSPC observation-checkpoint rollback and automatic retry checks passed.")
        finally:
            for child in reversed(children):
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=5)


if __name__ == "__main__":
    main()
