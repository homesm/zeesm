#!/usr/bin/env python3
"""Build the supported-device index (ui/src/generated/devices.json and zcl/device_index_summary.json).

Source: zigbee-herdsman-converters (MIT). TypeScript definitions are read statically and
never executed. Each definition contributes its identity (model, vendor, description and
the Zigbee model/manufacturer fingerprints) and a support level derived from what zeesm
implements, not from the upstream converter:

  standard      every extend/converter maps to standard ZCL behavior zeesm interprets
  datapoints    a Tuya datapoint device present in zcl/tuya_devices.json
  manufacturer  standard behavior plus manufacturer attributes in zcl/manufacturer_attributes.json
  partial       standard clusters work; listed vendor-specific features are not implemented
  unsupported   the device's function relies on behavior zeesm does not implement

Each device also gets `e`, a bitmask over the index's `features` list: what zeesm offers for
it, from the same sources as its support level (standard extends and exposes it interprets,
and its Tuya datapoints), so the web UI can show and filter by them. Partly supported devices
list only their standard features; unsupported ones list none.

All levels are derived from definitions, not physical tests. Usage:
    import_index.py <converters checkout> [commit]
"""
import json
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

# Modern extends whose behavior is standard ZCL that zeesm interprets or ignores safely.
STANDARD_EXTENDS = {
    'light', 'onOff', 'identify', 'battery', 'temperature', 'humidity', 'illuminance', 'occupancy',
    'pressure', 'iasZoneAlarm', 'electricityMeter', 'windowCovering', 'thermostat', 'lock',
    'soilMoisture', 'deviceTemperature', 'commandsOnOff', 'commandsLevelCtrl', 'commandsColorCtrl',
    'commandsScenes', 'commandsWindowCovering', 'deviceEndpoints', 'forcePowerSource',
    'quirkCheckinInterval', 'bindCluster', 'poll', 'forceDeviceType', 'skipDefaultResponse',
    'setupAttributes', 'setupConfigureForBinding', 'setupConfigureForReporting',
    'setupConfigureForReading', 'ignoreClusterReport', 'linkQuality', 'fan', 'lightingBallast',
    'contact', 'gasMeter', 'co2', 'pm25', 'flow', 'ota', 'quirkAddEndpointCluster', 'energyReset',
    'iasGetPanelStatusResponse', 'iasArmCommandDefaultResponse', 'reconfigureReportingsOnDeviceAnnounce',
    'forceZclVersion', 'addPhilipsGenBasicCluster', 'addPhilipsMsOccupancySensingCluster',
    'electricityMeterPoll', 'occupancyTimeout',
}
# Attribute helpers (numeric/binary/enumLookup/text) on these clusters are standard ZCL.
STANDARD_CLUSTER = re.compile(r'^(gen|ms|hvac|closures|ss|se|lighting|haElectrical|piren|manuSpecific)?')
# Vendor helpers zeesm implements natively (src/vendor_lumi.rs, src/vendor_lumi_reports.rs).
IMPLEMENTED = {'lumi_action_multistate', 'lumiAction', 'lumi_power', 'lumiPower', 'lumiPreventReset', 'lumi_specific', 'lumi_basic', 'iasWarning', 'lockExtend', 'lumi_contact', 'lumi_action', 'lumiElectricityMeter',
               'ikeaArrowClick', 'ikeaConfigureGenPollCtrl', 'tradfriCommandsLevelCtrl', 'ikeaConfigureStyrbar', 'styrbarCommandOn',
               'iasZoneInitiateTestMode',
               # src/app_lumi.rs, src/vendor_lumi.rs: setup and device-requested writes, occupancy
               # timeouts and Lumi readings, older wall-switch rockers and cube gestures.
               'lumiSetEventMode', 'lumiPreventLeave', 'lumi_on_off', 'lumi_action_analog', 'lumi_occupancy',
               'lumi_occupancy_illuminance', 'lumi_illuminance', 'lumi_temperature', 'lumi_pressure',
               'lumiVibration', 'lumiBattery',
               # src/cover.rs: open-percentage and Analog Output coverings, motor state, and
               # motors that report their position on Analog Output (ANALOG_REPORT).
               'lumi_curtain_position', 'lumi_curtain_position_tilt', 'lumi_curtain_status',
               'curtain_position_analog_output',
               'lumiStaticStateAction', 'lumiSlider', 'lumiVoc',
               'lumi_vibration_analog', 'lumi_co2', 'lumi_pm25', 'lumi_action_WXKG01LM', 'lumi_gas_density',
               # IAS smoke alarm with its test bit as the zone's second alarm.
               'lumi_smoke',
               # Command-mode presses of Opple remotes arrive as standard On/Off and Level command
               # events (event mode, written at setup, reports them as buttons instead).
               'lumi_action_on', 'lumi_action_off', 'lumi_action_step', 'lumi_action_move', 'lumi_action_stop',
               'lumi_action_step_color_temp', 'lumi_action_move_color_temp',
               # src/app_lumi.rs: curtain motors whose position is read back after a report, and
               # setup that runs again after a power loss.
               'lumiReadPositionOnReport', 'lumiOutageCountRestoreBindReporting',
               # src/vendor_lumi.rs: door lock events and states, lock cylinder keys.
               'lumi_door_lock_report', 'lumi_door_lock_low_battery', 'lumi_lock_report',
               'lumiAqaraH2EuShutterSwitchAction',
               # src/vendor.rs and src/vendor_lumi.rs: FP1 presence region settings and events.
               'lumi_presence_region_upsert', 'lumi_presence_region_delete', 'lumi_presence_region_events',
               'lumi_gas_sensitivity',
               # The W100's temperature is the standard reading (zeesm keeps no separate
               # local_temperature copy).
               'w100_temperature',
               # src/vendor.rs: the W600 heartbeat flags (battery is a model-scoped entry);
               # src/app_ota.rs: its weekly schedule upload (vendor.upload_schedule).
               'w600Heartbeat', 'w600WeeklySchedule',
               # src/vendor_buttons.rs: device-specific presses and motion (Tuya scene switches
               # and knobs, IKEA motion, dots, media and BILRESA presses, Hue remotes, Sengled,
               # Konke and Third Reality buttons).
               'on_off_action', 'multi_action', 'tradfriOccupancy', 'ikeaDotsClick', 'ikeaMediaCommands',
               'ikeaBilresaDouble', 'hue_dimmer_switch', 'hue_tap_dial', 'sengledSwitchAction', 'konke_action',
               'itcmdr_clicks', 'TS0726_action', 'sihas_action', 'hue_wall_switch', 'hue_smart_button_event',
               # Slacky-DIY Multistate Input presses (`localActionExtend` without reporting) and
               # easyiot numbered presses.
               'localActionExtend', 'easyiot_action',
               # DNCKAT wall switch keys: each relay state report is also a press.
               'DNCKAT_S00X_buttons',
               # SONOFF SNZB-01 and Develco SBTZB-110: On/Off commands named as presses; the
               # Konke scene switch's scene recalls, the Lidl FB20-002's Tuya On and the BTicino
               # K4003C's Binary Input presses; ORVIBO raw cluster 0x0017 presses.
               'ewelink_action', 'command_recall_konke', 'FB20002_on', 'K4003C_binary_input',
               'orvibo_raw_1', 'orvibo_raw_2',
               # Remotes writing the selected scene into Basic 0x4005 (src/vendor_buttons.rs
               # SCENE_WRITE_PRIMITIVE): the tint remotes and Sunricher ZG2858A.
               'tint_scene', 'zg2858A',
               # src/app_measurement.rs: zero readings held back (measurement models' DELAYED_ZERO).
               'TS011F_electrical_measurement',
               # src/measurement_models.rs (tools/devices/generate_measurement_models.py): the
               # bounded measurement polling of Tuya plugs, by fingerprint.
               'electricityMeasurementPoll',
               # Upstream's configure reads the model ID to log a mode change; zeesm reads it at
               # every interview and selects the definition again (src/backends/interview.rs).
               'gledoptoConfigureReadModelID',
               # src/measurement_models.rs DEMAND_MILLI: Schneider sockets' demand in mW.
               'EKO09738_metering',
               # Converters with no effect upstream: zemismart.ts `ignoreTuyaConfigureResponse`
               # drops the raw 0xE000 configure response, which zeesm interprets as nothing either,
               # and sonoff.ts `router_config` builds a result it never returns.
               'ignoreTuyaConfigureResponse', 'router_config',
               # src/vendor_presses.rs: presses reported as attribute values (STREDA rockers,
               # JetHome inputs, ptvo firmware, LeTV keys, SONOFF SNZB-01M and ZBMINIR2, Schneider
               # Wiser keys, Candeo's kinetic hub, Telink remotes, J.XUAN, and the zone statuses
               # of Linxura, zunzunbee and IMOU buttons).
               'rockerButtons', 'multiStateAction', 'ptvo_multistate_action', 'qlwz_letv8key_switch',
               'key_action_event', 'zbminiR2ExternalSwitchActions', 'visaKeyEventNotification',
               'kinetic_rf_button_multi_press', 'TLSR82xxAction', 'WSZ01_on_off_action', 'linxuraButton',
               'fzZunzunbeeSlateSwitchIAS', 'imouAlarmButton',
               # src/vendor_presses.rs: presses sent as commands (Legrand scene remotes, Shelly BLU
               # Button Tough, Heiman scene switch, Siglis zigfred, ADEO remote); SONOFF SNZB-01P and
               # Sber SBDV-00032 presses are the existing eWeLink and Tuya families.
               'command_recall_by_groupid', 'one_button_events', 'one_button_scene_events', 'heiman_scenes',
               'zifgredFromZigbeeButtonEvent', 'adeo_button_65024', 'ewelinkAction', 'tuyaOnOffActionLegacy'}
# Upstream models an implemented helper does not cover in zeesm: the SiHAS DIO-300Z's input
# shares its endpoint with the relay and is not transcribed (src/vendor_buttons.rs); the
# Slacky-DIY TS0001_power configures press reporting, which the press layouts do not, and the
# 8-, 12- and 20-key FreePads need more components than a device profile holds (32).
NOT_IMPLEMENTED_FOR = {'sihas_action': {'DIO-300Z'},
                       'localActionExtend': {'TS0001_power-SlD', 'FreePad-08K-SlD', 'FreePad-12K-SlD',
                                             'FreePad-20K-SlD'}}
# Vendor toZigbee converters that send only standard commands zeesm offers: Legrand's identify
# sends Identify Trigger Effect with the configured effect and colour, then Identify for 10 s;
# `device.identify` sends the Identify command (10 s by default) and the generic `zcl.command`
# sends Trigger Effect.
STANDARD_VENDOR_TZ = {'tzLegrand.identify'}
# Vendor toZigbee converters whose behaviour zeesm has: zemismart.ts `batteryQuery` reads the
# battery by sending Tuya's dataQuery, which `tuya.query` sends (at setup, on its interval and on
# request) to the datapoint device that uses it.
IMPLEMENTED_VENDOR_TZ = {'batteryQuery'}
# Legacy Tuya datapoint converters, with the writers they use, that the datapoint import
# transcribes (tools/tuya/legacy.py): their devices are datapoint devices, and one the import
# leaves out is listed among the definition's skipped converters.
LEGACY_DATAPOINTS = set(helpers['legacy'].CONVERTERS) | helpers['legacy'].writers()


def legacy_datapoints(item):
    m = re.fullmatch(r'legacy\.(?:fz|tz|fromZigbee|toZigbee)\.(\w+)', item.strip())
    return bool(m and m.group(1) in LEGACY_DATAPOINTS)


# Helpers and converters of these definitions whose whole behaviour is standard behaviour zeesm
# has: a standard extend offered only when its cluster is present (third_reality.ts
# `conditionalPressure`, stuckatprototype.ts `whenClusterPresent`), which zeesm's capabilities
# derived from the interviewed clusters already are; the Gewiss shutter's binding and lift
# reporting (`gewissShutterConfigure`), which the cover capability's setup configures; writers
# that pick the standard On/Off, Level or cover command by endpoint or by the device's mode
# (siglis.ts `coverAndLightToZigbee`, legrand.ts `light_state_device_mode_aware`); the Dawon gas
# valve closer's writer, which sends only the standard Off command (`dawondns_only_off`); and the
# Slacky-DIY air monitor's LED brightness, a Move to Level without On/Off that `level.set` sends.
STANDARD_BEHAVIOUR = {('conditionalPressure', '3RAP0149BZ'), ('whenClusterPresent', 'AirCube'),
                      ('gewissShutterConfigure', 'GWA1231'), ('coverAndLightToZigbee', 'ZFP-1A-CH'),
                      ('light_state_device_mode_aware', '067797'), ('dawondns_only_off', 'SG-V100-ZB'),
                      ('led_brightness', 'AirQ_Monitor_S01'),
                      # The Gewiss push button's inline Binary Input converter: its presses
                      # (src/vendor_presses.rs).
                      ('inline_fromZigbee', 'GWA1241'),
                      # Legrand's scene names and the wake-up/sleep switch's centre key, and the
                      # TERNCY LS01's raw presses (its PP01 and SD01 also read motion and a knob
                      # from the same frames); src/vendor_presses.rs.
                      ('scenes', '067767'), ('scenes', '752189'), ('master_switch_center', '752189'),
                      ('terncy_raw', 'TERNCY-LS01'),
                      # yale.ts `solis_action` decodes the standard Operation Event Notification
                      # from frames herdsman cannot parse; zeesm's door lock events read its
                      # source, code and user from the first four payload bytes.
                      ('solis_action', 'SOLIS01'),
                      # yandex.ts `reinterview`: src/app_rejoin.rs interviews these switches again
                      # at every announcement, and automatic setup binds their command endpoints.
                      ('reinterview', 'YNDX_00531'), ('reinterview', 'YNDX_00532'),
                      ('reinterview', 'YNDX_00537'), ('reinterview', 'YNDX_00538')}


# The definitions whose sirens take Start Warning's info byte reversed, which
# src/zcl_semantic.rs `REVERSED_WARNING` lists by their Zigbee model IDs.
REVERSED_WARNING = {'HESZB-120', 'SMSZB-120', 'SIRZB-110', 'SIRZB-111'}


def implemented(name, model):
    return (name in IMPLEMENTED and model not in NOT_IMPLEMENTED_FOR.get(name, ())) or (name, model) in STANDARD_BEHAVIOUR


# The Basic read Tuya firmware needs before it reports (`tuyaMagicPacket`): zeesm sends it at
# the interview of every device `crate::tuya::is_tuya` recognises, so a definition is covered
# when each of its fingerprints is one.
TUYA_MAGIC = 'tuyaMagicPacket'


def tuya_base_gaps(call, imported):
    """`tuyaBase({...})` options zeesm does not implement for a definition. For an imported
    datapoint definition the importer records them (tools/tuya/import_converters.py
    `base_options`): zeesm implements the datapoints, the time epoch, the configure query, the
    time pushes, announcement and interval queries and the Basic binding. Without a datapoint
    definition zeesm answers time requests from 1970 and runs none of these behaviours, and
    `forceTimeUpdates` without an epoch sends nothing upstream either. Zigbee2MQTT's firmware
    ID built from the MCU version is a display string and not counted."""
    if imported:
        return []
    body = re.search(r'tuyaBase\(\s*\{(.*)\}\s*\)', call, re.S)
    options = dict(re.findall(r'(\w+)\s*:\s*([^,]+)', body.group(1))) if body else {}
    epoch = options.get('timeStart', '').strip().strip('"')
    gaps = []
    for key, value in options.items():
        value = value.strip()
        if key == 'timeStart' and epoch != '1970':
            gaps.append('tuyaBase.timeStart')
        elif key == 'forceTimeUpdates' and epoch:
            gaps.append('tuyaBase.forceTimeUpdates')
        elif key in ('queryOnConfigure', 'queryOnDeviceAnnounce', 'queryIntervalSeconds', 'bindBasicOnConfigure', 'dp'):
            gaps.append('tuyaBase.' + key)
        elif key not in ('timeStart', 'forceTimeUpdates'):
            gaps.append('tuyaBase.' + key)
    return gaps


def is_tuya(model, manufacturer):
    """src/tuya.rs `is_tuya`: manufacturer names starting `_TZ` or `_TY`, or Tuya model IDs (`TS`
    and four characters starting with a digit)."""
    return (manufacturer or '').startswith(('_TZ', '_TY')) or bool(re.fullmatch(r'TS\d[0-9A-Za-z]{3}', model))
# Helpers transcribed by hand as several settings: counted through HELPERS.
# Legacy fromZigbee converters that map onto standard behavior zeesm implements.
STANDARD_FZ = re.compile(
    r'^(on_off|brightness|level_config|color_colortemp|color_config|temperature|humidity|illuminance|'
    r'occupancy|battery|ias_|metering|electrical_measurement|command_|power_source|identify|lock|'
    r'thermostat|cover_position_tilt|fan|pressure|co2|pm25|ignore_|linkquality|device_temperature|'
    r'soil_moisture|checkin_presence|power_on_behavior|meter_identification|genOnOff|'
    r'occupancy_with_timeout|basic|scenes|groups|ota|cover|lighting_ballast|flow|formaldehyde|'
    r'restorable_brightness|on_off_skip_duplicate_transaction|electrical_measurement_bulk|'
    r'metering_datareport|thermostat_weekly_schedule|hvac_user_interface|elko|poll_check_in)'
)


def call_names(body):
    """Function names called in an `extend` list, e.g. `m.light` -> `light`, also when the call
    gives type arguments (`m.binary<"cluster", Type>(...)`), whose commas separate no items."""
    names = []
    body = re.sub(r'(?<=\w)<(?:[^<>()]|<[^<>()]*>)*>(?=\s*\()', '', body)
    for item in elements(body):
        m = re.match(r'(?:\.\.\.)?\s*([\w.]+)\s*\(', item)
        if m:
            names.append((m.group(1).split('.')[-1], item))
        elif re.fullmatch(r'[\w.]+', item):
            names.append((item.split('.')[-1], item))
    return names


def cluster_of(call):
    m = re.search(r'\bcluster:\s*"([^"]+)"', call)
    if m:
        return m.group(1)
    m = re.search(r'\bcluster:\s*(0x[0-9a-fA-F]+|\d+)', call)
    return m.group(1) if m else None


def standard_cluster(name):
    if name is None:
        return False
    if re.fullmatch(r'0x[0-9a-fA-F]+|\d+', name):
        return int(name, 0) < 0xfc00
    return not name.startswith(('manuSpecific', 'custom', 'manu')) and bool(
        re.match(r'(gen|ms|hvac|closures|ss|se|lighting|haElectrical|haMeter|haDiagnostic|pi|telecom)', name))


def classify(definition, tuya_models, vendor_models, model, pairs=()):
    # Green Power devices (fingerprinted as GreenPower_<DeviceID>) work only through the Green
    # Power sink; their GPD command converters are the whole device.
    if re.search(r'modelID:\s*"GreenPower_', definition):
        names = []
        for field in ('fromZigbee', 'extend'):
            found = re.search(r'\b' + field + r':\s*\[', definition)
            if found:
                start = found.end() - 1
                names += [n for n, _ in call_names(definition[start + 1:match_bracket(definition, start)])]
        missing = sorted({n for n in names if n not in GREEN_POWER})
        return ('unsupported' if missing or not names else 'standard'), missing
    missing = []
    covered = model in vendor_models
    extend = re.search(r'\bextend:\s*\[', definition)
    if extend:
        start = extend.end() - 1
        for name, call in call_names(definition[start + 1:match_bracket(definition, start)]):
            # Sirens that expect a bit-reversed warning payload: the models src/zcl_semantic.rs
            # `REVERSED_WARNING` names get the reversed info byte.
            if name == 'iasWarning' and re.search(r'reversePayload:\s*true', call):
                if model not in REVERSED_WARNING:
                    missing.append('iasWarningReversePayload')
                continue
            if name in STANDARD_EXTENDS or implemented(name, model) or name in STANDARD_WRAPPERS:
                continue
            if name == TUYA_MAGIC and pairs and all(is_tuya(z, m) for z, m in pairs):
                continue
            # Local-epoch Time answers for Aqara models (src/backends/indication.rs); the
            # Unix-epoch variant is not implemented.
            if name == 'customTimeResponse' and '"2000_LOCAL"' in call:
                continue
            # Single-attribute library helpers count only when the import kept them.
            if name in HELPERS.get(model, ()):
                continue
            # Cluster declarations only describe frames other helpers use; they add no behavior.
            if name == 'deviceAddCustomCluster' or re.fullmatch(r'add\w*Cluster\w*', name) or name in DECLARATIONS:
                continue
            if name in ('numeric', 'binary', 'enumLookup', 'text', 'actionEnumLookup'):
                if standard_cluster(cluster_of(call)):
                    continue
                missing.append(name if model not in vendor_models else '')
                continue
            # Tuya's on/off and light helpers add Tuya-specific settings (power-on behaviour,
            # switch type, backlight, countdown) beside the standard function zeesm handles.
            if name.startswith('tuya') and re.search(r'(?i)light|onoff', name):
                missing.append(name)
                continue
            # Tuya modern datapoint extends (`dpTemperature`, `dpLight`) are covered only by the
            # datapoint import (tools/tuya/modern.py), whatever their name says.
            if re.fullmatch(r'dp[A-Z]\w*|combineActions', name) or name in MODERN_HELPER_LISTS:
                missing.append('tuya')
                continue
            if re.search(r'(?i)light|onoff|battery|temperature|humidity|illuminance|occupancy|ota|identify', name):
                continue
            # The bare Tuya base of a device without datapoints: the Basic read Tuya firmware
            # needs (`crate::tuya::MAGIC_ATTRIBUTES`) runs at every Tuya device's interview.
            bare = re.fullmatch(r'[\w.]*tuyaBase\(\s*\)', call.strip())
            if name == 'tuyaBase' and bare and 'tuyaDatapoints' not in definition:
                continue
            # A Tuya base with options (decision "Supported-device index accounting").
            if name == 'tuyaBase':
                missing += tuya_base_gaps(call, model in tuya_models)
                continue
            if name.startswith('tuya') or 'tuya' in call.lower():
                missing.append('tuya')
                continue
            missing.append(name)
    fz = re.search(r'\bfromZigbee:\s*\[', definition)
    if fz:
        start = fz.end() - 1
        # Type annotations of inline converters (`} satisfies Fz.Converter<"x", undefined,
        # [...]>`) are no list elements.
        body = re.sub(r'\s+satisfies\s+[\w.]+<[^<>]*(?:<[^<>]*>[^<>]*)*>', '', definition[start + 1:match_bracket(definition, start)])
        for item in elements(body):
            # A converter written inline is custom code.
            call = re.fullmatch(r'(?:\.\.\.\s*)?([\w.]+)(?:\(.*\)[\w.]*)?', item.strip(), re.S)
            name = call.group(1).split('.')[-1] if call else 'inline_fromZigbee'
            # Converters spread from a standard modern extend (`...m.light({...}).fromZigbee`).
            spread = re.match(r'\.\.\.\s*m\.(\w+)\(', item.strip())
            if spread and spread.group(1) in STANDARD_EXTENDS:
                continue
            # Only the generic converters (`fz.`) are standard by name; a vendor's converter of
            # the same name (`tuya.fz.cover_options`, `fzLocal.thermostat`) decodes its own data.
            standard = re.fullmatch(r'fz\.\w+', item.strip()) and STANDARD_FZ.match(name)
            if not name or standard or implemented(name, model) or name in HELPERS.get(model, ()):
                continue
            missing.append('tuya' if 'tuya' in name or item.startswith('tuya') or legacy_datapoints(item) else name)
    # toZigbee converters: the generic ones (`tz.`) write standard attributes and commands.
    # Legacy Lumi converters are settings and commands: covered when the import kept them (or
    # the setting they write), by src/cover.rs, or when they only read reported values. Other
    # vendors' converters are covered when the import transcribed the settings they write.
    tz = re.search(r'\btoZigbee:\s*\[', definition)
    if tz:
        start = tz.end() - 1
        for item in elements(definition[start + 1:match_bracket(definition, start)]):
            item = re.sub(r'^\{\s*\.\.\.\s*([\w.]+)\s*,.*\}$', r'\1', item.strip(), flags=re.S)
            if not item or item.startswith(('tz.', '...')):
                continue
            m = re.match(r'lumi\.toZigbee\.(\w+)$', item)
            if not m:
                name = item.split('.')[-1] if re.fullmatch(r'[\w.]+', item) else 'inline_toZigbee'
                # The datapoint writes of an imported Tuya datapoint device.
                if item == 'tuya.tz.datapoints' and model in tuya_models:
                    continue
                if name in HELPERS.get(model, ()) or item in STANDARD_VENDOR_TZ or (name, model) in STANDARD_BEHAVIOUR:
                    continue
                if name in IMPLEMENTED_VENDOR_TZ and model in tuya_models:
                    continue
                missing.append('tuya' if item.startswith('legacy.') and 'tuya' in name or legacy_datapoints(item) else name)
                continue
            name = m.group(1)
            needs = TZ_SETTING.get(name)
            # Upstream writes curtain options only for ZNCLDJ11LM and ZNCLDJ12LM; elsewhere the
            # converter refuses, so there is nothing more to implement.
            if name == 'lumi_curtain_options' and model not in ('ZNCLDJ11LM', 'ZNCLDJ12LM'):
                continue
            if name in IMPLEMENTED_TZ or name in HELPERS.get(model, ()) or (needs and needs in ATTRIBUTES.get(model, ())):
                continue
            missing.append(name)
    if model in REPORTING:
        missing.append('manufacturerReporting')
    # Datapoints and settings an import skipped (custom converters it does not transcribe).
    missing += sorted(SKIPPED.get(model, ()))
    if 'tuyaDatapoints' in definition or 'tuya' in missing:
        rest = sorted({m for m in missing if m and m != 'tuya'})
        if model not in tuya_models:
            return 'unsupported', rest
        return ('partial' if rest else 'datapoints'), rest
    missing = sorted({m for m in missing if m})
    if not missing:
        return ('manufacturer' if model in vendor_models else 'standard'), []
    return 'partial', missing


REPORTING = set()
# Device-file helpers returning a list of modern datapoint extends, which tools/tuya/modern.py
# opens (box.ts `sceneAction`, tuya.ts `convLocal.sceneCubeAction`): counted through the
# datapoint import like the extends themselves.
MODERN_HELPER_LISTS = set()
# Green Power converters (GPD command tables) zeesm implements natively in src/green_power.rs.
GREEN_POWER = {'enocean_ptm215z', 'enocean_ptm215ze', 'enocean_ptm216z', 'hue_tap', 'greenpower',
               'SRZGP2801K45C', 'sunricher_switch2801K2', 'sunricher_switch2801K4', 'led_trading_9133'}
DECLARATIONS = set()
# Helpers that return one standard modern extend.
STANDARD_WRAPPERS = set()
HELPERS = {}
ATTRIBUTES = {}
# Implemented legacy toZigbee converters; settings the import transcribes are found through
# HELPERS, and these through the setting they write.
IMPLEMENTED_TZ = {'lumi_curtain_position_state',
                  # src/vendor.rs: the feeder's and toilet's message writes.
                  'lumi_feeder', 'lumi_toilet', 'lumi_smart_panel_ZNCJMB14LM',
                  # src/vendor.rs: the W100's framed thermostat settings.
                  'w100_pmtsd', 'w100_mode',
                  # src/app_lumi.rs: the automatic limit calibration procedure.
                  'lumi_curtain_automatic_calibration_ZNCLDJ01LM',
                  # src/vendor.rs: FP1 presence region actions.
                  'lumi_presence_region_upsert', 'lumi_presence_region_delete',
                  # Read-only converters: reports carry these values.
                  'lumi_power', 'lumi_presence', 'lumi_density', 'lumi_buzzer_manual', 'lumi_alarm', 'lumi_state',
                  'lumi_power_outage_count', 'lumi_curtain_hooks_state', 'lumi_curtain_battery_voltage',
                  'lumi_curtain_battery', 'lumi_curtain_charging_status'}
TZ_SETTING = {'lumi_switch_operation_mode_basic': 'operation_mode', 'lumi_curtain_reverse': 'reverse_direction',
              'lumi_curtain_hand_open': 'hand_open'}


# Features the web UI shows, in bit order; append only, so a stored filter keeps its meaning.
FEATURES = ['light', 'switch', 'power', 'temperature', 'humidity', 'pressure', 'illuminance',
            'occupancy', 'presence', 'contact', 'water_leak', 'smoke', 'gas', 'co2', 'air_quality',
            'vibration', 'button', 'cover', 'thermostat', 'lock', 'alarm', 'fan', 'battery',
            'soil_moisture', 'valve']
# Standard extends (m.x()) and exposes (e.x()) zeesm interprets, and what they offer.
STANDARD_FEATURES = {
    'light': 'light', 'onOff': 'switch', 'switch': 'switch', 'electricityMeter': 'power', 'power': 'power',
    'energy': 'power', 'current': 'power', 'temperature': 'temperature', 'humidity': 'humidity',
    'pressure': 'pressure', 'illuminance': 'illuminance', 'illuminance_lux': 'illuminance',
    'occupancy': 'occupancy', 'presence': 'presence', 'contact': 'contact', 'water_leak': 'water_leak',
    'smoke': 'smoke', 'gas': 'gas', 'carbon_monoxide': 'gas', 'co2': 'co2', 'pm25': 'air_quality',
    'voc': 'air_quality', 'formaldehyd': 'air_quality', 'vibration': 'vibration', 'action': 'button',
    'commandsOnOff': 'button', 'commandsLevelCtrl': 'button', 'commandsColorCtrl': 'button',
    'commandsScenes': 'button', 'commandsWindowCovering': 'button', 'windowCovering': 'cover',
    'cover_position': 'cover', 'cover_position_tilt': 'cover', 'thermostat': 'thermostat',
    'climate': 'thermostat', 'lock': 'lock', 'fan': 'fan', 'battery': 'battery', 'battery_low': 'battery',
    'soilMoisture': 'soil_moisture', 'soil_moisture': 'soil_moisture', 'flow': 'valve',
}
# IAS zone types (m.iasZoneAlarm({zoneType})) and what they report.
ZONE_FEATURES = {'occupancy': 'occupancy', 'contact': 'contact', 'smoke': 'smoke', 'water_leak': 'water_leak',
                 'carbon_monoxide': 'gas', 'vibration': 'vibration', 'generic': 'alarm', 'alarm': 'alarm'}
# Implemented vendor helpers named after what they add (ikeaLight, lumiBattery, ikeaArrowClick…).
VENDOR_FEATURES = [(re.compile(r'Light$'), 'light'), (re.compile(r'Battery$'), 'battery'),
                   (re.compile(r'(?:Click|Action|action|Slider)$'), 'button'),
                   (re.compile(r'(?:Vibration)$'), 'vibration'), (re.compile(r'(?:Power|ElectricityMeter)$'), 'power'),
                   (re.compile(r'[Oo]ccupancy'), 'occupancy'), (re.compile(r'[Cc]ontact$'), 'contact'),
                   (re.compile(r'curtain_position'), 'cover')]
# Tuya datapoint names zeesm's Tuya table maps, and what they offer.
DATAPOINT_FEATURES = [(re.compile(r'^state(_l\d+)?$|^switch'), 'switch'), (re.compile(r'^brightness'), 'light'),
                      (re.compile(r'^(power|energy|current|produced_energy)$'), 'power'),
                      (re.compile(r'^(temperature|local_temperature)$'), 'temperature'), (re.compile(r'^humidity$'), 'humidity'),
                      (re.compile(r'^illuminance'), 'illuminance'), (re.compile(r'^occupancy$'), 'occupancy'),
                      (re.compile(r'^presence$'), 'presence'), (re.compile(r'^contact$'), 'contact'),
                      (re.compile(r'^water_leak$'), 'water_leak'), (re.compile(r'^smoke$'), 'smoke'),
                      (re.compile(r'^(gas|carbon_monoxide|co)$'), 'gas'), (re.compile(r'^co2$'), 'co2'),
                      (re.compile(r'^(pm25|pm10|voc|formaldehyd|formaldehyde)$'), 'air_quality'),
                      (re.compile(r'^vibration$'), 'vibration'), (re.compile(r'^action$'), 'button'),
                      (re.compile(r'^position$'), 'cover'), (re.compile(r'^(current_heating_setpoint|system_mode)$'), 'thermostat'),
                      (re.compile(r'^(alarm|siren)'), 'alarm'), (re.compile(r'^fan_'), 'fan'),
                      (re.compile(r'^battery$'), 'battery'), (re.compile(r'^soil_moisture$'), 'soil_moisture'),
                      (re.compile(r'^valve'), 'valve')]
KEYWORD_FEATURES = [(re.compile(r'(?i)light'), 'light'), (re.compile(r'(?i)onoff'), 'switch'),
                    (re.compile(r'(?i)battery'), 'battery'), (re.compile(r'(?i)temperature'), 'temperature'),
                    (re.compile(r'(?i)humidity'), 'humidity'), (re.compile(r'(?i)illuminance'), 'illuminance'),
                    (re.compile(r'(?i)occupancy'), 'occupancy')]
DATAPOINTS = {}
# Labels of what an import skipped for a model.
SKIPPED = {}


def features(definition, support, model):
    """The feature bitmask zeesm offers for one definition (see FEATURES)."""
    if support == 'unsupported':
        return 0
    found = set()
    for name in re.findall(r'\b(?:m|e|exposes|modernExtend)\.(\w+)\(', definition):
        if name in STANDARD_FEATURES:
            found.add(STANDARD_FEATURES[name])
    # Brand helpers classify() counts as standard by name (ikeaLight, philipsOnOff…).
    # Command helpers (commandsOnOff…) are what a remote sends, covered as buttons above.
    for helper in re.findall(r'\b(\w+)\(', definition):
        if helper.startswith('commands'):
            continue
        for keyword, f in KEYWORD_FEATURES:
            if keyword.search(helper):
                found.add(f)
    for zone in re.findall(r'zoneType:\s*"(\w+)"', definition):
        if zone in ZONE_FEATURES:
            found.add(ZONE_FEATURES[zone])
    if support != 'partial':
        for helper in re.findall(r'\b(\w+)\(', definition):
            if helper in IMPLEMENTED:
                found.update(f for pattern, f in VENDOR_FEATURES if pattern.search(helper))
        for name in DATAPOINTS.get(model, ()):
            found.update(f for pattern, f in DATAPOINT_FEATURES if pattern.search(name))
    # A light covers its own on/off, and a thermostat's position is its valve, not a cover.
    if 'light' in found:
        found.discard('switch')
    if 'thermostat' in found:
        found.discard('cover')
    return sum(1 << FEATURES.index(f) for f in found)


def main():
    # Helpers that only declare a custom cluster (heimanClusterSpecial) add no behavior.
    for path in sorted((SOURCE / 'src').rglob('*.ts')):
        text = path.read_text(encoding='utf-8')
        # Helpers whose whole body is one modern extend: a cluster declaration (also imported
        # unqualified, lytko.ts) adds no behavior, and a standard extend (streda.ts
        # `indicatorLeds` is `m.light(...)`) is standard.
        for form in (r'\bfunction (\w+)\([^)]*\)\s*(?::\s*ModernExtend\s*)?\{\s*return\s+((?:m\.|modernExtend\.)?\w+)\(',
                     r'\b(?:const|let) (\w+)\s*=\s*\([^)]*\)\s*(?::\s*ModernExtend\s*)?=>\s*(?:\{\s*return\s+)?((?:m\.|modernExtend\.)?\w+)\(',
                     r'(?<![\w.])(\w+):\s*\([^)]*\)\s*(?::\s*ModernExtend\s*)?=>\s*(?:\{\s*return\s+)?((?:m\.|modernExtend\.)?\w+)\('):
            for name, extend in re.findall(form, text):
                if extend.split('.')[-1] == 'deviceAddCustomCluster':
                    DECLARATIONS.add(name)
                elif '.' in extend and extend.split('.')[-1] in STANDARD_EXTENDS:
                    STANDARD_WRAPPERS.add(name)
        # Helpers returning a list of cluster declarations only (shelly.ts `shellyCustomClusters`).
        for m in re.finditer(r'(?<![\w.])(\w+)\(\)\s*(?::\s*[\w\[\]]+\s*)?\{\s*return\s*\[', text):
            start = m.end() - 1
            items = elements(text[start + 1:match_bracket(text, start)])
            if items and all(re.match(r'(?:m\.|modernExtend\.)?deviceAddCustomCluster\(', i.strip()) for i in items):
                DECLARATIONS.add(m.group(1))
        for name in set(re.findall(r'\.\.\.(?:\w+\.)?(\w+)\(\s*\)', text)):
            listed = helpers['modern'].helper_list(text, name, elements, match_bracket)
            if listed and all(re.match(r'(?:tuya\.modernExtend\.|\w+\.)?dp[A-Z]\w*\(', i.strip()) for i in listed):
                MODERN_HELPER_LISTS.add(name)
    tuya = json.loads((ROOT / 'zcl/tuya_devices.json').read_text(encoding='utf-8'))['devices']
    tuya_models = {d['model'] for d in tuya}
    for d in tuya:
        # A datapoint read as several properties (`many`) offers each of them.
        DATAPOINTS.setdefault(d['model'], set()).update(
            name for dp in d.get('datapoints', []) for name in ([s['name'] for s in dp['subs']] if dp['kind'] == 'many' else [dp['name']]))
        SKIPPED.setdefault(d['model'], set()).update(d.get('skipped', []))
    imported = json.loads((ROOT / 'zcl/manufacturer_attributes.json').read_text(encoding='utf-8'))['devices']
    vendor_models = {d['model'] for d in imported}
    for d in imported:
        HELPERS.setdefault(d['model'], set()).update(d.get('helpers', []))
        SKIPPED.setdefault(d['model'], set()).update(d.get('skipped', []))
        ATTRIBUTES.setdefault(d['model'], set()).update(
            a['name'].split('_left')[0].split('_right')[0] for a in d['attributes'])
    # Attributes whose reporting configuration cannot be read statically are not configured.
    REPORTING.update(d['model'] for d in imported if any(a.get('reporting') is True for a in d['attributes']))
    devices, seen = [], set()
    for path in sorted((SOURCE / 'src/devices').glob('*.ts')):
        text = path.read_text(encoding='utf-8')
        m = re.search(r'export const definitions[^=]*=\s*\[', text)
        if not m:
            continue
        start = m.end() - 1
        for definition in elements(text[start + 1:match_bracket(text, start)]):
            if not definition.startswith('{'):
                continue
            model = re.search(r'\bmodel:\s*"([^"]+)"', definition)
            vendor = re.search(r'\bvendor:\s*"([^"]+)"', definition)
            if not (model and vendor) or (model.group(1), vendor.group(1)) in seen:
                continue
            seen.add((model.group(1), vendor.group(1)))
            description = re.search(r'\bdescription:\s*"([^"]+)"', definition)
            zigbee = []
            z = re.search(r'\bzigbeeModel:\s*\[', definition)
            if z:
                zigbee += strings(definition[z.end() - 1:match_bracket(definition, z.end() - 1)])
            for f in re.finditer(r'modelID:\s*"([^"]+)"', definition):
                zigbee.append(f.group(1))
            for f in re.finditer(r'tuya\.fingerprint\(\s*"([^"]+)"', definition):
                zigbee.append(f.group(1))
            manufacturers = [f.group(1) for f in re.finditer(r'manufacturerName:\s*"([^"]+)"', definition)]
            for f in re.finditer(r'tuya\.fingerprint\(\s*"[^"]+"\s*,\s*\[', definition):
                manufacturers += strings(definition[f.end() - 1:match_bracket(definition, f.end() - 1)])
            # NUL padding upstream spells as "\u0000" is not part of the model ID.
            zigbee = [re.sub(r'(\\u0000)+$', '', z) for z in zigbee]
            if not zigbee:
                continue
            # (model ID, manufacturer name or None) fingerprints, for the Tuya Basic read.
            pairs = [(name, None) for name in strings(definition[z.end() - 1:match_bracket(definition, z.end() - 1)])] if z else []
            pairs += re.findall(r'\{\s*modelID:\s*"([^"]+)"\s*,\s*manufacturerName:\s*"([^"]+)"', definition)
            pairs += [(f.group(1), None) for f in re.finditer(r'\{\s*modelID:\s*"([^"]+)"\s*,?\s*\}', definition)]
            for f in re.finditer(r'tuya\.fingerprint\(\s*"([^"]+)"\s*,\s*\[', definition):
                pairs += [(f.group(1), n) for n in strings(definition[f.end() - 1:match_bracket(definition, f.end() - 1)])]
            support, missing = classify(definition, tuya_models, vendor_models, model.group(1), pairs)
            offered = features(definition, support, model.group(1))
            devices.append({
                'v': vendor.group(1), 'm': model.group(1),
                'd': description.group(1) if description else '',
                # Every manufacturer ID is kept (at most 128), so the web UI can find a Tuya variant by it.
                'z': sorted(set(zigbee))[:16], 'f': sorted(set(manufacturers))[:128],
                's': support, **({'x': missing[:8]} if missing else {}), **({'e': offered} if offered else {}),
            })
    devices.sort(key=lambda d: (d['v'].lower(), d['m'].lower()))
    counts = {}
    for d in devices:
        counts[d['s']] = counts.get(d['s'], 0) + 1
    vendors = len({d['v'] for d in devices})
    index = {
        'source': {'repository': 'https://github.com/Koenkk/zigbee-herdsman-converters', 'commit': COMMIT, 'license': 'MIT',
                   'copyright': 'Copyright (c) 2018 Koen Kanters'},
        'note': 'Support levels are derived from definitions and what zeesm implements; they are not physical test results.',
        'counts': counts, 'vendors': vendors, 'features': FEATURES, 'devices': devices,
    }
    (ROOT / 'ui/src/generated').mkdir(exist_ok=True)
    (ROOT / 'ui/src/generated/devices.json').write_text(json.dumps(index, separators=(',', ':'), ensure_ascii=False), encoding='utf-8')
    summary = {k: v for k, v in index.items() if k != 'devices'}
    summary['devices'] = len(devices)
    (ROOT / 'zcl/device_index_summary.json').write_text(json.dumps(summary, indent=1) + '\n', encoding='utf-8', newline='\n')
    print(json.dumps(summary))


main()
