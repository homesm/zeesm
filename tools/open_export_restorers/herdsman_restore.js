// Restore zeesm's open-format exports onto zeesm's Z-Stack emulator with zigbee-herdsman's own
// Z-Stack adapter code, as Zigbee2MQTT does when it starts with a coordinator backup and a blank
// adapter.
//
// Runs inside a throwaway container against JavaScript compiled from the pinned, unmodified
// zigbee-herdsman checkout (MIT; this script only calls its code). Arguments: the directory of
// exports, the compiled tree and the directory holding the emulator binaries. For each
// `<family>.json` a fresh Z-Stack emulator (`--formation blank --full-host-protocol`) is started
// on a loopback port. The file is placed where Zigbee2MQTT keeps `coordinator_backup.json`, and
// herdsman's adapter manager is given the network options the file names, as Zigbee2MQTT's
// configuration would: `determineStrategy` must choose `restoreBackup`, `beginRestore` then
// commissions a provisioning network, writes the backup (`AdapterBackup.restoreBackup`), resets
// the adapter and starts it from the restored state. Endpoint registration, which Zigbee2MQTT's
// start does afterwards, is not part of the restore and is not run. `AdapterBackup.createBackup`
// then reads the radio back, as Zigbee2MQTT's backups do, with the export's devices as the
// database, and the result is compared with the export field by field. One JSON line per file:
// the outcome per field, the counter increment herdsman applied and the elapsed seconds. Keys are
// compared here and never printed; herdsman's log is silenced (it names the provisioning key) and
// an error message is reported with any long hexadecimal run removed.
'use strict';
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {spawn} = require('node:child_process');
const [directory, compiled, emulators] = process.argv.slice(2);
const load = (relative) => require(path.join(compiled, relative));
load('utils/logger.js').setLogger({debug() {}, info() {}, warning() {}, error() {}});
const {Znp} = load('adapter/z-stack/znp/znp.js');
const {ZnpAdapterManager} = load('adapter/z-stack/adapter/manager.js');
const BackupUtils = load('utils/backup.js');
const ZSTACK_3X0 = 1;
const STEP_MS = 300000;

function within(promise, step) {
    let timer;
    const timeout = new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error(`${step} did not finish within ${STEP_MS / 1000} s`)), STEP_MS);
    });
    return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

async function emulator(scratch) {
    const ready = path.join(scratch, 'ready');
    const child = spawn(path.join(emulators, 'zeesm-znp-emulator'),
        ['--formation', 'blank', '--full-host-protocol', '--listen', '127.0.0.1:0', '--ready-file', ready], {stdio: 'ignore'});
    const deadline = Date.now() + 20000;
    while (!fs.existsSync(ready)) {
        if (child.exitCode !== null) throw new Error('emulator exited before listening');
        if (Date.now() > deadline) {
            child.kill('SIGKILL');
            throw new Error('emulator did not listen within 20 s');
        }
        await new Promise((resolve) => setTimeout(resolve, 50));
    }
    return {child, address: fs.readFileSync(ready, 'utf8').trim()};
}

function compare(file, unified) {
    const exported = new Map(file.devices.map((d) => [d.ieee_address, d]));
    const read = new Map(unified.devices.map((d) => [d.ieee_address, d]));
    const keyed = file.devices.filter((d) => d.link_key);
    const readKey = (ieee) => read.get(ieee)?.link_key;
    const counter = unified.network_key.frame_counter - file.network_key.frame_counter;
    const result = {
        network_key: unified.network_key.key === file.network_key.key,
        key_sequence: unified.network_key.sequence_number === file.network_key.sequence_number,
        // herdsman writes the PAN ID without leading zeros.
        pan_id: Number.parseInt(unified.pan_id, 16) === Number.parseInt(file.pan_id, 16),
        extended_pan_id: unified.extended_pan_id.toLowerCase() === file.extended_pan_id.toLowerCase(),
        channel: unified.channel === file.channel,
        channel_mask: JSON.stringify([...unified.channel_mask].sort((a, b) => a - b)) === JSON.stringify([...file.channel_mask].sort((a, b) => a - b)),
        nwk_update_id: unified.nwk_update_id === file.nwk_update_id,
        security_level: unified.security_level === file.security_level,
        coordinator_ieee: unified.coordinator_ieee.toLowerCase() === file.coordinator_ieee.toLowerCase(),
        frame_counter_at_or_above: counter >= 0,
        frame_counter_increment: counter,
        devices_exported: exported.size,
        devices_read: read.size,
        devices_with_link_keys_exported: keyed.length,
        link_keys_read: keyed.filter((d) => readKey(d.ieee_address)?.key === d.link_key.key).length,
        link_keys: keyed.every((d) => readKey(d.ieee_address)?.key === d.link_key.key),
        link_key_counters_at_or_above: keyed.every((d) => (readKey(d.ieee_address)?.tx_counter ?? -1) >= d.link_key.tx_counter),
        network_addresses: file.devices.filter((d) => d.nwk_address).every((d) => read.get(d.ieee_address)?.nwk_address === d.nwk_address),
    };
    if (file.stack_specific?.zstack) {
        result.tclk_seed = unified.stack_specific?.zstack?.tclk_seed === file.stack_specific.zstack.tclk_seed;
    }
    return result;
}

async function restore(file, scratch) {
    const document = JSON.parse(fs.readFileSync(file, 'utf8'));
    const backupPath = path.join(scratch, 'coordinator_backup.json');
    fs.copyFileSync(file, backupPath);
    const {child, address} = await emulator(scratch);
    const znp = new Znp(`tcp://${address}`, 115200, false);
    let step = 'connect';
    try {
        await within(znp.open(), step);
        const hex = (text) => [...Buffer.from(text, 'hex')];
        const networkOptions = {
            panID: Number.parseInt(document.pan_id, 16),
            extendedPanID: hex(document.extended_pan_id),
            channelList: [...document.channel_mask],
            networkKey: hex(document.network_key.key),
            networkKeyDistribute: false,
        };
        // The adapter object is used only after the restore, to register endpoints.
        const manager = new ZnpAdapterManager({}, znp, {
            version: ZSTACK_3X0, networkOptions, greenPowerGroup: 0x0b84, backupPath, adapterOptions: {},
        });
        step = 'strategy';
        manager.nwkOptions = await within(manager.parseConfigNetworkOptions(networkOptions), step);
        await within(manager.nv.init(), step);
        const strategy = await within(manager.determineStrategy(), step);
        if (strategy !== 'restoreBackup') return {restored: false, strategy};
        step = 'restore';
        await within(manager.beginRestore(), step);
        step = 'read back';
        const backup = await within(manager.backup.createBackup(document.devices.map((d) => d.ieee_address)), step);
        return {restored: true, strategy, ...compare(document, BackupUtils.toUnifiedBackup(backup))};
    } catch (error) {
        const message = String(error?.message ?? error).replace(/[0-9a-fA-F]{16,}/g, '<hex>').slice(0, 200);
        return {restored: false, error: `${step}: ${message}`};
    } finally {
        try {
            await znp.close();
        } catch {
            // The emulator is stopped next either way.
        }
        child.kill('SIGKILL');
    }
}

async function main() {
    for (const name of fs.readdirSync(directory).filter((n) => n.endsWith('.json')).sort()) {
        const started = Date.now();
        const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'herdsman-restore-'));
        let result;
        try {
            result = await restore(path.join(directory, name), scratch);
        } finally {
            fs.rmSync(scratch, {recursive: true, force: true});
        }
        result.seconds = Math.round((Date.now() - started) / 10) / 100;
        console.log(JSON.stringify({file: name, application: 'zigbee-herdsman', result}));
    }
}

main().then(() => process.exit(0), (error) => {
    console.error(`restorer failed: ${error?.constructor?.name}`);
    process.exit(1);
});
