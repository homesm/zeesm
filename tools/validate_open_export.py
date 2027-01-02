#!/usr/bin/env python3
"""Validate zeesm's open-format coordinator exports with the readers other applications use.

1. The ignored daemon E2E `open_exports_for_external_readers` (tests/coordinator_migration.rs)
   creates a network on each emulated radio type, runs and stops it, exports it with
   `network.backup.export` in the `open_coordinator_backup` format and writes the decrypted files
   into a scratch directory of this checkout.
2. zigpy, installed from its read-only reference clone into a throwaway Python container, reads
   every file with `NetworkBackup.from_dict` (ZHA's restore path) through
   `tools/open_export_readers/zigpy_reader.py`.
3. zigbee-herdsman, compiled from its read-only reference clone in a throwaway Node container,
   reads every file with Zigbee2MQTT's backup code (`readBackup`, `fromUnifiedBackup` and the
   Z-Stack, EmberZNet and deCONZ adapters' stored-backup readers) through
   `tools/open_export_readers/herdsman_reader.js`.

The references are run, never copied or modified (zigpy is GPL-3.0, zigbee-herdsman MIT). The
evidence file records both commits, the container images, every reader's verdict per file and
the elapsed time of each step; it holds no keys (the readers compare them and print only the
outcome). The scratch files hold the emulators' test keys and are deleted when the run ends,
also after a failure. Containers run with --rm and the zeesm.ephemeral label.

    MSYS_NO_PATHCONV=1 python tools/validate_open_export.py --target /target/feat-backup2 \
        --evidence work/open-export-readers.json

The evidence file reports the run; read it, then delete it.

Package downloads need network access: pip installs zigpy's dependencies and pnpm the
dependencies herdsman's lock file pins.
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


def verdicts(output, reader):
    lines = [json.loads(line) for line in output.splitlines() if line.startswith('{')]
    return {line['file']: line['result'] for line in lines if line.get('reader') == reader}


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    parser.add_argument('--target', required=True, help='Cargo target directory in the volume')
    parser.add_argument('--evidence', required=True, type=pathlib.Path)
    parser.add_argument('--memory', default='3328m')
    arguments = parser.parse_args()
    # Git Bash rewrites an argument such as /target/x into a Windows path unless the call is
    # prefixed with MSYS_NO_PATHCONV=1; such a path would seed a target inside the checkout.
    if not arguments.target.startswith('/target/'):
        raise SystemExit('--target must be a target directory in the volume, such as '
                         '/target/feat-name (run with MSYS_NO_PATHCONV=1 from Git Bash)')
    references = {'zigpy': reference(ZIGPY), 'zigbee-herdsman': reference(HERDSMAN)}
    scratch = ROOT / 'work' / f'open-export-{uuid.uuid4().hex}'
    scratch.mkdir(parents=True)
    steps = {}
    try:
        # The shell that runs this tool (Git Bash on Windows), not the system directory's.
        shell = shutil.which('bash')
        if shell is None:
            raise SystemExit('bash is required to run tools/cargo-docker.sh')
        _, steps['exports_seconds_with_build'] = run(
            [shell, 'tools/cargo-docker.sh', 'cargo', 'test', '--locked', '--features', FEATURES,
             '--test', 'coordinator_migration', 'open_exports_for_external_readers', '--',
             '--ignored', '--exact'],
            {'ZEESM_TARGET': arguments.target, 'ZEESM_LOWMEM': '1', 'ZEESM_MEMORY': arguments.memory,
             'MSYS_NO_PATHCONV': '1',
             'ZEESM_DOCKER_ARGS': f'-e ZEESM_OPEN_EXPORT_DIR=/buildsrc/work/{scratch.name}'})
        files = sorted(p.name for p in scratch.glob('*.json'))
        if not files:
            raise SystemExit('the export test wrote no files')
        mounts = ['-v', f'{docker_path(scratch)}:/exports:ro',
                  '-v', f'{docker_path(ROOT / "tools" / "open_export_readers")}:/readers:ro']
        zigpy_output, steps['zigpy_seconds'] = run(
            ['docker', 'run', '--rm', '--label', 'zeesm.ephemeral=1', '--memory=1g',
             '-v', f'{docker_path(ZIGPY)}:/ref/zigpy:ro', *mounts, PYTHON_IMAGE, 'sh', '-c',
             'set -e; cp -r /ref/zigpy /tmp/zigpy; rm -rf /tmp/zigpy/.git; '
             'pip install --quiet --no-cache-dir --root-user-action=ignore /tmp/zigpy >/dev/null; '
             'echo "python=$(python --version 2>&1)"; pip freeze | sed "s/^/freeze=/"; '
             'python -I /readers/zigpy_reader.py /exports'])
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
             'pnpm exec tsc -p tsconfig.json --outDir /tmp/out --composite false --incremental false '
             '--declaration false --declarationMap false --sourceMap false >/tmp/tsc.log 2>&1 '
             '|| echo "tsc_errors=$(grep -c error /tmp/tsc.log)"; '
             'test -f /tmp/out/utils/backup.js; '
             'NODE_PATH=/tmp/h/node_modules node /readers/herdsman_reader.js /exports /tmp/out'])
    finally:
        shutil.rmtree(scratch, ignore_errors=False)
    environment = {}
    for output in (zigpy_output, herdsman_output):
        for line in output.splitlines():
            if '=' in line and not line.startswith('{'):
                key, value = line.split('=', 1)
                environment.setdefault(key, [] if key == 'freeze' else value)
                if key == 'freeze':
                    environment['freeze'].append(value)
    zigpy, herdsman = verdicts(zigpy_output, 'zigpy'), verdicts(herdsman_output, 'zigbee-herdsman')
    value_keys = ('coordinator_ieee', 'pan_id', 'extended_pan_id', 'channel', 'security_level',
                  'nwk_update_id', 'network_key', 'key_sequence', 'frame_counter')
    summary = {}
    for name in files:
        z, h = zigpy.get(name, {}), herdsman.get(name, {})
        summary[name] = {
            'zigpy_reads_every_value': z.get('parsed', False) and all(
                z.get(k) is True for k in (*value_keys, 'channel_mask', 'network_addresses',
                                           'children', 'link_keys', 'stack_specific')),
            'zha_restore_accepts': z.get('complete') is True,
            'herdsman_reads_every_value': h.get('parsed', False) and all(
                h.get(k) is True for k in (*value_keys, 'channel_list', 'devices_match',
                                           'tclk_seed', 'hashed_tclk')),
            'herdsman_adapters_accepting': sorted(
                a for a, v in h.get('adapters', {}).items() if v.get('accepted')),
        }
    evidence = {
        'kind': 'Open-format coordinator exports read by zigpy and zigbee-herdsman',
        'date': time.strftime('%Y-%m-%d'),
        'zeesm_commit': git(ROOT, 'rev-parse', 'HEAD'),
        'zeesm_tree_clean': git(ROOT, 'status', '--porcelain', '--untracked-files=no') == '',
        'references': references,
        'images': {'python': PYTHON_IMAGE, 'node': NODE_IMAGE},
        'environment': environment,
        'elapsed_seconds': steps,
        'files': files,
        'summary': summary,
        'zigpy': zigpy,
        'zigbee_herdsman': herdsman,
    }
    arguments.evidence.parent.mkdir(parents=True, exist_ok=True)
    arguments.evidence.write_text(json.dumps(evidence, indent=1) + '\n', encoding='utf-8',
                                  newline='\n')
    print(json.dumps(summary, indent=1))


if __name__ == '__main__':
    main()
