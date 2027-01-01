// Supported-device index: identity and derived support level for known Zigbee devices.
// It is a separate lazily loaded asset, fetched only by the views that need it, and is
// kept in memory for the rest of the page's life once loaded.
import {t} from './i18n';

export type Support = 'standard' | 'datapoints' | 'manufacturer' | 'partial' | 'unsupported';
// `e` is a bitmask over the index's `features`: what zeesm offers for the device. One number per
// device keeps the index small; names are decoded only for the devices on screen.
export type KnownDevice = {v: string; m: string; d: string; z: string[]; f: string[]; s: Support; x?: string[]; e?: number};
export type DeviceIndex = {note: string; counts: Record<Support, number>; vendors: number; features?: string[]; devices: KnownDevice[]; source: {commit: string}};

let loading: Promise<DeviceIndex> | null = null;
export function deviceIndex(): Promise<DeviceIndex> {
  loading ??= import('./generated/devices.json?raw').then(module => JSON.parse(module.default) as DeviceIndex);
  return loading;
}

// Filter groups for the device list: devices that use only standard Zigbee features, and
// devices that need brand-specific features, split into Tuya devices, devices with extra
// brand features, and devices whose support is incomplete.
export type SupportGroup = 'standard' | 'brand' | 'datapoints' | 'manufacturer' | 'pipeline';
export const groupLevels: Record<SupportGroup, Support[]> = {
  standard: ['standard'],
  brand: ['datapoints', 'manufacturer', 'partial', 'unsupported'],
  datapoints: ['datapoints'],
  manufacturer: ['manufacturer'],
  pipeline: ['partial', 'unsupported'],
};
export function groupLabel(group: SupportGroup) {
  return ({
    standard: t('Standard clusters'),
    brand: t('Brand extensions'),
    datapoints: t('Tuya datapoints'),
    manufacturer: t('Extra brand features'),
    pipeline: t('Support in progress'),
  } as Record<SupportGroup, string>)[group];
}
/** What each support group means, in one line. */
export function groupHelp(group: SupportGroup) {
  return ({
    standard: t('zeesm reads these devices through standard Zigbee clusters only, as any Zigbee gateway would.'),
    brand: t('These devices also need features their brand defines; zeesm implements most of them.'),
    datapoints: t('Tuya devices that report through Tuya datapoints, which zeesm translates from its own table.'),
    manufacturer: t('Standard devices with extra brand-specific settings or readings that zeesm also handles.'),
    pipeline: t('Devices that need brand features zeesm does not implement yet; standard parts still work.'),
  } as Record<SupportGroup, string>)[group];
}
/** Feature names, by the keys the index lists. Unknown keys are shown as they are. */
export function featureLabel(key: string) {
  return ({
    light: t('Light'), switch: t('Switch'), power: t('Power metering'), temperature: t('Temperature'),
    humidity: t('Humidity'), pressure: t('Pressure'), illuminance: t('Illuminance'), occupancy: t('Motion'),
    presence: t('Presence'), contact: t('Door or window'), water_leak: t('Water leak'), smoke: t('Smoke'),
    gas: t('Gas'), co2: t('CO₂'), air_quality: t('Air quality'), vibration: t('Vibration'), button: t('Buttons'),
    cover: t('Blind or curtain'), thermostat: t('Thermostat'), lock: t('Lock'), alarm: t('Alarm'), fan: t('Fan'),
    battery: t('Battery'), soil_moisture: t('Soil moisture'), valve: t('Valve'),
  } as Record<string, string>)[key] ?? key.replaceAll('_', ' ');
}
/** The feature keys a device's bitmask names. */
export function deviceFeatures(index: DeviceIndex, device: KnownDevice): string[] {
  const keys = index.features ?? [], mask = device.e ?? 0;
  return keys.filter((_, bit) => mask & (1 << bit));
}
export function supportLabel(level: Support) {
  return ({
    standard: t('Supported'),
    datapoints: t('Supported (Tuya)'),
    manufacturer: t('Supported with brand features'),
    partial: t('Partly supported'),
    unsupported: t('Not supported yet'),
  } as Record<Support, string>)[level];
}

/** The definition for exactly this model and manufacturer: no other manufacturer's definition of
 *  the same model stands in for it. */
export function listed(index: DeviceIndex, model: string, manufacturer: string): KnownDevice | undefined {
  const candidates = index.devices.filter(device => device.z.includes(model));
  return candidates.find(device => device.f.includes(manufacturer)) ?? candidates.find(device => !device.f.length);
}
/** The definition for a device's reported model and manufacturer, if known: one listing the
 *  manufacturer, else one matching the model alone (no manufacturer IDs), else the model's only
 *  definition. A model several definitions tell apart by manufacturer ID, as Tuya's TS0601 is
 *  shared by hundreds of products, identifies nothing when none lists the manufacturer. */
export function identify(index: DeviceIndex, model: string, manufacturer: string): KnownDevice | undefined {
  const candidates = index.devices.filter(device => device.z.includes(model));
  return candidates.find(device => device.f.includes(manufacturer)) ?? candidates.find(device => !device.f.length)
    ?? (candidates.length === 1 ? candidates[0] : undefined);
}
