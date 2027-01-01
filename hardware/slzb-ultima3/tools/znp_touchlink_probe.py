"""Touchlink scan on the Ultima's Z-Stack radio over raw MT, printing every frame that comes back.

    ULTIMA_HOST=<address> python znp_touchlink_probe.py CHANNEL TRIES

Only while no zeesm network uses chip 1's port. Registers endpoint 12 with the Touchlink
profile, makes it the Inter-PAN endpoint, tunes to CHANNEL, sends TRIES scan requests built as
zeesm's src/touchlink.rs builds them (AF_DATA_REQUEST_EXT to PAN 0xFFFF, endpoint 0xFE) and
prints each MT frame received within 1 s of each request, then restores the network channel.
"""
import socket
import struct
import sys
import time

import ultima

HOST, PORT = ultima.host(), 7638
channel, tries = int(sys.argv[1]), int(sys.argv[2])
link = socket.create_connection((HOST, PORT), timeout=5)
buffer = b''


def send(cmd0, cmd1, data=b''):
    body = bytes([len(data), cmd0, cmd1]) + data
    fcs = 0
    for b in body:
        fcs ^= b
    link.sendall(b'\xfe' + body + bytes([fcs]))


def frames(seconds):
    global buffer
    deadline = time.monotonic() + seconds
    out = []
    while time.monotonic() < deadline:
        link.settimeout(max(0.01, deadline - time.monotonic()))
        try:
            chunk = link.recv(512)
        except (TimeoutError, socket.timeout):
            break
        buffer += chunk
        while True:
            start = buffer.find(b'\xfe')
            if start < 0 or len(buffer) < start + 5:
                break
            length = buffer[start + 1]
            if len(buffer) < start + 5 + length:
                break
            cmd0, cmd1 = buffer[start + 2], buffer[start + 3]
            data = buffer[start + 4:start + 4 + length]
            out.append((cmd0, cmd1, data))
            buffer = buffer[start + 5 + length:]
    return out


def request(name, cmd0, cmd1, data=b''):
    send(cmd0, cmd1, data)
    for c0, c1, d in frames(1.5):
        print(f'  {name}: {c0:02x} {c1:02x} {d.hex()}', flush=True)


request('SYS_PING', 0x21, 0x01)
request('AF_REGISTER ep12', 0x24, 0x00, bytes([12]) + struct.pack('<H', 0xC05E) + bytes([0x05, 0x00, 0, 0, 0, 0]))
request('INTER_PAN_CTL register ep12', 0x24, 0x10, bytes([2, 12]))
request(f'INTER_PAN_CTL channel {channel}', 0x24, 0x10, bytes([1, channel]))
for attempt in range(1, tries + 1):
    transaction = 0x12340000 + attempt
    zcl = bytes([0x11, attempt, 0x00]) + struct.pack('<I', transaction) + bytes([0x04, 0x12])
    data = bytes([2]) + struct.pack('<Q', 0xFFFF) + bytes([0xFE]) + struct.pack('<H', 0xFFFF) + bytes([12])
    data += struct.pack('<H', 0x1000) + bytes([attempt, 0, 30]) + struct.pack('<H', len(zcl)) + zcl
    print(f'scan {attempt} (transaction {transaction:#x}):', flush=True)
    send(0x24, 0x02, data)
    got = frames(1.0)
    for c0, c1, d in got:
        print(f'  {c0:02x} {c1:02x} {d.hex()}', flush=True)
    if not got:
        print('  nothing', flush=True)
request('INTER_PAN_CTL restore', 0x24, 0x10, bytes([0]))
link.close()
