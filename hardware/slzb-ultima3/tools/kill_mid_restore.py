"""Inside zhs-hw: end the daemon with SIGKILL during a restore, after its radio write began.

    docker cp hardware/slzb-ultima3/tools/kill_mid_restore.py zhs-hw:/tmp/
    MSYS_NO_PATHCONV=1 docker exec zhs-hw python3 /tmp/kill_mid_restore.py SECONDS RESETS DELAY

Start it, then the restore (network.start on an erased radio). On EmberZNet 8.0.2 over the
Ultima's TCP bridge, RESETS 1 and DELAY 1 ended the attempt during its readback; RESETS 2 came
after the commit.

Polls the restore record (coordinator_restores.metadata attempts.running_since) every 100 ms.
Once an attempt has authorized its first radio write, it waits for RESETS further "NCP reset"
log lines, then DELAY seconds, and kills the daemon. Prints each step on a monotonic clock and
the record as the killed daemon left it. Exits 1 when SECONDS pass without a kill.
"""
import json
import sqlite3
import subprocess
import sys
import time

DB, LOG = '/data/zeesm.sqlite', '/tmp/zhs.log'
seconds, resets, delay = float(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3])
began = time.monotonic()


def show(text):
    print(f'{time.monotonic() - began:6.2f}s {text}', flush=True)


def attempts():
    with sqlite3.connect(f'file:{DB}?mode=ro', uri=True, timeout=2) as db:
        row = db.execute('SELECT metadata FROM coordinator_restores').fetchone()
    return json.loads(row[0]).get('attempts') if row else None


def reset_lines():
    with open(LOG, encoding='utf-8', errors='replace') as log:
        return sum('NCP reset' in line for line in log)


start_count = None
while time.monotonic() - began < seconds:
    if start_count is None:
        current = attempts()
        if current and current.get('running_since'):
            start_count = reset_lines()
            show(f'first radio write authorized: running_since {current["running_since"]}; resets so far {start_count}')
    elif reset_lines() >= start_count + resets:
        show(f'{resets} NCP reset(s) after the first write; killing in {delay} s')
        time.sleep(delay)
        subprocess.run(['pkill', '-KILL', '-x', 'zeesm'], check=True)
        show('daemon killed')
        deadline = time.monotonic() + 10
        while subprocess.run(['pgrep', '-x', 'zeesm'], capture_output=True).returncode == 0:
            if time.monotonic() > deadline:
                sys.exit('the daemon is still running 10 s after SIGKILL')
            time.sleep(0.1)
        show(f'record left by the killed daemon: {json.dumps(attempts())}')
        sys.exit(0)
    time.sleep(0.1)
sys.exit(f'no kill within {seconds} s (attempt seen: {start_count is not None})')
