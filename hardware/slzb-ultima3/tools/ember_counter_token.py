"""One-off: read and raise EmberZNet's stored outgoing-counter tokens over ASH/EZSP on TCP.

The tokens count 4096-frame blocks (EmberZNet 8.0.2): after a reset the NCP resumes its NWK
counter (token 0x1E563) and APS counter (token 0x1E123) at block * 4096. Only run against the
test radio while no zeesm network uses the port.

usage: ember_counter_token.py HOST PORT [BLOCK]   (without BLOCK it only reads)
"""
import socket
import struct
import sys
import time

NONCE, APS = 0x1E563, 0x1E123
FLAG, ESC, CANCEL = 0x7E, 0x7D, 0x1A
RESERVED = {0x7E, 0x7D, 0x11, 0x13, 0x18, 0x1A}


def crc16(data):
    crc = 0xFFFF
    for b in data:
        crc ^= b << 8
        for _ in range(8):
            crc = ((crc << 1) ^ 0x1021) if crc & 0x8000 else crc << 1
            crc &= 0xFFFF
    return crc


def randomize(data):
    out, rand = bytearray(), 0x42
    for b in data:
        out.append(b ^ rand)
        rand = (rand >> 1) ^ 0xB8 if rand & 1 else rand >> 1
    return bytes(out)


def stuff(frame):
    out = bytearray()
    for b in frame:
        if b in RESERVED:
            out += bytes([ESC, b ^ 0x20])
        else:
            out.append(b)
    return bytes(out) + bytes([FLAG])


class Ash:
    def __init__(self, host, port):
        self.sock = socket.create_connection((host, port), timeout=5)
        self.buf = bytearray()
        self.tx = 0  # our next frame number
        self.rx = 0  # next NCP frame number we expect
        self.seq = 0

    def send_raw(self, control, data=b''):
        body = bytes([control]) + data
        self.sock.sendall(stuff(body + struct.pack('>H', crc16(body))))

    def frame(self, deadline):
        while time.monotonic() < deadline:
            if FLAG in self.buf:
                i = self.buf.index(FLAG)
                raw, self.buf = bytes(self.buf[:i]), self.buf[i + 1:]
                if CANCEL in raw:
                    raw = raw[raw.rindex(CANCEL) + 1:]
                raw = bytes(b for b in raw if b not in (0x11, 0x13))
                out, esc = bytearray(), False
                for b in raw:
                    if b == ESC:
                        esc = True
                    elif esc:
                        out.append(b ^ 0x20)
                        esc = False
                    else:
                        out.append(b)
                if len(out) < 3 or crc16(out[:-2]) != struct.unpack('>H', out[-2:])[0]:
                    continue
                return out[0], bytes(out[1:-2])
            try:
                chunk = self.sock.recv(256)
            except socket.timeout:
                continue
            if not chunk:
                raise ConnectionError('adapter closed the connection')
            self.buf += chunk
        raise TimeoutError('no ASH frame')

    def reset(self):
        self.sock.sendall(bytes([CANCEL]))
        self.send_raw(0xC0)
        deadline = time.monotonic() + 10
        while True:
            control, data = self.frame(deadline)
            if control == 0xC1:
                self.tx = self.rx = 0
                return data

    def ezsp(self, frame_id, params=b'', legacy=False):
        seq = self.seq
        self.seq = (self.seq + 1) & 0xFF
        if legacy:
            payload = bytes([seq, 0x00, frame_id]) + params
        else:
            payload = bytes([seq, 0x00, 0x01]) + struct.pack('<H', frame_id) + params
        control = (self.tx << 4) | self.rx
        self.tx = (self.tx + 1) & 7
        self.send_raw(control, randomize(payload))
        deadline = time.monotonic() + 10
        while True:
            control, data = self.frame(deadline)
            if control & 0x80:
                continue  # ACK, NAK or other control frames
            self.rx = ((control >> 4) + 1) & 7
            self.send_raw(0x80 | self.rx)
            reply = randomize(data)
            if reply[0] != seq or not reply[1] & 0x80:
                continue  # another sequence
            if not legacy and struct.unpack('<H', reply[3:5])[0] != frame_id:
                continue  # a callback
            return reply[3:] if legacy else reply[5:]


def token(ash, key):
    reply = ash.ezsp(0x0102, struct.pack('<II', key, 0))
    status, length = struct.unpack('<II', reply[:8])
    if status != 0 or length != 4:
        raise RuntimeError(f'getTokenData {key:#x}: status {status:#x}, length {length}')
    return struct.unpack('<I', reply[8:12])[0]


def main():
    host, port = sys.argv[1], int(sys.argv[2])
    block = int(sys.argv[3]) if len(sys.argv) > 3 else None
    ash = Ash(host, port)
    print('RSTACK', ash.reset().hex(' '))
    version = ash.ezsp(0x0000, bytes([19]), legacy=True)
    print('version', version.hex(' '))
    again = ash.ezsp(0x0000, bytes([version[0]]))
    if again[:4] != version[:4]:
        raise RuntimeError(f'version negotiation changed: {again.hex(" ")}')
    before = {name: token(ash, key) for name, key in (('nwk', NONCE), ('aps', APS))}
    print('stored blocks', before, {k: v * 4096 for k, v in before.items()})
    if block is None:
        return
    if any(v >= block for v in before.values()):
        raise RuntimeError('a stored block is already at or above the requested one; nothing written')
    for name, key in (('nwk', NONCE), ('aps', APS)):
        reply = ash.ezsp(0x0103, struct.pack('<III', key, 0, 4) + struct.pack('<I', block))
        status = struct.unpack('<I', reply[:4])[0]
        if status != 0:
            raise RuntimeError(f'setTokenData {name}: status {status:#x}')
    after = {name: token(ash, key) for name, key in (('nwk', NONCE), ('aps', APS))}
    print('written blocks', after)
    if any(v != block for v in after.values()):
        raise RuntimeError('readback differs from the written block')
    print('RSTACK after write', ash.reset().hex(' '))


if __name__ == '__main__':
    main()
