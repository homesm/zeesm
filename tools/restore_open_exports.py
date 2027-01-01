#!/usr/bin/env python3
"""Restore zeesm's open-format coordinator exports with other applications onto the emulated radios.

1. The ignored daemon E2E `open_exports_for_external_readers` (tests/coordinator_migration.rs)
   creates a network on each emulated radio type, runs and stops it, exports it with
   `network.backup.export` in the `open_coordinator_backup` format and writes the decrypted files
   into a scratch directory of this checkout. The same build provides the emulator binaries.
2. zigpy, zigpy-znp and bellows, installed from their read-only reference clones into a throwaway
   Python container, restore every file: zigpy-znp's `network_restore` onto the Z-Stack emulator,
   then its `network_backup` reads the radio back; zigpy's `BackupManager.restore_backup` (ZHA's
   restore) through bellows onto the EmberZNet emulator, then `load_network_info` reads it back
   (`tools/open_export_restorers/zigpy_restore.py`).
3. zigbee-herdsman, compiled from its read-only reference clone in a throwaway Node container,
   restores every file onto the Z-Stack emulator with its Z-Stack adapter manager, as Zigbee2MQTT
   does with a coordinator backup and a blank adapter, and reads it back with its backup code
   (`tools/open_export_restorers/herdsman_restore.js`).

Each restore runs against a fresh emulator inside the application's container (the emulators
listen on loopback only), started with `--full-host-protocol`. The read-back is compared with the
export inside the container: network key and sequence, PAN ID, extended PAN ID, channel, channel
mask, update ID, security level, coordinator IEEE, a frame counter at or above the exported one,
device link keys and their counters, network addresses and the trust centre's seed or hashed key.
The evidence file records every reference commit, the container images, the installed versions,
each application's outcome per file and field and the elapsed time of each step; it holds no keys.
The scratch files hold the emulators' test keys and are deleted when the run ends, also after a
failure. Containers run with --rm and the zeesm.ephemeral label.

    MSYS_NO_PATHCONV=1 python tools/restore_open_exports.py --target /target/feat-otainterop \
        --evidence work/open-export-restores.json

The evidence file reports the run; read it, then delete it.

Run it while holding a Rust slot: step 1 is a Cargo container. Package downloads need network
access: pip installs zigpy's dependencies and pnpm the dependencies herdsman's lock file pins.
While a restore is being worked on, `--exports DIR` restores the files an earlier step 1 left in
a directory under `work/` (built from the same target, which must still hold the emulators) and
`--applications` picks some of `zigpy-znp,bellows,zigbee-herdsman`; such a directory is not
deleted by the tool, so delete it afterwards.
"""
import argparse
import json
import os
import pathlib
import shutil
import subprocess
import sys
import time
import uuid

ROOT = pathlib.Path(__file__).resolve().parent.parent
FEATURES = 'ui,mqtt,mcp,radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-zhs'
PYTHON_IMAGE = 'python:3.12-slim'
# The development image (Dockerfile.test); it carries Node 22 with npm and corepack.
NODE_IMAGE = 'zeesm-dev:local'
# The read-only reference clones, in the folder ZEESM_REFERENCES names or in `zigbee_repos` beside this
# checkout. They may be at later commits than docs/references.md records; the evidence records the
# commit each run used.
REFERENCES = pathlib.Path(os.environ.get('ZEESM_REFERENCES') or ROOT.parent / 'zigbee_repos')
ZIGPY = REFERENCES / 'zigpy'
ZIGPY_ZNP = REFERENCES / 'zigpy-znp'
BELLOWS = REFERENCES / 'bellows'
HERDSMAN = REFERENCES / 'zigbee-herdsman'


def docker_path(path):
    """A host path as Docker Desktop on Windows takes it in a bind mount."""
    return str(path).replace('\\', '/')


def git(repository, *arguments):
    return subprocess.run(['git', '-C', str(repository), *arguments], check=True,
                          capture_output=True, text=True).stdout.strip()


def reference(repository):
    if not (repository / '.git').exists():
        raise SystemExit(f'{repository} is not a git checkout')
    return {'path': docker_path(repository), 'commit': git(repository, 'rev-parse', 'HEAD'),
            'clean': git(repository, 'status', '--porcelain', '--untracked-files=no') == ''}


def run(command, environment=None, timeout=3600):
    """Runs one step and returns its standard output and elapsed seconds; fails on error."""
    started = time.monotonic()
    result = subprocess.run(command, capture_output=True, text=True, timeout=timeout, cwd=ROOT,
                            env={**os.environ, **(environment or {})})
    elapsed = round(time.monotonic() - started, 2)
    if result.returncode != 0:
        sys.stderr.write(result.stdout[-4000:] + result.stderr[-4000:])
        raise SystemExit(f'step failed ({result.returncode}): {" ".join(command[:6])} ...')
    return result.stdout, elapsed


def outcomes(output):
    lines = [json.loads(line) for line in output.splitlines() if line.startswith('{')]
    by_application = {}
    for line in lines:
        by_application.setdefault(line['application'], {})[line['file']] = line['result']
    return by_application


def environment(output):
    found = {}
    for line in output.splitlines():
        if '=' in line and not line.startswith('{'):
            key, value = line.split('=', 1)
            if key == 'freeze':
                found.setdefault('freeze', []).append(value)
            else:
                found.setdefault(key, value)
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    parser.add_argument('--target', required=True, help='Cargo target directory in the volume')
    parser.add_argument('--evidence', required=True, type=pathlib.Path)
    parser.add_argument('--memory', default='3328m')
    parser.add_argument('--exports', type=pathlib.Path,
                        help='a directory under work/ holding exports from an earlier run')
    parser.add_argument('--applications', default='zigpy-znp,bellows,zigbee-herdsman')
    arguments = parser.parse_args()
    applications = arguments.applications.split(',')
    unknown = set(applications) - {'zigpy-znp', 'bellows', 'zigbee-herdsman'}
    if unknown:
        raise SystemExit(f'unknown applications: {sorted(unknown)}')
    # Git Bash rewrites an argument such as /target/x into a Windows path unless the call is
    # prefixed with MSYS_NO_PATHCONV=1; such a path would seed a target inside the checkout.
    if not arguments.target.startswith('/target/') or arguments.target.count('/') != 2:
        raise SystemExit('--target must be a target directory in the volume, such as '
                         '/target/feat-name (run with MSYS_NO_PATHCONV=1 from Git Bash)')
    subpath = arguments.target.removeprefix('/target/') + '/debug'
    references = {'zigpy': reference(ZIGPY), 'zigpy-znp': reference(ZIGPY_ZNP),
                  'bellows': reference(BELLOWS), 'zigbee-herdsman': reference(HERDSMAN)}
    reused = arguments.exports is not None
    if reused:
        scratch = arguments.exports.resolve()
        if scratch.parent != ROOT / 'work' or not scratch.is_dir():
            raise SystemExit('--exports must be an existing directory directly under work/')
    else:
        scratch = ROOT / 'work' / f'open-export-{uuid.uuid4().hex}'
        scratch.mkdir(parents=True)
    steps = {}
    zigpy_output = herdsman_output = ''
    try:
        if not reused:
            # The shell that runs this tool (Git Bash on Windows), not the system directory's.
            shell = shutil.which('bash')
            if shell is None:
                raise SystemExit('bash is required to run tools/cargo-docker.sh')
            _, steps['exports_seconds_with_build'] = run(
                [shell, 'tools/cargo-docker.sh', 'cargo', 'test', '--locked', '--features',
                 FEATURES, '--test', 'coordinator_migration', 'open_exports_for_external_readers',
                 '--', '--ignored', '--exact'],
                {'ZEESM_TARGET': arguments.target, 'ZEESM_LOWMEM': '1',
                 'ZEESM_MEMORY': arguments.memory, 'MSYS_NO_PATHCONV': '1',
                 'ZEESM_DOCKER_ARGS': f'-e ZEESM_OPEN_EXPORT_DIR=/buildsrc/work/{scratch.name}'})
        files = sorted(p.name for p in scratch.glob('*.json'))
        if not files:
            raise SystemExit('the export test wrote no files')
        mounts = ['-v', f'{docker_path(scratch)}:/exports:ro',
                  '-v', f'{docker_path(ROOT / "tools" / "open_export_restorers")}:/restorers:ro',
                  '--mount', f'type=volume,src=zeesm-target,dst=/emu,volume-subpath={subpath},readonly']
        python_runs = ' '.join(f'python -I /restorers/zigpy_restore.py {a} /exports /emu;'
                               for a in applications if a != 'zigbee-herdsman')
        if python_runs:
            zigpy_output, steps['zigpy_seconds'] = run(
                ['docker', 'run', '--rm', '--label', 'zeesm.ephemeral=1', '--memory=1g',
                 '-v', f'{docker_path(ZIGPY)}:/ref/zigpy:ro',
                 '-v', f'{docker_path(ZIGPY_ZNP)}:/ref/zigpy-znp:ro',
                 '-v', f'{docker_path(BELLOWS)}:/ref/bellows:ro', *mounts, PYTHON_IMAGE, 'sh', '-c',
                 'set -e; for r in zigpy zigpy-znp bellows; do cp -r /ref/$r /tmp/$r; rm -rf /tmp/$r/.git; done; '
                 'pip install --quiet --no-cache-dir --root-user-action=ignore /tmp/zigpy >/dev/null; '
                 # The checkouts carry no git metadata here, so their versions fall back to a
                 # placeholder that fails the libraries' zigpy version pins: install them without
                 # dependencies and add the ones zigpy does not bring.
                 'pip install --quiet --no-cache-dir --root-user-action=ignore --no-deps /tmp/zigpy-znp /tmp/bellows >/dev/null; '
                 'pip install --quiet --no-cache-dir --root-user-action=ignore coloredlogs click click-log >/dev/null; '
                 'echo "python=$(python --version 2>&1)"; pip freeze | sed "s/^/freeze=/"; '
                 + python_runs], timeout=7200)
        if 'zigbee-herdsman' in applications:
            herdsman_output, steps['herdsman_seconds'] = run(
                ['docker', 'run', '--rm', '--label', 'zeesm.ephemeral=1', '--memory=2g',
                 '-v', f'{docker_path(HERDSMAN)}:/ref/herdsman:ro', *mounts, NODE_IMAGE, 'sh', '-c',
                 'set -e; mkdir /tmp/h; cd /ref/herdsman; '
                 'cp -r src package.json pnpm-lock.yaml tsconfig.json /tmp/h/; '
                 'test ! -f pnpm-workspace.yaml || cp pnpm-workspace.yaml /tmp/h/; cd /tmp/h; '
                 'export COREPACK_ENABLE_DOWNLOAD_PROMPT=0; corepack enable >/dev/null 2>&1; '
                 'pnpm install --frozen-lockfile --ignore-scripts >/dev/null; '
                 'echo "node=$(node --version)"; echo "pnpm=$(pnpm --version)"; '
                 'echo "typescript=$(node -p "require(\'typescript/package.json\').version")"; '
                 # Compiled next to package.json: herdsman's backup code reads its own version from it.
                 'pnpm exec tsc -p tsconfig.json --outDir /tmp/h/dist --composite false --incremental false '
                 '--declaration false --declarationMap false --sourceMap false >/tmp/tsc.log 2>&1 '
                 '|| echo "tsc_errors=$(grep -c error /tmp/tsc.log)"; '
                 'test -f /tmp/h/dist/adapter/z-stack/adapter/manager.js; '
                 'NODE_PATH=/tmp/h/node_modules node /restorers/herdsman_restore.js /exports /tmp/h/dist /emu'],
                timeout=7200)
    finally:
        if not reused:
            shutil.rmtree(scratch, ignore_errors=False)
    results = {**outcomes(zigpy_output), **outcomes(herdsman_output)}
    fields = ('network_key', 'key_sequence', 'pan_id', 'extended_pan_id', 'channel',
              'coordinator_ieee', 'frame_counter_at_or_above', 'link_keys')
    summary = {application: {name: {'restored': result.get('restored', False),
                                     'fields_equal': [f for f in fields if result.get(f) is True],
                                     'fields_different': [f for f in fields if result.get(f) is False]}
                             for name, result in per_file.items()}
               for application, per_file in results.items()}
    evidence = {
        'kind': 'Open-format coordinator exports restored by zigpy-znp, bellows and zigbee-herdsman '
                'onto the emulated radios',
        'date': time.strftime('%Y-%m-%d'),
        'zeesm_commit': git(ROOT, 'rev-parse', 'HEAD'),
        'zeesm_tree_clean': git(ROOT, 'status', '--porcelain', '--untracked-files=no') == '',
        'references': references,
        'images': {'python': PYTHON_IMAGE, 'node': NODE_IMAGE},
        'environment': {'python': environment(zigpy_output), 'node': environment(herdsman_output)},
        'elapsed_seconds': steps,
        'files': files,
        'summary': summary,
        'results': results,
    }
    arguments.evidence.parent.mkdir(parents=True, exist_ok=True)
    arguments.evidence.write_text(json.dumps(evidence, indent=1) + '\n', encoding='utf-8',
                                  newline='\n')
    print(json.dumps(summary, indent=1))


if __name__ == '__main__':
    main()
