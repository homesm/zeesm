"""ASH reset timing over the Ultima's TCP bridge (as far as TCP shows it).

    ULTIMA_HOST=<address> python ash_probe.py [trials]

While no network uses chip 0's port, it connects, sends CANCEL + RST, and times each RSTACK on a
monotonic clock, together with the TCP connect time (the bridge's round trip). A UART
tap would see the NCP's own timing; this sees it plus the bridge. Prints every trial and a summary.
"""
import socket
import statistics
import sys
import time

import ultima

HOST, PORT = ultima.host(), 6638
RST = bytes([0x1A, 0xC0, 0x38, 0xBC, 0x7E])
trials = int(sys.argv[1]) if len(sys.argv) > 1 else 5
connects, resets = [], []
for trial in range(1, trials + 1):
    started = time.monotonic()
    with socket.create_connection((HOST, PORT), timeout=10) as link:
        connected = time.monotonic()
        link.settimeout(10)
        link.sendall(RST)
        sent = time.monotonic()
        buffer = b''
        frame = None
        while frame is None:
            chunk = link.recv(256)
            if not chunk:
                sys.exit(f'trial {trial}: the bridge closed the connection')
            buffer += chunk
            for part in buffer.split(b'\x7e')[:-1]:
                # The NCP may send line noise before its CANCEL byte; a frame follows the last
                # CANCEL or SUBSTITUTE byte.
                body = part.replace(b'\x18', b'\x1a').rsplit(b'\x1a', 1)[-1].lstrip(b'\xff')
                if body[:1] == b'\xc1':
                    frame = body
                    break
        answered = time.monotonic()
    connects.append(connected - started)
    resets.append(answered - sent)
    version, code = (frame[1], frame[2]) if len(frame) >= 3 else (None, None)
    print(f'trial {trial}: connect {1000 * (connected - started):.0f} ms, RST to RSTACK '
          f'{1000 * (answered - sent):.0f} ms, version {version}, reset code {code:#04x}' if code is not None
          else f'trial {trial}: short RSTACK {frame.hex()}', flush=True)
    time.sleep(1)
print(f'connect median {1000 * statistics.median(connects):.0f} ms; RST to RSTACK median '
      f'{1000 * statistics.median(resets):.0f} ms, min {1000 * min(resets):.0f}, max {1000 * max(resets):.0f}')
