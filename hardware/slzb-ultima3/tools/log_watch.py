"""Poll the zhs-hw daemon log and report joins and unanswered frames of one child: log_watch.py SHORT_HEX MINUTES

Every 5 s it reads the log lines added since the last read. It prints each device join, rejoin,
leave and failed interview, and each frame from the child at SHORT_HEX (for example 604b) that
gets no coordinator transmission to it within 3 s; every 5 minutes it prints how many of the
child's frames were seen and answered. Ends after MINUTES.

Only a transmission addressed to the child itself (a direct child of the coordinator) counts as
an answer: the log shows MAC headers only, so a reply routed through the child's parent router is
reported as unanswered, and the log then shows it as a transmission to that router.
"""
import re
import subprocess
import sys
import time

short, minutes = sys.argv[1].lower(), float(sys.argv[2])
source = str(int(short, 16))
to_child = re.compile(r'radio transmission transmission=\d+ bytes=\d+ header=6[0-9a-f]{9}' + short[2:] + short[:2] + '0000')
event = re.compile(r'(joined|rejoined|left) the host-stack|interview failed')
began = time.monotonic()
ANSI = re.compile(r'\x1b\[[0-9;]*m')


def lines_from(start):
    run = subprocess.run(['docker', 'exec', 'zhs-hw', 'sh', '-c', f'tail -n +{start} /tmp/zhs.log'],
                         capture_output=True, text=True, encoding='utf-8', errors='replace', timeout=60,
                         env={'MSYS_NO_PATHCONV': '1', 'PATH': __import__('os').environ['PATH']})
    return [ANSI.sub('', l) for l in run.stdout.splitlines()]


def clock(line):
    return line[11:23]


count = int(subprocess.run(['docker', 'exec', 'zhs-hw', 'sh', '-c', 'wc -l < /tmp/zhs.log'],
                           capture_output=True, text=True, timeout=60).stdout.strip())
position = count + 1
pending = []  # (seconds of day, line) of child frames awaiting an answer
seen = answered = 0
summary_at = time.monotonic() + 300


def seconds(line):
    h, m, s = line[11:23].split(':')
    return int(h) * 3600 + int(m) * 60 + float(s)


print(f'watching from log line {position}', flush=True)
while time.monotonic() - began < minutes * 60:
    new = lines_from(position)
    position += len(new)
    for line in new:
        if f'device frame source={source} ' in line:
            seen += 1
            pending.append((seconds(line), line))
        elif to_child.search(line):
            if pending:
                answered += 1
                pending.clear()
        elif event.search(line):
            print(f'{clock(line)} {line.split("zeesm::backends::")[-1][:170]}', flush=True)
        latest = seconds(line) if len(line) > 23 and line[4] == '-' else None
        if latest is not None:
            for at, frame in [p for p in pending if latest - p[0] > 3]:
                print(f'{clock(frame)} UNANSWERED {frame.split("device frame ")[-1][:120]}', flush=True)
            pending = [p for p in pending if latest - p[0] <= 3]
    if time.monotonic() > summary_at:
        print(f'summary: {seen} frames from 0x{short}, {answered} answered', flush=True)
        summary_at = time.monotonic() + 300
    time.sleep(5)
print(f'ended: {seen} frames from 0x{short}, {answered} answered', flush=True)
