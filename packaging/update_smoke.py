#!/usr/bin/env python3
"""An installed zeesm updates itself to a newer build: the part the release checks share.

  update_smoke.py certificate DIR
      Make DIR/updates.pem and DIR/updates.key, the certificate of the local update address.
  update_smoke.py run --certificate DIR --port N --file FILE --platform P --version V
                      --api HOST:PORT --token-file FILE
      Offer FILE on the stable channel at https://127.0.0.1:N, install it through the API and
      wait until the gateway answers as version V and serves its web UI.

The gateway is started with ZEESM_UPDATES=https://127.0.0.1:N and ZEESM_EXTRA_ROOTS=DIR/updates.pem.
"""
import argparse, contextlib, hashlib, http.server, json, shutil, ssl, subprocess, threading, time, urllib.error, urllib.request
from pathlib import Path

BUILD = '0' * 12


def certificate(directory):
    openssl = shutil.which('openssl')
    if not openssl:
        raise SystemExit('openssl is needed to make the certificate of the local update address')
    subprocess.run([openssl, 'req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes', '-days', '1',
                    '-subj', '/CN=updates.test', '-addext', 'subjectAltName=IP:127.0.0.1',
                    '-addext', 'basicConstraints=critical,CA:FALSE',
                    '-keyout', str(directory / 'updates.key'), '-out', str(directory / 'updates.pem')],
                   check=True, capture_output=True)


@contextlib.contextmanager
def channel(directory, port, file, platform, version):
    """Serve `file` as the release the stable channel offers."""
    path, now = f'/files/{file.name}', int(time.time())
    document = json.dumps({
        'kind': 'channel', 'channel': 'stable', 'version': version, 'build': BUILD, 'made': now, 'released': now, 'issued': now,
        'notes': f'https://127.0.0.1:{port}/notes',
        'files': [{'platform': platform, 'url': f'https://127.0.0.1:{port}{path}', 'size': file.stat().st_size,
                   'sha512': hashlib.sha512(file.read_bytes()).hexdigest()}]}).encode()

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            size = {'/stable.json': len(document), path: file.stat().st_size}.get(self.path)
            self.send_response(200 if size is not None else 404)
            self.send_header('Content-Length', str(size or 0))
            self.end_headers()
            if self.path == '/stable.json':
                self.wfile.write(document)
            elif size is not None:
                with file.open('rb') as source:
                    shutil.copyfileobj(source, self.wfile)

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(('127.0.0.1', port), Handler)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(directory / 'updates.pem', directory / 'updates.key')
    server.socket = context.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield
    finally:
        server.shutdown()
        server.server_close()


def install(call, version, seconds=180):
    """Look, install and follow it over the restart. `call(path, body)` is the API; returns the
    gateway's last answer."""
    offered = call('/api/v1/update/check', {})
    if (offered['available'] or {}).get('version') != version or not offered['installs_itself']:
        raise SystemExit(f'version {version} is not offered for installation: {offered}')
    call('/api/v1/update/install', {'version': version, 'build': offered['available']['build']})
    deadline, steps = time.monotonic() + seconds, []
    while time.monotonic() < deadline:
        try:
            view = call('/api/v1/update', None)
        except (OSError, ValueError):  # It restarts.
            time.sleep(0.1)
            continue
        if view['install'] is None:
            if view['installed']['version'] != version or (view['last'] or {}).get('outcome') != 'installed':
                raise SystemExit(f'the update ended otherwise: {view}')
            return {'steps': steps, 'view': view}
        if view['install']['state'] not in steps:
            steps.append(view['install']['state'])
        time.sleep(0.05)
    raise SystemExit(f'the gateway did not answer as {version} within {seconds} s (steps {steps})')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = p.add_subparsers(dest='command', required=True)
    commands.add_parser('certificate').add_argument('directory', type=Path)
    run = commands.add_parser('run')
    run.add_argument('--certificate', type=Path, required=True)
    run.add_argument('--port', type=int, required=True)
    run.add_argument('--file', type=Path, required=True)
    run.add_argument('--platform', required=True)
    run.add_argument('--version', required=True)
    run.add_argument('--api', required=True)
    run.add_argument('--token-file', type=Path, required=True)
    a = p.parse_args()
    if a.command == 'certificate':
        certificate(a.directory)
        return
    headers = {'Authorization': 'Bearer ' + a.token_file.read_text().strip(), 'Content-Type': 'application/json'}

    def call(path, body):
        request = urllib.request.Request(f'http://{a.api}{path}', data=None if body is None else json.dumps(body).encode(), headers=headers)
        with urllib.request.urlopen(request, timeout=60) as response:
            return json.load(response)

    with channel(a.certificate, a.port, a.file, a.platform, a.version):
        done = install(call, a.version)
    with urllib.request.urlopen(f'http://{a.api}/', timeout=10) as page:
        if b'<html' not in page.read().lower():
            raise SystemExit('the new version serves no web UI')
    print(json.dumps(done))


if __name__ == '__main__':
    main()
