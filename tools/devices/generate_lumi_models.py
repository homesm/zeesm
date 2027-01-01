#!/usr/bin/env python3
"""Generate src/vendor_lumi_models.rs: Aqara/Xiaomi (Lumi) Zigbee model IDs and their model names.

Source: zigbee-herdsman-converters (MIT). Definitions are read statically and never executed.
The model name selects the model-specific heartbeat and attribute entries in
src/vendor_lumi.rs; `metering` marks definitions that decode energy, voltage, current and
power. Usage:
    generate_lumi_models.py <converters checkout> [commit]
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SOURCE = Path(sys.argv[1])
COMMIT = sys.argv[2] if len(sys.argv) > 2 else ''
sys.argv = sys.argv[:1] + [str(SOURCE)]

source = (ROOT / 'tools/tuya/import_converters.py').read_text(encoding='utf-8')
helpers = {'__file__': str(ROOT / 'tools/tuya/import_converters.py')}
exec(compile(source.split('\ndef main():')[0], 'import_converters', 'exec'), helpers)  # parsing helpers only
match_bracket, elements, strings = helpers['match_bracket'], helpers['elements'], helpers['strings']

# Definitions that meter, or expose heartbeat energy without a meter converter (WS-EUK03).
METERING = re.compile(r'\b(lumi_power|lumiPower|lumiElectricityMeter)\b|\be\.energy\(\)')
# Door sensors that report contact as the On/Off attribute (inverted).
CONTACT = re.compile(r'\blumi_contact\b')
# Remotes that report presses as On/Off attribute changes (wall switches use lumi_on_off too).
ONOFF_ACTION = re.compile(r'\blumi_action\b')
# Feature bits (src/vendor_lumi_reports.rs) and the converter or helper each one follows.
FEATURES = (
    # lumiSetEventMode, or lumiCommandMode unless it opts out: write event mode at setup.
    # A definition's configure that writes {mode: 1} to the Lumi cluster does the same.
    ('EVENT_MODE', lambda d: 'lumiSetEventMode()' in d or bool(re.search(r'lumiCommandMode\((?![^)]*setEventMode:\s*false)', d))
     or bool(re.search(r'"manuSpecificLumi",\s*\{\s*mode:\s*1\s*\}', d))),
    # lumiPreventLeave: answer a 0xFCC0 0x00FC "false" report with "true".
    ('PREVENT_LEAVE', lambda d: 'lumiPreventLeave()' in d),
    # Motion sensors that only report occupancy: zeesm clears it after a timeout.
    ('MOTION', lambda d: bool(re.search(r'\b(lumi_occupancy|lumi_occupancy_illuminance|occupancy_with_timeout)\b', d))),
    # 0xFCC0 0x0112 carries motion and illuminance (offset by 65536).
    ('MOTION_ILLUMINANCE', lambda d: bool(re.search(r'\blumi_occupancy_illuminance\b', d))),
    # Illuminance Measurement reports plain lux instead of the logarithmic ZCL value.
    ('PLAIN_ILLUMINANCE', lambda d: bool(re.search(r'\blumi_illuminance\b', d))),
    # Temperature and pressure readings outside the sensor's physical range are dropped.
    ('BOUNDED_CLIMATE', lambda d: bool(re.search(r'\blumi_(temperature|pressure)\b', d))),
    # lumiVibration: shake, triple strike and movement events instead of IAS zones and buttons.
    ('VIBRATION', lambda d: 'lumiVibration()' in d),
    # lumi_vibration_analog: vibration, tilt and drop on Door Lock, with angles and strength.
    ('VIBRATION_ANALOG', lambda d: bool(re.search(r'\blumi_vibration_analog\b', d))),
    # lumi_co2: CO2 Measurement carries ppm rather than the ZCL fraction.
    ('PLAIN_CO2', lambda d: bool(re.search(r'\blumi_co2\b', d))),
    # lumi_action_WXKG01LM: press and release reported separately; holds follow from timing.
    ('PRESS_TIMING', lambda d: bool(re.search(r'\blumi_action_WXKG01LM\b', d))),
    # lumiStaticStateAction: 0xFCC0 0x01F3 = 1 is a "static" event.
    ('STATIC_STATE', lambda d: 'lumiStaticStateAction()' in d),
    # lumiSlider: 0xFCC0 0x028C reports slider gestures.
    ('SLIDER', lambda d: 'lumiSlider()' in d),
    # lumiVoc: Analog Input carries VOC in ppb, not active power.
    ('VOC', lambda d: 'lumiVoc(' in d),
    # lumiReadPositionOnReport: read the position back after a report of the given cluster.
    ('READ_POSITION_ANALOG', lambda d: 'lumiReadPositionOnReport("genAnalogOutput")' in d),
    ('READ_POSITION_BASIC', lambda d: 'lumiReadPositionOnReport("genBasic")' in d),
    ('READ_POSITION_MULTISTATE', lambda d: 'lumiReadPositionOnReport("genMultistateOutput")' in d),
    # lumiOutageCountRestoreBindReporting: a rising power-outage count runs device setup again.
    ('OUTAGE_RESTORE', lambda d: 'lumiOutageCountRestoreBindReporting()' in d),
    # lumi_door_lock_report: byte-string reports, or numbers on the ZNMS11LM.
    ('LOCK_REPORT', lambda d: bool(re.search(r'\blumi_door_lock_report\b', d)) and '"ZNMS11LM"' not in d),
    ('LOCK_REPORT_NUMERIC', lambda d: bool(re.search(r'\blumi_door_lock_report\b', d)) and '"ZNMS11LM"' in d),
    ('LOCK_LOW_BATTERY', lambda d: bool(re.search(r'\blumi_door_lock_low_battery\b', d))),
    ('KEY_REPORT', lambda d: bool(re.search(r'\blumi_lock_report\b', d))),
    ('SINGLE_PRESS', lambda d: 'lumiAqaraH2EuShutterSwitchAction()' in d),
    ('REGIONS', lambda d: bool(re.search(r'\blumi_presence_region_upsert\b', d))),
    ('LOCAL_TIME', lambda d: 'customTimeResponse("2000_LOCAL")' in d),
    ('GAS_SENSITIVITY_REPORT', lambda d: 'lumi.fromZigbee.lumi_gas_sensitivity' in d),
    ('WAKE_MODE', lambda d: 'lumi.toZigbee.lumi_cube_operation_mode' in d),
    ('AUTO_CALIBRATION', lambda d: 'lumi_curtain_automatic_calibration_ZNCLDJ01LM' in d),
    ('W100', lambda d: 'lumi.fromZigbee.w100_specific' in d),
    # The W600: window and valve-alarm flags in heartbeat key 0x9C, and requests for the
    # external temperature it was given.
    ('W600', lambda d: 'w600Heartbeat()' in d),
    # lumi_action_multistate or lumiAction: Multistate Input present values are button actions,
    # whichever endpoint reports them.
    ('ACTIONS', lambda d: 'lumi.fromZigbee.lumi_action_multistate' in d or 'lumiAction(' in d),
    # lumi_power or lumiPower: Analog Input present value is active power, whichever endpoint
    # reports it.
    ('POWER', lambda d: 'lumi.fromZigbee.lumi_power' in d or 'lumiPower(' in d),
)
# lumiBattery heartbeat keys other than the default voltage (key 1).
# A nested `voltageToPercentage: {...}` may come first (FP310); comments are already stripped.
BATTERY_KEYS = re.compile(r'lumiBattery\(\{(?:[^{}]|\{[^{}]*\})*?voltageAttribute:\s*(0x[0-9a-fA-F]+|\d+)'
                          r'(?:(?:[^{}]|\{[^{}]*\})*?percentageAttribute:\s*(0x[0-9a-fA-F]+|\d+))?')
# Battery percentage from heartbeat voltage: `voltageToPercentage: {min, max}` (mV).
BATTERY = re.compile(r'voltageToPercentage:\s*\{\s*min:\s*(\d+),\s*max:\s*(\d+)\s*\}')


def key(model):
    return re.sub(r'[^a-z0-9]+', '_', model.lower()).strip('_')


def main():
    models, fingerprints = {}, {}
    for path in sorted((SOURCE / 'src/devices').glob('*.ts')):
        text = path.read_text(encoding='utf-8')
        m = re.search(r'export const definitions[^=]*=\s*\[', text)
        if not m:
            continue
        start = m.end() - 1
        for definition in elements(text[start + 1:match_bracket(text, start)]):
            model = re.search(r'\bmodel:\s*"([^"]+)"', definition)
            z = re.search(r'\bzigbeeModel:\s*\[', definition)
            if not (model and z):
                continue
            ids = [i for i in strings(definition[z.end() - 1:match_bracket(definition, z.end() - 1)]) if i.startswith('lumi.')]
            if not ids:
                continue
            name = model.group(1)
            k = key(name)
            if k in models and models[k][0] != name:
                raise SystemExit(f'model key collision: {name} and {models[k][0]}')
            old = models.get(k, (name, False, False, False, (), (0, 0), (1, 0)))
            metering = bool(METERING.search(definition)) or old[1]
            contact = bool(CONTACT.search(definition)) or old[2]
            onoff = (bool(ONOFF_ACTION.search(definition)) and 'lumi_on_off' not in definition) or old[3]
            features = tuple(sorted(set(old[4]) | {f for f, test in FEATURES if test(definition)}))
            battery = BATTERY.search(definition)
            battery = (int(battery.group(1)), int(battery.group(2))) if battery else old[5]
            found = BATTERY_KEYS.search(definition)
            battery_keys = (int(found.group(1), 0), int(found.group(2), 0) if found.group(2) else 0) if found else old[6]
            models[k] = (name, metering, contact, onoff, features, battery, battery_keys)
            for i in ids:
                # The first definition claiming a Zigbee model wins, as upstream matching does.
                fingerprints.setdefault(i, k)
    keys = sorted(models)
    out = [
        '//! Generated by tools/devices/generate_lumi_models.py; do not edit.',
        f'//! Source: https://github.com/Koenkk/zigbee-herdsman-converters {COMMIT} (src/devices)',
        '//! Copyright (c) 2018 Koen Kanters; MIT license. Model names only; unverified on physical devices.',
        'use super::*;',
        '',
        '/// Sorted by key.',
        'pub static MODELS: &[Model] = &[',
    ]
    for k in keys:
        name, metering, contact, onoff, features, battery, battery_keys = models[k]
        bits = ' | '.join(features) or '0'
        out.append(f'    Model {{ key: "{k}", model: "{name}", metering: {str(metering).lower()}, '
                   f'contact: {str(contact).lower()}, onoff_action: {str(onoff).lower()}, features: {bits}, '
                   f'battery: {battery}, battery_keys: {battery_keys} }},')
    out += ['];', '', '/// (Zigbee model ID, index into MODELS), sorted by model ID.', 'pub static FINGERPRINTS: &[(&str, u16)] = &[']
    for i in sorted(fingerprints):
        out.append(f'    ("{i}", {keys.index(fingerprints[i])}),')
    out.append('];')
    (ROOT / 'src/vendor_lumi_models.rs').write_text('\n'.join(out) + '\n', encoding='utf-8', newline='\n')
    print(f'{len(keys)} models, {len(fingerprints)} Zigbee model IDs, {sum(m[1] for m in models.values())} metering, '
          f'{sum(m[2] for m in models.values())} contact, {sum(m[3] for m in models.values())} on/off action, '
          + ', '.join(f'{sum(f in m[4] for m in models.values())} {f.lower()}' for f, _ in FEATURES)
          + f', {sum(m[5] != (0, 0) for m in models.values())} battery ranges')


main()
