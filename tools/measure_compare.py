#!/usr/bin/env python3
"""Sequential, alternating-build diagnostics using the existing load workload."""
import argparse
import hashlib
import json
import platform
from pathlib import Path
from measure_load import DEFAULT_DEVICES, WORKLOADS, run, utc


def identity(path):
    return {'sha256': hashlib.sha256(path.read_bytes()).hexdigest(),
            'bytes': path.stat().st_size}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for label in ('before', 'after'):
        parser.add_argument(f'--{label}-dir', type=Path, required=True)
        parser.add_argument(f'--{label}-revision', required=True)
    parser.add_argument('--devices', type=int, nargs='+', choices=sorted(WORKLOADS),
                        default=list(DEFAULT_DEVICES))
    parser.add_argument('--repetitions', type=int, default=3)
    parser.add_argument('--warmup-seconds', type=int, default=5)
    parser.add_argument('--reports-seconds', type=int, default=60)
    parser.add_argument('--load-seconds', type=int, default=60)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    if not (1 <= args.repetitions <= 5 and 1 <= args.warmup_seconds <= 60
            and 1 <= args.reports_seconds <= 3600 and 1 <= args.load_seconds <= 259200):
        parser.error('invalid workload bounds')
    if len(args.devices) != len(set(args.devices)):
        parser.error('duplicate workloads; use --repetitions')
    result = {
        'schema_version': 1, 'kind': 'alternating-build synthetic load diagnostic',
        'product_workload_compliant': False,
        'limitations': [
            'Standard profiles only; no manufacturer handlers or discrete events',
            'Core/API only; optional consumers disabled',
            'Sampled Linux status counters, not allocation or execution profiles',
            'Reference Pi/kernel/storage not exercised; host not isolated or frequency-pinned',
            'Configured report rates are not independently verified delivery counts',
        ],
        'host': {'uname': list(platform.uname()), 'python': platform.python_version()},
        'parameters': {k: str(v) if isinstance(v, Path) else v for k, v in vars(args).items()},
        'builds': {}, 'harness': {}, 'started_at': utc(), 'results': [],
    }
    for label in ('before', 'after'):
        directory = getattr(args, f'{label}_dir')
        result['builds'][label] = {
            'revision': getattr(args, f'{label}_revision'),
            'binaries': {name: identity(directory / name) for name in ('zeesm', 'zeesm-emulator')},
        }
    for name in ('measure.py', 'measure_load.py', 'measure_compare.py'):
        result['harness'][name] = identity(Path(__file__).parent / name)
    args.output.parent.mkdir(parents=True, exist_ok=True)

    def save():
        staging = args.output.with_suffix('.tmp')
        staging.write_text(json.dumps(result, indent=2) + '\n')
        staging.replace(args.output)

    save()
    try:
        for repetition in range(1, args.repetitions + 1):
            labels = ('before', 'after') if repetition % 2 else ('after', 'before')
            for count in args.devices:
                for label in labels:
                    args.binary_dir = getattr(args, f'{label}_dir')
                    print(f'{label}: {getattr(args, f"{label}_revision")}', flush=True)
                    result['results'].append({'build': label, **run(args, count, repetition)})
                    save()
    except Exception as error:
        result['failure'] = f'{type(error).__name__}: {error}'
        save()
        raise
    result['finished_at'] = utc()
    save()


if __name__ == '__main__':
    main()
