"""A USB serial radio for browser tests: a pseudo-terminal linked as a /dev/ttyUSB port, as the
gateway's search lists them, with a /dev/serial/by-id name for it and a radio emulator listening
on TCP behind it. Bytes pass only while the terminal is set to the
radio's speed and flow control, as a real radio's UART answers only at its own; at other settings
what the host sends is lost, as at a wrong speed. Prints `ready` once the paths exist and the
emulator is connected, and removes the paths when stdin closes.

Usage: python3 serial-radio.py <tty path> <by-id path> <emulator port> <baud> <none|software|hardware>
"""
import errno
import fcntl
import os
import pty
import select
import socket
import struct
import sys
import termios
import time

tty, by_id, port, baud, flow = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), sys.argv[5]
if flow not in ('none', 'software', 'hardware'):
    sys.exit(f'unsupported flow control {flow}')
# The host sets any speed through termios2 (the serial library does), which the classic
# termios interface reports only as "other"; TCGETS2 (x86-64) gives the speed in baud.
TCGETS2 = 0x802C542A

# The emulator may still be starting: try for five seconds.
until = time.monotonic() + 5
while True:
    try:
        emulator = socket.create_connection(('127.0.0.1', port), timeout=1)
        break
    except OSError:
        if time.monotonic() >= until:
            raise
        time.sleep(0.1)
emulator.settimeout(None)

master, slave = pty.openpty()
os.symlink(os.ttyname(slave), tty)
os.symlink(os.path.join('../..', os.path.basename(tty)), by_id)
# Nothing here holds the port open, as a radio's UART holds nobody's: the gateway does not open
# a port another program holds. The terminal's settings are read through its master.
os.close(slave)


def matches():
    raw = fcntl.ioctl(master, TCGETS2, bytes(44))
    iflag, _, cflag, _ = struct.unpack_from('4I', raw)
    (ospeed,) = struct.unpack_from('I', raw, 40)
    settings = (bool(cflag & termios.CRTSCTS), bool(iflag & termios.IXON))
    return ospeed == baud and settings == (flow == 'hardware', flow == 'software')


print('ready', flush=True)
try:
    # While no program has the port open, the master reports a hang-up: it is looked at again
    # every 50 ms until the gateway opens the port.
    hung_up = False
    while True:
        watched = [emulator, sys.stdin] if hung_up else [master, emulator, sys.stdin]
        readable, _, _ = select.select(watched, [], [], 0.05 if hung_up else None)
        hung_up = False
        if sys.stdin in readable and not sys.stdin.buffer.read1(1):
            break
        if master in readable:
            try:
                data = os.read(master, 4096)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                hung_up = True
                continue
            if matches():
                emulator.sendall(data)
        if emulator in readable:
            data = emulator.recv(4096)
            if not data:
                sys.exit('the emulator closed the connection')
            if matches():
                try:
                    os.write(master, data)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
finally:
    os.unlink(by_id)
    os.unlink(tty)
