#!/usr/bin/env python3
"""Validate the HTTP MCP connector with Authelia as an issuer on another host.

Authelia, pinned by version and image digest, runs in its own container under the host name
issuer.zeesm.test on a new Docker network. The ignored e2e test
`mcp_http_external_authelia_on_another_host_issues_scoped_audience_bound_rotating_tokens` runs
in the shared Rust build image (tools/cargo-docker.sh) on the same network: it writes Authelia's
configuration, private authority, certificate and signing keys into a directory both containers
mount, starts and restarts Authelia through tests/fixtures/authelia/supervise.sh, and checks the
gateway against the tokens Authelia issues. The containers carry the ephemeral label and are
removed, with the network and the shared directory, when the run ends, also after a failure.

  MSYS_NO_PATHCONV=1 ZEESM_TARGET=/target/feat-x ZEESM_LOWMEM=1 python tools/validate_mcp_authelia.py

On Windows, MSYS_NO_PATHCONV=1 keeps the shell from rewriting the target path. The cargo-docker.sh settings (ZEESM_TARGET, ZEESM_MEMORY, ZEESM_LOWMEM, ...) pass through.
"""
import os
import pathlib
import shutil
import subprocess
import sys
import time
import uuid

IMAGE = (
    "authelia/authelia:4.39.28"
    "@sha256:bd97cff4fcbf715b5ff1f9ae286afbe6033afce385302520b0368122d43a6f54"
)
HOST = "issuer.zeesm.test"
FEATURES = "ui,mqtt,mcp,radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-zhs"
TEST = "mcp_http_external_authelia_on_another_host_issues_scoped_audience_bound_rotating_tokens"


def docker(*arguments, check=True):
    return subprocess.run(["docker", *arguments], check=check, capture_output=True, text=True)


def main():
    target = os.environ.get("ZEESM_TARGET", "/target")
    if not target.startswith("/"):
        sys.exit(f"ZEESM_TARGET is the host path {target!r}; set MSYS_NO_PATHCONV=1 on Windows")
    root = pathlib.Path(__file__).resolve().parent.parent
    run = uuid.uuid4().hex[:8]
    shared = root / "work" / f"authelia-{run}"
    shared.mkdir(parents=True)
    network = f"zeesm-issuer-{run}"
    container = f"zeesm-authelia-{run}"
    started = time.monotonic()
    docker("network", "create", "--label", "zeesm.ephemeral=1", network)
    try:
        docker(
            "run", "-d", "--rm", "--label", "zeesm.ephemeral=1", "--name", container,
            "--network", network, "--network-alias", HOST, "--memory", "256m",
            "-v", f"{shared.as_posix()}:/shared",
            "-v", f"{(root / 'tests/fixtures/authelia/supervise.sh').as_posix()}:/supervise.sh:ro",
            "--entrypoint", "/bin/sh", IMAGE, "/supervise.sh",
        )
        environment = dict(os.environ)
        environment["ZEESM_DOCKER_ARGS"] = " ".join([
            environment.get("ZEESM_DOCKER_ARGS", ""),
            f"--network {network}",
            f"-e ZEESM_EXTERNAL_ISSUER_DIR=/buildsrc/work/authelia-{run}",
            f"-e ZEESM_EXTERNAL_ISSUER_HOST={HOST}",
        ]).strip()
        test = subprocess.run(
            [
                "sh", str(root / "tools/cargo-docker.sh"), "cargo", "test", "--locked",
                "--features", FEATURES, "--test", "e2e", "--", "--ignored", "--exact",
                f"mcp_http_tests::authelia::{TEST}",
            ],
            env=environment,
            cwd=root,
        )
        for log in sorted(shared.glob("authelia-*.log")):
            print(f"--- {log.name}", file=sys.stderr)
            print(log.read_text(errors="replace")[-4000:], file=sys.stderr)
        print(f"elapsed {time.monotonic() - started:.1f} s, test exit {test.returncode}")
        return test.returncode
    finally:
        # Every step runs; the ones that fail are reported once all have run.
        problems = []
        (shared / "stop").touch()
        docker("rm", "-f", container, check=False)
        deadline = time.monotonic() + 30
        while docker("ps", "-aq", "--filter", f"name=^{container}$").stdout.strip():
            if time.monotonic() > deadline:
                problems.append(f"container {container} is still present")
                break
            time.sleep(1)
        removed = docker("network", "rm", network, check=False)
        if removed.returncode != 0:
            problems.append(f"network {network}: {removed.stderr.strip()}")
        shutil.rmtree(shared)
        if problems:
            raise RuntimeError("; ".join(problems))


if __name__ == "__main__":
    sys.exit(main())
