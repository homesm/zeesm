"""Summarise a sharded browser run: tests passed, failed and skipped across the shares, the run's
elapsed time, the summed test time, the slowest spec files and every failure with its message.

    python tools/browser_summary.py ui/test-results/shards <shares> <elapsed seconds>

Exits non-zero when a test failed or a share left no report (a share that crashed or was stopped).
"""
import json
import pathlib
import re
import sys
from collections import Counter

ANSI = re.compile(r'\x1b\[[0-9;]*m')


def tests(suite, file=''):
    file = suite.get('file', file)
    for spec in suite.get('specs', []):
        for test in spec.get('tests', []):
            yield file, spec['title'], test
    for child in suite.get('suites', []):
        yield from tests(child, file)


def main():
    directory, shares, elapsed = pathlib.Path(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
    counts, per_file, failures, missing = Counter(), Counter(), [], []
    for share in range(1, shares + 1):
        report = directory / f'{share}.json'
        if not report.exists():
            missing.append(share)
            continue
        for suite in json.loads(report.read_text(encoding='utf-8')).get('suites', []):
            for file, title, test in tests(suite):
                results = test.get('results', [])
                seconds = sum(result.get('duration', 0) for result in results) / 1000
                per_file[file] += seconds
                status = test.get('status', 'skipped')
                counts[status] += 1
                if status == 'unexpected':
                    errors = [ANSI.sub('', error.get('message', '')) for result in results for error in result.get('errors', [])]
                    failures.append((share, file, title, errors[0].strip().splitlines()[:6] if errors else []))
    print(f'browser run: {shares} shares, elapsed {elapsed} s, summed test time {sum(per_file.values()):.0f} s')
    print(f"passed {counts['expected']}, failed {counts['unexpected']}, flaky {counts['flaky']}, skipped {counts['skipped']}")
    for file, seconds in per_file.most_common(5):
        print(f'  {seconds:6.1f} s  {file}')
    for share, file, title, lines in failures:
        print(f'FAILED (share {share}) {file} › {title}')
        for line in lines:
            print(f'    {line}')
    for share in missing:
        print(f'share {share} left no report: see {directory / f"{share}.log"}')
    return 1 if failures or missing else 0


if __name__ == '__main__':
    sys.exit(main())
