#!/usr/bin/env python3
"""Remove this project's leftover test and build containers.

Test and build containers run with `--rm` and the `zeesm.ephemeral=1` label.
`--rm` does not cover a killed docker client or a detached named run, so
harnesses call `cleanup()` in a `finally` block and this script can be run by
hand. Containers of other projects are never touched: only the label or the
legacy `zeesm-`/`zigd-` name prefixes select a container, and running
containers are left alone unless `--running` is given. Long-lived instances
(the `zeesm.instance` label, or the hardware and trial instance names) are never
selected: a crash-looping instance is briefly exited between restarts.
"""
import argparse
import subprocess

LABEL = 'zeesm.ephemeral=1'
PREFIXES = ('zeesm-', 'zigd-')
INSTANCES = ('zeesm-hw', 'zeesm-trial')


def _containers(running):
    status = [] if running else ['--filter', 'status=exited', '--filter', 'status=created', '--filter', 'status=dead']
    out = subprocess.run(['docker', 'ps', '-a', *status, '--format',
                          '{{.ID}} {{.Names}} {{.Label "zeesm.ephemeral"}} {{.Label "zeesm.instance"}}'],
                         capture_output=True, text=True, check=True).stdout
    for line in out.splitlines():
        ident, name, ephemeral, instance = (line.split(' ') + ['', '', '', ''])[:4]
        if instance or name in INSTANCES:
            continue
        if ephemeral == '1' or name.startswith(PREFIXES):
            yield ident, name


def cleanup(running=False, dry_run=False):
    """Remove matching containers; return their names. Never raises."""
    try:
        found = list(_containers(running))
    except (OSError, subprocess.CalledProcessError):
        return []
    if found and not dry_run:
        subprocess.run(['docker', 'rm', '-f', *(i for i, _ in found)], capture_output=True)
    return [n for _, n in found]


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--running', action='store_true', help='also stop and remove running project containers')
    p.add_argument('--dry-run', action='store_true')
    a = p.parse_args()
    for name in cleanup(a.running, a.dry_run):
        print(('would remove ' if a.dry_run else 'removed ') + name)


if __name__ == '__main__':
    main()
