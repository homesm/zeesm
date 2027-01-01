"""Device-file converter families for tools/zcl/import_manufacturer_attributes.py.

Transcribed by hand from zigbee-herdsman-converters (MIT, commit pinned by the importer) and
read statically; nothing upstream is executed. Each family function takes one definition's
text and returns the table entries it adds and the upstream converter names they implement
(`helpers`, which the supported-device index reads), as `lytko_settings` does in the importer.

Entries use the importer's kinds, plus `at_least` (a read-only boolean true from `threshold` of
the attribute up). An entry with `standard` set is a property of the standard capability of its
cluster that the device reads its own way (`Attribute::standard`): it is decoded onto the
standard component, the standard decoding of that name from the attribute gives way to it, and a
lookup without values hides a reading the device fills with nonsense.
"""
import re

import vendor_converters

THERMOSTAT = 0x0201
INT16, UINT16, UINT32, ENUM8 = 0x29, 0x21, 0x23, 0x30
# ZCL Thermostat attributes.
LOCAL_TEMPERATURE, PI_HEATING_DEMAND, SYSTEM_MODE = 0x0000, 0x0008, 0x001c
# `reporting.thermostatPIHeatingDemand`: 0 s to an hour, a change of 10 %.
DEMAND_REPORTING = [0, 3600, 10]


def heating_from_demand():
    """The thermostats whose converter publishes `running_state` heat from a heating demand of
    10 % up and idle below it (stelpro.ts `stelpro_thermostat`, sinope.ts `thermostat`,
    eurotronic.ts `eurotronic_thermostat`): zeesm's thermostat names that state `heating`. The
    demand is reported as their configure sets it up."""
    return {'name': 'heating', 'kind': 'at_least', 'standard': True, 'cluster': THERMOSTAT,
            'attribute': PI_HEATING_DEMAND,
            'type': 0x20, 'manufacturer': None, 'write': False, 'threshold': 10, 'reporting': DEMAND_REPORTING}


def converters(definition, field):
    """The converter list items of a definition's `fromZigbee` or `toZigbee`."""
    found = re.search(r'\b' + field + r':\s*\[([^\]]*)\]', definition)
    return [item.strip() for item in found.group(1).split(',') if item.strip()] if found else []


# stelpro.ts (and stello.ts through `import * as stelpro`): `fzLocal.stelpro_thermostat` is the
# standard thermostat reading, with the running state from the heating demand and Stelpro's own
# mode (hvacThermostat 0x401C, enum8, reported every 1-60 minutes) read as system mode auto when
# it is 5 (eco); `fzLocal.power` and `fzLocal.energy` read hvacThermostat 0x4008 (uint16, W) and
# 0x4009 (uint32, Wh, published in kWh); `tzLocal.thermostat_outdoor_temperature` writes the
# outdoor temperature to display, `outdoor_temperature_display`, to 0x4001 (int16, hundredths),
# which no converter reads.
STELPRO_OWN_MODE = 0x401c


def stelpro(definition):
    fz = converters(definition, 'fromZigbee')
    tz = converters(definition, 'toZigbee')
    named = lambda items, name: any(re.search(r'(?:^|\.)fzLocal\.' + name + r'$|(?:^|\.)tzLocal\.' + name + r'$', i)
                                    for i in items)
    entries, done = [], []
    if named(fz, 'stelpro_thermostat'):
        entries += [heating_from_demand(),
                    {'name': 'system_mode', 'kind': 'enumLookup', 'standard': True, 'cluster': THERMOSTAT, 'attribute': STELPRO_OWN_MODE,
                     'type': ENUM8, 'manufacturer': None, 'write': False, 'lookup': [['auto', 5]],
                     'reporting': [60, 3600, 1]}]
        done.append('stelpro_thermostat')
    if named(fz, 'power'):
        entries.append({'name': 'power', 'kind': 'numeric', 'cluster': THERMOSTAT, 'attribute': 0x4008,
                        'type': UINT16, 'manufacturer': None, 'write': False, 'unit': 'W'})
        done.append('power')
    if named(fz, 'energy'):
        entries.append({'name': 'energy', 'kind': 'numeric', 'cluster': THERMOSTAT, 'attribute': 0x4009,
                        'type': UINT32, 'manufacturer': None, 'write': False, 'scale': 1000.0, 'unit': 'kWh'})
        done.append('energy')
    if named(tz, 'thermostat_outdoor_temperature'):
        entries.append({'name': 'outdoor_temperature_display', 'kind': 'numeric', 'cluster': THERMOSTAT,
                        'attribute': 0x4001, 'type': INT16, 'manufacturer': None, 'write': True, 'read': False,
                        'scale': 100.0, 'unit': '°C'})
        done.append('thermostat_outdoor_temperature')
    return entries, done


# acova.ts: `acova.fz.thermostat` reads the standard thermostat with Acova's system modes in
# hvacThermostat 0x001C (`constants.acovaThermostatSystemModes`: 0 off, 1 heat, 3 auto, 4
# away_or_vacation) and, on the ALCANTARA2, publishes no local temperature (upstream sets it to
# null on every report); `acova.tz.acova_thermostat_system_mode` writes the system mode with the
# same values. The TAFFETAS2/PERCALE2 reads with the standard `fz.thermostat` and writes with
# Acova's values, so its entry only writes.
ACOVA_MODES = [['off', 0], ['heat', 1], ['auto', 3], ['away_or_vacation', 4]]


def acova(definition):
    fz = converters(definition, 'fromZigbee')
    tz = converters(definition, 'toZigbee')
    model = re.search(r'\bmodel:\s*"([^"]+)"', definition).group(1)
    reads = 'acova.fz.thermostat' in fz
    writes = 'acova.tz.acova_thermostat_system_mode' in tz
    entries, done = [], []
    if reads or writes:
        entries.append({'name': 'system_mode', 'kind': 'enumLookup', 'standard': True, 'cluster': THERMOSTAT, 'attribute': SYSTEM_MODE,
                        'type': ENUM8, 'manufacturer': None, 'write': writes, 'read': reads, 'lookup': ACOVA_MODES})
    if reads:
        done.append('thermostat')
        if model == 'ALCANTARA2':
            entries.append({'name': 'local_temperature', 'kind': 'enumLookup', 'standard': True, 'cluster': THERMOSTAT,
                            'attribute': LOCAL_TEMPERATURE, 'type': INT16, 'manufacturer': None, 'write': False,
                            'lookup': []})
    if writes:
        done.append('acova_thermostat_system_mode')
    return entries, done


# sinope.ts: `fzLocal.sinope` reads the manufacturer cluster 0xFF01 and `fzLocal.thermostat`
# Thermostat 0x0400-0x0404 (both with the Sinopé code 0x119C) beside the standard thermostat
# attributes, the latter with the running state from the heating demand; the device file's
# toZigbee converters write them. A definition gets each setting its exposes name or one of its
# toZigbee converters writes (writable only then). Values upstream turns into names are kept:
# -327.68 °C floor limits read "off" and an auxiliary load of 65535 "disabled"; the outdoor
# temperature display is on unless its timeout is 12 s (written as 10,800 s or 12 s); the
# displayed time is written as local seconds since 2000, the gateway's time for "now". The
# backlight's second and third values swap where `meta.sinopeAlternateBacklightAutoDim` is set.
SINOPE = 0x119c
OFF_SETPOINT = {'kind': 'sentinel', 'scale': 100.0, 'sentinel': -32768, 'sentinel_name': 'off', 'unit': '°C'}
CYCLES = [['15_sec', 15], ['5_min', 300], ['10_min', 600], ['15_min', 900], ['20_min', 1200], ['30_min', 1800]]
# (name, cluster, attribute, type, conversion, toZigbee converter writing it or None)
SINOPE_SETTINGS = [
    ('gfci_status', 0xff01, 0x0115, ENUM8, {'kind': 'enumLookup', 'lookup': [['off', 0], ['on', 1]]}, None),
    ('floor_limit_status', 0xff01, 0x010c, ENUM8, {'kind': 'enumLookup', 'lookup': [['off', 0], ['on', 1]]}, None),
    ('second_display_mode', 0xff01, 0x0012, ENUM8,
     {'kind': 'enumLookup', 'lookup': [['auto', 0], ['setpoint', 1], ['outdoor temp', 2]]}, 'second_display_mode'),
    ('outdoor_temperature_timeout', 0xff01, 0x0011, UINT16, {'kind': 'numeric', 'unit': 's'},
     'outdoor_temperature_timeout'),
    ('enable_outdoor_temperature', 0xff01, 0x0011, UINT16,
     {'kind': 'binary', 'on': ['OFF', 12], 'off': ['ON', 10800]}, 'enable_outdoor_temperature'),
    ('thermostat_outdoor_temperature', 0xff01, 0x0010, INT16, {'kind': 'numeric', 'scale': 100.0, 'unit': '°C'},
     'thermostat_outdoor_temperature'),
    ('current_time_to_display', 0xff01, 0x0020, UINT32, {'kind': 'numeric', 'unit': 's'}, None),
    ('thermostat_time', 0xff01, 0x0020, UINT32, {'kind': 'local_time', 'read': False}, 'thermostat_time'),
    ('floor_control_mode', 0xff01, 0x0105, ENUM8, {'kind': 'enumLookup', 'lookup': [['ambiant', 1], ['floor', 2]]},
     'floor_control_mode'),
    ('ambiant_max_heat_setpoint', 0xff01, 0x0108, INT16, OFF_SETPOINT, 'ambiant_max_heat_setpoint'),
    ('floor_min_heat_setpoint', 0xff01, 0x0109, INT16, OFF_SETPOINT, 'floor_min_heat_setpoint'),
    ('floor_max_heat_setpoint', 0xff01, 0x010a, INT16, OFF_SETPOINT, 'floor_max_heat_setpoint'),
    ('floor_temperature_sensor', 0xff01, 0x010b, ENUM8, {'kind': 'enumLookup', 'lookup': [['10k', 0], ['12k', 1]]},
     'temperature_sensor'),
    ('floor_temperature', 0xff01, 0x0107, INT16, {'kind': 'numeric', 'scale': 100.0, 'unit': '°C'}, None),
    ('room_temperature', 0xff01, 0x010d, INT16, {'kind': 'numeric', 'scale': 100.0, 'unit': '°C'}, None),
    ('time_format', 0xff01, 0x0114, ENUM8, {'kind': 'enumLookup', 'lookup': [['24h', 0], ['12h', 1]]}, 'time_format'),
    ('connected_load', 0xff01, 0x0119, UINT16, {'kind': 'numeric', 'unit': 'W'}, 'connected_load'),
    ('aux_connected_load', 0xff01, 0x0118, UINT16,
     {'kind': 'sentinel', 'scale': 1.0, 'sentinel': 65535, 'sentinel_name': 'disabled', 'unit': 'W'},
     'aux_connected_load'),
    ('pump_protection', 0xff01, 0x0128, 0x20, {'kind': 'binary', 'on': ['ON', 1], 'off': ['OFF', 255]},
     'pump_protection'),
    ('timer_seconds', 0xff01, 0x00a0, UINT32, {'kind': 'numeric', 'unit': 's'}, 'timer_seconds'),
    ('led_intensity_on', 0xff01, 0x0052, 0x20, {'kind': 'numeric', 'unit': '%'}, 'led_intensity_on'),
    ('led_intensity_off', 0xff01, 0x0053, 0x20, {'kind': 'numeric', 'unit': '%'}, 'led_intensity_off'),
    ('led_color_on', 0xff01, 0x0050, 0x22, {'kind': 'rgb', 'read': False}, 'led_color_on'),
    ('led_color_off', 0xff01, 0x0051, 0x22, {'kind': 'rgb', 'read': False}, 'led_color_off'),
    ('minimum_brightness', 0xff01, 0x0055, UINT16, {'kind': 'numeric'}, 'minimum_brightness'),
    ('keypad_lockout', 0xff01, 0x0002, ENUM8, {'kind': 'enumLookup', 'lookup': [['unlock', 0], ['lock', 1]]},
     'keypad_lockout'),
    ('low_water_temp_protection', 0xff01, 0x0076, 0x20, {'kind': 'numeric', 'unit': '°C'},
     'low_water_temp_protection'),
    ('eco_mode', 0xff01, 0x0071, 0x28, {'kind': 'numeric', 'scale': 10.0}, 'eco_mode'),
]
SINOPE_THERMOSTAT = [
    ('thermostat_occupancy', THERMOSTAT, 0x0400, ENUM8,
     {'kind': 'enumLookup', 'lookup': [['unoccupied', 0], ['occupied', 1]]}, 'thermostat_occupancy'),
    ('main_cycle_output', THERMOSTAT, 0x0401, UINT16, {'kind': 'enumLookup', 'lookup': CYCLES + [['off', 65535]]},
     'main_cycle_output'),
    ('backlight_auto_dim', THERMOSTAT, 0x0402, ENUM8, {'kind': 'enumLookup'}, 'backlight_autodim'),
    ('aux_cycle_output', THERMOSTAT, 0x0404, UINT16, {'kind': 'enumLookup', 'lookup': [['off', 65535]] + CYCLES},
     'aux_cycle_output'),
]


def sinope(definition):
    fz = converters(definition, 'fromZigbee')
    tz = {re.sub(r'^tzLocal\.', '', item) for item in converters(definition, 'toZigbee')}
    exposed = set(re.findall(r'\.(?:numeric|enum|binary|composite)\(\s*"(\w[\w ]*)"', definition))
    entries, done = [], []

    def add(table):
        for name, cluster, attribute, kind, conv, writer in table:
            # The thermostats' keypad lockout is the standard Thermostat User Interface one.
            if (name not in exposed or name == 'keypad_lockout') and writer not in tz:
                continue
            entry = {'name': name, 'cluster': cluster, 'attribute': attribute, 'type': kind, 'manufacturer': SINOPE,
                     'write': writer in tz, **conv}
            if name == 'backlight_auto_dim':
                alternate = 'sinopeAlternateBacklightAutoDim: true' in definition
                entry['lookup'] = [['on_demand', 0], ['off', 1], ['sensing', 2]] if alternate else [
                    ['on_demand', 0], ['sensing', 1], ['off', 2]]
            entries.append(entry)
            if writer in tz:
                done.append(writer)
    if 'fzLocal.thermostat' in fz:
        entries.append(heating_from_demand())
        add(SINOPE_THERMOSTAT)
        done.append('thermostat')
    if 'fzLocal.sinope' in fz:
        add(SINOPE_SETTINGS)
        done.append('sinope')
        # The switches' presses (src/vendor_presses.rs), reported as their configure sets up.
        if '"up_single"' in definition:
            entries.append({'name': 'action_report', 'kind': 'press', 'cluster': 0xff01, 'attribute': 0x0054,
                            'type': ENUM8, 'manufacturer': SINOPE, 'write': False, 'reporting': [0, 0, 0]})
    # `fzLocal.ias_water_leak_alarm` (RM3500ZB): a leak is zone status bit 0 (tamper is the
    # standard bit 2).
    if 'fzLocal.ias_water_leak_alarm' in fz:
        entries.append({'name': 'water_leak', 'kind': 'mask_bit', 'cluster': 0x0500, 'attribute': 0x0002, 'type': 0x19,
                        'manufacturer': None, 'write': False, 'bit': 0, 'on': 'true', 'off': 'false'})
        done.append('ias_water_leak_alarm')
    return entries, done


# nodon.ts SEM-4-1-00: its inline `energy_reset` writer sends Basic Reset to Factory Defaults,
# which clears the meter's energy counters ("reset").
def nodon_energy_reset(definition):
    if not re.search(r'\bmodel:\s*"SEM-4-1-00"', definition):
        return [], []
    return [vendor_converters.command('energy_reset', 0x0000, 0x00, [('reset', 0)])], ['inline_toZigbee']


# (applies to the definition's file and text, family): a definition in another file that uses
# the family's converters names them through the family file's import (stello.ts
# `stelpro.fzLocal`).
FAMILIES = [
    (lambda path, definition: path == 'stelpro.ts' or 'stelpro.fzLocal.' in definition
     or 'stelpro.tzLocal.' in definition, stelpro),
    (lambda path, definition: path == 'acova.ts', acova),
    (lambda path, definition: path == 'sinope.ts', sinope),
    (lambda path, definition: path == 'nodon.ts', nodon_energy_reset),
]


def family_settings(path, definition, endpoints=None):
    """The entries and transcribed converter names of every family and device-file converter
    (tools/zcl/vendor_converters.py) a definition uses."""
    entries, done = vendor_converters.converter_settings(path, definition, endpoints or {})
    for applies, family in FAMILIES:
        if applies(path, definition):
            more, names = family(definition)
            entries += more
            done += names
    return entries, done
