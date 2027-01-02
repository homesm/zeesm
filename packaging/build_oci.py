#!/usr/bin/env python3
"""Assemble multi-architecture OCI archives from staged release binaries (run on the host).

Uses docker buildx with an OCI exporter. Each variant becomes one OCI image index tar covering
linux/amd64, linux/arm64 and linux/arm/v7, appended to release.json with its digest.
"""
import argparse, hashlib, json, shutil, subprocess, tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLATFORMS = {'linux/amd64': 'x86_64-unknown-linux-musl', 'linux/arm64': 'aarch64-unknown-linux-musl',
             'linux/arm/v7': 'armv7-unknown-linux-musleabihf'}
CONFIG = """# Container configuration: the API listens on all container interfaces; publish the port
# explicitly and configure credentials before exposing it beyond the host.
schema_version = 1
data_dir = "/var/lib/zeesm"

[api]
listen = "0.0.0.0:8787"
unix_socket = "/run/zeesm/api.sock"
administrator_uid = 10001
"""


def sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for block in iter(lambda: f.read(1 << 16), b''):
            h.update(block)
    return h.hexdigest()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--release', type=Path, required=True, help='dist/<version> directory')
    p.add_argument('--builder', default='zeesm-oci')
    a = p.parse_args()
    manifest = json.loads((a.release / 'release.json').read_text())
    if subprocess.run(['docker', 'buildx', 'inspect', a.builder], capture_output=True).returncode:
        subprocess.run(['docker', 'buildx', 'create', '--name', a.builder, '--driver', 'docker-container'], check=True)
    manifest['artifacts'] = [x for x in manifest['artifacts'] if x['kind'] != 'oci']
    for variant in manifest['variants']:
        with tempfile.TemporaryDirectory() as directory:
            context = Path(directory)
            (context / 'empty').mkdir()
            rootfs = context / 'rootfs'
            (rootfs / 'etc/zeesm').mkdir(parents=True)
            (rootfs / 'etc/passwd').write_text('root:x:0:0:root:/:/sbin/nologin\nzeesm:x:10001:10001:zeesm:/var/lib/zeesm:/sbin/nologin\n')
            (rootfs / 'etc/group').write_text('root:x:0:\nzeesm:x:10001:\n')
            (rootfs / 'etc/zeesm/zeesm.toml').write_text(CONFIG)
            if variant == 'full':  # It installs its updates into the data volume.
                (rootfs / 'usr/share/zeesm').mkdir(parents=True)
                (rootfs / 'usr/share/zeesm/installed-as').write_text('image\n')
            for platform, target in PLATFORMS.items():
                binary = context / 'bin' / platform / 'zeesm'
                binary.parent.mkdir(parents=True)
                shutil.copyfile(a.release / 'stage' / f'{variant}-{target}' / 'zeesm', binary)
                binary.chmod(0o755)
                shutil.copyfile(ROOT / 'LICENSE', binary.parent / 'LICENSE')
                shutil.copyfile(a.release / 'stage' / f'{variant}-{target}' / 'THIRD-PARTY-LICENCES.txt', binary.parent / 'THIRD-PARTY-LICENCES.txt')
            shutil.copyfile(ROOT / 'packaging/Dockerfile.oci', context / 'Dockerfile')
            out = a.release / f"zeesm-{variant}-{manifest['version']}-oci.tar"
            subprocess.run(['docker', 'buildx', 'build', '--builder', a.builder, '--platform', ','.join(PLATFORMS),
                            '--build-arg', f"VERSION={manifest['version']}", '--build-arg', f"REVISION={manifest['source_commit']}",
                            '--build-arg', f'VARIANT={variant}', '--build-arg', f"SOURCE_DATE_EPOCH={manifest['created_epoch']}",
                            '--output', f'type=oci,dest={out},rewrite-timestamp=true', str(context)], check=True)
            manifest['artifacts'].append({'name': out.name, 'kind': 'oci', 'variant': variant, 'platforms': list(PLATFORMS),
                                          'bytes': out.stat().st_size, 'sha256': sha256(out)})
    (a.release / 'release.json').write_text(json.dumps(manifest, indent=1) + '\n')
    print(json.dumps([x for x in manifest['artifacts'] if x['kind'] == 'oci'], indent=1))


if __name__ == '__main__':
    main()
