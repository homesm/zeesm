"""Restore zeesm's open-format exports onto zeesm's emulated radios with zigpy's radio libraries.

Runs inside a throwaway container where zigpy and the radio library were installed from the
pinned, unmodified checkouts (GPL-3.0; this script only runs their published tools and public
API and copies none of their code). Arguments: the radio library (`zigpy-znp` or `bellows`), the
directory of exports and the directory holding the emulator binaries.

For each `<family>.json`, a fresh emulator is started on a loopback port:

- `zigpy-znp`: the Z-Stack emulator (`--formation blank --full-host-protocol`); zigpy-znp's
  `network_restore` tool writes the file with its default counter increment, then its
  `network_backup` tool reads the radio back.
- `bellows`: the EmberZNet emulator (`--no-network --full-host-protocol`); zigpy's
  `BackupManager.restore_backup` (the path ZHA's restore takes) writes it through bellows with
  zigpy's default counter increment, and `load_network_info` reads the radio back.

The read-back is compared with the export field by field and one JSON line per file is printed:
the outcome per field, the counter increment the application applied and the elapsed seconds.
Keys are compared here and never printed; an exception is reported by its type and the step it
happened in, because messages may quote the input.
"""
import asyncio
import json
import pathlib
import subprocess
import sys
import tempfile
import time

EMULATORS = {
    'zigpy-znp': ('zeesm-znp-emulator', ['--formation', 'blank', '--full-host-protocol']),
    'bellows': ('zeesm-ezsp-emulator', ['--no-network', '--full-host-protocol']),
}
STEP_SECONDS = 300


def start(binary, arguments, scratch):
    """The emulator on a loopback port it chose, and that port once it is listening."""
    ready = scratch / 'ready'
    process = subprocess.Popen([str(binary), *arguments, '--listen', '127.0.0.1:0',
                                '--ready-file', str(ready)],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    deadline = time.monotonic() + 20
    while not ready.exists():
        if process.poll() is not None:
            raise RuntimeError('emulator exited before listening')
        if time.monotonic() > deadline:
            process.kill()
            raise RuntimeError('emulator did not listen within 20 s')
        time.sleep(0.05)
    return process, ready.read_text().strip()


def run(step, command):
    result = subprocess.run(command, capture_output=True, text=True, timeout=STEP_SECONDS)
    if result.returncode != 0:
        # The last line names the exception type; the rest may quote key material.
        last = (result.stderr.strip().splitlines() or ['no output'])[-1]
        raise RuntimeError(f'{step}: {last.split(":")[0]}')


def compare(export, readback):
    """Whether the radio holds what the export says; keys are compared, never returned."""
    exported = {d['ieee_address']: d for d in export['devices']}
    read = {d['ieee_address']: d for d in readback.get('devices', [])}
    keyed = {ieee: d['link_key'] for ieee, d in exported.items() if d.get('link_key')}
    read_keys = {ieee: d['link_key'] for ieee, d in read.items() if d.get('link_key')}
    counter = readback['network_key']['frame_counter'] - export['network_key']['frame_counter']
    stack = export.get('stack_specific') or {}
    stack_read = readback.get('stack_specific') or {}
    result = {
        'network_key': readback['network_key']['key'] == export['network_key']['key'],
        'key_sequence': readback['network_key']['sequence_number']
        == export['network_key']['sequence_number'],
        'pan_id': int(readback['pan_id'], 16) == int(export['pan_id'], 16),
        'extended_pan_id': readback['extended_pan_id'].lower() == export['extended_pan_id'].lower(),
        'channel': readback['channel'] == export['channel'],
        'channel_mask': sorted(readback['channel_mask']) == sorted(export['channel_mask']),
        'nwk_update_id': readback['nwk_update_id'] == export['nwk_update_id'],
        'security_level': readback['security_level'] == export['security_level'],
        'coordinator_ieee': readback['coordinator_ieee'].lower() == export['coordinator_ieee'].lower(),
        'frame_counter_at_or_above': counter >= 0,
        'frame_counter_increment': counter,
        'devices_exported': len(exported),
        'devices_read': len(read),
        'devices_with_link_keys_exported': len(keyed),
        'link_keys_read': sum(1 for ieee, key in keyed.items()
                              if read_keys.get(ieee, {}).get('key') == key['key']),
        'link_keys': all(read_keys.get(ieee, {}).get('key') == key['key']
                         for ieee, key in keyed.items()),
        'link_key_counters_at_or_above': all(
            read_keys.get(ieee, {}).get('tx_counter', -1) >= key['tx_counter']
            for ieee, key in keyed.items()),
        'network_addresses': all(read.get(ieee, {}).get('nwk_address') == d.get('nwk_address')
                                 for ieee, d in exported.items() if d.get('nwk_address')),
    }
    # The NCP's own key table, where the application's read-back cannot be relied on.
    radio = readback.get('radio_link_keys')
    if radio is not None:
        result['radio_link_keys'] = all(radio.get(ieee, (None,))[0] == key['key']
                                        for ieee, key in keyed.items())
        result['radio_link_key_counters_at_or_above'] = all(
            radio.get(ieee, (None, -1))[1] >= key['tx_counter'] for ieee, key in keyed.items())
    # The trust centre's own key material, where the export names it.
    if 'zstack' in stack:
        result['tclk_seed'] = (stack_read.get('zstack') or {}).get('tclk_seed') \
            == stack['zstack'].get('tclk_seed')
    if 'ezsp' in stack:
        result['hashed_tclk'] = (stack_read.get('ezsp') or {}).get('hashed_tclk') \
            == stack['ezsp'].get('hashed_tclk')
    return result


def restore_znp(file, address, scratch):
    readback = scratch / 'readback.json'
    radio = f'socket://{address}'
    run('restore', [sys.executable, '-I', '-m', 'zigpy_znp.tools.network_restore', '-i', str(file), radio])
    run('read back', [sys.executable, '-I', '-m', 'zigpy_znp.tools.network_backup', '-o', str(readback), radio])
    return json.loads(readback.read_text())


async def radio_link_keys(app):
    """The NCP's key table read entry by entry (EZSP 14 and later), as {ieee: (key, tx counter)}.

    bellows at the pinned commit reads EZSP 14 replies of exportLinkKeyByIndex in the EZSP 13
    field order, so its `load_network_info` skips every key; the table is read here in the
    reply's own order (status, context, key, metadata) through bellows' command layer.
    """
    import bellows.types as t
    ezsp = app._ezsp
    if ezsp.ezsp_version < 14:
        return None
    status, size = await ezsp.getConfigurationValue(configId=t.EzspConfigId.CONFIG_KEY_TABLE_SIZE)
    if t.sl_Status.from_ember_status(status) != t.sl_Status.OK:
        raise RuntimeError('key table size unreadable')
    keys = {}
    for index in range(size):
        status, context, key, data = await ezsp.exportLinkKeyByIndex(index=index)
        if t.sl_Status.from_ember_status(status) == t.sl_Status.OK:
            ieee = str(context.eui64).replace(':', '').lower()
            keys[ieee] = (key.serialize().hex(), int(data.outgoing_frame_counter))
    return keys


async def restore_bellows(file, address):
    from bellows.zigbee.application import ControllerApplication
    from zigpy.backups import NetworkBackup
    app = await ControllerApplication.new(
        {'device': {'path': f'socket://{address}'}}, auto_form=False, start_radio=False)
    await app.connect()
    try:
        step = 'restore'
        await asyncio.wait_for(app.backups.restore_backup(
            NetworkBackup.from_dict(json.loads(file.read_text())), create_new=False), STEP_SECONDS)
        step = 'read back'
        await asyncio.wait_for(app.load_network_info(load_devices=True), STEP_SECONDS)
        readback = NetworkBackup(network_info=app.state.network_info,
                                 node_info=app.state.node_info).as_open_coordinator_json()
        step = 'key table'
        readback['radio_link_keys'] = await asyncio.wait_for(radio_link_keys(app), STEP_SECONDS)
        return readback
    except Exception as error:
        raise RuntimeError(f'{step}: {type(error).__name__}') from None
    finally:
        await app.disconnect()


def main():
    library, exports, emulators = sys.argv[1], pathlib.Path(sys.argv[2]), pathlib.Path(sys.argv[3])
    binary, arguments = EMULATORS[library]
    for file in sorted(exports.glob('*.json')):
        started = time.monotonic()
        export = json.loads(file.read_text())
        with tempfile.TemporaryDirectory() as scratch:
            scratch = pathlib.Path(scratch)
            process = None
            try:
                process, address = start(emulators / binary, arguments, scratch)
                if library == 'zigpy-znp':
                    readback = restore_znp(file, address, scratch)
                else:
                    readback = asyncio.run(restore_bellows(file, address))
                result = {'restored': True, **compare(export, readback)}
            except Exception as error:  # by type and step only: messages may quote key material
                text = str(error)
                result = {'restored': False,
                          'error': text if text.startswith(('restore:', 'read back:', 'emulator'))
                          else type(error).__name__}
            finally:
                if process is not None:
                    process.kill()
                    process.wait()
        result['seconds'] = round(time.monotonic() - started, 2)
        print(json.dumps({'file': file.name, 'application': library, 'result': result}), flush=True)


if __name__ == '__main__':
    main()
