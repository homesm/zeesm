"""Wait up to 90 s for the bulb to be heard, then switch it on for ~2 s and off again: bulb_check.py MODEL SWITCH_COMPONENT"""
import sys
import time
import hw_ops as h
B, SW = sys.argv[1], sys.argv[2]
t0 = time.monotonic(); end = t0 + 90
while time.monotonic() < end and h.devices().get(B) != 'online':
    time.sleep(2)
h.show('heard after s', round(time.monotonic() - t0, 1)); h.show('devices', h.devices())
def sw(on):
    c = h.api('GET', f'/api/v1/resources/{SW}')
    return h.post('switch.set', {'on': on}, {'kind': 'component', 'id': SW}, c.get('revision'), 30)
if h.devices().get(B) == 'online':
    t = time.monotonic(); h.show('on', sw(True)); time.sleep(2)
    off = sw(False); h.show('off', off)
    for _ in range(5):
        if off.get('status') == 'succeeded':
            break
        time.sleep(2); off = sw(False); h.show('off retry', off)
    h.show('on for s', round(time.monotonic() - t, 1))
