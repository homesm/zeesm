#!/usr/bin/env python3
"""Reproducible Linux process measurements; does not certify the product workload."""
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import platform
import secrets
import socket
import statistics
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid


def port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def process_sample(pid):
    root = Path(f"/proc/{pid}")
    status = dict(line.split(":", 1) for line in (root / "status").read_text().splitlines() if ":" in line)
    stat = (root / "stat").read_text().rsplit(")", 1)[1].split()
    # Kernels without task I/O accounting (Docker Desktop's WSL2 6.18) have no io file: unknown.
    io = dict(line.split(":", 1) for line in (root / "io").read_text().splitlines()) if (root / "io").exists() else None
    return {
        "at_monotonic": time.monotonic(),
        "rss_bytes": int(status["VmRSS"].split()[0]) * 1024,
        # Reuse the same status read. Missing kernel fields are unknown, not zero.
        # These sampled counters distinguish ownership classes, not live allocations.
        "rss_anon_bytes": int(status["RssAnon"].split()[0]) * 1024 if "RssAnon" in status else None,
        "rss_file_bytes": int(status["RssFile"].split()[0]) * 1024 if "RssFile" in status else None,
        "rss_shmem_bytes": int(status["RssShmem"].split()[0]) * 1024 if "RssShmem" in status else None,
        "cpu_seconds": (int(stat[11]) + int(stat[12])) / os.sysconf("SC_CLK_TCK"),
        "threads": int(status["Threads"]),
        "write_bytes": int(io["write_bytes"]) if io else None,
        "read_bytes": int(io["read_bytes"]) if io else None,
        "fds": len(list((root / "fd").iterdir())),
    }


def percentile(values, percent):
    values = sorted(values)
    return values[min(len(values) - 1, int((len(values) - 1) * percent))]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--devices", type=int, default=200)
    parser.add_argument("--idle-seconds", type=int, default=900)
    parser.add_argument("--control-seconds", type=int, default=60)
    parser.add_argument("--commands-per-second", type=float, default=2)
    parser.add_argument("--binary-dir", type=Path, default=Path("target/release"))
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not 1 <= args.devices <= 1000 or args.idle_seconds < 1 or args.control_seconds < 1 or not 0 < args.commands_per_second <= 4:
        parser.error("invalid workload bounds")
    result = run(args)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2) + "\n")


from measure_timing import timed_case


@timed_case
def run(args):
    binaries = args.binary_dir.resolve()
    profile = "compact" if args.devices <= 250 else "standard"
    network = str(uuid.uuid4())
    children = []
    result = {"schema_version": 1, "measurement_kind": "emulator idle and command probe", "product_workload_compliant": False,
              "limitations": ["Host is not the specified Pi/kernel/storage reference", "One property/device; 50% switches and 50% temperature sensors", "No sustained unsolicited report/event load", "Core/API only; optional consumers disabled", "Not a 72-hour soak"],
              "host": {"uname": list(platform.uname()), "python": platform.python_version()}, "devices": args.devices, "resource_profile": profile,
              "binary_sha256": hashlib.sha256((binaries / "zeesm").read_bytes()).hexdigest(), "binary_bytes": (binaries / "zeesm").stat().st_size,
              "started_at": datetime.datetime.now(datetime.timezone.utc).isoformat()}
    with tempfile.TemporaryDirectory(prefix="zeesm-measure-") as temporary:
        root = Path(temporary)
        token = secrets.token_hex(32)
        (root / "token").write_text(token)
        (root / "token").chmod(0o600)
        radio_port, api_port = port(), port()
        config = root / "config.toml"
        config.write_text(f'schema_version=1\nresource_profile="{profile}"\ndata_dir={json.dumps(str(root / "data"))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:{api_port}"\ntoken_file={json.dumps(str(root / "token"))}\n[[networks]]\nid="{network}"\nname="Measured emulator"\nbackend="emulator"\ntransport="tcp:127.0.0.1:{radio_port}"\nmode="attach"\n')

        def api(path, data=None):
            request = urllib.request.Request(f"http://127.0.0.1:{api_port}/api/v1/{path}", data=None if data is None else json.dumps(data).encode(),
                                             headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"})
            with urllib.request.urlopen(request, timeout=5) as response:
                return json.load(response)

        try:
            children.append(subprocess.Popen([str(binaries / "zeesm-emulator"), "--listen", f"127.0.0.1:{radio_port}", "--network-id", network, "--devices", str(args.devices)], stdout=subprocess.DEVNULL))
            started = time.monotonic()
            daemon = subprocess.Popen([str(binaries / "zeesm"), "serve", "--config", str(config)], stdout=subprocess.DEVNULL)
            children.append(daemon)
            api_ready = None
            for _ in range(300):
                try:
                    health = api("health")
                    if api_ready is None:
                        api_ready = time.monotonic() - started
                    if health["networks"][0]["state"] == "ready":
                        break
                except (OSError, urllib.error.URLError):
                    pass
                time.sleep(0.05)
            else:
                raise RuntimeError("daemon did not become ready")
            result["api_ready_seconds"] = api_ready
            result["inventory_ready_seconds"] = time.monotonic() - started
            resources, cursor = [], None
            while True:
                page = api("resources?limit=100" + (f"&cursor={cursor}" if cursor else ""))
                resources.extend(page["items"])
                cursor = page["next_cursor"]
                if not cursor:
                    break
            assert len(resources) == args.devices
            switches = [r["components"][0]["id"] for r in resources if r["profile_id"] == "standard.on_off"]
            time.sleep(2)
            samples = [process_sample(daemon.pid)]
            idle_end = time.monotonic() + args.idle_seconds
            print(f"Measuring {args.devices} devices: idle for {args.idle_seconds}s", flush=True)
            while time.monotonic() < idle_end:
                time.sleep(max(0, min(5, idle_end - time.monotonic())))
                samples.append(process_sample(daemon.pid))
            first, last = samples[0], samples[-1]
            result["idle"] = {"duration_seconds": last["at_monotonic"] - first["at_monotonic"], "rss_median_bytes": statistics.median(s["rss_bytes"] for s in samples), "rss_peak_bytes": max(s["rss_bytes"] for s in samples), "cpu_percent_one_core": 100 * (last["cpu_seconds"] - first["cpu_seconds"]) / (last["at_monotonic"] - first["at_monotonic"]), "samples": samples}
            print(f"Measuring {args.devices} devices: control for {args.control_seconds}s", flush=True)
            latencies, outcomes, samples = [], [], [process_sample(daemon.pid)]
            control_start = time.monotonic()
            index = 0
            while time.monotonic() - control_start < args.control_seconds:
                begin = time.monotonic()
                accepted = api("operations", {"request_id": str(uuid.uuid4()), "admit_before": (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)).isoformat(), "target": {"kind": "component", "id": switches[index % len(switches)]}, "action": "switch.set", "arguments": {"on": index % 2 == 0}, "timeout_ms": 5000})
                latencies.append((time.monotonic() - begin) * 1000)
                while True:
                    operation = api(f"operations/{accepted['operation_id']}")
                    if operation["status"] not in ("queued", "running"):
                        assert operation["status"] == "succeeded", operation
                        break
                    time.sleep(0.025)
                outcomes.append((time.monotonic() - begin) * 1000)
                index += 1
                samples.append(process_sample(daemon.pid))
                time.sleep(max(0, control_start + index / args.commands_per_second - time.monotonic()))
            first, last = samples[0], process_sample(daemon.pid)
            result["control"] = {"commands": index, "duration_seconds": last["at_monotonic"] - first["at_monotonic"], "admission_p95_ms": percentile(latencies, .95), "admission_p99_ms": percentile(latencies, .99), "outcome_p99_ms": percentile(outcomes, .99), "rss_peak_bytes": max(s["rss_bytes"] for s in samples), "cpu_percent_one_core": 100 * (last["cpu_seconds"] - first["cpu_seconds"]) / (last["at_monotonic"] - first["at_monotonic"]), "write_bytes": None if last["write_bytes"] is None else last["write_bytes"] - first["write_bytes"], "admission_samples_ms": latencies, "outcome_samples_ms": outcomes, "process_samples": samples}
            result["finished_at"] = datetime.datetime.now(datetime.timezone.utc).isoformat()
            print(json.dumps({"output": str(args.output), "devices": args.devices, "idle_rss_mib": result["idle"]["rss_median_bytes"] / 2**20, "idle_cpu_percent": result["idle"]["cpu_percent_one_core"], "admission_p99_ms": result["control"]["admission_p99_ms"]}), flush=True)
        finally:
            for child in reversed(children):
                child.terminate()
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()

    return result


if __name__ == "__main__":
    main()
