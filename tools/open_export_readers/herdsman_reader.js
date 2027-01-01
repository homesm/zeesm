// Read zeesm's open-format exports with zigbee-herdsman's own backup code, as Zigbee2MQTT runs it.
//
// Runs inside a throwaway container against JavaScript compiled from the pinned, unmodified
// zigbee-herdsman checkout (MIT; this script only calls its code). For each `<family>.json` in
// the directory given as the first argument (the compiled tree is the second) it prints one JSON
// line: whether `readBackup` and `BackupUtils.fromUnifiedBackup` took the file, whether every
// value they read equals the value in the file, and whether each adapter's own stored-backup
// reader accepts it: Z-Stack (`AdapterBackup.getStoredBackup`), EmberZNet and deCONZ (their
// `getStoredBackup`, called on an object holding only `backupPath`). The ESPZB adapter keeps its
// reader in a private class member, so the shared path above stands for it. Keys are compared
// here and never printed; a refusal is reported by herdsman's own message, which names no key.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const [directory, compiled] = process.argv.slice(2);
const load = (relative) => require(path.join(compiled, relative));
const {readBackup} = load('adapter/utils.js');
const BackupUtils = load('utils/backup.js');
const {AdapterBackup} = load('adapter/z-stack/adapter/adapter-backup.js');
const {EmberAdapter} = load('adapter/ember/adapter/emberAdapter.js');
const {DeconzAdapter} = load('adapter/deconz/adapter/deconzAdapter.js');

function accepted(read) {
    try {
        return {accepted: read() !== undefined};
    } catch (error) {
        return {accepted: false, refusal: String(error.message).slice(0, 200)};
    }
}

function compare(file, backup) {
    const devices = file.devices;
    const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
    const read = backup.devices.map((d) => ({
        ieee: d.ieeeAddress.toString('hex'),
        nwk: d.networkAddress,
        child: d.isDirectChild,
        key: d.linkKey ? [d.linkKey.key.toString('hex'), d.linkKey.txCounter, d.linkKey.rxCounter] : null,
    }));
    const written = devices.map((d) => ({
        ieee: d.ieee_address,
        nwk: d.nwk_address === null || d.nwk_address === undefined ? null : Number.parseInt(d.nwk_address, 16),
        child: typeof d.is_child === 'boolean' ? d.is_child : true,
        key: d.link_key ? [d.link_key.key, d.link_key.tx_counter, d.link_key.rx_counter] : null,
    }));
    return {
        coordinator_ieee: backup.coordinatorIeeeAddress.toString('hex') === file.coordinator_ieee,
        pan_id: backup.networkOptions.panId === Number.parseInt(file.pan_id, 16),
        extended_pan_id: backup.networkOptions.extendedPanId.toString('hex') === file.extended_pan_id,
        channel: backup.logicalChannel === file.channel,
        channel_list: same(backup.networkOptions.channelList, file.channel_mask),
        security_level: backup.securityLevel === file.security_level,
        nwk_update_id: backup.networkUpdateId === file.nwk_update_id,
        network_key: backup.networkOptions.networkKey.toString('hex') === file.network_key.key,
        key_sequence: backup.networkKeyInfo.sequenceNumber === file.network_key.sequence_number,
        frame_counter: backup.networkKeyInfo.frameCounter === file.network_key.frame_counter,
        devices_match: same(read, written),
        tclk_seed: (backup.znp?.trustCenterLinkKeySeed?.toString('hex') ?? null) === (file.stack_specific?.zstack?.tclk_seed ?? null),
        hashed_tclk: (backup.ezsp?.hashed_tclk?.toString('hex') ?? null) === (file.stack_specific?.ezsp?.hashed_tclk ?? null),
        devices: devices.length,
    };
}

for (const name of fs.readdirSync(directory).filter((n) => n.endsWith('.json')).sort()) {
    const file = path.join(directory, name);
    let result;
    try {
        const data = readBackup(file);
        const backup = BackupUtils.fromUnifiedBackup(data);
        result = {
            parsed: true,
            ...compare(JSON.parse(fs.readFileSync(file, 'utf8')), backup),
            adapters: {
                zstack: accepted(() => new AdapterBackup(undefined, undefined, file).getStoredBackup()),
                ember: accepted(() => EmberAdapter.prototype.getStoredBackup.call({backupPath: file})),
                deconz: accepted(() => DeconzAdapter.prototype.getStoredBackup.call({backupPath: file})),
            },
            internal: {
                znpVersion: data.metadata?.internal?.znpVersion ?? null,
                ezspVersion: data.metadata?.internal?.ezspVersion ?? null,
                espzbVersion: data.metadata?.internal?.espzbVersion ?? null,
            },
        };
    } catch (error) {
        result = {parsed: false, error: error.constructor.name};
    }
    console.log(JSON.stringify({file: name, reader: 'zigbee-herdsman', result}));
}
