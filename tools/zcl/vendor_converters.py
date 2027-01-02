"""Device-file and library converters transcribed by hand for tools/zcl/vendor_families.py.

zigbee-herdsman-converters (MIT, commit pinned by the importer) is the source of every value;
nothing upstream is executed. `CONVERTERS` is keyed by (definition file, converter name): a
definition in that file that names the converter (as `<prefix>.<name>` in its converter lists
or as `<name>(` in its extends) gets its entries, given directly or by a function of the
definition text and its endpoint map. Attributes upstream reads without a declared type keep the
type their values need: a reading decodes whatever type the device reports, and only writes
use it.
"""
import re


def setting(name, cluster, attribute, kind_type, kind, code=None, write=False, **more):
    return {'name': name, 'kind': kind, 'cluster': cluster, 'attribute': attribute, 'type': kind_type,
            'manufacturer': code, 'write': write, **more}


def number(name, cluster, attribute, kind_type, scale=None, unit='', **more):
    entry = setting(name, cluster, attribute, kind_type, 'numeric', **more)
    if scale is not None:
        entry['scale'] = float(scale)
    if unit:
        entry['unit'] = unit
    return entry


def choice(name, cluster, attribute, kind_type, lookup, **more):
    pairs = lookup.items() if isinstance(lookup, dict) else enumerate(lookup)
    if not isinstance(lookup, dict):
        pairs = [(n, i) for i, n in pairs]
    return setting(name, cluster, attribute, kind_type, 'enumLookup', lookup=[[k, v] for k, v in pairs], **more)


def flag(name, cluster, attribute, kind_type, on=('true', 1), off=('false', 0), **more):
    return setting(name, cluster, attribute, kind_type, 'binary', on=list(on), off=list(off), **more)


def bit(name, cluster, attribute, kind_type, index, on='true', off='false', **more):
    return setting(name, cluster, attribute, kind_type, 'mask_bit', bit=index, on=on, off=off, **more)


def command(name, cluster, command_id, lookup=(), width=1, repeat=0, prefix='', suffix='', code=None, **more):
    """A command setting sent as `prefix`, the value as `width` little-endian bytes `repeat` times
    and `suffix`; write-only (no attribute) unless `attribute` and `read` are given."""
    return {'name': name, 'kind': 'command', 'cluster': cluster, 'attribute': more.pop('attribute', 0xffff),
            'type': more.pop('type', 0x20), 'manufacturer': code, 'write': True, 'command': command_id,
            'prefix': prefix, 'width': width, 'repeat': repeat, 'suffix': suffix,
            'lookup': [list(x) for x in lookup], 'maximum': more.pop('maximum', 0), 'read': more.pop('read', False),
            **more}


WRITE_ONLY = {'write': True, 'read': False}
# IAS Zone status (bitmap16); zone status change notifications arrive as its reports.
ZONE = (0x0500, 0x0002, 0x19)
TRIGGER = [('true', 1)]
LEGRAND, DEVELCO, HEIMAN, DATEK, SPRUT, SCHNEIDER = 0x1021, 0x1015, 0x120b, 0x1337, 0x6666, 0x105e


def legrand_binary_input(definition, endpoints):
    """lib/legrand.ts `binary_input_on_off`: the Binary Input present value as `state` (ON when
    set), per named endpoint on definitions with an endpoint map (`state_left`)."""
    if not endpoints:
        return [flag('state', 0x000f, 0x0055, 0x10, ('ON', 1), ('OFF', 0))]
    return [flag(f'state_{n}', 0x000f, 0x0055, 0x10, ('ON', 1), ('OFF', 0), endpoint=e, endpoint_name=n)
            for n, e in endpoints.items()]


def bacchus_energy(definition, endpoints):
    """bacchus.ts `energy`: an `m.numeric` on Metering with a fixed scale and precision (the
    device's multiplier and divisor are not applied), reported every 0-30 s on a change of 1
    (`electicityReporting`)."""
    ids = {'currentSummDelivered': 0x0000, 'currentTier1SummDelivered': 0x0100, 'currentTier2SummDelivered': 0x0102,
           'currentTier3SummDelivered': 0x0104, 'currentTier4SummDelivered': 0x0106}
    entries = []
    for call in re.finditer(r'(?<![\w.])energy\(\{([^{}]*)\}', definition):
        body = call.group(1)
        name = re.search(r'name:\s*"(\w+)"', body).group(1)
        attribute = ids[re.search(r'attribute:\s*"(\w+)"', body).group(1)]
        scale = int(re.search(r'scale:\s*(\d+)', body).group(1))
        precision = int(re.search(r'precision:\s*(\d+)', body).group(1))
        entries.append(number(name, 0x0702, attribute, 0x25, scale, 'kWh', precision=precision, reporting=[0, 30, 1]))
    return entries


CONVERTERS = {
    # woolley.ts `BSD29`: the plug's power, voltage and current in 0xFC11 0x7006, 0x7005 and
    # 0x7004, in thousandths.
    ('woolley.ts', 'BSD29'): [number('power', 0xfc11, 0x7006, 0x23, 1000, 'W'),
                              number('voltage', 0xfc11, 0x7005, 0x23, 1000, 'V'),
                              number('current', 0xfc11, 0x7004, 0x23, 1000, 'A')],
    # databyte.ts `DTB2011014`: the four keys' states in On/Off 0xA191-0xA194 (ON when 1).
    ('databyte.ts', 'DTB2011014'): [flag(f'key_{i}', 0x0006, 0xa190 + i, 0x20, ('ON', 1), ('OFF', 0))
                                    for i in range(1, 5)],
    # databyte.ts `DTB190502A1` and `DTB190502A1_LED`: CPU temperature, key and LED states in
    # On/Off 0xA191-0xA193; the LED is set in Basic 0x4010 (uint16), which no converter reads.
    ('databyte.ts', 'DTB190502A1'): [
        number('cpu_temperature', 0x0006, 0xa191, 0x29, None, '°C', precision=2),
        choice('key_state', 0x0006, 0xa192, 0x20, {'KEY_SYS': 0, 'KEY_UP': 1, 'KEY_DOWN': 2, 'KEY_NONE': 3}),
        choice('led_state', 0x0006, 0xa193, 0x20, {'OFF': 0, 'ON': 1})],
    ('databyte.ts', 'DTB190502A1_LED'): [choice('LED', 0x0000, 0x4010, 0x21, {'OFF': 0, 'ON': 1}, **WRITE_ONLY)],
    # tuya.ts `TS0224`: the siren's volume, IAS WD 0x0002 written with type data24 (mute 0, low
    # 10, medium 30, high 50), which nothing reads; its `light` is the standard On/Off command and
    # its `duration` is only kept by Zigbee2MQTT.
    ('tuya.ts', 'TS0224'): [choice('volume', 0x0502, 0x0002, 0x0a, {'mute': 0, 'low': 10, 'medium': 30, 'high': 50},
                                   **WRITE_ONLY)],
    # moes.ts `adcbzi_calibration`: Window Covering 0xF002 (enum8).
    ('moes.ts', 'adcbzi_calibration'): [choice('calibration', 0x0102, 0xf002, 0x30,
                                               {'stop': 0, 'calibrate': 1, 'calibrate_reverse': 2}, write=True)],
    # adeo.ts `LDSENK08` and dlink.ts `DCH_B112`: zone status bit 0 clear is the contact closed,
    # bit 1 vibration (tamper and battery low are the standard zone bits); adeo.ts
    # `LDSENK08_sensitivity` writes IAS Zone CurrentZoneSensitivityLevel, which nothing reads.
    ('adeo.ts', 'LDSENK08'): [bit('contact', *ZONE, 0, 'false', 'true'), bit('vibration', *ZONE, 1)],
    ('adeo.ts', 'LDSENK08_sensitivity'): [number('sensitivity', 0x0500, 0x0013, 0x20, **WRITE_ONLY)],
    ('dlink.ts', 'DCH_B112'): [bit('contact', *ZONE, 0, 'false', 'true'), bit('vibration', *ZONE, 1)],
    # wally.ts, sunricher.ts, ewelink.ts, fireangel.ts: zone status bits by endpoint (contact
    # closed while bit 0 is clear on endpoint 1, water leak on endpoint 2, rain on endpoint 1) and
    # carbon monoxide in bit 8.
    ('wally.ts', 'U02I007C01_contact'): [bit('contact', *ZONE, 0, 'false', 'true', endpoint=1)],
    ('wally.ts', 'U02I007C01_water_leak'): [bit('water_leak', *ZONE, 0, endpoint=2)],
    ('sunricher.ts', 'U02I007C01_contact'): [bit('contact', *ZONE, 0, 'false', 'true', endpoint=1)],
    ('ewelink.ts', 'WS01_rain'): [bit('rain', *ZONE, 0, endpoint=1)],
    ('fireangel.ts', 'W2_module_carbon_monoxide'): [bit('carbon_monoxide', *ZONE, 8)],
    # ctm.ts `ctm_water_leak_alarm` (bit 0 an active leak, bit 1 a leak), dawon_dns.ts
    # `dawon_card_holder` (bit 0 a card) and climax.ts `ias_keypad` (bit 5 restore reports).
    ('ctm.ts', 'ctm_water_leak_alarm'): [bit('active_water_leak', *ZONE, 0), bit('water_leak', *ZONE, 1)],
    ('dawon_dns.ts', 'dawon_card_holder'): [bit('card', *ZONE, 0)],
    ('climax.ts', 'ias_keypad'): [bit('restore_reports', *ZONE, 5)],
    ('legrand.ts', 'binary_input_on_off'): legrand_binary_input,
    # ctm.ts `ctm_stove_guard`: the stove guard's 0xFFC9 (Datek code) alarm status, battery and
    # activity, read only.
    ('ctm.ts', 'ctm_stove_guard'): [
        choice('alarm_status', 0xffc9, 0x0001, 0x20, {'ok': 0, 'tamper': 1, 'high_temperatur': 2, 'timer': 3,
                                                      'battery_alarm': 4, 'error': 5, 'unknown': 255}, code=DATEK),
        flag('battery_low', 0xffc9, 0x0002, 0x20, code=DATEK),
        flag('active', 0xffc9, 0x0005, 0x20, code=DATEK)],
    # slacky_diy.ts `device_model_number`: the door sensor model, Door Lock 0xF002 (enum8).
    ('slacky_diy.ts', 'device_model_number'): [
        choice('door_device_number', 0x0007, 0xf002, 0x30, {f'model_{i}': i for i in range(6)}, write=True)],
    # diyruz.ts `diyruz_geiger` and `diyruz_geiger_config`: events and dose on Illuminance
    # Measurement 0xF001/0xF002, and the counter settings on Illuminance Level Sensing
    # 0xF000-0xF005.
    ('diyruz.ts', 'diyruz_geiger'): [
        number('radioactive_events_per_minute', 0x0400, 0xf001, 0x21, None, 'rpm'),
        number('radiation_dose_per_hour', 0x0400, 0xf002, 0x23, None, 'μR/h')],
    ('diyruz.ts', 'diyruz_geiger_config'): [
        number('sensitivity', 0x0401, 0xf000, 0x21, write=True),
        flag('led_feedback', 0x0401, 0xf001, 0x10, ('ON', 1), ('OFF', 0), write=True),
        flag('buzzer_feedback', 0x0401, 0xf002, 0x10, ('ON', 1), ('OFF', 0), write=True),
        number('sensors_count', 0x0401, 0xf003, 0x20, write=True),
        choice('sensors_type', 0x0401, 0xf004, 0x30, {'СБМ-20/СТС-5/BOI-33': 0, 'СБМ-19/СТС-6': 1, 'Others': 2},
               write=True),
        number('alert_threshold', 0x0401, 0xf005, 0x23, None, 'μR/h', write=True)],
    # diyruz.ts `diyruz_zintercom_config`: the intercom's state, mode, sound and times on Door
    # Lock 0x0050-0x0057.
    ('diyruz.ts', 'diyruz_zintercom_config'): [
        choice('state', 0x0101, 0x0050, 0x30, {'idle': 0, 'ring': 1, 'talk': 2, 'open': 3, 'drop': 4}),
        choice('mode', 0x0101, 0x0051, 0x30, {'never': 0, 'once': 1, 'always': 2, 'drop': 3}, write=True),
        flag('sound', 0x0101, 0x0052, 0x10, ('ON', 1), ('OFF', 0), write=True),
        number('time_ring', 0x0101, 0x0053, 0x20, None, 's', write=True),
        number('time_talk', 0x0101, 0x0054, 0x20, None, 's', write=True),
        number('time_open', 0x0101, 0x0055, 0x20, None, 's', write=True),
        number('time_report', 0x0101, 0x0056, 0x20, None, 's', write=True),
        number('time_bell', 0x0101, 0x0057, 0x20, None, 's', write=True)],
    ('bacchus.ts', 'energy'): bacchus_energy,
    # heiman.ts helpers on Heiman's clusters (code 0x120B): the fault state (0xFC90 0x0002), the
    # radar sensitivity (0xFC8B 0xF002) and the air quality monitor's readings (0xFC81) with its
    # formaldehyde (Formaldehyde Measurement in thousandths, beside the standard reading).
    ('heiman.ts', 'heimanClusterDeviceFaultState'): [
        choice('fault_state', 0xfc90, 0x0002, 0x21, ['normal', 'smoke_fault', 'co_fault', 'gas_fault', 'co2_fault',
                                                     'temperature_fault', 'humidity_fault', 'air_quality_fault',
                                                     'vibrator_fault', 'illuminance_fault', 'pir_fault', 'radar_fault',
                                                     'dust_pollution_fault'], code=HEIMAN)],
    ('heiman.ts', 'heimanClusterRadarSensitivityExtend'): [number('sensitivity', 0xfc8b, 0xf002, 0x20, None, '%',
                                                                  code=HEIMAN, write=True)],
    ('heiman.ts', 'heiman_air_quality'): [
        choice('battery_state', 0xfc81, 0xf002, 0x20, {'not_charging': 0, 'charging': 1, 'charged': 2}),
        number('pm10', 0xfc81, 0xf003, 0x21, None, 'µg/m³'), number('voc', 0xfc81, 0xf004, 0x21, None, 'ppb'),
        number('aqi', 0xfc81, 0xf005, 0x21)],
    ('heiman.ts', 'heiman_hcho'): [number('hcho', 0x042b, 0x0000, 0x39, 1000, 'mg/m³')],
    # heiman.ts `iasWarningDeviceMute`: a temporary mute is Start Warning with the fixed payload
    # 00 58 02 00 00.
    ('heiman.ts', 'iasWarningDeviceMute'): [command('temporary_mute', 0x0502, 0x00, [('mute', 0)],
                                                    prefix='0058020000')],
    # develco.ts `ias_occupancy_timeout` and `led_control` (Develco code 0x1015): the motion
    # sensors' alarm off delay (IAS Zone 0x8001) and LED control (Basic 0x8100).
    ('develco.ts', 'ias_occupancy_timeout'): [number('occupancy_timeout', 0x0500, 0x8001, 0x21, None, 's',
                                                     code=DEVELCO, write=True)],
    ('develco.ts', 'led_control'): [choice('led_control', 0x0000, 0x8100, 0x18,
                                           {'off': 0, 'fault_only': 1, 'motion_only': 2, 'both': 255},
                                           code=DEVELCO, write=True)],
    ('frient.ts', 'ias_occupancy_timeout'): [number('occupancy_timeout', 0x0500, 0x8001, 0x21, None, 's',
                                                    code=DEVELCO, write=True)],
    ('frient.ts', 'led_control'): [choice('led_control', 0x0000, 0x8100, 0x18,
                                          {'off': 0, 'fault_only': 1, 'motion_only': 2, 'both': 255},
                                          code=DEVELCO, write=True)],
    # tuya.ts `temperature_unit` (KCTW1Z): 0xE002 0xE00B.
    ('tuya.ts', 'temperature_unit'): [choice('temperature_unit', 0xe002, 0xe00b, 0x30,
                                             {'celsius': 0, 'fahrenheit': 1}, write=True)],
    # schneider_electric.ts `schneider_dimmer_mode`: Ballast Configuration 0xE000 with the
    # Schneider code.
    ('schneider_electric.ts', 'schneider_dimmer_mode'): [choice('dimmer_mode', 0x0301, 0xe000, 0x30,
                                                                {'RC': 1, 'RL': 2}, code=SCHNEIDER, write=True)],
    # schneider_electric.ts `schneider_lighting_ballast_configuration`: the standard ballast
    # settings and the same control mode.
    ('schneider_electric.ts', 'schneider_lighting_ballast_configuration'): [
        choice('dimmer_mode', 0x0301, 0xe000, 0x30, {'RC': 1, 'RL': 2}, code=SCHNEIDER, write=True)],
    # kmpcil.ts `kmpcil_res005_occupancy` and `kmpcil_res005_on_off`: occupancy from Binary
    # Input and the relay as Binary Output present values.
    ('kmpcil.ts', 'kmpcil_res005_occupancy'): [flag('occupancy', 0x000f, 0x0055, 0x10)],
    ('kmpcil.ts', 'kmpcil_res005_on_off'): [flag('state', 0x0010, 0x0055, 0x10, ('ON', 1), ('OFF', 0), write=True)],
    # datek.ts `led_on_motion`: IAS Zone 0x4000 (boolean) with the Datek code.
    ('datek.ts', 'led_on_motion'): [flag('led_on_motion', 0x0500, 0x4000, 0x10, code=DATEK, write=True)],
    # lib/legrand.ts `power_alarm`: the active value (0xF000; active above 0), whether the alarm
    # is enabled (0xF001) and its threshold (0xF002) on Electrical Measurement, written without a
    # manufacturer code as upstream writes them.
    ('legrand.ts', 'power_alarm'): [
        number('power_alarm_active_value', 0x0b04, 0xf000, 0x20),
        setting('power_alarm_active', 0x0b04, 0xf000, 0x20, 'at_least', threshold=1),
        flag('power_alarm_enabled', 0x0b04, 0xf001, 0x10, write=True),
        number('power_alarm_wh_threshold', 0x0b04, 0xf002, 0x29, None, 'Wh', write=True)],
    # sprut.ts `sendCommand` (Drivent): Window Covering commands 0x00-0x03 with the Sprut code.
    ('sprut.ts', 'sendCommand'): [command(name, 0x0102, cid, [('SEND', 0)], code=SPRUT)
                                  for name, cid in (('reset_limit', 0), ('open_limit', 1), ('close_limit', 2),
                                                    ('reset_block', 3))],
    # wirenboard.ts `sprutIrBlaster`: the IR blaster's commands on 0x6603 (Sprut code); playing
    # and learning take the ROM slot (a number here, an object {rom} upstream).
    ('wirenboard.ts', 'sprutIrBlaster'): [command(name, 0x6603, cid, repeat=1, code=SPRUT)
                                          for name, cid in (('play_store', 0), ('learn_start', 1), ('learn_stop', 2))]
                                         + [command(name, 0x6603, cid, TRIGGER, code=SPRUT)
                                            for name, cid in (('clear_store', 3), ('play_ram', 4),
                                                              ('learn_ram_start', 5), ('learn_ram_stop', 6))],
    # pushok.ts `stallTime` and `valveStatus`: Multistate Value and Multistate Input present
    # values (the POK001's status has three more values).
    ('pushok.ts', 'stallTime'): [number('stall_time', 0x0014, 0x0055, 0x21, None, 's', write=True)],
    # bitron.ts `thermostat_hysteresis`: Thermostat 0x0101 and 0x0102 (Astrel code 0x1071), which
    # upstream nests as `hysteresis` {high, low}.
    ('bitron.ts', 'thermostat_hysteresis'): [number('hysteresis_high', 0x0201, 0x0101, 0x21, code=0x1071, write=True),
                                             number('hysteresis_low', 0x0201, 0x0102, 0x21, code=0x1071, write=True)],
    # third_reality.ts `thirdreality_private_motion_sensor`: occupancy is bit 0 of 0xFC00 0x0002.
    ('third_reality.ts', 'thirdreality_private_motion_sensor'): [bit('occupancy', 0xfc00, 0x0002, 0x19, 0,
                                                                     code=0x130d)],
    # tuya.ts `ts0201_temperature_humidity_alarm`: limits and alarms on 0xE002.
    ('tuya.ts', 'ts0201_temperature_humidity_alarm'): [
        number('alarm_temperature_max', 0xe002, 0xd00a, 0x29, None, '°C', write=True),
        number('alarm_temperature_min', 0xe002, 0xd00b, 0x29, None, '°C', write=True),
        number('alarm_humidity_max', 0xe002, 0xd00d, 0x29, None, '%', write=True),
        number('alarm_humidity_min', 0xe002, 0xd00e, 0x29, None, '%', write=True),
        choice('alarm_humidity', 0xe002, 0xd00f, 0x30, {'below_min_humdity': 0, 'over_humidity': 1, 'off': 2}),
        choice('alarm_temperature', 0xe002, 0xd006, 0x30, {'below_min_temperature': 0, 'over_temperature': 1,
                                                           'off': 2})],
    # slacky_diy.ts `waterPreset`: Metering 0xF000-0xF002 on endpoint 3, written only (upstream
    # takes them together as `preset`).
    ('slacky_diy.ts', 'waterPreset'): [
        number('hot_water_preset', 0x0702, 0xf000, 0x23, None, 'L', endpoint=3, **WRITE_ONLY),
        number('cold_water_preset', 0x0702, 0xf001, 0x23, None, 'L', endpoint=3, **WRITE_ONLY),
        number('step_water_preset', 0x0702, 0xf002, 0x21, None, 'L', endpoint=3, **WRITE_ONLY)],
    # perenio.ts `diagnostic` (Diagnostics last message LQI and RSSI on endpoint 10) and
    # `switch_type` (each relay's switch type in Multistate Value present value, per endpoint).
    ('perenio.ts', 'diagnostic'): [number('last_message_lqi', 0x0b05, 0x011c, 0x20, endpoint=10),
                                   number('last_message_rssi', 0x0b05, 0x011d, 0x28, None, 'dB', endpoint=10)],
    ('perenio.ts', 'switch_type'): lambda definition, endpoints: [
        choice(f'switch_type_{n}', 0x0014, 0x0055, 0x21,
               {'momentary_state': 1, 'maintained_state': 16, 'maintained_toggle': 204, 'momentary_release': 205,
                'momentary_press': 220}, write=True, endpoint=e, endpoint_name=n)
        for n, e in endpoints.items()],
    # lib/legrand.ts `pilot_wire_mode`: read from 0xFC40 0x0000 and set with the cluster's
    # command 0x00 carrying the mode byte (Legrand code).
    ('legrand.ts', 'pilot_wire_mode'): [command('pilot_wire_mode', 0xfc40, 0x00,
                                               [('comfort', 0), ('comfort_-1', 1), ('comfort_-2', 2), ('eco', 3),
                                                ('frost_protection', 4), ('off', 5)],
                                               repeat=1, code=LEGRAND, attribute=0x0000, type=0x30, read=True)],
    # pushok.ts `pok020Thermostat`: the standard thermostat, with the sensor used for control in
    # Thermostat RemoteSensing bit 0 and the calibration status in AlarmMask.
    ('pushok.ts', 'pok020Thermostat'): [
        bit('sensor_source', 0x0201, 0x001a, 0x18, 0, 'external', 'internal', write=True),
        choice('alarm', 0x0201, 0x001d, 0x18, ['ok', 'never_calibrated', 'calibration_error_p0',
                                               'calibration_error_p1_not_found', 'calibration_error_p1_too_close',
                                               'calibration_error_p2_too_small', 'calibration_error_p2_not_found',
                                               'calibration_lost']),
        number('alarm_mask', 0x0201, 0x001d, 0x18)],
    # lib/develco.ts `faultStatus`: Binary Input Reliability (no fault, unreliable, process
    # error) and the fault flag (StatusFlags exactly 1), reported as its configure sets up.
    ('develco.ts', 'faultStatus'): [
        choice('reliability', 0x000f, 0x0067, 0x30, {'no_fault_detected': 0, 'unreliable_other': 7,
                                                     'process_error': 8}, reporting=[0, 65000, 0]),
        flag('fault', 0x000f, 0x006f, 0x18, reporting=[0, 65000, 0])],
    # schneider_electric.ts `fixedLoadDemand` (Metering 0x4510, uint24, Schneider code: the load
    # the heater reports as its demand while heating) and `runningStateFromPower` (heat while the
    # demand is above 0).
    ('schneider_electric.ts', 'fixedLoadDemand'): [number('fixed_load_demand', 0x0702, 0x4510, 0x22, None, 'W',
                                                          code=SCHNEIDER, write=True)],
    ('schneider_electric.ts', 'runningStateFromPower'): [
        setting('running_state', 0x0702, 0x0400, 0x2a, 'at_least', threshold=1, names=['heat', 'idle'])],
    # bituo_technik.ts `phase_energy`: Metering CurrentTier1-3SummationDelivered and Received as
    # each phase's consumed and produced energy, which the device's multiplier and divisor scale
    # (src/app_measurement.rs reads them from the endpoint's metering capability).
    ('bituo_technik.ts', 'phase_energy'): [
        setting(f'{kind}energy_phase_{phase}', 0x0702, 0x0100 + 2 * i + received, 0x25, 'metered', unit='kWh')
        for i, phase in enumerate('abc') for received, kind in ((0, ''), (1, 'produced_'))],
    # bacchus.ts `timeHHMM`: Time cluster attributes kept as seconds and shown as "HH:MM".
    ('bacchus.ts', 'timeHHMM'): lambda definition, endpoints: [
        setting(m.group(1), 0x000a, {'localTime': 0x0007, 'dstStart': 0x0003, 'dstEnd': 0x0004}[m.group(2)], 0x23,
                'day_time', write=m.group(3) == 'ALL')
        for m in re.finditer(r'timeHHMM\(\{\s*name:\s*"(\w+)",\s*cluster:\s*"genTime",\s*attribute:\s*"(\w+)",'
                             r'[^{}]*?access:\s*"(\w+)"', definition)],
    # sunricher.ts `setModel`: a device's model ID written into Basic 0x0005 (char string), which
    # some ZG9030A-MW drivers left as HK-DIM in manufacturing; written only.
    ('sunricher.ts', 'setModel'): [
        setting('model', 0x0000, 0x0005, 0x42, 'steps', write=True,
                options=[[name, None, [[0x0000, 0x0005, 0x42, f'{len(name):02x}' + name.encode().hex()]]]
                         for name in ('HK-DIM', 'ZG9030A-MW')])],
    # leviton.ts `on_off_via_brightness`: the dimmer's state from its level (ON above 0).
    ('leviton.ts', 'on_off_via_brightness'): [setting('state', 0x0008, 0x0000, 0x20, 'at_least', threshold=1,
                                                      names=['ON', 'OFF'])],
    # lixee.ts `fzZiPulses` and `tzSeMetering`: the pulse counter's own unit, multiplier and divisor
    # (Metering 0x0300-0x0302), named as upstream names them.
    ('lixee.ts', 'fzZiPulses'): [
        choice('unitOfMeasure', 0x0702, 0x0300, 0x30, ['kWh', 'm3', 'ft3', 'ccf', 'US gl', 'IMP gl', 'BTUs', 'L (litre)',
                                                      'kPA (jauge)', 'kPA (absolu)', 'kPA (absolu)', 'sans unité', 'MJ',
                                                      'kVar'], write=True),
        number('multiplier', 0x0702, 0x0301, 0x22, write=True),
        number('divisor', 0x0702, 0x0302, 0x22, write=True)],
    # streda.ts `doorbell`: the buzzer sounds once on an On/Off On command to endpoint 6.
    ('streda.ts', 'doorbell'): [command('doorbell', 0x0006, 0x01, [('ring', 0)], endpoint=6)],
    # slacky_diy.ts `features_sensors`: Thermostat User Interface 0xF009 (enum8), written only.
    ('slacky_diy.ts', 'features_sensors'): [choice('features_sensors', 0x0204, 0xf009, 0x30,
                                                   {'co2_forced_calibration': 1, 'co2_factory_reset': 2,
                                                    'bind_reset': 3}, **WRITE_ONLY)],
}


# tuya.ts `ts0216_siren`, `ts0216_volume` and `ts0216_duration` (IAS WD) on the Woox R7051 and
# Cleverio SA100 sirens: the duration is MaxDuration, the volume 0x0002 kept as 100 - 0.9 x
# volume (`mapNumberRange(value, 0, 100, 100, 10)`, read back the same way) and the alarm 0xF000
# not zero. The writers come first, so a written setting keeps its write access. The TS0216
# definition is left out: it matches by model alone, and its _TYZB01_sbpc1zrb variant keeps the
# volume on another range.
TS0216_VOLUME = setting('volume', 0x0502, 0x0002, 0x20, 'affine', scale=-0.9, offset=100.0, valueMin=0,
                        valueMax=100, unit='%')
TS0216_DURATION = number('duration', 0x0502, 0x0000, 0x21, None, 's')
for siren_file in ('woox.ts', 'cleverio.ts'):
    CONVERTERS[(siren_file, 'ts0216_volume')] = [{**TS0216_VOLUME, 'write': True}]
    CONVERTERS[(siren_file, 'ts0216_duration')] = [{**TS0216_DURATION, 'write': True}]
    CONVERTERS[(siren_file, 'ts0216_siren')] = [TS0216_DURATION, TS0216_VOLUME,
                                                setting('alarm', 0x0502, 0xf000, 0x20, 'at_least', threshold=1)]


def pushok_status(definition, endpoints):
    """pushok.ts `valveStatus`: Multistate Input present value read as the valve status; a call
    may extend the lookup (the POK001's offline and blocked states)."""
    lookup = {'OFF': 0, 'ON': 1, 'MOVING': 2, 'STUCK': 3}
    call = re.search(r'valveStatus\(\{\s*lookup:\s*\{([^{}]*)\}', definition)
    if call:
        lookup = {k: int(v) for k, v in re.findall(r'"?(\w+)"?\s*:\s*(\d+)', call.group(1))}
    return [choice('status', 0x0012, 0x0055, 0x21, lookup)]


CONVERTERS[('pushok.ts', 'valveStatus')] = pushok_status
# lixee.ts `tzSeMetering` writes the settings `fzZiPulses` reads.
CONVERTERS[('lixee.ts', 'tzSeMetering')] = CONVERTERS[('lixee.ts', 'fzZiPulses')]


def names_in(definition):
    """Every device-file or library converter and helper a definition names: converters of a
    local or vendor object (`fzLocal.x`, `tzLocal.x`, `fzLegrand.x`, `develco.fz.x`) and helper
    calls (`x(`, `heimanExtend.x(`). Library converters of the generic `fz`/`tz` modules and
    Tuya's are not device-file converters."""
    found = set(re.findall(r'\b(?:fzLocal|tzLocal|fz[A-Z]\w*|tz[A-Z]\w*|\w+_fz|\w+_tz)\.(\w+)\b', definition))
    found |= set(re.findall(r'(?<![\w.])(?!tuya\b|legacy\b)\w+\.(?:fz|tz|fromZigbee|toZigbee)\.(\w+)\b', definition))
    found |= set(re.findall(r'(?<![\w.])(\w+)\(', definition))
    found |= set(re.findall(r'\b\w+(?:Extend|Local|_extend|_local)\.(\w+)\(', definition))
    # The Tuya library's IAS WD siren converters.
    found |= set(re.findall(r'\btuya\.(?:fz|tz)\.(ts0216_\w+)', definition))
    # A device file's own converters named bare in a converter list (lixee.ts `fzZiPulses`).
    for field in ('fromZigbee', 'toZigbee'):
        listed = re.search(r'\b' + field + r':\s*\[([^\]]*)\]', definition)
        if listed:
            found |= {item.strip() for item in listed.group(1).split(',') if re.fullmatch(r'\s*\w+\s*', item)}
    return found


def converter_settings(path, definition, endpoints):
    """The entries and converter names of `CONVERTERS` a definition in `path` uses; a function
    that finds nothing in the definition transcribes nothing."""
    entries, done = [], []
    listed = names_in(definition)
    for (file, name), value in CONVERTERS.items():
        if file != path or name not in listed:
            continue
        more = value(definition, endpoints) if callable(value) else [dict(e) for e in value]
        if more:
            entries += more
            done.append(name)
    return entries, done
