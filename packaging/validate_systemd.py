"""systemd checks for validate_release.py: the archive installation's unit and the Debian
package's unit each start under systemd, report ready and answer. With a newer build, each
installation then updates itself to it without an end of its process, still runs it after a
restart, and goes back with `zeesm release rollback`.

Every container is removed when its check ends and carries the ephemeral label; the systemd
image created here is removed in `finally`.
"""
import secrets, subprocess, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EPHEMERAL = ['--label', 'zeesm.ephemeral=1']
SYSTEMD_IMAGE = 'zeesm-systemd-validate:local'
SYSTEMD_DOCKERFILE = """FROM debian:bookworm
RUN apt-get update \\
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends systemd systemd-sysv adduser openssl python3 zstd \\
 && rm -rf /var/lib/apt/lists/* \\
 && systemctl mask getty.target console-getty.service systemd-logind.service systemd-udevd.service systemd-udev-trigger.service
STOPSIGNAL SIGRTMIN+3
"""
TOKEN = r"""
set -e
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > /tmp/token
"""
# Both installations start from the configuration they ship; only the address and the
# credential are the check's.
CONFIGURE = r"""
install -o zeesm -g zeesm -m 600 /tmp/token /etc/zeesm/token
sed -i 's|^listen = .*|listen = "127.0.0.1:18789"\ntoken_file = "/etc/zeesm/token"|' /etc/zeesm/zeesm.toml
mkdir -p /tmp/updates /etc/systemd/system/zeesm.service.d
python3 /src/update_smoke.py certificate /tmp/updates
install -m 644 /tmp/updates/updates.pem /etc/zeesm/updates.pem
printf '[Service]\nEnvironment=ZEESM_UPDATES=https://127.0.0.1:18443 ZEESM_EXTRA_ROOTS=/etc/zeesm/updates.pem\n' \
  > /etc/systemd/system/zeesm.service.d/updates.conf
systemctl daemon-reload
systemctl enable --now zeesm
"""
ANSWERS = r"""
test "$(systemctl show -p Type --value zeesm)" = notify
test "$(systemctl is-active zeesm)" = active
exec 3<>/dev/tcp/127.0.0.1/18789
printf 'GET /api/v1/health HTTP/1.0\r\nAuthorization: Bearer %s\r\n\r\n' "$(cat /tmp/token)" >&3
case "$(cat <&3)" in *"200 OK"*) echo "unit reported ready";; *) exit 1;; esac
"""
ARCHIVE = r"""
useradd --system --user-group --home-dir /var/lib/zeesm --shell /usr/sbin/nologin zeesm
install -d -o zeesm -g zeesm -m 700 /var/lib/zeesm
mkdir -p /etc/zeesm /opt/zeesm
tar --zstd -xf /dist/{archive} -C /opt/zeesm --strip-components=1 --no-same-owner
install -o root -g zeesm -m 640 /opt/zeesm/etc/zeesm.toml.example /etc/zeesm/zeesm.toml
cp /opt/zeesm/systemd/zeesm.service /etc/systemd/system/zeesm.service
systemd-analyze verify /etc/systemd/system/zeesm.service
"""
DEBIAN = r"""
dpkg -i /dist/{ui_deb} /dist/{deb} >/dev/null
"""
UPDATE = r"""
says() {{ python3 - "$1" <<'PYTHON'
import json, sys, urllib.request
request = urllib.request.Request('http://127.0.0.1:18789/api/v1/update', headers={{'Authorization': 'Bearer ' + open('/tmp/token').read()}})
found = json.load(urllib.request.urlopen(request, timeout=10))['installed']['version']
sys.exit(0 if found == sys.argv[1] else f'version {{found}} runs, not {{sys.argv[1]}}')
PYTHON
}}
pid=$(systemctl show -p MainPID --value zeesm)
python3 /src/update_smoke.py run --certificate /tmp/updates --port 18443 --file /newer/{archive} --platform x86_64-linux-musl \
  --version {newer} --api 127.0.0.1:18789 --token-file /tmp/token
test "$(systemctl show -p MainPID --value zeesm)" = "$pid"
test "$(systemctl show -p NRestarts --value zeesm)" = 0
systemctl restart zeesm
says {newer}
systemctl stop zeesm
{program} release rollback --config /etc/zeesm/zeesm.toml
systemctl start zeesm
says {ver}
test -z "$(find /var/lib/zeesm ! -user zeesm)"
echo "updated to {newer} and back to {ver}"
"""


def docker(*args, check=True, timeout=1800):
    done = subprocess.run(['docker', *args], capture_output=True, text=True, timeout=timeout)
    if check and done.returncode:
        raise RuntimeError(f'docker {" ".join(args[:3])} failed ({done.returncode}): {(done.stdout + done.stderr)[-2000:]}')
    return done


def run(r, release, ver, newer=None):
    """Both units of the x86-64 `full` build; `r` is validate_release.py's report and `newer`
    the directory of a newer build to update to."""
    def archive(version):
        return f'zeesm-full-{version}-x86_64-unknown-linux-musl.tar.zst'
    def update(program):
        return newer and UPDATE.format(archive=archive(newer.name), newer=newer.name, ver=ver, program=program)
    debian = ver.replace('-', '~')
    try:
        done = subprocess.run(['docker', 'build', *EPHEMERAL, '-t', SYSTEMD_IMAGE, '-'], input=SYSTEMD_DOCKERFILE,
                              capture_output=True, text=True, timeout=1800)
        if done.returncode:
            r.note('systemd validation image', False, (done.stdout + done.stderr)[-3000:])
            return
        unit(r, release, 'archive unit under systemd', ARCHIVE.format(archive=archive(ver)), newer, update('/opt/zeesm/bin/zeesm'))
        unit(r, release, 'debian unit under systemd', DEBIAN.format(ui_deb=f'zeesm-ui_{debian}_all.deb', deb=f'zeesm-full_{debian}_amd64.deb'),
             newer, update('/usr/bin/zeesm'))
    finally:
        docker('image', 'rm', '-f', SYSTEMD_IMAGE, check=False)


def unit(r, release, title, install, newer, update):
    """Install and start in a container whose PID 1 is systemd, once it has finished booting."""
    mounts = ['-v', f'{newer}:/newer:ro'] if newer else []
    name = f'zeesm-systemd-{secrets.token_hex(4)}'
    try:
        docker('run', '-d', '--rm', *EPHEMERAL, '--name', name, '--privileged', '--cgroupns=private',
               '--tmpfs', '/run', '--tmpfs', '/run/lock', '--tmpfs', '/tmp',
               '-v', f'{release}:/dist:ro', '-v', f'{ROOT / "packaging"}:/src:ro', *mounts, SYSTEMD_IMAGE, '/lib/systemd/systemd')
        # systemctl answers once systemd is up; --wait then blocks until booting finished.
        deadline, state = time.monotonic() + 120, ''
        while state not in ('running', 'degraded'):
            if time.monotonic() > deadline:
                raise RuntimeError(f'systemd did not finish booting within 120 s: {state}')
            time.sleep(0.5)
            state = docker('exec', name, 'timeout', '120', 'systemctl', 'is-system-running', '--wait', check=False, timeout=130).stdout.strip()
        started = r.run(title, ['docker', 'exec', name, 'bash', '-c', TOKEN + install + CONFIGURE + ANSWERS], contains='unit reported ready')
        if started and update:
            r.run(title.replace('under systemd', 'updates itself and goes back'), ['docker', 'exec', name, 'bash', '-ec', update], contains='updated to')
    except (RuntimeError, subprocess.TimeoutExpired) as error:
        r.note(title, False, str(error)[-3000:])
    finally:
        docker('rm', '-f', name, check=False)
