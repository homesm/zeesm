#!/usr/bin/env python3
"""Build the double-click Windows program inside packaging/Dockerfile.release.

Packs ui/dist (built for this version, as build_release.py says it) into a deterministic archive, builds zeesm.exe for
x86_64-pc-windows-gnu with the `full` and `desktop` features (or the set --features names) and
that archive inside, and writes dist/windows/zeesm-<build date>-<build time>-build_<short
commit>.exe, the build's start in UTC (with -dirty when the tree has uncommitted changes, and
the feature set after it when it is not the default, then -symbols for a build that keeps its
symbols). The program reports the same start time next to its build. The linker writes a
symbols build's symbols to a PDB, which is copied beside the program with the same name and a
.pdb extension (for tools/code_pages.py). See docs/building.md#windows-build.
"""
import argparse, hashlib, io, json, os, shutil, struct, subprocess, tarfile, time
from pathlib import Path

import build_release as release

ROOT = Path(__file__).resolve().parent.parent
TARGET = 'x86_64-pc-windows-gnu'
DEFAULT_FEATURES = 'full,desktop'


def git(*args):
    return subprocess.run(['git', '-c', f'safe.directory={ROOT}', '-C', str(ROOT), *args], check=True,
                          capture_output=True, text=True, env={**os.environ, 'TZ': 'UTC'}).stdout.strip()


def ui_archive(source, destination, epoch, texts):
    """Deterministic zstd tar of the UI package: sorted members, fixed owners and times. `texts`
    (name: bytes) go in beside it: the licences, which the program unpacks with the UI and no
    one is served."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode='w', format=tarfile.PAX_FORMAT) as tar:
        for path in sorted(p for p in source.rglob('*') if p.is_file()):
            info = tarfile.TarInfo(path.relative_to(source).as_posix())
            info.size, info.mode, info.mtime = path.stat().st_size, 0o644, epoch
            with path.open('rb') as f:
                tar.addfile(info, f)
        for name, text in sorted(texts.items()):
            info = tarfile.TarInfo(name)
            info.size, info.mode, info.mtime = len(text), 0o644, epoch
            tar.addfile(info, io.BytesIO(text))
    subprocess.run(['zstd', '-19', '-q', '--no-progress', '-f', '-o', str(destination)], input=raw.getvalue(), check=True)
    return hashlib.sha256(destination.read_bytes()).hexdigest()


def pdb_name(exe):
    """The PDB file name in the program's CodeView debug record."""
    data = exe.read_bytes()
    pe = struct.unpack_from('<I', data, 0x3c)[0]
    sections, opt_size = struct.unpack_from('<H', data, pe + 6)[0], struct.unpack_from('<H', data, pe + 20)[0]
    rva, size = struct.unpack_from('<II', data, pe + 24 + 112 + 8 * 6)  # PE32+ data directory 6: debug
    for k in range(sections if rva else 0):
        _, va, raw_size, raw_ptr = struct.unpack_from('<IIII', data, pe + 24 + opt_size + 40 * k + 8)
        if va <= rva < va + raw_size:
            for e in range(size // 28):
                kind, length, _, pointer = struct.unpack_from('<IIII', data, raw_ptr + rva - va + 28 * e + 12)
                if kind == 2 and data[pointer:pointer + 4] == b'RSDS':
                    return data[pointer + 24:pointer + length].split(b'\0')[0].decode()
    raise SystemExit(f'{exe} has no CodeView record: the linker wrote no PDB')


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--out', type=Path, default=ROOT / 'dist' / 'windows')
    p.add_argument('--target-dir', type=Path, default=Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target')) / 'windows-desktop')
    p.add_argument('--codegen-units', default='4', help='release codegen units; one needs more memory and time to build')
    p.add_argument('--check', action='store_true', help='run strict Clippy for the Windows desktop build instead of building it')
    p.add_argument('--features', default=DEFAULT_FEATURES,
                   help='Cargo features, which must include desktop; another set than the default is named in the file name')
    p.add_argument('--symbols', action='store_true',
                   help='keep the symbols, as a PDB beside the program (for tools/code_pages.py); adds -symbols to the '
                        'file name')
    a = p.parse_args()
    if 'desktop' not in a.features.split(','):
        raise SystemExit('--features must include desktop: the double-click program serves its built-in UI')
    commit, short = git('rev-parse', 'HEAD'), git('rev-parse', '--short', 'HEAD')
    epoch = int(git('log', '-1', '--format=%ct'))
    dirty = '-dirty' if git('status', '--porcelain', '--untracked-files=no') else ''
    version = release.version()
    manifest = json.loads((ROOT / 'ui/dist/zeesm-ui.json').read_text())
    if manifest['package_version'] != version or manifest['api_major'] != 1:
        raise SystemExit('ui/dist does not match this version and API major: build it with `npm run build` in ui/')
    a.target_dir.mkdir(parents=True, exist_ok=True)
    archive = a.target_dir / 'zeesm-ui.tar.zst'
    digest = ui_archive(ROOT / 'ui/dist', archive, epoch, {
        'LICENSE': (ROOT / 'LICENSE').read_bytes(), release.THIRD_PARTY: release.third_party(TARGET, a.features, True)})
    env = {**os.environ, 'ZEESM_SOURCE_COMMIT': commit + dirty, 'ZEESM_BUILD_ID': short + dirty, 'ZEESM_UI_ARCHIVE': str(archive),
                        'ZEESM_UI_ARCHIVE_SHA256': digest, 'CARGO_PROFILE_RELEASE_CODEGEN_UNITS': a.codegen_units}
    if a.symbols:
        env['CARGO_PROFILE_RELEASE_STRIP'] = 'false'
    if a.check:
        subprocess.run(['cargo-zigbuild', 'clippy', '--locked', '--target', TARGET, '--features', a.features, '--bins',
                        '--target-dir', str(a.target_dir), '--', '-D', 'warnings'], cwd=ROOT, check=True, env=env)
        return
    started = time.gmtime()
    built = time.strftime('%Y%m%d-%H%M', started)
    env['ZEESM_BUILD_TIME'] = time.strftime('%Y-%m-%dT%H:%M:00Z', started)
    began = time.monotonic()
    subprocess.run(['cargo', 'zigbuild', '--locked', '--release', '--target', TARGET, '--no-default-features',
                    '--features', a.features, '--bin', 'zeesm', '--target-dir', str(a.target_dir)], cwd=ROOT, check=True,
                   env=env)
    elapsed = time.monotonic() - began
    a.out.mkdir(parents=True, exist_ok=True)
    variant = '' if a.features == DEFAULT_FEATURES else '-' + a.features.replace(',', '+')
    symbols = '-symbols' if a.symbols else ''
    name = f'zeesm-{built}-build_{short}{dirty}{variant}{symbols}.exe'
    shutil.copyfile(a.target_dir / TARGET / 'release' / 'zeesm.exe', a.out / name)
    pdb = None
    if a.symbols:
        pdb = a.out / (name[:-len('.exe')] + '.pdb')
        shutil.copyfile(a.target_dir / TARGET / 'release' / 'deps' / pdb_name(a.out / name), pdb)
    data = (a.out / name).read_bytes()
    print(json.dumps({'file': str(a.out / name), 'bytes': len(data), 'sha256': hashlib.sha256(data).hexdigest(),
                      'commit': commit + dirty, 'ui_archive_bytes': archive.stat().st_size, 'ui_archive_sha256': digest,
                      'features': a.features, 'symbols': a.symbols, 'pdb': pdb and str(pdb),
                      'pdb_bytes': pdb and pdb.stat().st_size, 'codegen_units': a.codegen_units,
                      'build_elapsed_seconds': round(elapsed, 1)}, indent=1))


if __name__ == '__main__':
    main()
