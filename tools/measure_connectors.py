#!/usr/bin/env python3
"""Idle RSS/CPU of the daemon with optional connectors off, on, switched off live, and in a
headless build; and MQTT alone with Home Assistant discovery, without (`ha`) and with health
reports every minute (`ha_health`). Emulator devices; one network; a local Mosquitto broker for
MQTT."""
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import platform
import secrets
import statistics
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid

from measure import port, process_sample
from measure_timing import timed_case

CASES = ("off", "on", "switched_off", "headless")
# MQTT only, with discovery; `ha_health` adds `bridge/health` every minute and its sensors.
HA = ("ha", "ha_health")
# Builds that release allocator pages after a live switch-off report that case as "released".
SWITCHED = ("switched_off", "released")


def connectors(config, enabled, broker):
    return {
        "mqtt": {**config["mqtt"], "enabled": enabled, "broker": broker},
        "mcp": {**config["mcp"], "enabled": enabled},
        "zha": config["zha"],
    }


@timed_case
def run(args, devices, case):
    full, headless = args.full.resolve(), args.headless.resolve()
    binary = headless if case == "headless" else full
    profile = "compact" if devices <= 250 else "standard"
    network = str(uuid.uuid4())
    children = []
    result = {"schema_version": 1, "measurement_kind": "connector idle cost", "devices": devices, "case": case,
              "resource_profile": profile, "binary_sha256": hashlib.sha256((binary / "zeesm").read_bytes()).hexdigest(),
              "binary_bytes": (binary / "zeesm").stat().st_size, "binary_dir": str(binary), "warmup_seconds": args.warmup, "sampling_seconds": args.sampling,
              "sampling_interval_seconds": 1, "host": {"uname": list(platform.uname()), "python": platform.python_version()}}
    with tempfile.TemporaryDirectory(prefix="zeesm-connectors-") as temporary:
        root = Path(temporary)
        token = secrets.token_hex(32)
        (root / "token").write_text(token)
        (root / "token").chmod(0o600)
        radio_port, api_port, broker_port = port(), port(), port()
        on = case in ("on", *SWITCHED)
        connector_config = ""
        if case in HA:
            health = "health_interval_minutes=1\n" if case == "ha_health" else ""
            connector_config = f'[mqtt]\nenabled=true\nbroker="127.0.0.1:{broker_port}"\ndiscovery=true\n{health}'
        if on:
            ui = args.ui.resolve()
            connector_config = (f'[ui]\nenabled=true\nassets_dir={json.dumps(str(ui))}\n'
                                f'[mqtt]\nenabled=true\nbroker="127.0.0.1:{broker_port}"\n'
                                f'[mcp]\nenabled=true\nresource="http://127.0.0.1:{api_port}/mcp"\nissuer="http://127.0.0.1:9/"\njwks_url="http://127.0.0.1:9/jwks"\n'
                                f'[[mcp.principals]]\nsubject="measure"\nscopes=["read"]\n')
        config = root / "config.toml"
        config.write_text(f'schema_version=1\nresource_profile="{profile}"\ndata_dir={json.dumps(str(root / "data"))}\n'
                          f'[api]\nunix_socket=""\nlisten="127.0.0.1:{api_port}"\ntoken_file={json.dumps(str(root / "token"))}\n'
                          f'{connector_config}[[networks]]\nid="{network}"\nname="Measured emulator"\nbackend="emulator"\n'
                          f'transport="tcp:127.0.0.1:{radio_port}"\nmode="attach"\n')

        def api(path, data=None):
            request = urllib.request.Request(f"http://127.0.0.1:{api_port}/api/v1/{path}", data=None if data is None else json.dumps(data).encode(),
                                             headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"})
            with urllib.request.urlopen(request, timeout=5) as response:
                return json.load(response)

        try:
            if on or case in HA:
                children.append(subprocess.Popen(["mosquitto", "-p", str(broker_port)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
            children.append(subprocess.Popen([str((args.emulator or binary) / "zeesm-emulator"), "--listen", f"127.0.0.1:{radio_port}", "--network-id", network,
                                              "--devices", str(devices)], stdout=subprocess.DEVNULL))
            daemon = subprocess.Popen([str(binary / "zeesm"), "serve", "--config", str(config)], stdout=subprocess.DEVNULL)
            children.append(daemon)
            for _ in range(1200):
                try:
                    if api("health")["networks"][0]["state"] == "ready":
                        break
                except (OSError, urllib.error.URLError, KeyError, IndexError):
                    pass
                time.sleep(0.05)
            else:
                raise RuntimeError("daemon did not become ready")
            if case in ("on", *HA):
                deadline = time.monotonic() + 30
                while api("runtime")["connector_status"]["mqtt"]["state"] != "live":
                    if time.monotonic() > deadline:
                        raise RuntimeError("MQTT did not connect")
                    time.sleep(0.2)
            if case in SWITCHED:
                time.sleep(args.warmup)
                result["before_switch_off_rss_bytes"] = process_sample(daemon.pid)["rss_bytes"]
                current = api("configuration")
                settings = connectors(current["configuration"], False, current["configuration"]["mqtt"]["broker"])
                accepted = api("operations", {"request_id": str(uuid.uuid4()), "admit_before": (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)).isoformat(),
                                              "target": {"kind": "service", "id": "daemon"}, "action": "configuration.connectors.set",
                                              "arguments": {"settings": settings}, "timeout_ms": 30000, "expected_revision": current["revision"]})
                while True:
                    operation = api(f"operations/{accepted['operation_id']}")
                    if operation["status"] not in ("queued", "running"):
                        assert operation["status"] == "succeeded", operation
                        break
                    time.sleep(0.05)
                status = api("runtime")["connector_status"]
                assert status["mqtt"]["state"] == "off" and status["mqtt"]["sessions"] == 0 and status["mcp"]["state"] == "off", status
            time.sleep(args.warmup)
            samples = [process_sample(daemon.pid)]
            end = time.monotonic() + args.sampling
            while time.monotonic() < end:
                time.sleep(max(0, min(1, end - time.monotonic())))
                samples.append(process_sample(daemon.pid))
            first, last = samples[0], samples[-1]
            result["connector_status"] = api("runtime")["connector_status"] if case != "headless" else None
            result["idle"] = {"duration_seconds": last["at_monotonic"] - first["at_monotonic"],
                              "rss_median_bytes": statistics.median(s["rss_bytes"] for s in samples),
                              "rss_anon_median_bytes": statistics.median(s["rss_anon_bytes"] for s in samples),
                              "rss_peak_bytes": max(s["rss_bytes"] for s in samples),
                              "threads": last["threads"], "fds": last["fds"],
                              "cpu_percent_one_core": 100 * (last["cpu_seconds"] - first["cpu_seconds"]) / (last["at_monotonic"] - first["at_monotonic"])}
            status = Path(f"/proc/{daemon.pid}/status").read_text()
            result["idle"]["vm_hwm_bytes"] = int(next(line for line in status.splitlines() if line.startswith("VmHWM")).split()[1]) * 1024
        finally:
            for child in reversed(children):
                child.terminate()
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--full", type=Path, required=True, help="directory with zeesm and zeesm-emulator built with ui,mqtt,mcp")
    parser.add_argument("--headless", type=Path, required=True, help="directory with a build without optional features")
    parser.add_argument("--emulator", type=Path, help="directory whose zeesm-emulator to use (for example a glibc one beside a musl daemon)")
    parser.add_argument("--ui", type=Path, required=True, help="built UI package directory")
    parser.add_argument("--devices", type=int, nargs="+", default=[50, 200, 1000])
    parser.add_argument("--warmup", type=int, default=10)
    parser.add_argument("--sampling", type=int, default=30)
    parser.add_argument("--cases", nargs="+", choices=CASES + HA + ("released",), default=list(CASES))
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    results = []
    for devices in args.devices:
        for case in args.cases:
            results.append(run(args, devices, case))
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps({"schema_version": 1, "repetitions": 1, "cases": results,
                                       "sum_elapsed_seconds": sum(r["elapsed_seconds"] for r in results)}, indent=2) + "\n")
    for r in results:
        print(f'{r["devices"]:>5} {r["case"]:<13} rss {r["idle"]["rss_median_bytes"] / 2**20:7.2f} MiB  '
              f'private {r["idle"]["rss_anon_median_bytes"] / 2**20:7.2f} MiB  peak {r["idle"]["vm_hwm_bytes"] / 2**20:7.2f} MiB  '
              f'cpu {r["idle"]["cpu_percent_one_core"]:5.2f}%  threads {r["idle"]["threads"]}  elapsed {r["elapsed_seconds"]:.1f}s', flush=True)


if __name__ == "__main__":
    main()
