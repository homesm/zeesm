import type {Json} from './api';
import {t, tn} from './i18n';

/** A Zigbee OTA file version, shown the same way everywhere in the UI. */
export const fileVersion = (value: unknown) => typeof value === 'number' ? '0x' + value.toString(16).padStart(8, '0') : t('unknown');

/** The software build a device reported (Basic cluster), which people recognise; empty when unknown. */
export const softwareBuild = (value: Json | undefined): string => typeof value?.software_build === 'string' ? value.software_build : '';

/** An image size in plain units. */
export function imageSize(bytes: unknown) {
  const size = Number(bytes);
  if (!Number.isFinite(size) || size < 0) return t('unknown');
  return size >= 1024 * 1024 ? t('{size} MB', {size: Math.round(size / 104857.6) / 10}) : t('{size} KB', {size: Math.max(1, Math.round(size / 1024))});
}

const reasons = (): Record<string, string> => ({
  no_source: t('No update source is configured.'),
  source_unreachable: t('The update source could not be reached.'),
  source_invalid: t('The update source sent a list that could not be read.'),
  source_too_large: t('The update source sent a list that is too large.'),
  not_listed: t('The update source lists no firmware for this device.'),
  hardware_version_unknown: t('The listed firmware is for specific hardware versions, and this device has not reported its hardware version.'),
  image_unverifiable: t('The listed firmware has no published checksum or size, so it cannot be verified.'),
  image_too_large: t('The listed firmware is larger than the 32 MiB limit.'),
  insecure_image_url: t('The listed firmware is only offered over an unencrypted connection.'),
  image_host_not_allowed: t('The listed firmware is offered from a server that is not allowed for this update source.'),
  image_excluded: t('The update source’s firmware for this device type is not offered because devices failed after installing it.'),
  ota_unsupported: t('This device does not support wireless firmware updates.'),
  device_unreachable: t('The device did not answer. Battery devices may be asleep: wake the device and check again.'),
  version_unknown: t('The device did not report its firmware version.'),
  network_unavailable: t('Start the Zigbee network so the device’s firmware version can be read.'),
  time_limit: t('The check ran out of time before this device was read.'),
  directory_missing: t('A firmware folder configured on the gateway does not exist.'),
  directory_unreadable: t('A firmware folder configured on the gateway, or a file in it, could not be read.'),
  directory_too_large: t('A firmware folder configured on the gateway holds more than 256 entries; it is not read.'),
});

const ignoredReasons = (): Record<string, string> => ({
  malformed: t('not a Zigbee OTA image'),
  oversized: t('larger than the 32 MiB limit'),
  duplicate: t('the same image as another file'),
  unreadable: t('could not be read'),
});

/** Files in the gateway's firmware folders that a check did not offer, one line per reason. */
export function folderNotes(sources: unknown): string[] {
  if (!Array.isArray(sources)) return [];
  const reasons = ignoredReasons();
  return sources.flatMap((source: Json) => source?.directory && source.ignored && typeof source.ignored === 'object'
    ? Object.entries(source.ignored as Record<string, unknown>).filter(([code]) => code in reasons).map(([code, count]) =>
      tn(Number(count), '{count} file in {folder} is not offered: {reason}', '{count} files in {folder} are not offered: {reason}', {folder: String(source.directory), reason: reasons[code]}))
    : []);
}

/** Why a firmware check could not answer, in plain words; the gateway's text is the fallback. */
export function reasonText(reason: Json | undefined): string {
  return reasons()[reason?.code] || reason?.message || t('The check did not finish.');
}

/** A local date and time as a datetime-local field holds it. */
export function localInput(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

/** The suggested update window: the coming night from 02:00 to 05:00, local time. */
export function nightWindow(now = new Date()): [Date, Date] {
  const start = new Date(now);
  start.setHours(2, 0, 0, 0);
  if (start <= now) start.setDate(start.getDate() + 1);
  const end = new Date(start);
  end.setHours(5);
  return [start, end];
}

/** Release notes open only as an HTTPS link; index text is untrusted. */
export const releaseNotes = (url: unknown) => typeof url === 'string' && url.startsWith('https://') ? url : '';
