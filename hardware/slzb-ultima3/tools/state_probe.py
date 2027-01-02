"""Inside zhs-hw: the host-stack state's security bookkeeping without any key value.

    python3 state_probe.py [NETWORK]

NETWORK is the network's id (default: the one zhs_api.py creates).

Prints each device's address, child flag and whether it holds its own link key, and whether that
key differs from the one seen at the previous probe (compared through SHA-256 digests kept in a
root-only file, never printed), the last NWK and APS frame counters accepted from each device,
the coordinator's reserved NWK counter and its next APS header counter.
"""
import hashlib
import json
import os
import sys

NETWORK = sys.argv[1] if len(sys.argv) > 1 else '00000000-0000-4000-8000-000000000001'
STATE = f'/data/zhs/{NETWORK}.json'
SEEN = '/tmp/zhs-key-digests.json'
state = json.load(open(STATE))
seen = json.load(open(SEEN)) if os.path.exists(SEEN) else {}
digests = {}
for device in state['devices']:
    key = device.get('link_key')
    digest = hashlib.sha256(key.encode()).hexdigest() if key else None
    digests[device['ieee']] = digest
    changed = None if device['ieee'] not in seen else seen[device['ieee']] != digest
    print(json.dumps({'ieee': device['ieee'], 'short': f"0x{device['short']:04x}", 'child': device.get('child'),
                      'own_link_key': key is not None, 'negotiated': device.get('negotiated', False),
                      'key_changed_since_last_probe': changed}))
fd = os.open(SEEN, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, 'w') as out:
    json.dump(digests, out)
print(json.dumps({'nwk_incoming': state.get('incoming'), 'aps_incoming': state.get('aps_incoming'),
                  'counter_reserved': state['counter_reserved'], 'aps_next': state['aps_next'],
                  'held': len(state.get('unaddressed') or [])}))
