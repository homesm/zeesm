#!/usr/bin/env python3
"""Choose the tests a change affects, for incremental checks between full regressions.

    python tools/affected_tests.py                     # uncommitted changes against HEAD
    python tools/affected_tests.py --base origin/main  # everything not yet pushed
    python tools/affected_tests.py --run               # also run the commands, in order
    python tools/affected_tests.py --files src/mqtt.rs # the tests that cover these paths

It prints each changed file with the tests it selects, then the commands: rustfmt, strict Clippy and
cargo-nextest through tools/cargo-docker.sh, a second nextest run for the ESPZB Touchlink test when
ESPZB tests are selected, and tools/browser-run.sh for web UI changes. tools/run-regression.sh stays
the full regression before a push; this choice only orders the work in between.

Rules, from the narrowest:
- tests/<binary>.rs and every tests/ file it includes through #[path]: that test binary.
- tests/fixtures/<name>: the test binaries whose files name that fixture.
- src/bin/ (an emulator or one of its fixtures): the test binaries that start that emulator.
- src/backends/<radio>_*: the test binaries compiled for that radio's feature; other src/backends
  files (native driver logic shared by every radio): the test binaries of every radio.
- crates/zigbee-host-stack/: its own tests and the host-stack daemon tests; crates/zeesm-tables/:
  its own tests, the library's unit tests and e2e.
- any other src/ file, profiles/, schemas/, zcl/: the library's and binaries' unit tests and e2e;
  backup, recovery, coordinator and checkpoint files also select the backup and migration binaries.
- the build definition (Cargo.toml, Cargo.lock, rust-toolchain.toml, Dockerfile.test, .config/,
  vendor/): every test.
- documentation, evidence, tools/, packaging/ and the website: no cargo test.
"""
import argparse
import os
import pathlib
import re
import shlex
import shutil
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
# The workspace's packages (Cargo.toml `members` and the root package).
PACKAGES = ['zeesm', 'zeesm-held', 'zeesm-tables', 'zigbee-host-stack']
FEATURES = 'ui,mqtt,mcp,radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-espzb,radio-zhs,self-update'
RADIOS = ('ezsp', 'znp', 'deconz', 'xbee', 'espzb', 'zhs')
# Backend file prefixes that belong to a radio family under another name.
FAMILY_ALIASES = {'ash': 'ezsp'}
BACKUP_FILE = re.compile(r'^src/(app_)?(backup|recovery|coordinator|storage_recovery|checkpoint)')
BACKUP_BINARIES = ('backup_application', 'backup_archive', 'backup_bundle', 'coordinator_backup',
                   'coordinator_migration', 'emulator_restore', 'network_failover')
BUILD_DEFINITION = re.compile(r'^(Cargo\.toml|Cargo\.lock|rust-toolchain\.toml|Dockerfile\.test|\.config/|vendor/)')
SOURCE_DATA = re.compile(r'^(profiles|schemas|zcl)/')
PATH_ATTRIBUTE = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
BIN_EXE = re.compile(r'CARGO_BIN_EXE_([A-Za-z0-9_-]+)')
FEATURE_GATE = re.compile(r'#!\[cfg\((.*)\)\]')
TOUCHLINK_TEST = 'espzb_touchlink_scans_identifies_and_resets'
# The reference clones (docs/references.md) stand in the folder ZEESM_REFERENCES names, or in
# `zigbee_repos` beside this checkout; ESPZB_NCP and ESPZB_NCP_TOUCHLINK name the two simulators' own.
REFERENCES = pathlib.Path(os.environ.get('ZEESM_REFERENCES') or ROOT.parent / 'zigbee_repos')
ESPZB_NCP = os.environ.get('ESPZB_NCP') or (REFERENCES / 'espzb-ncp').as_posix()
ESPZB_NCP_TOUCHLINK = os.environ.get('ESPZB_NCP_TOUCHLINK') or (REFERENCES / 'espzb-ncp-touchlink').as_posix()


def git(*args):
    return subprocess.run(['git', '-C', str(ROOT), *args], capture_output=True, text=True, check=True).stdout


def changed_files(base):
    tracked = git('diff', '--name-only', base).splitlines()
    untracked = git('ls-files', '--others', '--exclude-standard').splitlines()
    return sorted(set(tracked) | set(untracked))


def included(path, seen):
    """Every file a Rust file pulls in through #[path], followed recursively."""
    if path in seen or not path.exists():
        return seen
    seen.add(path)
    for target in PATH_ATTRIBUTE.findall(path.read_text(encoding='utf-8')):
        included((path.parent / target).resolve(), seen)
    return seen


def test_binaries():
    """name -> (repository-relative files compiled into the binary, its #![cfg] gate)."""
    binaries = {}
    for path in sorted((ROOT / 'tests').glob('*.rs')):
        files = included(path.resolve(), set())
        gate = FEATURE_GATE.search(path.read_text(encoding='utf-8'))
        binaries[path.stem] = ({f.relative_to(ROOT).as_posix() for f in files}, gate.group(1) if gate else '')
    return binaries


def emulator_names():
    """Repository-relative src/bin file -> the binary names that compile it (Cargo.toml [[bin]])."""
    manifest = (ROOT / 'Cargo.toml').read_text(encoding='utf-8')
    names = {}
    for name, path in re.findall(r'\[\[bin\]\]\s*name\s*=\s*"([^"]+)"\s*path\s*=\s*"([^"]+)"', manifest):
        for file in included((ROOT / path).resolve(), set()):
            names.setdefault(file.relative_to(ROOT).as_posix(), set()).add(name)
    return names


class Selection:
    def __init__(self):
        self.binaries, self.packages, self.unit_tests, self.everything = set(), set(), False, False
        self.browser_specs, self.all_browser_specs = set(), False


def select(files, binaries, emulators):
    selection, reasons = Selection(), []
    file_text = {}

    def text(file):
        if file not in file_text:
            file_text[file] = (ROOT / file).read_text(encoding='utf-8')
        return file_text[file]

    def binaries_naming(needle):
        return {name for name, (sources, _) in binaries.items() if any(needle in text(s) for s in sources)}

    def radio_binaries(radio):
        return {name for name, (_, gate) in binaries.items() if f'"radio-{radio}"' in gate}

    for file in files:
        chosen, why = set(), ''
        if BUILD_DEFINITION.match(file):
            selection.everything, why = True, 'the build definition: every test'
        elif file.startswith('tests/') and file.endswith('.rs'):
            chosen = {name for name, (sources, _) in binaries.items() if file in sources}
            why = 'test code' if chosen else 'test code that no test binary includes'
        elif file.startswith('tests/fixtures/'):
            fixture = '/'.join(file.split('/')[:3])
            chosen = binaries_naming(fixture)
            why = f'fixture {fixture}' if chosen else f'fixture {fixture}, named by no test binary'
        elif file.startswith('src/bin/'):
            names = emulators.get(file, set())
            chosen = set().union(*(binaries_naming(f'CARGO_BIN_EXE_{name}') for name in names)) if names else set()
            why = f'emulator {", ".join(sorted(names))}' if names else 'src/bin file that no binary compiles'
        elif file.startswith('src/backends/'):
            prefix = pathlib.PurePosixPath(file).stem.split('_')[0]
            radio = FAMILY_ALIASES.get(prefix, prefix)
            if radio in RADIOS:
                chosen, why = radio_binaries(radio), f'{radio} driver'
            else:
                chosen = set().union(*(radio_binaries(r) for r in RADIOS))
                why = 'native driver logic shared by every radio'
            selection.unit_tests = True
        elif file.startswith('crates/zigbee-host-stack/'):
            selection.packages.add('zigbee-host-stack')
            chosen, why = radio_binaries('zhs'), 'host stack crate'
        elif file.startswith('crates/zeesm-tables/'):
            selection.packages.add('zeesm-tables')
            selection.unit_tests = True
            chosen, why = {'e2e'}, 'generated tables crate'
        elif file.startswith('src/') or SOURCE_DATA.match(file):
            selection.unit_tests = True
            chosen, why = {'e2e'}, 'shared daemon code or data'
            if BACKUP_FILE.match(file):
                chosen |= set(BACKUP_BINARIES)
                why = 'backup, recovery or coordinator code'
        elif file.startswith('ui/'):
            if file.startswith('ui/tests/') and file.endswith('.spec.ts'):
                selection.browser_specs.add(file.removeprefix('ui/'))
                why = 'browser spec'
            else:
                selection.all_browser_specs, why = True, 'web UI: every browser spec'
        else:
            why = 'no cargo test'
        selection.binaries |= chosen
        reasons.append((file, why, sorted(chosen)))
    return selection, reasons


def nextest_filter(selection):
    if selection.everything:
        return None
    parts = [f'binary(={name})' for name in sorted(selection.binaries)]
    parts += [f'package(={name})' for name in sorted(selection.packages)]
    if selection.unit_tests:
        parts.append('(package(=zeesm) & (kind(lib) | kind(bin)))')
    return ' | '.join(parts)


def commands(selection, binaries):
    cargo = ['sh', 'tools/cargo-docker.sh']
    runs = []
    expression = nextest_filter(selection)
    if expression is None or expression:
        selected = set(binaries) if expression is None else selection.binaries
        espzb = 'espzb_gateway' in selected
        oidc = any('fixtures/oidc-issuer' in (ROOT / s).read_text(encoding='utf-8')
                   for name in selected for s in binaries[name][0])
        # The workspace's own packages: --all would also check path dependencies, among them the
        # crates in vendor/, which keep their own formatting.
        runs.append((cargo + ['cargo', 'fmt', '--check'] + [a for p in PACKAGES for a in ('-p', p)], {}))
        runs.append((cargo + ['cargo', 'clippy', '--locked', '--workspace', '--all-targets', '--features', FEATURES,
                              '--', '-D', 'warnings'], {}))
        nextest = ['cargo', 'nextest', 'run', '--locked', '--workspace', '--features', FEATURES, '--run-ignored', 'all']
        main_filter = f'not test(~{TOUCHLINK_TEST})' if expression is None else f'({expression}) & not test(~{TOUCHLINK_TEST})'
        prepare = 'cd tests/fixtures/oidc-issuer && npm ci --ignore-scripts --no-audit --no-fund && cd /buildsrc && ' if oidc else ''
        espzb_args = {'ZEESM_DOCKER_ARGS': f'-e ESPZB_REFERENCE=/espzb -v {ESPZB_NCP}:/espzb:ro'} if espzb else {}
        runs.append((cargo + ['sh', '-c', prepare + shlex.join(nextest + ['-E', main_filter])], espzb_args))
        if espzb:
            runs.append((cargo + nextest[:-1] + ['only', '-E', f'test(~{TOUCHLINK_TEST})'],
                         {'ZEESM_DOCKER_ARGS': f'-e ESPZB_REFERENCE=/espzb -v {ESPZB_NCP_TOUCHLINK}:/espzb:ro'}))
    if selection.all_browser_specs:
        runs.append((['sh', 'tools/browser-run.sh'], {}))
    elif selection.browser_specs:
        runs.append((['sh', 'tools/browser-run.sh', *sorted(selection.browser_specs)], {}))
    return runs


def shown(command, environment):
    prefix = ' '.join(f"{key}={shlex.quote(value)}" for key, value in environment.items())
    return f'{prefix} {shlex.join(command)}'.strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    parser.add_argument('--base', default='HEAD', help='compare the working tree with this revision (default HEAD)')
    parser.add_argument('--files', nargs='+', metavar='PATH',
                        help='choose the tests for these repository paths instead of the changes against --base')
    parser.add_argument('--run', action='store_true', help='run the commands in order and stop at the first failure')
    arguments = parser.parse_args()
    if arguments.files:
        files, source = sorted({pathlib.PurePath(f).as_posix() for f in arguments.files}), 'given paths'
    else:
        files, source = changed_files(arguments.base), f'changes against {arguments.base}'
    if not files:
        print(f'No {source}.')
        return 0
    binaries = test_binaries()
    selection, reasons = select(files, binaries, emulator_names())
    print(f'Files from {source} ({len(files)}):')
    for file, why, chosen in reasons:
        print(f'  {file}: {why}' + (f' -> {", ".join(chosen)}' if chosen else ''))
    runs = commands(selection, binaries)
    if not runs:
        print('No tests to run.')
        return 0
    print('Commands:')
    for command, environment in runs:
        print('  ' + shown(command, environment))
    if not arguments.run:
        return 0
    if shutil.which('sh') is None:
        sys.exit('affected_tests: --run needs sh on PATH (Git Bash on Windows)')
    for command, environment in runs:
        print(f'\n>>> {shown(command, environment)}', flush=True)
        result = subprocess.run(command, cwd=ROOT, env={**os.environ, **environment})
        if result.returncode != 0:
            print(f'affected_tests: failed with exit {result.returncode}', file=sys.stderr)
            return result.returncode
    return 0


if __name__ == '__main__':
    sys.exit(main())
