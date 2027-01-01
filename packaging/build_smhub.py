#!/usr/bin/env python3
"""Build the zeesm application package for SMLIGHT SMHUB hubs.

SMHUB hubs (riscv64 Linux with OpenRC) install applications as opkg packages from a feed.
Run inside packaging/Dockerfile.release, this script cross-builds the smhub variant of
build_release.py as a static musl binary and packs it with the web UI and packaging/smhub/CONTROL into
dist/<version>/smhub/: the package, a feed index (Packages and Packages.gz) and smhub.json,
which records the build. The package follows the layout of the hubs' application packages,
so a feed builder can take packaging/smhub/CONTROL unchanged. Nothing is published here.
"""
import argparse, gzip, hashlib, io, json, lzma, os, re, shutil, struct, tarfile, time, tomllib
from pathlib import Path

import build_release as release

ROOT = release.ROOT
CONTROL = ROOT / 'packaging/smhub/CONTROL'
TARGET = release.SMHUB_TARGET
VARIANT = 'smhub'
FEATURES = release.VARIANTS[VARIANT]
PREFIX = 'opt/zeesm'
# Control files the hub runs; the others are data it reads.
SCRIPTS = {'postinst', 'prerm', 'postrm', 'openrc'}
# Modes of directories the package shares with other applications, as the hub has them.
SHARED_DIRECTORIES = {'opt': 0o755, 'opt/bin': 0o775}


def control_fields():
    """The control file's fields in order; it has no continuation lines."""
    fields = []
    for line in (CONTROL / 'control').read_text(encoding='utf-8').splitlines():
        name, separator, value = line.partition(': ')
        if not separator or not re.fullmatch(r'[A-Za-z][A-Za-z0-9-]*', name) or not value.strip():
            raise SystemExit(f'packaging/smhub/CONTROL/control: not a field: {line!r}')
        fields.append((name, value))
    return fields


def check_control(ver):
    """The checks the hubs' package build applies, plus agreement between the control files."""
    for path in sorted(CONTROL.iterdir()):
        if b'\r' in path.read_bytes():
            raise SystemExit(f'{path.relative_to(ROOT)} has carriage returns; the hub runs it with /bin/sh')
    fields = control_fields()
    values = dict(fields)
    if len(values) != len(fields):
        raise SystemExit('packaging/smhub/CONTROL/control repeats a field')
    if values.get('Package') != 'zeesm' or values.get('Architecture') != 'riscv64' or 'Description' not in values:
        raise SystemExit('packaging/smhub/CONTROL/control must describe package zeesm for riscv64')
    package_version = values.get('Version', '')
    if not re.fullmatch(re.escape(ver) + r'-[0-9]+(~(dev|beta)[0-9]+)?', package_version):
        raise SystemExit(f'control version {package_version!r} is not a package revision of zeesm {ver}')
    heading = (CONTROL / 'CHANGELOG.md').read_text(encoding='utf-8').splitlines()[0]
    if heading != f'## v{package_version}':
        raise SystemExit(f'CHANGELOG.md starts with {heading!r}, not the entry for {package_version}')
    schema = json.loads((CONTROL / 'schema.json').read_text(encoding='utf-8'))['system']
    config = tomllib.loads((CONTROL / 'zeesm.toml').read_text(encoding='utf-8'))
    port = int(config['api']['listen'].rpartition(':')[2])
    if config['api'].get('plain_http') is not True:
        raise SystemExit('zeesm.toml must turn on api.plain_http: the hub opens applications over plain HTTP')
    if schema['iframe_port']['default'] != port:
        raise SystemExit('schema.json iframe_port differs from the API port in zeesm.toml')
    if config['data_dir'] not in schema['data_dir']['default']:
        raise SystemExit('schema.json data_dir does not list the data directory in zeesm.toml')
    if config['ui'] != {'enabled': True, 'assets_dir': f'/{PREFIX}/ui', 'embedding': 'same_host'}:
        raise SystemExit(f'zeesm.toml must serve the web UI from /{PREFIX}/ui and allow the hub to frame it')
    return fields, package_version


def check_binary(binary):
    """The hub runs 64-bit little-endian RISC-V; the binary must not need a program loader."""
    data = binary.read_bytes()
    if data[:6] != b'\x7fELF\x02\x01' or struct.unpack_from('<H', data, 18)[0] != 243:
        raise SystemExit(f'{binary} is not a 64-bit little-endian RISC-V program')
    offset, = struct.unpack_from('<Q', data, 32)
    size, count = struct.unpack_from('<HH', data, 54)
    if any(struct.unpack_from('<I', data, offset + i * size)[0] == 3 for i in range(count)):
        raise SystemExit(f'{binary} is dynamically linked; the package needs a static program')


def tar_xz(members, epoch):
    """Deterministic xz tar of (path, source, mode): bytes or a Path for a file, ('link',
    target) for a symbolic link, None for a directory. Parent directories are added."""
    entries = {path: (source, mode) for path, source, mode in members}
    for path in list(entries):
        for parent in Path(path).parents:
            name = parent.as_posix()
            if name != '.':
                entries.setdefault(name, (None, SHARED_DIRECTORIES.get(name, 0o755)))
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode='w', format=tarfile.GNU_FORMAT) as tar:
        for path in sorted(entries):
            source, mode = entries[path]
            info = tarfile.TarInfo('./' + path)
            info.mode, info.mtime, info.uname, info.gname = mode, epoch, 'root', 'root'
            if source is None:
                info.type = tarfile.DIRTYPE
                tar.addfile(info)
            elif isinstance(source, tuple):
                info.type, info.linkname = tarfile.SYMTYPE, source[1]
                tar.addfile(info)
            else:
                data = source if isinstance(source, bytes) else source.read_bytes()
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
    # Preset 6 decompresses in 9 MiB, which a hub with little free memory has.
    return lzma.compress(raw.getvalue(), format=lzma.FORMAT_XZ, preset=6), sorted(entries)


def ar(members):
    """The outer archive as opkg-build writes it: member names end in a slash, owner root."""
    out = io.BytesIO(b'!<arch>\n')
    out.seek(0, io.SEEK_END)
    for name, data in members:
        out.write(f'{name + "/":<16}{0:<12}{0:<6}{0:<6}{"644":<8}{len(data):<10}`\n'.encode())
        out.write(data)
        if len(data) % 2:
            out.write(b'\n')
    return out.getvalue()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--commit', required=True)
    p.add_argument('--epoch', type=int, required=True, help='SOURCE_DATE_EPOCH for archive timestamps')
    p.add_argument('--out', type=Path, default=ROOT / 'dist')
    p.add_argument('--target-dir', type=Path, default=ROOT / 'target' / 'release-musl',
                   help='Cargo target directory; build_release.py uses the same default')
    a = p.parse_args()
    ver = release.version()
    fields, package_version = check_control(ver)
    ui_dir = ROOT / 'ui/dist'
    ui_manifest = json.loads((ui_dir / 'zeesm-ui.json').read_text())
    if ui_manifest['package_version'] != ver or ui_manifest['api_major'] != 1:
        raise SystemExit('ui/dist does not match this release version and API major')
    out = a.out / ver / 'smhub'
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)

    features = FEATURES
    began = time.monotonic()
    release.run(['cargo', 'zigbuild', '--locked', '--release', '--target', TARGET, '--no-default-features',
                 '--features', features, '--bin', 'zeesm', '--target-dir', str(a.target_dir)], cwd=ROOT,
                env=release.build_environment(a.commit, a.epoch))
    elapsed = time.monotonic() - began
    binary = a.target_dir / TARGET / 'release' / 'zeesm'
    check_binary(binary)
    meta = release.metadata(TARGET, features)
    inspection = release.inspect_host_stack(meta, binary, VARIANT)
    bom = release.sbom(meta, ver, VARIANT, TARGET)
    bom_bytes = (json.dumps(bom, indent=1) + '\n').encode()

    data = [(f'{PREFIX}/bin/zeesm', binary, 0o755),
            (f'{PREFIX}/bin/installed-as', release.INSTALLED_AS[VARIANT], 0o644),
            # On the hub's PATH, for `zeesm admin` and `zeesm validate`.
            ('opt/bin/zeesm', ('link', '../zeesm/bin/zeesm'), 0o777),
            (f'{PREFIX}/sbom.cdx.json', bom_bytes, 0o644),
            (f'{PREFIX}/{release.THIRD_PARTY}', release.third_party(TARGET, features, True), 0o644)]
    data += [(f'{PREFIX}/{name}', path, 0o644) for name, path in release.licenses()]
    data += [(f'{PREFIX}/ui/' + path.relative_to(ui_dir).as_posix(), path, 0o644)
             for path in sorted(ui_dir.rglob('*')) if path.is_file()]
    data_tar, installed = tar_xz(data, a.epoch)
    control_tar, _ = tar_xz([(path.name, path, 0o755 if path.name in SCRIPTS else 0o644)
                             for path in sorted(CONTROL.iterdir())], a.epoch)
    package = out / f'zeesm_{package_version}_riscv64.ipk'
    package.write_bytes(ar([('debian-binary', b'2.0\n'), ('control.tar.xz', control_tar), ('data.tar.xz', data_tar)]))

    # The feed index, as opkg-make-index writes it: the control fields with the package's
    # digest, size and file name before the description.
    digest = hashlib.md5(package.read_bytes()).hexdigest()
    entry = []
    for name, value in fields:
        if name == 'Description':
            entry += [f'MD5Sum: {digest}', f'Size: {package.stat().st_size}', f'Filename: {package.name}']
        entry.append(f'{name}: {value}')
    index = ('\n'.join(entry) + '\n\n').encode()
    (out / 'Packages').write_bytes(index)
    (out / 'Packages.gz').write_bytes(gzip.compress(index, mtime=a.epoch))

    manifest = {
        'schema_version': 1, 'product': 'zeesm', 'version': ver, 'package_version': package_version,
        'source_commit': a.commit, 'created_epoch': a.epoch,
        'toolchain': {'rustc': release.run(['rustc', '-Vv']).strip().splitlines(),
                      'cargo_zigbuild': release.run(['cargo-zigbuild', '--version']).strip(),
                      'zig': release.run(['zig', 'version']).strip()},
        'inputs': {'Cargo.lock': release.sha256(ROOT / 'Cargo.lock'), 'ui/package-lock.json': release.sha256(ROOT / 'ui/package-lock.json'),
                   'control': {path.name: release.sha256(path) for path in sorted(CONTROL.iterdir())}},
        'compatibility': {'configuration_schema': 1, 'storage_schema': release.storage_schema(), 'api_major': 1,
                          'required_os': dict(fields)['Required-OS-Version']},
        'build': {'variant': VARIANT, 'features': features, 'target': TARGET, 'build_elapsed_seconds': round(elapsed, 3),
                  'binary_bytes': binary.stat().st_size, 'binary_sha256': release.sha256(binary),
                  'sbom_components': len(bom['components']), 'inspection': inspection},
        'ui': {'package_version': ui_manifest['package_version'], 'files': len(ui_manifest['files']),
               'manifest_sha256': release.sha256(ui_dir / 'zeesm-ui.json')},
        'package': {'name': package.name, 'bytes': package.stat().st_size, 'sha256': release.sha256(package), 'md5': digest,
                    'installed_paths': len(installed)},
        'published': None,
    }
    (out / 'smhub.json').write_text(json.dumps(manifest, indent=1) + '\n')
    print(json.dumps({'package': manifest['package'], 'build': manifest['build']}, indent=1))


if __name__ == '__main__':
    main()
