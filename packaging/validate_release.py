#!/usr/bin/env python3
"""Validate a built release directory on the host with Docker (QEMU for foreign architectures).

Checks are recorded in validation.json beside release.json. Every check keeps its command
output tail; a failure is recorded, never silently skipped.
"""
import argparse, hashlib, json, struct, subprocess, sys, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / 'tools'))
sys.path.insert(0, str(ROOT / 'packaging'))
import docker_cleanup  # noqa: E402
import validate_systemd  # noqa: E402
ARCH = {'x86_64-unknown-linux-musl': ('linux/amd64', 'amd64', 62), 'aarch64-unknown-linux-musl': ('linux/arm64', 'arm64', 183),
        'armv7-unknown-linux-musleabihf': ('linux/arm/v7', 'armhf', 40)}
TOKEN = 'a' * 64


def elf(path):
    data = path.read_bytes()
    assert data[:4] == b'\x7fELF', 'not ELF'
    bits64 = data[4] == 2
    machine = struct.unpack_from('<H', data, 18)[0]
    if bits64:
        phoff, = struct.unpack_from('<Q', data, 32)
        phentsize, phnum = struct.unpack_from('<HH', data, 54)
    else:
        phoff, = struct.unpack_from('<I', data, 28)
        phentsize, phnum = struct.unpack_from('<HH', data, 42)
    types = [struct.unpack_from('<I', data, phoff + i * phentsize)[0] for i in range(phnum)]
    return machine, 3 in types, 2 in types  # PT_INTERP, PT_DYNAMIC


class Report:
    def __init__(self):
        self.checks = []

    def run(self, name, cmd, expect=0, contains=None, timeout=1800):
        began = time.monotonic()
        done = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        output = (done.stdout + done.stderr)[-3000:]
        ok = (done.returncode == expect if expect is not None else done.returncode != 0) and (contains is None or contains in output)
        self.checks.append({'name': name, 'ok': ok, 'exit_code': done.returncode, 'elapsed_seconds': round(time.monotonic() - began, 3), 'output_tail': output})
        print(('PASS ' if ok else 'FAIL ') + name, flush=True)
        return ok

    def note(self, name, ok, detail):
        self.checks.append({'name': name, 'ok': ok, 'detail': detail})
        print(('PASS ' if ok else 'FAIL ') + name, flush=True)


def docker(platform, mounts, image, script):
    cmd = ['docker', 'run', '--rm', '--label', 'zeesm.ephemeral=1', '--platform', platform]
    for host, guest in mounts:
        cmd += ['-v', f'{host}:{guest}']
    return cmd + [image, 'bash', '-ec', script]


ARCHIVE_SMOKE = r'''
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null && apt-get install -y -qq zstd >/dev/null
mkdir -p /t && tar --zstd -xf /dist/{tar} -C /t && cd /t/{base}
test -f systemd/zeesm.service
test "$(stat -c %a bin/zeesm)" = 755
./bin/zeesm --version
./bin/zeesm validate --config etc/zeesm.toml.example
printf '%s' {token} > /t/token && chmod 600 /t/token
cat > /t/serve.toml <<EOF
schema_version = 1
data_dir = "/t/data"
[api]
listen = "127.0.0.1:18787"
unix_socket = "/t/api.sock"
token_file = "/t/token"
EOF
case "{variant}" in headless*)
  printf '[mqtt]\nenabled = true\n' >> /t/mqtt.toml
  cat /t/serve.toml /t/mqtt.toml > /t/headless-mqtt.toml
  if ./bin/zeesm validate --config /t/headless-mqtt.toml 2>/t/err; then echo "headless accepted MQTT"; exit 1; fi
  grep -q "not compiled" /t/err && echo "headless refuses uncompiled MQTT";;
esac
./bin/zeesm serve --config /t/serve.toml & pid=$!
for i in $(seq 1 600); do
  if exec 3<>/dev/tcp/127.0.0.1/18787 2>/dev/null; then
    printf 'GET /api/v1/health HTTP/1.0\r\nAuthorization: Bearer {token}\r\n\r\n' >&3
    reply=$(cat <&3); exec 3>&-
    case "$reply" in *"200 OK"*) echo "health ok"; break;; esac
  fi
  sleep 0.1
done
kill -TERM $pid; wait $pid || true
test -f /t/data/zeesm.sqlite && echo "storage created"
'''

DEB_SMOKE = r'''
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null
apt-get install -y -qq /dist/{ui_deb} /dist/{deb} >/dev/null
id zeesm
grep -qx 'assets_dir = "/usr/share/zeesm/ui"' /etc/zeesm/zeesm.toml && grep -qx 'enabled = true' /etc/zeesm/zeesm.toml && echo "web UI on by default"
test "$(stat -c '%U:%a' /var/lib/zeesm)" = "zeesm:700"
test "$(stat -c '%U:%G:%a' /etc/zeesm/zeesm.toml)" = "root:zeesm:640"
test -f /lib/systemd/system/zeesm.service
zeesm --version
su -s /bin/sh zeesm -c 'zeesm validate --config /etc/zeesm/zeesm.toml'
echo '# local edit' >> /etc/zeesm/zeesm.toml
apt-get install -y -qq /dist/{other} >/dev/null
test "$(dpkg-query -W -f='${{db:Status-Status}}' zeesm-{variant} 2>/dev/null)" != installed || {{ echo "conflicting variant still installed"; exit 1; }}
grep -q '# local edit' /etc/zeesm/zeesm.toml && echo "conffile preserved across variant replacement"
apt-get purge -y -qq zeesm-{other_variant} >/dev/null
test ! -e /usr/bin/zeesm && test -d /var/lib/zeesm && echo "purge removed binary and kept network state"
'''

UNIT_VERIFY = r'''
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null && apt-get install -y -qq systemd /dist/{ui_deb} /dist/{deb} >/dev/null
systemd-analyze verify /lib/systemd/system/zeesm.service && echo "unit verified"
systemd-analyze security --offline=yes /lib/systemd/system/zeesm.service 2>&1 | tail -1
'''

UI_SMOKE = r'''
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null && apt-get install -y -qq /dist/{ui_deb} /dist/{deb} >/dev/null
test -f /usr/share/zeesm/ui/zeesm-ui.json
printf '%s' {token} > /tmp/token && chmod 600 /tmp/token
cat > /tmp/ui.toml <<EOF
schema_version = 1
data_dir = "/tmp/data"
[api]
listen = "127.0.0.1:18788"
unix_socket = ""
token_file = "/tmp/token"
[ui]
enabled = true
assets_dir = "/usr/share/zeesm/ui"
EOF
zeesm serve --config /tmp/ui.toml & pid=$!
for i in $(seq 1 600); do
  if exec 3<>/dev/tcp/127.0.0.1/18788 2>/dev/null; then
    printf 'GET / HTTP/1.0\r\n\r\n' >&3; reply=$(cat <&3); exec 3>&-
    case "$reply" in *"200 OK"*"<html"*|*"200 OK"*"<!doctype"*|*"200 OK"*"<!DOCTYPE"*) echo "ui served"; break;; esac
  fi
  sleep 0.1
done
kill -TERM $pid; wait $pid || true
'''


def main():
    try:
        run_checks()
    finally:
        docker_cleanup.cleanup()


def run_checks():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--release', type=Path, required=True)
    p.add_argument('--skip-oci', action='store_true')
    p.add_argument('--only-systemd', action='store_true', help='run only the checks of both units under systemd')
    p.add_argument('--update-to', type=Path, help='dist/<version> of a newer build, which the installations update themselves to')
    a = p.parse_args()
    release = a.release.resolve()
    manifest = json.loads((release / 'release.json').read_text())
    ver = manifest['version']
    debian = ver.replace('-', '~')
    r = Report()
    targets = sorted({b['target'] for b in manifest['builds']})
    if not a.only_systemd:
        for artifact in manifest['artifacts']:
            path = release / artifact['name']
            h = hashlib.sha256(path.read_bytes()).hexdigest()
            r.note(f"digest {artifact['name']}", h == artifact['sha256'], h)
        mounts = [(str(release), '/dist')]
        for target in targets:
            platform, deb_arch, machine = ARCH[target]
            for variant in manifest['variants']:
                machine_found, interp, dynamic = elf(release / 'stage' / f'{variant}-{target}' / 'zeesm')
                r.note(f'static {variant} {target}', machine_found == machine and not interp, {'e_machine': machine_found, 'pt_interp': interp, 'pt_dynamic': dynamic})
                base = f'zeesm-{variant}-{ver}-{target}'
                script = ARCHIVE_SMOKE.format(tar=base + '.tar.zst', base=base, token=TOKEN, variant=variant)
                r.run(f'archive smoke {variant} {target}', docker(platform, mounts, 'debian:bookworm-slim', script), contains='storage created')
            if {'full', 'headless'} <= set(manifest['variants']):
                script = DEB_SMOKE.format(ui_deb=f'zeesm-ui_{debian}_all.deb', deb=f'zeesm-full_{debian}_{deb_arch}.deb', other=f'zeesm-headless_{debian}_{deb_arch}.deb', variant='full', other_variant='headless')
                r.run(f'deb install, replace and purge {target}', docker(platform, mounts, 'debian:bookworm', script), contains='purge removed binary')
        if 'x86_64-unknown-linux-musl' in targets:
            r.run('systemd unit verify', docker('linux/amd64', mounts, 'debian:bookworm', UNIT_VERIFY.format(ui_deb=f'zeesm-ui_{debian}_all.deb', deb=f'zeesm-full_{debian}_amd64.deb')), contains='unit verified')
            r.run('ui package served', docker('linux/amd64', mounts, 'debian:bookworm', UI_SMOKE.format(ui_deb=f'zeesm-ui_{debian}_all.deb', deb=f'zeesm-full_{debian}_amd64.deb', token=TOKEN)), contains='ui served')
            r.run('musl full device control E2E', ['docker', 'run', '--rm', '--label', 'zeesm.ephemeral=1', '-v', f'{release}:/dist', '-v', f'{ROOT}:/buildsrc', '-v', 'zeesm-target:/buildsrc/target',
                                                    'zeesm-dev:local', 'python3', '-B', '/buildsrc/packaging/smoke_e2e.py',
                                                    '/dist/stage/full-x86_64-unknown-linux-musl/zeesm', '/buildsrc/target/debug/zeesm-emulator'], contains='switch.set succeeded')
        if not a.skip_oci:
            for variant in manifest['variants']:
                oci = release / f'zeesm-{variant}-{ver}-oci.tar'
                tag = f'zeesm-{variant}:{ver}-validate'
                for platform in ['linux/amd64', 'linux/arm64', 'linux/arm/v7']:
                    arch = platform.split('/', 1)[1].replace('/', '-')
                    local = f'{tag}-{arch}'
                    if r.run(f'oci load {variant} {platform}', ['docker', 'run', '--rm', '--label', 'zeesm.ephemeral=1', '-v', f'{release}:/dist', '-v', '/var/run/docker.sock:/var/run/docker.sock',
                                                                  'quay.io/skopeo/stable:v1.16', 'copy', '--override-os', 'linux', '--override-arch', platform.split('/')[1],
                                                                  *(['--override-variant', 'v7'] if platform.endswith('v7') else []),
                                                                  f'oci-archive:/dist/{oci.name}', f'docker-daemon:{local}']):
                        r.run(f'oci run {variant} {platform}', ['docker', 'run', '--rm', '--label', 'zeesm.ephemeral=1', '--platform', platform, local, '--version'], contains='zeesm')
                        r.run(f'oci no shell {variant} {platform}', ['docker', 'run', '--rm', '--label', 'zeesm.ephemeral=1', '--platform', platform, '--entrypoint', '/bin/sh', local, '-c', 'true'], expect=None)
                        user = subprocess.run(['docker', 'image', 'inspect', '-f', '{{.Config.User}}', local], capture_output=True, text=True).stdout.strip()
                        r.note(f'oci non-root {variant} {platform}', user == '10001:10001', user)
                        subprocess.run(['docker', 'image', 'rm', local], capture_output=True)
    if 'x86_64-unknown-linux-musl' in targets:
        validate_systemd.run(r, release, ver, a.update_to and a.update_to.resolve())
    summary = {'release': ver, 'source_commit': manifest['source_commit'], 'passed': sum(c['ok'] for c in r.checks), 'failed': sum(not c['ok'] for c in r.checks), 'checks': r.checks}
    (release / ('validation-systemd.json' if a.only_systemd else 'validation.json')).write_text(json.dumps(summary, indent=1) + '\n')
    print(json.dumps({k: v for k, v in summary.items() if k != 'checks'}))
    raise SystemExit(1 if summary['failed'] else 0)


if __name__ == '__main__':
    main()
