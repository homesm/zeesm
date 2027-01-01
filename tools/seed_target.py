#!/usr/bin/env python3
"""Seed a new Cargo target directory with dependencies another target already built.

A branch's first build in an empty target directory otherwise compiles every dependency again
(several minutes at one job). `tools/cargo-docker.sh` runs this inside the build container before
the command: when `$CARGO_TARGET_DIR/debug` holds no builds yet, it copies from the seed target's
`debug` directory (`$ZEESM_SEED`, Main's `/target` by default) the dependency units that the
seed's workspace crates were recently built against: their fingerprints, build-script outputs
and compiled files, with modification times kept. It walks the dependency graph from the
workspace units built within a day of the seed's latest build, so dependency versions and
features the seed no longer uses are left behind (at 0616d08a a three-day window copied 3,123
units and 6.3 GiB; one day, 1,035 units and 1.3 GiB of compiled files). A unit with an output newer than its
fingerprint may still be compiling in the seed and is left out.

Workspace crates are never copied, so they always build from this checkout's sources. Cargo
relocates copied build-script output paths itself and rebuilds any unit whose fingerprint or
output does not match, so a partial or stale seed only costs build time. Nothing is ever written
to the seed. Any failure leaves the target to build normally.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import time

RECENT_SECONDS = 86400
FIRST_BUILD_MIB = 2816
HASH = re.compile(r'-([0-9a-f]{16})(?:\.|$)')


def _workspace_packages():
    out = subprocess.run(['cargo', 'metadata', '--no-deps', '--offline', '--format-version', '1'],
                         capture_output=True, text=True, check=True).stdout
    return {package['name'] for package in json.loads(out)['packages']}


def _package(unit_dir):
    return unit_dir.rsplit('-', 1)[0]


def _units(fingerprints):
    """Map each fingerprint hash file's value to its unit directory."""
    by_hash = {}
    for unit_dir in os.listdir(fingerprints):
        path = os.path.join(fingerprints, unit_dir)
        for name in os.listdir(path):
            if name.endswith('.json') or name.startswith(('dep-', 'output-', 'invoked', 'stderr')):
                continue
            try:
                with open(os.path.join(path, name)) as file:
                    value = file.read(64).strip()
            except OSError:
                continue
            if re.fullmatch(r'[0-9a-f]{16}', value):
                by_hash[value] = unit_dir
    return by_hash


def _dependencies(fingerprints, unit_dir, by_hash):
    path = os.path.join(fingerprints, unit_dir)
    for name in os.listdir(path):
        if not name.endswith('.json'):
            continue
        try:
            with open(os.path.join(path, name)) as file:
                deps = json.load(file).get('deps', [])
        except (OSError, ValueError):
            continue
        for dep in deps:
            if isinstance(dep, list) and dep and isinstance(dep[-1], int):
                found = by_hash.get((dep[-1] & 0xFFFF_FFFF_FFFF_FFFF).to_bytes(8, 'little').hex())
                if found:
                    yield found


def _finished(source, unit_dir, outputs):
    """Whether the unit's fingerprint was written after its outputs: the seed may be compiling it."""
    path = os.path.join(source, '.fingerprint', unit_dir)
    stamps = [os.path.getmtime(os.path.join(path, name)) for name in os.listdir(path)
              if not name.endswith('.json') and not name.startswith(('dep-', 'output-', 'invoked', 'stderr'))]
    build = os.path.join(source, 'build', unit_dir)
    written = [os.path.getmtime(path) for path in outputs]
    written += [os.path.getmtime(os.path.join(root, name)) for root, _, names in os.walk(build) for name in names]
    return bool(stamps) and max(written, default=0) <= max(stamps) + 1


def _invoked(fingerprints, unit_dir):
    try:
        return os.path.getmtime(os.path.join(fingerprints, unit_dir, 'invoked.timestamp'))
    except OSError:
        return 0


def _selected(seed, workspace):
    fingerprints = os.path.join(seed, '.fingerprint')
    by_hash = _units(fingerprints)
    roots = [unit for unit in os.listdir(fingerprints) if _package(unit) in workspace]
    newest = max((_invoked(fingerprints, unit) for unit in roots), default=0)
    pending = [unit for unit in roots if newest and _invoked(fingerprints, unit) >= newest - RECENT_SECONDS]
    seen = set(pending)
    while pending:
        for dep in _dependencies(fingerprints, pending.pop(), by_hash):
            if dep not in seen:
                seen.add(dep)
                pending.append(dep)
    return {unit for unit in seen if _package(unit) not in workspace}


def _copy(source, destination):
    """Copy a file or directory with its modification times; return the bytes copied."""
    if not os.path.isdir(source):
        shutil.copy2(source, destination, follow_symlinks=False)
        return os.path.getsize(destination)
    shutil.copytree(source, destination, symlinks=True, dirs_exist_ok=True)
    return sum(os.path.getsize(os.path.join(root, name)) for root, _, names in os.walk(destination) for name in names)


def seed(target, seed_target):
    source, destination = os.path.join(seed_target, 'debug'), os.path.join(target, 'debug')
    if os.path.realpath(target) == os.path.realpath(seed_target):
        return
    if os.path.isdir(os.path.join(destination, '.fingerprint')) or not os.path.isdir(os.path.join(source, '.fingerprint')):
        return
    started = time.monotonic()
    units = _selected(source, _workspace_packages())
    if not units:
        print(f'seed_target: no recent workspace builds in {seed_target}; building from scratch', file=sys.stderr)
        return
    outputs = {}
    for name in os.listdir(os.path.join(source, 'deps')):
        match = HASH.search(name)
        if match:
            outputs.setdefault(match.group(1), []).append(name)
    copies = []
    for unit in sorted(units):
        files = outputs.get(unit.rsplit('-', 1)[1], [])
        if not _finished(source, unit, [os.path.join(source, 'deps', name) for name in files]):
            continue
        copies.append(('.fingerprint', unit))
        if os.path.isdir(os.path.join(source, 'build', unit)):
            copies.append(('build', unit))
        copies.extend(('deps', name) for name in files)
    size = 0
    for directory, name in copies:
        os.makedirs(os.path.join(destination, directory), exist_ok=True)
        size += _copy(os.path.join(source, directory, name), os.path.join(destination, directory, name))
    copied = sum(directory == '.fingerprint' for directory, _ in copies)
    print(f'seed_target: copied {copied} of {len(units)} dependency units ({size / 2**20:.0f} MiB) from {seed_target} '
          f'in {time.monotonic() - started:.1f} s', file=sys.stderr)
    try:
        with open('/sys/fs/cgroup/memory.max') as file:
            limit = file.read().strip()
    except OSError:
        limit = 'max'
    if limit != 'max' and int(limit) < FIRST_BUILD_MIB * 2**20:
        print(f'seed_target: the first build in a new target creates its incremental state and needs about '
              f'{FIRST_BUILD_MIB} MiB (ZEESM_MEMORY={FIRST_BUILD_MIB}m); this container has {int(limit) // 2**20} MiB',
              file=sys.stderr)


def main():
    target, seed_target = os.environ.get('CARGO_TARGET_DIR', ''), os.environ.get('ZEESM_SEED', '')
    if not target or not seed_target:
        return
    try:
        seed(target, seed_target)
    except Exception as error:  # A failed seed only means a slower first build.
        print(f'seed_target: not seeded ({error}); building from scratch', file=sys.stderr)


if __name__ == '__main__':
    main()
