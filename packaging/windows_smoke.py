#!/usr/bin/env python3
"""Windows build smoke: run on a Windows PC with the cross-built programs.

    python packaging/windows_smoke.py <dir with zeesm.exe, zeesm-emulator.exe, zeesm-ezsp-emulator.exe> <ui/dist>
    python packaging/windows_smoke.py --desktop <zeesm-YYYYMMDD-HHMM-build_ID.exe from packaging/build_windows.py>

The emulators may run elsewhere, for example in Docker where Windows Smart App Control blocks
unsigned emulator programs: pass --emulator HOST:PORT (started with --network-id NETWORK below)
and --ezsp HOST:PORT (started with --fragment) instead of their programs. --update-to names a
newer build of the double-click program, which the one --desktop names updates itself to (the
local update address needs openssl on the search path, as Git for Windows brings it).

Checks configuration rules for COM ports, device control through the coordinator emulator and
through the EZSP backend over TCP (as with a network-attached radio), the web UI's first-start
sign-in without a token file or local socket, the runtime summary's Windows figures and an
orderly stop on Ctrl+Break. --desktop starts the double-click program without arguments in a
temporary LOCALAPPDATA (port 8091 when free) and checks its first configuration, the built-in
web UI, that the shell and COM libraries stay unloaded, a second start while it runs, an orderly
stop, a restart that keeps the unpacked UI and the message kept on screen when it cannot start. Prints one JSON line per check and a summary;
exits 1 on a failure.
"""
import argparse, datetime, json, os, secrets, shutil, signal, subprocess, sys, tempfile, time, urllib.error, urllib.request, uuid
from pathlib import Path

import update_smoke

if os.name != 'nt':
    raise SystemExit('run this on Windows')
ARGS = argparse.ArgumentParser(description=__doc__)
ARGS.add_argument('bin', type=Path, nargs='?')
ARGS.add_argument('ui', type=Path, nargs='?')
ARGS.add_argument('--desktop', type=Path, help='the double-click program built with the desktop feature')
ARGS.add_argument('--update-to', type=Path, help='a newer build of the double-click program')
ARGS.add_argument('--emulator', help='address of a running coordinator emulator')
ARGS.add_argument('--ezsp', help='address of a running EZSP emulator')
ARGS = ARGS.parse_args()
if ARGS.bin is None and ARGS.desktop is None:
    raise SystemExit('give the program folder and ui/dist, or --desktop')
BIN, UI = (ARGS.bin or Path('.')).resolve(), (ARGS.ui or Path('.')).resolve()
ZEESM, EMULATOR, EZSP = BIN / 'zeesm.exe', BIN / 'zeesm-emulator.exe', BIN / 'zeesm-ezsp-emulator.exe'
NETWORK = 'fdc49662-98a4-47ed-a3ed-8dbd045c3e2d'
SHELL_LIBRARIES = {'shell32.dll', 'combase.dll', 'windows.storage.dll', 'wininet.dll', 'urlmon.dll', 'ole32.dll'}
results = []


def check(name, ok, detail=None):
    results.append(ok)
    print(json.dumps({'check': name, 'ok': bool(ok), 'detail': detail}), flush=True)


def wait_file(path, process, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if path.exists() and path.read_text().strip():
            return path.read_text().strip()
        if process.poll() is not None:
            raise RuntimeError(f'{process.args[0]} exited with {process.returncode}')
        time.sleep(0.05)
    raise RuntimeError(f'{path.name} not written')


def start(args, ready, **kw):
    ready.unlink(missing_ok=True)
    process = subprocess.Popen([str(a) for a in args] + ['--ready-file', str(ready)], stdout=subprocess.DEVNULL,
                               stderr=kw.pop('stderr', subprocess.DEVNULL), **kw)
    return process, wait_file(ready, process)


def radio(address, args, ready):
    """A given emulator address, or a local emulator started for this case."""
    return (None, address) if address else start(args, ready)


def stop(process):
    if process is not None and process.poll() is None:
        process.terminate()
        process.wait(timeout=15)


class Api:
    def __init__(self, address, token=None):
        self.base, self.headers = f'http://{address}', {'Content-Type': 'application/json'}
        if token:
            self.headers['Authorization'] = 'Bearer ' + token

    def call(self, path, body=None, method=None):
        request = urllib.request.Request(self.base + path, data=None if body is None else json.dumps(body).encode(),
                                         headers=self.headers, method=method)
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.headers, response.read()

    def json(self, path, body=None):
        return json.loads(self.call(path, body)[1])

    def operate(self, component, action, arguments):
        receipt = self.json('/api/v1/operations', {
            'request_id': str(uuid.uuid4()), 'action': action, 'arguments': arguments, 'timeout_ms': 5000,
            'admit_before': (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)).isoformat(),
            'target': {'kind': 'component', 'id': component}})
        for _ in range(200):
            operation = self.json('/api/v1/operations/' + receipt['operation_id'])
            if operation['status'] not in ('queued', 'running'):
                return operation
            time.sleep(0.05)
        return operation


def resources(api, count, seconds=60):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            items = api.json('/api/v1/resources')['items']
            if len(items) >= count and all(r.get('components') for r in items[:count]):
                return items
        except (OSError, ValueError):
            pass
        time.sleep(0.2)
    raise RuntimeError('inventory not discovered')


def config(root, body, token=True):
    text = f"schema_version=1\ndata_dir='{root / 'data'}'\n"
    text += "[backup]\nautomatic_refresh=false\n[device_setup]\nenabled=false\n"
    text += f"[api]\nlisten='127.0.0.1:0'\n" + (f"token_file='{root / 'token'}'\n" if token else '') + body
    (root / 'zeesm.toml').write_text(text)
    return root / 'zeesm.toml'


def validate(root, transport):
    path = config(root, f"[[networks]]\nid='{NETWORK}'\nname='Port'\nbackend='ember'\ntransport='{transport}'\nmode='attach'\n"
                        "serial={baud=115200,flow_control='none'}\n")
    done = subprocess.run([str(ZEESM), 'validate', '--config', str(path)], capture_output=True, text=True)
    return done.returncode == 0, (done.stdout + done.stderr).strip()[-300:]


def port_free(port):
    import socket
    with socket.socket() as probe:
        try:
            probe.bind(('127.0.0.1', port))
            return True
        except OSError:
            return False


def modules(pid):
    """Lower-case file names of the libraries loaded in a running process."""
    import ctypes
    from ctypes import wintypes
    kernel32 = ctypes.WinDLL('kernel32', use_last_error=True)
    psapi = ctypes.WinDLL('psapi', use_last_error=True)
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    psapi.EnumProcessModulesEx.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.HMODULE), wintypes.DWORD,
                                           ctypes.POINTER(wintypes.DWORD), wintypes.DWORD]
    psapi.GetModuleBaseNameW.argtypes = [wintypes.HANDLE, wintypes.HMODULE, wintypes.LPWSTR, wintypes.DWORD]
    # PROCESS_QUERY_INFORMATION | PROCESS_VM_READ
    handle = kernel32.OpenProcess(0x0400 | 0x0010, False, pid)
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        found, needed = (wintypes.HMODULE * 1024)(), wintypes.DWORD()
        # LIST_MODULES_ALL
        if not psapi.EnumProcessModulesEx(handle, found, ctypes.sizeof(found), ctypes.byref(needed), 0x03):
            raise ctypes.WinError(ctypes.get_last_error())
        count = needed.value // ctypes.sizeof(wintypes.HMODULE)
        if count > len(found):
            raise RuntimeError(f'{count} modules do not fit the list')
        names, name = set(), ctypes.create_unicode_buffer(260)
        for module in found[:count]:
            if not psapi.GetModuleBaseNameW(handle, module, name, len(name)):
                raise ctypes.WinError(ctypes.get_last_error())
            names.add(name.value.lower())
        return names
    finally:
        kernel32.CloseHandle(handle)


def desktop(program):
    """Double-click start: no arguments, a temporary LOCALAPPDATA, no browser."""
    with tempfile.TemporaryDirectory() as home:
        base = Path(home) / 'zeesm'
        env = {**os.environ, 'LOCALAPPDATA': home, 'ZEESM_OPEN_BROWSER': '0'}
        default = port_free(8091)
        if not default:
            # Another gateway uses the default port: prepare the same first configuration on another.
            base.mkdir()
            (base / 'zeesm.toml').write_text(f"schema_version=1\ndata_dir='{base / 'data'}'\n[api]\nlisten='127.0.0.1:18791'\n"
                                             f"[ui]\nenabled=true\nassets_dir='{base / 'ui'}'\n")
        def launch(**kw):
            return subprocess.Popen([str(program)], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                    stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NEW_PROCESS_GROUP, text=True, **kw)
        first = launch()
        try:
            address = wait_file(base / 'zeesm.ready', first, 60)
            text = (base / 'zeesm.toml').read_text()
            check('desktop first configuration', not default or ('127.0.0.1:8091' in text and 'enabled = true' in text), text)
            marker = (base / 'ui.sha256').read_text().strip() if (base / 'ui.sha256').exists() else None
            check('desktop built-in UI unpacked', (base / 'ui' / 'zeesm-ui.json').is_file() and marker is not None, marker)
            api = Api(address)
            page = api.call('/')[1].decode(errors='replace')
            check('desktop web UI served', '<html' in page.lower(), address)
            # The browser opens from a separate rundll32 process, so the shell and COM libraries
            # never load into the gateway.
            loaded = modules(first.pid)
            check('desktop keeps the shell libraries out', not loaded & SHELL_LIBRARIES, sorted(loaded))
            status = api.json('/api/v1/session/setup')
            check('desktop first sign-in needs no setup code', status.get('setup_code_required') is False, status)
            second = subprocess.run([str(program)], env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            check('desktop second start shows the running one', second.returncode == 0 and 'already running' in second.stdout,
                  (second.returncode, second.stdout.strip()[-200:]))
        finally:
            try:
                os.kill(first.pid, signal.CTRL_BREAK_EVENT)
                code = first.wait(timeout=15)
                check('desktop orderly stop on Ctrl+Break', code == 0, code)
            except (OSError, subprocess.TimeoutExpired) as error:
                check('desktop orderly stop on Ctrl+Break', False, repr(error))
            stop(first)
        banner = first.stdout.read()
        check('desktop start banner', 'is starting' in banner and 'Settings and data' in banner, banner.strip()[:300])
        installed = (base / 'ui' / 'zeesm-ui.json').stat().st_mtime_ns
        again = launch()
        try:
            wait_file(base / 'zeesm.ready', again, 60)
            check('desktop restart keeps the unpacked UI', (base / 'ui' / 'zeesm-ui.json').stat().st_mtime_ns == installed)
        finally:
            os.kill(again.pid, signal.CTRL_BREAK_EVENT)
            again.wait(timeout=15)
            stop(again)
        # The configured port is taken: the window stays open with the reason until Enter.
        listen = '127.0.0.1:8091' if default else '127.0.0.1:18791'
        import socket
        with socket.socket() as blocker:
            blocker.bind(('127.0.0.1', int(listen.rsplit(':', 1)[1])))
            blocker.listen()
            failed = subprocess.run([str(program)], env=env, input='\n', capture_output=True, text=True, timeout=60)
        check('desktop failure stays on screen until Enter', failed.returncode != 0 and 'Press Enter' in failed.stderr,
              (failed.returncode, failed.stderr.strip()[-300:]))


def version_of(program):
    """`zeesm <version> ...`, as the program says it."""
    return subprocess.run([str(program), '--version'], capture_output=True, text=True, check=True).stdout.split()[1]


def update_itself(program, newer):
    """The double-click program updates itself, runs the new version at its next start and goes back."""
    old, new, port = version_of(program), version_of(newer), 18443
    with tempfile.TemporaryDirectory() as home:
        base = Path(home) / 'zeesm'
        base.mkdir()
        (base / 'zeesm.toml').write_text(f"schema_version=1\ndata_dir='{base / 'data'}'\n[api]\nlisten='127.0.0.1:18792'\n"
                                         f"[ui]\nenabled=true\nassets_dir='{base / 'ui'}'\n")
        update_smoke.certificate(Path(home))
        env = {**os.environ, 'LOCALAPPDATA': home, 'ZEESM_OPEN_BROWSER': '0', 'ZEESM_UPDATES': f'https://127.0.0.1:{port}',
               'ZEESM_EXTRA_ROOTS': str(Path(home) / 'updates.pem')}
        password = 'windows-smoke-' + secrets.token_hex(8)

        def begin():
            (base / 'zeesm.ready').unlink(missing_ok=True)
            process = subprocess.Popen([str(program)], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                       stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NEW_PROCESS_GROUP)
            return process, Api(wait_file(base / 'zeesm.ready', process, 60))

        def sign_in(api, path):
            api.headers.pop('Cookie', None)
            headers, body = api.call(path, {'password': password})
            api.headers.update({'Cookie': headers['Set-Cookie'].split(';', 1)[0], 'X-CSRF-Token': json.loads(body)['csrf_token']})

        def end(process, name):
            os.kill(process.pid, signal.CTRL_BREAK_EVENT)
            code = process.wait(timeout=30)
            check(name, code == 0, code)

        def installed(api):
            return api.json('/api/v1/update')['installed']['version']

        process, api = begin()
        try:
            sign_in(api, '/api/v1/session/setup')
            check('update: the installed version', installed(api) == old, old)

            def call(path, body):
                try:
                    return api.json(path, body)
                except urllib.error.HTTPError as error:
                    if error.code != 401:
                        raise
                    sign_in(api, '/api/v1/session/password')  # Sessions end with the version that kept them.
                    return api.json(path, body)
            with update_smoke.channel(Path(home), port, newer, 'x86_64-windows', new):
                done = update_smoke.install(call, new)
            check('update: the new version runs', installed(api) == new and process.poll() is None, done['steps'])
            check('update: its web UI is served', '<html' in api.call('/')[1].decode(errors='replace').lower())
            end(process, 'update: orderly stop of the new version')
            process, api = begin()
            sign_in(api, '/api/v1/session/password')
            check('update: the next start runs the new version', installed(api) == new)
            # Ending the started program alone, as Task Manager does, ends the version it started.
            process.kill()
            process.wait(timeout=10)
            deadline = time.monotonic() + 15
            while not port_free(18792) and time.monotonic() < deadline:
                time.sleep(0.1)
            check('update: the version ends with the program that started it', port_free(18792))
            back = subprocess.run([str(program), 'release', 'rollback', '--config', str(base / 'zeesm.toml')], env=env, capture_output=True, text=True, timeout=60)
            check('update: going back', back.returncode == 0, (back.stdout + back.stderr).strip()[-300:])
            process, api = begin()
            sign_in(api, '/api/v1/session/password')
            check('update: the earlier version runs again', installed(api) == old)
            end(process, 'update: orderly stop of the earlier version')
        finally:
            stop(process)


def main():
    if ARGS.desktop:
        desktop(ARGS.desktop.resolve())
        if ARGS.update_to:
            update_itself(ARGS.desktop.resolve(), ARGS.update_to.resolve())
        failed = results.count(False)
        print(json.dumps({'checks': len(results), 'failed': failed}))
        sys.exit(1 if failed else 0)
    version = subprocess.run([str(ZEESM), '--version'], capture_output=True, text=True)
    check('version', version.returncode == 0 and version.stdout.startswith('zeesm'), version.stdout.strip())
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        token = secrets.token_hex(32)
        (root / 'token').write_text(token)
        for transport, accepted in [('serial:COM3', True), ('serial:com12', True), (r'serial:\\.\COM4', True),
                                    (r'serial:\\.\CNCA0', True), ('serial:CNCA0', False), ('serial:/dev/ttyUSB0', False),
                                    ('serial:COM', False)]:
            ok, output = validate(root, transport)
            check(f'validate {transport}', ok == accepted, output)

        # Coordinator emulator over TCP: discovery and a switch command.
        emulator, address = radio(ARGS.emulator, [EMULATOR, '--listen', '127.0.0.1:0', '--network-id', NETWORK], root / 'emulator.ready')
        path = config(root, f"[[networks]]\nid='{NETWORK}'\nname='Smoke'\nbackend='emulator'\ntransport='tcp:{address}'\nmode='attach'\n")
        daemon, api_address = start([ZEESM, 'serve', '--config', path], root / 'daemon.ready')
        try:
            api = Api(api_address, token)
            items = resources(api, 2)
            switch = next(r for r in items if r['profile_id'] == 'standard.on_off')
            operation = api.operate(switch['components'][0]['id'], 'switch.set', {'on': True})
            check('emulator switch.set', operation['status'] == 'succeeded', operation['status'])
        finally:
            stop(daemon)
            stop(emulator)

        # EZSP over TCP, the protocol of network-attached Ember radios.
        shutil.rmtree(root / 'data')
        ezsp, address = radio(ARGS.ezsp, [EZSP, '--fragment', '--listen', '127.0.0.1:0'], root / 'ezsp.ready')
        path = config(root, f"[[networks]]\nid='{NETWORK}'\nname='EZSP'\nbackend='ember'\ntransport='tcp:{address}'\nmode='attach'\n")
        daemon, api_address = start([ZEESM, 'serve', '--config', path], root / 'daemon.ready')
        try:
            api = Api(api_address, token)
            relay = resources(api, 1)[0]
            check('ezsp interview', relay['model'] == 'EZSP two-channel relay', relay['model'])
            output = next(c['id'] for c in relay['components'] if c['key'] == 'ep2.output')
            operation = api.operate(output, 'switch.set', {'on': True})
            check('ezsp switch.set', operation['status'] == 'succeeded', operation['status'])
        finally:
            stop(daemon)
            stop(ezsp)

        # Web UI without a token file: first start from this PC, then the runtime summary.
        shutil.rmtree(root / 'data')
        path = config(root, f"[ui]\nenabled=true\nassets_dir='{UI}'\n", token=False)
        log = open(root / 'daemon.log', 'wb')
        daemon, api_address = start([ZEESM, 'serve', '--config', path], root / 'daemon.ready', stderr=log,
                                    creationflags=subprocess.CREATE_NEW_PROCESS_GROUP)
        try:
            api = Api(api_address)
            page = api.call('/')[1].decode(errors='replace')
            check('web UI served', '<html' in page.lower(), len(page))
            status = api.json('/api/v1/session/setup')
            check('first start needs no setup code locally', status.get('setup_code_required') is False, status)
            headers, body = api.call('/api/v1/session/setup', {'password': 'windows-smoke-' + secrets.token_hex(8)})
            cookie = headers['Set-Cookie'].split(';', 1)[0]
            api.headers.update({'Cookie': cookie, 'X-CSRF-Token': json.loads(body)['csrf_token']})
            runtime = api.json('/api/v1/runtime')
            process, storage, build = runtime['process'], runtime['storage'], runtime['app']['build']
            check('runtime build', build['target'] == 'x86_64-windows', build)
            check('runtime memory', (process.get('rss_bytes') or 0) > 1 << 20 and (process.get('rss_peak_bytes') or 0) >= process['rss_bytes'], process)
            # Windows 10/11 22H2 with the September 2023 update and later report the private working set.
            check('runtime private memory', 0 < (process.get('private_resident_bytes') or 0) < process['rss_bytes'], process)
            # The counting allocator, with SQLite routed through it, reports the gateway's data.
            check('runtime data memory', 0 < (process.get('data_bytes') or 0) <= (process.get('data_peak_bytes') or 0)
                  and (runtime.get('memory') or {}).get('parts', {}).get('database', 0) > 0, process)
            check('runtime cpu', process.get('cpu_seconds') is not None, process.get('cpu_seconds'))
            check('runtime free disk', (storage.get('free_bytes') or 0) > 0, storage.get('free_bytes'))
        finally:
            try:
                os.kill(daemon.pid, signal.CTRL_BREAK_EVENT)
                code = daemon.wait(timeout=15)
                check('orderly stop on Ctrl+Break', code == 0, code)
            except (OSError, subprocess.TimeoutExpired) as error:
                check('orderly stop on Ctrl+Break', False, repr(error))
            stop(daemon)
            log.close()
    failed = results.count(False)
    print(json.dumps({'checks': len(results), 'failed': failed}))
    sys.exit(1 if failed else 0)


if __name__ == '__main__':
    main()
