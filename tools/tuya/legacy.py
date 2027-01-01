"""Legacy Tuya datapoint converters transcribed as datapoint tables.

Used by tools/tuya/import_converters.py. zigbee-herdsman-converters (MIT, commit fff5ded,
src/lib/legacy.ts) keeps converters written before `meta.tuyaDatapoints`: a fromZigbee
converter (`legacy.fz.<name>`) decodes datapoints by number in a switch statement and toZigbee
converters (`legacy.tz.<name>`) write them, each for the keys it lists. Each entry here is a
hand transcription of one fromZigbee converter into the table kinds of tools/tuya/inline.py:
per datapoint the property, its conversion and, for a written property, the toZigbee converter
that writes it with its wire type. A toZigbee converter's keys are writable whether or not an
expose offers them, as upstream accepts every listed key; a key it writes through another
datapoint than the one that reports the property, or with another conversion, is a write alias.

Converters whose meaning depends on the manufacturer name (`meta.device.manufacturerName`)
take it as an argument; the importer splits a definition into one table entry per distinct
result. Behaviour these tables cannot hold (timers that clear a state, values Zigbee2MQTT keeps
in its own state, composite options, raw writes) is not transcribed, so definitions using those
converters stay partly supported.
"""
import re

import inline

RAW = {'kind': 'raw'}


def number(divisor=1.0, **kw):
    conv = inline.number(divisor, **kw)
    conv.pop('write')
    return conv


def lookup(entries, fallback=None):
    conv = {'kind': 'lookup', 'entries': [list(e) for e in entries]}
    if fallback is not None:
        conv['fallback'] = fallback
    return conv


def equals(value):
    return {'kind': 'equals', 'value': value}


def among(yes, known=()):
    return {'kind': 'among', 'yes': list(yes), 'known': list(known)}


def scaled(lo, hi, device_lo, device_hi):
    """A property range [lo, hi] mapped onto the device range, rounded (`mapNumberRange`)."""
    return {'kind': 'range', 'range': [lo, hi, device_lo, device_hi]}


INVERT = {'kind': 'invert'}
NONZERO = {'kind': 'nonzero'}
ON_OFF = [['ON', 1], ['OFF', 0]]


def many(*subs):
    return {'kind': 'many', 'subs': list(subs)}


def sub(name, conv, unit=''):
    return inline.sub(name, conv, unit)


def dp(number_, name, conv, writer=None, wire=None, unit='', alias=False):
    """One datapoint entry. `writer` names the toZigbee converter that writes it (with `wire`,
    the datapoint type it sends); `alias` marks a write that never decodes."""
    out = {'dp': number_, 'name': name, **conv, 'write': wire if writer else None}
    if writer:
        out['writer'] = writer
    if unit:
        out['unit'] = unit
    if alias:
        out['alias'] = True
    return out


# legacy.ts `tuya_switch` with `tuya_switch_state`: datapoints 1-6 are the switches named l1-l6
# in a multi-endpoint definition's endpoint map, datapoint 1 the only one otherwise.
def tuya_switch(definition, manufacturer):
    if re.search(r'multiEndpoint:\s*true', definition):
        m = re.search(r'\bendpoint:\s*\([^)]*\)\s*=>\s*(?:\{\s*return\s+)?\(?\{([^{}]*)\}', definition)
        names = re.findall(r'\b(l[1-6])\s*:\s*\d+', m.group(1)) if m else []
        return [dp(int(n[1]), f'state_{n}', lookup(ON_OFF), 'tuya_switch_state', 'bool') for n in names] or None
    return [dp(1, 'state', lookup(ON_OFF), 'tuya_switch_state', 'bool')]


# `tuya_water_leak`: datapoint 101 (`dataPoints.waterLeak`) as the leak state.
def tuya_water_leak(definition, manufacturer):
    return [dp(101, 'water_leak', RAW)]


# `moes_switch`: datapoints 14 and 15 (`moesSwitchPowerOnBehavior`, `moesSwitchIndicateLight`)
# as the `moesSwitch` lookups, written as enum datapoints by `legacy.tz.moes_switch`.
def moes_switch(definition, manufacturer):
    return [dp(14, 'power_on_behavior', lookup([['off', 0], ['on', 1], ['previous', 2]]), 'moes_switch', 'enum'),
            dp(15, 'indicate_light', lookup([['off', 0], ['switch', 1], ['position', 2], ['freeze', 3]]),
               'moes_switch', 'enum')]


# `TS0222`: illuminance (2) and battery (4).
def ts0222(definition, manufacturer):
    return [dp(2, 'illuminance', RAW, unit='lx'), dp(4, 'battery', RAW, unit='%')]


# `ZMRM02`: battery on 10; any other datapoint is a button whose value 0, 1 or 2 is a single,
# double or hold press (`button_<dp>_<press>`), for the six buttons the definition exposes.
def zmrm02(definition, manufacturer):
    presses = [dp(b, 'action', lookup([[f'button_{b}_{p}', i] for i, p in enumerate(('single', 'double', 'hold'))]))
               for b in range(1, 7)]
    return presses + [dp(10, 'battery', RAW, unit='%')]


# `tuya_remote`: the same presses named `<dp>_<press>` for buttons 1-6, battery on 10.
def tuya_remote(definition, manufacturer):
    presses = [dp(b, 'action', lookup([[f'{b}_{p}', i] for i, p in enumerate(('single', 'double', 'hold'))]))
               for b in range(1, 7)]
    return presses + [dp(10, 'battery', RAW, unit='%')]


# `SA12IZL`: smoke while state (1) is 0, battery (15), silence siren (16, a Boolean written by
# `SA12IZL_silence_siren`) and the alarm enable (20: 0 is true), written as an enum by
# `SA12IZL_alarm` (true 0, false 1).
def sa12izl(definition, manufacturer):
    return [dp(1, 'smoke', equals(0)), dp(15, 'battery', RAW, unit='%'),
            dp(16, 'silence_siren', RAW, 'SA12IZL_silence_siren', 'bool'),
            dp(20, 'alarm', INVERT, 'SA12IZL_alarm', 'enum')]


# `R7049_status` (Woox smoke alarm): smoke while 1 is false, the test alarm (8) and its result
# (9), the fault alarm (11), battery level (14, with battery_low at 0), silence siren (16) and
# the alarm enable (20: 0 is true).
def r7049_status(definition, manufacturer):
    return [dp(1, 'smoke', INVERT), dp(8, 'test_alarm', RAW, 'R7049_testAlarm', 'bool'),
            dp(9, 'test_alarm_result', lookup([['checking', 0], ['check_success', 1], ['check_failure', 2], ['others', 3]])),
            dp(11, 'fault_alarm', NONZERO),
            dp(14, 'datapoint_14', many(sub('battery_level', lookup([['low', 0], ['middle', 1], ['high', 2]])),
                                         sub('battery_low', equals(0)))),
            dp(16, 'silence_siren', RAW, 'R7049_silenceSiren', 'bool'),
            dp(20, 'alarm', INVERT, 'R7049_alarm', 'enum')]


# `woox_R7060` (irrigation control, active status reports): the valve state on 102 (2 is OFF,
# anything else ON) and battery on 101. The valve is switched through On/Off (`tz.on_off`).
def woox_r7060(definition, manufacturer):
    return [dp(102, 'state', lookup([['OFF', 2]], 'ON')), dp(101, 'battery', RAW, unit='%')]


# `hpsz` (presence sensor): presence while 1 is 1, presence and absence durations in minutes
# (101, 102) and the LED state (103), a Boolean written by `legacy.tz.hpsz`.
def hpsz(definition, manufacturer):
    return [dp(1, 'presence', equals(1)), dp(101, 'duration_of_attendance', RAW, unit='min'),
            dp(102, 'duration_of_absence', RAW, unit='min'), dp(103, 'led_state', RAW, 'hpsz', 'bool')]


CHECKING = [['checking', 0], ['check_success', 1], ['check_failure', 2], ['others', 3]]


# `tuya_alecto_smoke`: smoke state (1), smoke value (2), self check (8) and its result (9), smoke
# test (11), lifecycle (12), battery state (14) and percentage (15), silence (16); self check
# and silence are Booleans written by `legacy.tz.tuya_alecto_smoke`.
def tuya_alecto_smoke(definition, manufacturer):
    return [dp(1, 'smoke_state', lookup([['alarm', 0], ['normal', 1]])), dp(2, 'smoke_value', RAW),
            dp(8, 'self_checking', RAW, 'tuya_alecto_smoke', 'bool'), dp(9, 'checking_result', lookup(CHECKING)),
            dp(11, 'smoke_test', RAW), dp(12, 'lifecycle', RAW),
            dp(14, 'battery_state', lookup([['low', 0], ['middle', 1], ['high', 2]])),
            dp(15, 'battery', RAW, unit='%'), dp(16, 'silence', RAW, 'tuya_alecto_smoke', 'bool')]


# `tuya_air_quality`: temperature (18, tenths; upstream subtracts 0xFFFF above 0x2000, which is
# one tenth off the 16-bit two's complement the device sends, so a negative reading is read as
# the signed value), humidity (19, tenths), VOC (21), formaldehyde (20), and two datapoints
# whose meaning depends on the manufacturer name: 22 (CO2 on the air house keepers and two
# boxes, formaldehyde otherwise) and 2 (PM2.5 on the house keepers, where values above 1,000
# are no reading; formaldehyde in hundredths, formaldehyde, or CO2 otherwise).
DWCARSAT = ('_TZE200_dwcarsat', '_TZE204_dwcarsat')


def tuya_air_quality(definition, manufacturer):
    co2_on_22 = manufacturer in DWCARSAT + ('_TZE200_ryfmq5rl', '_TZE200_mja3fuja')
    out = [dp(18, 'temperature', number(10.0, signed16=True), unit='°C'),
           dp(19, 'humidity', number(10.0), unit='%'),
           dp(22, 'co2', RAW, unit='ppm') if co2_on_22 else dp(22, 'formaldehyd', RAW, unit='µg/m³')]
    if manufacturer in DWCARSAT:
        out.append(dp(2, 'pm25', number(1.0, low=-(2 ** 31), high=1000), unit='µg/m³'))
    elif manufacturer == '_TZE200_ryfmq5rl':
        out.append(dp(2, 'formaldehyd', number(100.0), unit='µg/m³'))
    elif manufacturer == '_TZE200_mja3fuja':
        out.append(dp(2, 'formaldehyd', RAW, unit='µg/m³'))
    else:
        out.append(dp(2, 'co2', RAW, unit='ppm'))
    out.append(dp(21, 'voc', number(10.0) if manufacturer == '_TZE200_ryfmq5rl' else RAW, unit='ppb'))
    out.append(dp(20, 'formaldehyd', RAW, unit='µg/m³'))
    return out


# `tuya_CO`: carbon monoxide in hundredths of a ppm (2) and the alarm (1: true is OFF).
def tuya_co(definition, manufacturer):
    return [dp(1, 'carbon_monoxide', lookup([['OFF', 1], ['ON', 0]])), dp(2, 'co', number(100.0), unit='ppm')]


MS_O_SENSITIVITY = [['sensitive', 0], ['normal', 1], ['cautious', 2]]
MS_V_SENSITIVITY = [['speed_priority', 0], ['normal_priority', 1], ['accuracy_priority', 2]]
MS_MODE = [['general_model', 0], ['temporaty_stay', 1], ['basic_detection', 2], ['sensor_test', 3]]


# `tuya_motion_sensor` (`msLookups`): occupancy (1), sensitivities (101, 102), vacancy delay
# (103), mode (104), vacant confirm time (105), reference luminance (106), luminance
# preferences (107, 108), luminance level (109) and the LED (110, 0 is ON); the settings are
# written by `legacy.tz.tuya_motion_sensor`.
def tuya_motion_sensor(definition, manufacturer):
    w = 'tuya_motion_sensor'
    return [dp(1, 'occupancy', among([1], [0, 1])),
            dp(101, 'v_sensitivity', lookup(MS_V_SENSITIVITY), w, 'enum'),
            dp(102, 'o_sensitivity', lookup(MS_O_SENSITIVITY), w, 'enum'),
            dp(103, 'vacancy_delay', RAW, w, 'value', unit='s'), dp(104, 'mode', lookup(MS_MODE), w, 'enum'),
            dp(105, 'vacant_confirm_time', RAW), dp(106, 'reference_luminance', RAW),
            dp(107, 'light_on_luminance_prefer', RAW, w, 'value'),
            dp(108, 'light_off_luminance_prefer', RAW, w, 'value'), dp(109, 'luminance_level', RAW),
            dp(110, 'led_status', lookup([['ON', 0], ['OFF', 1]]), w, 'enum')]


# `tuya_smart_vibration_sensor`: contact while 1 is false, battery (3) and vibration (10).
def tuya_smart_vibration_sensor(definition, manufacturer):
    return [dp(1, 'contact', INVERT), dp(3, 'battery', RAW, unit='%'), dp(10, 'vibration', NONZERO)]


# `tm081`: contact while 1 is not true, battery (2).
def tm081(definition, manufacturer):
    return [dp(1, 'contact', INVERT), dp(2, 'battery', RAW, unit='%')]


SELF_TEST = CHECKING + [['comm_fault', 4], ['radar_fault', 5]]


# `tuya_smart_human_presense_sensor`: presence (1), radar sensitivity (2), minimum and maximum
# range and target distance in centimetres (3, 4, 9), self test (6), detection delay and
# fading time in tenths of a second (101, 102), CLI (103) and illuminance (104); the five
# settings are written by `legacy.tz.tuya_smart_human_presense_sensor` as values multiplied
# back.
def tuya_smart_human_presense_sensor(definition, manufacturer):
    w = 'tuya_smart_human_presense_sensor'
    return [dp(1, 'presence', among([1], [0, 1])), dp(2, 'radar_sensitivity', RAW, w, 'value'),
            dp(3, 'minimum_range', number(100.0), w, 'value', unit='m'),
            dp(4, 'maximum_range', number(100.0), w, 'value', unit='m'),
            dp(6, 'self_test', lookup(SELF_TEST)), dp(9, 'target_distance', number(100.0), unit='m'),
            dp(101, 'detection_delay', number(10.0), w, 'value', unit='s'),
            dp(102, 'fading_time', number(10.0), w, 'value', unit='s'), dp(103, 'cli', RAW),
            dp(104, 'illuminance', RAW, unit='lx')]


BATTERY_LEVEL = [['low', 0], ['middle', 1], ['high', 2]]


# `tuya_temperature_humidity_sensor`: temperature (1, tenths, read as a signed value; see
# `tuya_air_quality`), humidity (2, tenths on _TZE200_bjawzodf and _TZE200_zl1kmjqx), battery
# level (3, battery_low at 0) and battery (4).
def tuya_temperature_humidity_sensor(definition, manufacturer):
    tenths = manufacturer in ('_TZE200_bjawzodf', '_TZE200_zl1kmjqx')
    return [dp(1, 'temperature', number(10.0, signed16=True), unit='°C'),
            dp(2, 'humidity', number(10.0) if tenths else RAW, unit='%'),
            dp(3, 'datapoint_3', many(sub('battery_level', lookup(BATTERY_LEVEL)), sub('battery_low', equals(0)))),
            dp(4, 'battery', RAW, unit='%')]


ALARM_STATES = [['lower_alarm', 0], ['upper_alarm', 1], ['canceled', 2]]


# `nous_lcd_temperature_humidity_sensor`: temperature (1, tenths), humidity (2), battery (4),
# display unit (9), alarm limits (10-13, temperatures in tenths), alarm states (14, 15), report
# intervals (17, 18) and sensitivities (19 in tenths, 20), written by
# `legacy.tz.nous_lcd_temperature_humidity_sensor` (temperatures times ten, rounded).
def nous_lcd(definition, manufacturer):
    w = 'nous_lcd_temperature_humidity_sensor'
    return [dp(1, 'temperature', number(10.0), unit='°C'), dp(2, 'humidity', RAW, unit='%'),
            dp(4, 'battery', RAW, unit='%'),
            dp(9, 'temperature_unit_convert', lookup([['celsius', 0], ['fahrenheit', 1]]), w, 'enum'),
            dp(10, 'max_temperature', number(10.0), w, 'value', unit='°C'),
            dp(11, 'min_temperature', number(10.0), w, 'value', unit='°C'),
            dp(12, 'max_humidity', number(1.0), w, 'value', unit='%'),
            dp(13, 'min_humidity', number(1.0), w, 'value', unit='%'),
            dp(14, 'temperature_alarm', lookup(ALARM_STATES)), dp(15, 'humidity_alarm', lookup(ALARM_STATES)),
            dp(17, 'temperature_report_interval', RAW, w, 'value', unit='min'),
            dp(18, 'humidity_report_interval', RAW, w, 'value', unit='min'),
            dp(19, 'temperature_sensitivity', number(10.0), w, 'value', unit='°C'),
            dp(20, 'humidity_sensitivity', RAW, w, 'value', unit='%')]


# `tuya_illuminance_temperature_humidity_sensor`: battery (3), illuminance (7), temperature (8,
# tenths) and humidity (9).
def tuya_illuminance_temperature_humidity_sensor(definition, manufacturer):
    return [dp(3, 'battery', RAW, unit='%'), dp(7, 'illuminance', RAW, unit='lx'),
            dp(8, 'temperature', number(10.0), unit='°C'), dp(9, 'humidity', RAW, unit='%')]


# `tuya_illuminance_sensor`: brightness state (1) and illuminance (2).
def tuya_illuminance_sensor(definition, manufacturer):
    return [dp(1, 'brightness_state', lookup([['low', 0], ['middle', 1], ['high', 2], ['strong', 3]])),
            dp(2, 'illuminance', RAW, unit='lx')]


# `SLUXZB`: brightness level (1), illuminance (2) and battery (4).
def sluxzb(definition, manufacturer):
    return [dp(1, 'brightness_level', lookup([['low', 0], ['middle', 1], ['high', 2]])),
            dp(2, 'illuminance', RAW, unit='lx'), dp(4, 'battery', RAW, unit='%')]


POWER_TYPE = [['battery_full', 0], ['battery_high', 1], ['battery_medium', 2], ['battery_low', 3], ['usb', 4]]
POWER = many(sub('power_type', lookup(POWER_TYPE)), sub('battery_low', equals(3)))
# The melody is written as an enum of its number ("1" to "18", as exposed).
MELODIES = lookup([[str(n), n] for n in range(1, 19)])


# `neo_nas_pd07`: occupancy (101), power type (102), tamper (103), temperature (104, tenths),
# humidity (105), display scale (106: true is °C), alarm limits (107-110), two unnamed flags
# (111, 112) and the alarm state (113); `legacy.tz.neo_nas_pd07` writes the limits as values
# and the scale and flags as Booleans.
def neo_nas_pd07(definition, manufacturer):
    w = 'neo_nas_pd07'
    return [dp(101, 'occupancy', NONZERO), dp(102, 'datapoint_102', POWER), dp(103, 'tamper', NONZERO),
            dp(104, 'temperature', number(10.0), unit='°C'), dp(105, 'humidity', RAW, unit='%'),
            dp(106, 'temperature_scale', lookup([['°C', 1], ['°F', 0]]), w, 'bool'),
            dp(107, 'temperature_min', RAW, w, 'value', unit='°C'), dp(108, 'temperature_max', RAW, w, 'value', unit='°C'),
            dp(109, 'humidity_min', RAW, w, 'value', unit='%'), dp(110, 'humidity_max', RAW, w, 'value', unit='%'),
            dp(111, 'unknown_111', lookup(ON_OFF), w, 'bool'), dp(112, 'unknown_112', lookup(ON_OFF), w, 'bool'),
            dp(113, 'alarm', lookup([['over_temperature', 0], ['over_humidity', 1], ['below_min_temperature', 2],
                                     ['below_min_humdity', 3], ['off', 4]]))]


# `neo_t_h_alarm`: power type (101), melody (102), duration (103, seconds), alarm (104),
# temperature (105, tenths), humidity (106), alarm limits (107-110), temperature and humidity
# alarms (113, 114) and volume (116: 0 high, 2 low), all written by `legacy.tz.neo_t_h_alarm`.
def neo_t_h_alarm(definition, manufacturer):
    w = 'neo_t_h_alarm'
    return [dp(101, 'datapoint_101', POWER), dp(102, 'melody', MELODIES, w, 'enum'),
            dp(103, 'duration', RAW, w, 'value', unit='s'), dp(104, 'alarm', RAW, w, 'bool'),
            dp(105, 'temperature', number(10.0), unit='°C'), dp(106, 'humidity', RAW, unit='%'),
            dp(107, 'temperature_min', RAW, w, 'value', unit='°C'), dp(108, 'temperature_max', RAW, w, 'value', unit='°C'),
            dp(109, 'humidity_min', RAW, w, 'value', unit='%'), dp(110, 'humidity_max', RAW, w, 'value', unit='%'),
            dp(113, 'temperature_alarm', RAW, w, 'bool'), dp(114, 'humidity_alarm', RAW, w, 'bool'),
            dp(116, 'volume', lookup([['low', 2], ['medium', 1], ['high', 0]]), w, 'enum')]


# `neo_alarm`: volume (5: 0 low, 2 high), duration (7), alarm (13), battery percentage (15)
# and melody (21), written by `legacy.tz.neo_alarm` except the battery.
def neo_alarm(definition, manufacturer):
    w = 'neo_alarm'
    return [dp(5, 'volume', lookup([['low', 0], ['medium', 1], ['high', 2]]), w, 'enum'),
            dp(7, 'duration', RAW, w, 'value', unit='s'), dp(13, 'alarm', RAW, w, 'bool'),
            dp(15, 'battpercentage', RAW, unit='%'), dp(21, 'melody', MELODIES, w, 'enum')]


# `ZB006X_settings` (Fantem dimmer, active status reports): power supply mode (101), external
# switch type (103), load detection mode (105), external switch status (106), control mode
# (109), load type (112) and dimmability (113); `legacy.tz.ZB006X_settings` writes the switch
# type, detection and control modes as enums with the sendData command.
def zb006x_settings(definition, manufacturer):
    w = 'ZB006X_settings'
    return [dp(101, 'power_supply_mode', lookup([['unknown', 0], ['no_neutral', 1], ['with_neutral', 2]])),
            dp(103, 'switch_type', lookup([['unknown', 0], ['toggle', 1], ['momentary', 2], ['rotary', 3],
                                           ['auto_config', 4]]), w, 'enum'),
            dp(105, 'load_detection_mode', lookup([['none', 0], ['first_power_on', 1], ['every_power_on', 2]]), w, 'enum'),
            dp(106, 'switch_status', RAW),
            dp(109, 'control_mode', lookup([['ext_switch', 0], ['remote', 1], ['both', 2]]), w, 'enum'),
            dp(112, 'load_type', lookup([['unknown', 0], ['resistive_capacitive', 1], ['unknown', 2], ['detecting', 3]])),
            dp(113, 'load_dimmable', lookup([['unknown', 0], ['dimmable', 1], ['not_dimmable', 2]]))]


# `wls100z_water_leak`: a leak while 1 is below 1, battery (4).
def wls100z_water_leak(definition, manufacturer):
    return [dp(1, 'water_leak', equals(0)), dp(4, 'battery', RAW, unit='%')]


# `tuya_dinrail_switch` with `tuya_switch_state`: the relay (1, a Boolean), energy (17,
# hundredths of a kWh), current (18, mA), power (19, tenths of a W) and voltage (20, tenths).
def tuya_dinrail_switch(definition, manufacturer):
    return [dp(1, 'state', lookup(ON_OFF), 'tuya_switch_state', 'bool'),
            dp(17, 'energy', number(100.0), unit='kWh'), dp(18, 'current', number(1000.0), unit='A'),
            dp(19, 'power', number(10.0), unit='W'), dp(20, 'voltage', number(10.0), unit='V')]


# `tuya_dimmer` with `tuya_dimmer_state` and `tuya_dimmer_level`, for manufacturer names outside
# its two special branches: state (1) and the level (3, 10-1,000) read as brightness 0-254 and
# as the raw level. `tuya_dimmer_level` writes brightness (0-254), brightness_percent and
# brightness_min (0-100 %) mapped onto 0-1,000 and the raw level to datapoint 3, and
# min_brightness and max_brightness (1-255 onto 0-1,000) to datapoints 3 and 5. The
# _TZE200_swaamsoy and earda branches are not transcribed.
EARDA = ('_TZE200_3p5ydos3', '_TZE200_9i9dt8is', '_TZE200_dfxkcots', '_TZE200_w4cryh2i')


def tuya_dimmer(definition, manufacturer):
    if manufacturer == '_TZE200_swaamsoy' or manufacturer in EARDA:
        return None
    w = 'tuya_dimmer_level'
    return [dp(1, 'state', lookup(ON_OFF), 'tuya_dimmer_state', 'bool'),
            dp(3, 'datapoint_3', many(sub('brightness', scaled(0, 254, 10, 1000)), sub('level', RAW))),
            dp(3, 'brightness', scaled(0, 254, 0, 1000), w, 'value', alias=True),
            dp(3, 'brightness_percent', scaled(0, 100, 0, 1000), w, 'value', alias=True),
            dp(3, 'brightness_min', scaled(0, 100, 0, 1000), w, 'value', alias=True),
            dp(3, 'level', scaled(0, 1000, 0, 1000), w, 'value', alias=True),
            dp(3, 'min_brightness', scaled(1, 255, 0, 1000), w, 'value', alias=True),
            dp(5, 'max_brightness', scaled(1, 255, 0, 1000), w, 'value', alias=True)]


# fromZigbee converter name -> builder(definition, manufacturer name or None) returning its
# datapoints, or None when the definition's variant is not transcribed.
CONVERTERS = {
    'tuya_switch': tuya_switch,
    'tuya_water_leak': tuya_water_leak,
    'moes_switch': moes_switch,
    'TS0222': ts0222,
    'ZMRM02': zmrm02,
    'tuya_remote': tuya_remote,
    'SA12IZL': sa12izl,
    'R7049_status': r7049_status,
    'woox_R7060': woox_r7060,
    'hpsz': hpsz,
    'tuya_alecto_smoke': tuya_alecto_smoke,
    'tuya_air_quality': tuya_air_quality,
    'tuya_CO': tuya_co,
    'tuya_motion_sensor': tuya_motion_sensor,
    'tuya_smart_vibration_sensor': tuya_smart_vibration_sensor,
    'tm081': tm081,
    'tuya_smart_human_presense_sensor': tuya_smart_human_presense_sensor,
    'tuya_temperature_humidity_sensor': tuya_temperature_humidity_sensor,
    'nous_lcd_temperature_humidity_sensor': nous_lcd,
    'tuya_illuminance_temperature_humidity_sensor': tuya_illuminance_temperature_humidity_sensor,
    'tuya_illuminance_sensor': tuya_illuminance_sensor,
    'SLUXZB': sluxzb,
    'neo_nas_pd07': neo_nas_pd07,
    'neo_t_h_alarm': neo_t_h_alarm,
    'neo_alarm': neo_alarm,
    'ZB006X_settings': zb006x_settings,
    'wls100z_water_leak': wls100z_water_leak,
    'tuya_dinrail_switch': tuya_dinrail_switch,
    'tuya_dimmer': tuya_dimmer,
}
# toZigbee converters that send with Tuya's sendData command (0x04) instead of dataRequest.
SEND_DATA = {'ZB006X_settings'}


def writers():
    """Every toZigbee converter some transcription writes through."""
    out = set()
    for build in CONVERTERS.values():
        for manufacturer in (None,):
            for d in build('', manufacturer) or []:
                if d.get('writer'):
                    out.add(d['writer'])
    return out
