"""Read zeesm's open-format exports with zigpy's own Open Coordinator Backup model.

Runs inside a throwaway container where zigpy was installed from the pinned, unmodified
checkout (GPL-3.0; this script only calls its public API and copies none of its code). For each
`<family>.json` in the directory given as the only argument it prints one JSON line: whether
`NetworkBackup.from_dict` took the file, whether ZHA's restore would accept it
(`NetworkBackup.is_complete()`, which `BackupManager.restore_backup` requires), and whether every
value zigpy read equals the value in the file. Keys are compared here and never printed; an
exception is reported by its type only, because zigpy's messages may quote the input.
"""
import json
import pathlib
import sys

import zigpy.types as t
from zigpy.backups import NetworkBackup


def address(value):
    """zigpy prints EUI-64 addresses as colon-separated bytes, most significant first."""
    return str(value).replace(':', '').lower()


def check(document):
    backup = NetworkBackup.from_dict(document)
    info, node = backup.network_info, backup.node_info
    devices = document['devices']
    with_address = {d['ieee_address']: int(d['nwk_address'], 16)
                    for d in devices if d.get('nwk_address') is not None}
    children = {d['ieee_address'] for d in devices if d.get('is_child', True)}
    keyed = {d['ieee_address']: d['link_key'] for d in devices if d.get('link_key')}
    read_keys = {address(k.partner_ieee): k for k in info.key_table}
    return {
        'parsed': True,
        'complete': backup.is_complete(),
        'coordinator_ieee': address(node.ieee) == document['coordinator_ieee'],
        'pan_id': int(info.pan_id) == int(document['pan_id'], 16),
        'extended_pan_id': address(info.extended_pan_id) == document['extended_pan_id'],
        'channel': info.channel == document['channel'],
        'channel_mask': info.channel_mask == t.Channels.from_channel_list(document['channel_mask']),
        'security_level': info.security_level == document['security_level'],
        'nwk_update_id': info.nwk_update_id == document['nwk_update_id'],
        'network_key': info.network_key.key.serialize().hex() == document['network_key']['key'],
        'key_sequence': info.network_key.seq == document['network_key']['sequence_number'],
        'frame_counter': info.network_key.tx_counter == document['network_key']['frame_counter'],
        'network_addresses': {address(k): int(v) for k, v in info.nwk_addresses.items()} == with_address,
        'children': {address(c) for c in info.children} == children,
        'link_keys': set(read_keys) == set(keyed) and all(
            read_keys[ieee].key.serialize().hex() == key['key']
            and read_keys[ieee].tx_counter == key['tx_counter']
            and read_keys[ieee].rx_counter == key['rx_counter']
            for ieee, key in keyed.items()),
        'stack_specific': (info.stack_specific or {}) == (document.get('stack_specific') or {}),
        'devices': len(devices),
        'devices_with_link_keys': len(keyed),
    }


def main():
    for path in sorted(pathlib.Path(sys.argv[1]).glob('*.json')):
        document = json.loads(path.read_text())
        try:
            result = check(document)
        except Exception as error:  # reported by type only: messages may quote key material
            result = {'parsed': False, 'error': type(error).__name__}
        print(json.dumps({'file': path.name, 'reader': 'zigpy', 'result': result}))


if __name__ == '__main__':
    main()
