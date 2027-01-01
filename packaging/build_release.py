#!/usr/bin/env python3
"""Build zeesm release artifacts inside packaging/Dockerfile.release.

Produces per-target musl binaries for the headless, headless-zhs, full and smhub variants, tar
archives, Debian packages with the systemd unit, the separate UI package, CycloneDX SBOMs
and one release manifest. The archives of full and smhub hold the web UI: they are also what an
installed zeesm updates itself from (docs/deployment.md#updates). The version is MODULE_VERSION,
which a release's job sets (0.9.0-beta.1), or else the one in Cargo.toml. Every variant carries the HomeSM module role (`zeesm module`), so
one program serves standalone and as HomeSM's Zigbee module. Every artifact
holds the licence texts of the libraries built into it. Each build is inspected for the host stack: its normal
dependency graph and its binary contain ZigbeeHostStack exactly when its features select
it. OCI images are assembled afterwards from the staged binaries (packaging/build_oci.py).
Nothing is published here.
"""
import argparse, datetime, hashlib, io, json, os, re, shutil, subprocess, tarfile, tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
THIRD_PARTY = 'THIRD-PARTY-LICENCES.txt'


def storage_schema():
    """The SQLite schema version the daemon migrates to, read from its source."""
    found = re.search(r'^(?:pub(?:\([a-z]+\))? )?const VERSION: i64 = (\d+);$', (ROOT / 'src/storage_schema.rs').read_text(encoding='utf-8'), re.M)
    if not found:
        raise SystemExit('src/storage_schema.rs does not declare the storage schema version')
    return int(found.group(1))


TARGETS = {
    'x86_64-unknown-linux-musl': {'deb': 'amd64', 'oci': 'linux/amd64'},
    'aarch64-unknown-linux-musl': {'deb': 'arm64', 'oci': 'linux/arm64'},
    'armv7-unknown-linux-musleabihf': {'deb': 'armhf', 'oci': 'linux/arm/v7'},
}
# SMHUB hubs; packaging/build_smhub.py makes the package that installs zeesm there first.
SMHUB_TARGET = 'riscv64gc-unknown-linux-musl'
RADIOS = 'radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-espzb'
# The HomeSM module role; `zeesm serve` never starts it (docs/homesm-module.md).
MODULE = 'homesm-module'
VARIANTS = {
    'headless': RADIOS + ',' + MODULE,
    'headless-zhs': RADIOS + ',radio-zhs,' + MODULE,
    'full': 'full,' + MODULE,
    # The full set plus plain HTTP on the local network, which only hubs have: the hub's web
    # interface reaches its applications over HTTP unless it was opened over HTTPS.
    'smhub': 'full,lan-http,' + MODULE,
}


def configuration(variant, ui):
    """The configuration a variant ships: the packaged one, for full with the web UI on, whose
    files lie in `ui`, so a fresh install opens on its setup page. The headless variants have no
    UI code and stay core and API only."""
    text = (ROOT / 'packaging/zeesm.toml').read_text()
    return (text + f'\n[ui]\nenabled = true\nassets_dir = "{ui}"\n' if variant == 'full' else text).encode()


SUMMARY = {
    'headless': 'core daemon, API, CLI, all radio backends and the HomeSM module role',
    'headless-zhs': 'core daemon, API, CLI, all radio backends, the HomeSM module role and ZigbeeHostStack code (disabled by default)',
    'full': 'core daemon plus optional UI serving, MQTT, MCP, ZHA connector, the HomeSM module role and ZigbeeHostStack code (all disabled by default)',
    'smhub': 'the full variant plus plain HTTP on the local network, for SMHUB hubs',
}
# Whether each variant's features select the host stack (`full` includes `radio-zhs`).
HOST_STACK = {'headless': False, 'headless-zhs': True, 'full': True, 'smhub': True}
# How the program was installed: the file `installed-as` beside it, from which the program knows
# that it may update itself (src/update/launch.rs).
INSTALLED_AS = {'full': b'archive\n', 'smhub': b'smhub\n'}
# The package only the host stack adds, and text only its code carries: the paths of its
# source files in panic locations. A build without the host stack contains neither.
HOST_STACK_PACKAGE = 'zigbee-host-stack'
HOST_STACK_MARKER = b'crates/zigbee-host-stack/src/'


def sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for block in iter(lambda: f.read(1 << 16), b''):
            h.update(block)
    return h.hexdigest()


def run(cmd, **kw):
    done = subprocess.run(cmd, text=True, capture_output=True, **kw)
    if done.returncode:
        raise SystemExit(f'{cmd[:3]} failed ({done.returncode}):\n{done.stderr[-4000:]}')
    return done.stdout


def version():
    """The release's number, as build.rs takes it."""
    return os.environ.get('MODULE_VERSION') or re.search(r'^version = "([^"]+)"', (ROOT / 'Cargo.toml').read_text(), re.M).group(1)


def build_environment(commit, epoch):
    """What a build says about itself. The commit's time is a build input, not the clock, so the
    reported build stays reproducible."""
    built = datetime.datetime.fromtimestamp(epoch, datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')
    return {**os.environ, 'ZEESM_SOURCE_COMMIT': commit, 'ZEESM_BUILD_TIME': built}


def metadata(target, features):
    return json.loads(run(['cargo', 'metadata', '--format-version', '1', '--locked', '--filter-platform', target,
                           '--no-default-features', '--features', features], cwd=ROOT))


def reachable(meta):
    """Package IDs reachable from the root through normal (not dev or build) dependencies."""
    nodes = {n['id']: n for n in meta['resolve']['nodes']}
    seen, stack = set(), [meta['resolve']['root']]
    while stack:
        current = stack.pop()
        for dep in nodes[current]['deps']:
            if any(k['kind'] is None for k in dep['dep_kinds']) and dep['pkg'] not in seen:
                seen.add(dep['pkg'])
                stack.append(dep['pkg'])
    return seen


def package_names(meta):
    packages = {p['id']: p for p in meta['packages']}
    return {packages[i]['name'] for i in reachable(meta)}


def inspect_host_stack(meta, binary, variant):
    """The dependency-exclusion inspection (docs/deployment.md#host-stack-build-variants):
    the variant's normal dependency graph and its linked binary contain the host stack
    exactly when its features select it; otherwise the build fails."""
    found = {
        'host_stack_selected': HOST_STACK[variant],
        'host_stack_dependency': HOST_STACK_PACKAGE in package_names(meta),
        'host_stack_code': HOST_STACK_MARKER in binary.read_bytes(),
    }
    if not found['host_stack_dependency'] == found['host_stack_code'] == HOST_STACK[variant]:
        raise SystemExit(f'{variant}: host-stack inclusion disagrees with its features: {found}')
    return found


def sbom(meta, ver, variant, target):
    """CycloneDX 1.5 component list: packages reachable through normal dependencies."""
    packages = {p['id']: p for p in meta['packages']}
    lock = {}
    for block in (ROOT / 'Cargo.lock').read_text().split('[[package]]')[1:]:
        name = re.search(r'name = "([^"]+)"', block).group(1)
        version_ = re.search(r'version = "([^"]+)"', block).group(1)
        checksum = re.search(r'checksum = "([0-9a-f]+)"', block)
        if checksum:
            lock[(name, version_)] = checksum.group(1)
    seen = reachable(meta)
    components = []
    for pid in sorted(seen, key=lambda i: (packages[i]['name'], packages[i]['version'])):
        p = packages[pid]
        c = {'type': 'library', 'name': p['name'], 'version': p['version'],
             'purl': f"pkg:cargo/{p['name']}@{p['version']}"}
        if p.get('license'):
            c['licenses'] = [{'expression': p['license']}]
        if (p['name'], p['version']) in lock:
            c['hashes'] = [{'alg': 'SHA-256', 'content': lock[(p['name'], p['version'])]}]
        components.append(c)
    return {'bomFormat': 'CycloneDX', 'specVersion': '1.5', 'version': 1,
            'metadata': {'component': {'type': 'application', 'name': f'zeesm-{variant}', 'version': ver,
                                       'licenses': [{'expression': 'GPL-3.0-or-later'}],
                                       'properties': [{'name': 'zeesm:target', 'value': target},
                                                      {'name': 'zeesm:features', 'value': VARIANTS[variant]}]}},
            'components': components}


def ui_sbom(ver):
    lock = json.loads((ROOT / 'ui/package-lock.json').read_text())
    components = []
    for path, p in sorted(lock.get('packages', {}).items()):
        if not path or p.get('dev'):
            continue
        name = path.split('node_modules/')[-1]
        c = {'type': 'library', 'name': name, 'version': p['version'], 'purl': f"pkg:npm/{name.replace('@', '%40')}@{p['version']}"}
        if p.get('license'):
            c['licenses'] = [{'expression': p['license']}]
        if p.get('integrity'):
            c['properties'] = [{'name': 'npm:integrity', 'value': p['integrity']}]
        components.append(c)
    return {'bomFormat': 'CycloneDX', 'specVersion': '1.5', 'version': 1,
            'metadata': {'component': {'type': 'application', 'name': 'zeesm-ui', 'version': ver,
                                       'licenses': [{'expression': 'GPL-3.0-or-later'}]}},
            'components': components}


def add(tar, path, arcname, mode):
    info = tar.gettarinfo(str(path), arcname)
    info.mode, info.uid, info.gid, info.uname, info.gname, info.mtime = mode, 0, 0, 'root', 'root', EPOCH
    with open(path, 'rb') as f:
        tar.addfile(info, f)


def add_bytes(tar, data, arcname, mode):
    info = tarfile.TarInfo(arcname)
    info.size, info.mode, info.mtime, info.uname, info.gname = len(data), mode, EPOCH, 'root', 'root'
    tar.addfile(info, io.BytesIO(data))


def archive(dest, members):
    """Deterministic zstd tar: sorted members, fixed owners and modification time."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode='w', format=tarfile.PAX_FORMAT) as tar:
        for arcname, source, mode in sorted(members, key=lambda m: m[0]):
            if isinstance(source, bytes):
                add_bytes(tar, source, arcname, mode)
            else:
                add(tar, source, arcname, mode)
    subprocess.run(['zstd', '-19', '-q', '--no-progress', '-f', '-o', str(dest)], input=raw.getvalue(), check=True)


def licenses():
    files = [('LICENSE', ROOT / 'LICENSE')]
    for p in sorted((ROOT / 'licenses').rglob('*')):
        if p.is_file():
            files.append(('licenses/' + p.relative_to(ROOT / 'licenses').as_posix(), p))
    return files


def ui_libraries():
    """Where the packages the web UI is built from are installed: .github/app.sh leaves them in
    dist/ui-libraries, `npm ci` in ui/."""
    lock = (ROOT / 'ui/package-lock.json').read_bytes()
    for folder in (ROOT / 'dist/ui-libraries', ROOT / 'ui'):
        if (folder / 'node_modules').is_dir() and (folder / 'package-lock.json').read_bytes() == lock:
            return folder
    raise SystemExit("the web UI's packages, whose licence texts go into the release, are not there: run `npm ci` in ui/")


def third_party(target, features, ui):
    """The licence texts of the libraries in the program and, with `ui`, in the web UI, as one file.
    homesm-kit/packaging/licences.py collects them, and fails when a library has none."""
    tool = ROOT / 'homesm-kit/packaging/licences.py'
    with tempfile.TemporaryDirectory() as directory:
        out = Path(directory) / THIRD_PARTY
        run(['python3', '-B', str(tool), 'collect', '--title', f'zeesm {version()}', '--package', 'zeesm',
             '--targets', target, '--no-default-features', '--features', features,
             *(['--npm', str(ui_libraries())] if ui else []),
             '--also', 'Protocol definitions of zigbee-herdsman, MIT=licenses/zigbee-herdsman-MIT.txt',
             '--out', str(out)], cwd=ROOT)
        return out.read_bytes()


def debian_version(ver):
    """A pre-release sorts before its release: 0.9.0~beta.1."""
    return ver.replace('-', '~')


def deb(dest_dir, package, ver, arch, files, control_extra, conffiles, scripts):
    stage = dest_dir / f'.{package}_{arch}'
    shutil.rmtree(stage, ignore_errors=True)
    for target, source, mode in files:
        path = stage / target.lstrip('/')
        path.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(source, bytes):
            path.write_bytes(source)
        else:
            shutil.copyfile(source, path)
        path.chmod(mode)
    size = sum(p.stat().st_size for p in stage.rglob('*') if p.is_file()) // 1024 + 1
    sums = ''.join(f"{hashlib.md5(p.read_bytes()).hexdigest()}  {p.relative_to(stage).as_posix()}\n"
                   for p in sorted(stage.rglob('*')) if p.is_file())
    debian = stage / 'DEBIAN'
    debian.mkdir()
    (debian / 'control').write_text(f"Package: {package}\nVersion: {ver}\nArchitecture: {arch}\n"
                                    f"Maintainer: zeesm local release build <root@localhost>\nInstalled-Size: {size}\n"
                                    f"Section: net\nPriority: optional\n{control_extra}")
    (debian / 'md5sums').write_text(sums)
    if conffiles:
        (debian / 'conffiles').write_text(''.join(c + '\n' for c in conffiles))
    for name, body in scripts.items():
        (debian / name).write_text(body)
        (debian / name).chmod(0o755)
    out = dest_dir / f'{package}_{ver}_{arch}.deb'
    env = dict(os.environ, SOURCE_DATE_EPOCH=str(EPOCH))
    run(['dpkg-deb', '--root-owner-group', '-Zxz', '--build', str(stage), str(out)], env=env)
    shutil.rmtree(stage)
    return out


POSTINST = """#!/bin/sh
set -e
if [ "$1" = configure ]; then
    if ! getent passwd zeesm >/dev/null; then
        adduser --system --group --home /var/lib/zeesm --no-create-home --quiet zeesm
    fi
    if getent group dialout >/dev/null; then
        adduser --quiet zeesm dialout || true
    fi
    install -d -o zeesm -g zeesm -m 0700 /var/lib/zeesm
    chown root:zeesm /etc/zeesm/zeesm.toml
    chmod 0640 /etc/zeesm/zeesm.toml
    if [ -d /run/systemd/system ]; then
        systemctl daemon-reload >/dev/null || true
    fi
fi
exit 0
"""
PRERM = """#!/bin/sh
set -e
if [ -d /run/systemd/system ] && [ "$1" = remove ]; then
    systemctl stop zeesm.service >/dev/null 2>&1 || true
fi
exit 0
"""
POSTRM = """#!/bin/sh
set -e
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || true
fi
# Network state and credentials in /var/lib/zeesm are retained, even on purge.
exit 0
"""


def main():
    global EPOCH
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--commit', required=True)
    p.add_argument('--epoch', type=int, required=True, help='SOURCE_DATE_EPOCH for archive timestamps')
    p.add_argument('--out', type=Path, default=ROOT / 'dist')
    p.add_argument('--targets', nargs='+', default=list(TARGETS), choices=[*TARGETS, SMHUB_TARGET])
    p.add_argument('--variants', nargs='+', default=['headless', 'headless-zhs', 'full'], choices=list(VARIANTS),
                   help='smhub is built alone, for ' + SMHUB_TARGET)
    p.add_argument('--target-dir', type=Path, default=ROOT / 'target' / 'release-musl',
                   help='Cargo target directory shared by the variants, so dependencies with equal features compile once')
    p.add_argument('--discard-builds', action='store_true',
                   help="remove each target's compiled outputs once its artifacts are written (small disks)")
    a = p.parse_args()
    if (a.variants == ['smhub']) != (a.targets == [SMHUB_TARGET]):
        raise SystemExit(f'the smhub variant and the target {SMHUB_TARGET} go together, alone')
    EPOCH = a.epoch
    ver = version()
    out = a.out / ver
    if out.exists():
        shutil.rmtree(out)
    (out / 'stage').mkdir(parents=True)
    ui_dir = ROOT / 'ui/dist'
    ui_manifest = json.loads((ui_dir / 'zeesm-ui.json').read_text())
    if ui_manifest['package_version'] != ver or ui_manifest['api_major'] != 1:
        raise SystemExit('ui/dist does not match this release version and API major')
    manifest = {
        'schema_version': 1, 'product': 'zeesm', 'version': ver, 'source_commit': a.commit,
        'created_at': datetime.datetime.fromtimestamp(EPOCH, datetime.timezone.utc).isoformat(), 'created_epoch': EPOCH,
        'toolchain': {'rustc': run(['rustc', '-Vv']).strip().splitlines(), 'cargo_zigbuild': run(['cargo-zigbuild', '--version']).strip(),
                      'zig': run(['zig', 'version']).strip()},
        'inputs': {'Cargo.lock': sha256(ROOT / 'Cargo.lock'), 'ui/package-lock.json': sha256(ROOT / 'ui/package-lock.json'),
                   'schemas': {p.name: sha256(p) for p in sorted((ROOT / 'schemas').glob('*.json'))}},
        'compatibility': {'configuration_schema': 1, 'storage_schema': storage_schema(), 'api_major': 1, 'ui_manifest_schema': 1,
                          'kernel_target': 'Linux 6.18 or newer (support target; not verified by this build)'},
        'variants': {v: {'features': VARIANTS[v], 'summary': SUMMARY[v]} for v in a.variants},
        'builds': [], 'artifacts': [],
    }
    for target in a.targets:
        names = {}
        for variant in a.variants:
            features = VARIANTS[variant]
            target_dir = a.target_dir
            began = time.monotonic()
            run(['cargo', 'zigbuild', '--locked', '--release', '--target', target, '--no-default-features',
                 '--features', features, '--bin', 'zeesm', '--target-dir', str(target_dir)], cwd=ROOT,
                env=build_environment(a.commit, EPOCH))
            elapsed = time.monotonic() - began
            binary = out / 'stage' / f'{variant}-{target}' / 'zeesm'
            binary.parent.mkdir(parents=True)
            shutil.copyfile(target_dir / target / 'release' / 'zeesm', binary)
            binary.chmod(0o755)
            meta = metadata(target, features)
            inspection = inspect_host_stack(meta, binary, variant)
            names[variant] = package_names(meta)
            bom = sbom(meta, ver, variant, target)
            bom_bytes = (json.dumps(bom, indent=1) + '\n').encode()
            (binary.parent / 'sbom.cdx.json').write_bytes(bom_bytes)
            texts = third_party(target, features, variant in ('full', 'smhub'))
            (binary.parent / THIRD_PARTY).write_bytes(texts)
            manifest['builds'].append({'variant': variant, 'target': target, 'build_elapsed_seconds': round(elapsed, 3),
                                       'binary_bytes': binary.stat().st_size, 'binary_sha256': sha256(binary),
                                       'sbom_components': len(bom['components']), 'inspection': inspection})
            base = f'zeesm-{variant}-{ver}-{target}'
            members = [(f'{base}/bin/zeesm', binary, 0o755), (f'{base}/sbom.cdx.json', bom_bytes, 0o644),
                       (f'{base}/{THIRD_PARTY}', texts, 0o644)]
            members += [(f'{base}/{name}', path, 0o644) for name, path in licenses()]
            if variant != 'smhub':
                members += [(f'{base}/etc/zeesm.toml.example', configuration(variant, '/opt/zeesm/ui'), 0o644),
                            (f'{base}/systemd/zeesm.service', ROOT / 'packaging/zeesm-archive.service', 0o644)]
            if variant in ('full', 'smhub'):
                members += [(f'{base}/bin/installed-as', INSTALLED_AS[variant], 0o644)]
                members += [(f'{base}/ui/' + p.relative_to(ui_dir).as_posix(), p, 0o644) for p in sorted(ui_dir.rglob('*')) if p.is_file()]
            tar_path = out / f'{base}.tar.zst'
            archive(tar_path, members)
            manifest['artifacts'].append({'name': tar_path.name, 'kind': 'archive', 'variant': variant, 'target': target,
                                          'bytes': tar_path.stat().st_size, 'sha256': sha256(tar_path)})
            if variant == 'smhub':
                continue
            others = ', '.join(f'zeesm-{v}' for v in VARIANTS if v not in (variant, 'smhub'))
            arch = TARGETS[target]['deb']
            installed_as = [('/usr/share/zeesm/installed-as', b'debian\n', 0o644)] if variant == 'full' else []
            deb_path = deb(out, f'zeesm-{variant}', debian_version(ver), arch,
                           [('/usr/bin/zeesm', binary, 0o755), ('/lib/systemd/system/zeesm.service', ROOT / 'packaging/zeesm.service', 0o644),
                            ('/etc/zeesm/zeesm.toml', configuration(variant, '/usr/share/zeesm/ui'), 0o640),
                            (f'/usr/share/doc/zeesm-{variant}/copyright', ROOT / 'LICENSE', 0o644),
                            (f'/usr/share/doc/zeesm-{variant}/{THIRD_PARTY}', texts, 0o644),
                            (f'/usr/share/doc/zeesm-{variant}/sbom.cdx.json', bom_bytes, 0o644), *installed_as],
                           f"Depends: adduser{f', zeesm-ui (= {debian_version(ver)})' if variant == 'full' else ''}\nProvides: zeesm\nConflicts: {others}\nReplaces: {others}\n"
                           f"Description: Zigbee system manager ({variant})\n Includes the {SUMMARY[variant]}.\n",
                           ['/etc/zeesm/zeesm.toml'], {'postinst': POSTINST, 'prerm': PRERM, 'postrm': POSTRM})
            manifest['artifacts'].append({'name': deb_path.name, 'kind': 'debian', 'variant': variant, 'target': target,
                                          'bytes': deb_path.stat().st_size, 'sha256': sha256(deb_path)})
        # The packages the host stack adds to the headless set: its exclusive dependencies.
        if 'headless' in names and 'headless-zhs' in names:
            manifest.setdefault('host_stack_exclusive_packages', {})[target] = sorted(names['headless-zhs'] - names['headless'])
        if a.discard_builds and (a.target_dir / target).exists():
            shutil.rmtree(a.target_dir / target)
    ui_bom = (json.dumps(ui_sbom(ver), indent=1) + '\n').encode()
    if a.variants == ['smhub']:
        finish(manifest, out, ui_manifest, ui_dir, ui_bom)
        return
    ui_deb = deb(out, 'zeesm-ui', debian_version(ver), 'all',
                 [('/usr/share/zeesm/ui/' + p.relative_to(ui_dir).as_posix(), p, 0o644) for p in sorted(ui_dir.rglob('*')) if p.is_file()]
                 + [('/usr/share/doc/zeesm-ui/sbom.cdx.json', ui_bom, 0o644), ('/usr/share/doc/zeesm-ui/copyright', ROOT / 'LICENSE', 0o644),
                    (f'/usr/share/doc/zeesm-ui/{THIRD_PARTY}', third_party(a.targets[0], VARIANTS['full'], True), 0o644)],
                 'Description: zeesm browser UI static assets\n Prebuilt, content-hashed assets served by zeesm-full when [ui] is enabled.\n',
                 [], {})
    manifest['artifacts'].append({'name': ui_deb.name, 'kind': 'ui', 'bytes': ui_deb.stat().st_size, 'sha256': sha256(ui_deb)})
    # Optional language packs: hosted as one directory (index.json plus <locale>.json) and
    # installed by gateways from their configured ui.language_packs_url.
    languages = ROOT / 'ui/dist-languages'
    if not (languages / 'index.json').is_file():
        raise SystemExit('ui/dist-languages is missing: run `node scripts/i18n.mjs index` in ui/')
    (out / 'ui-languages').mkdir(exist_ok=True)
    for path in sorted(languages.glob('*.json')):
        target = out / 'ui-languages' / path.name
        target.write_bytes(path.read_bytes())
        manifest['artifacts'].append({'name': f'ui-languages/{path.name}', 'kind': 'ui-language', 'bytes': target.stat().st_size, 'sha256': sha256(target)})
    finish(manifest, out, ui_manifest, ui_dir, ui_bom)


def finish(manifest, out, ui_manifest, ui_dir, ui_bom):
    """Write release.json, which describes every artifact."""
    manifest['ui'] = {'package_version': ui_manifest['package_version'], 'files': len(ui_manifest['files']),
                      'manifest_sha256': sha256(ui_dir / 'zeesm-ui.json'), 'sbom_components': len(json.loads(ui_bom)['components'])}
    (out / 'release.json').write_text(json.dumps(manifest, indent=1) + '\n')
    print(json.dumps({'version': manifest['version'], 'artifacts': len(manifest['artifacts']), 'builds': manifest['builds']}, indent=1))


if __name__ == '__main__':
    main()
