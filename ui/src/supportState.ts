// Whether a device's Device support view can be used. It is for devices the gateway does not
// support yet: no profile written for the model and no device table describes them, or the device
// index lists the model as partly supported or not supported yet. A device that uses a local
// profile keeps the view, so its owner can record it again and refine the profile.
import {useEffect, useState} from 'preact/hooks';
import type {Json} from './api';
import {deviceIndex, listed, type Support} from './deviceIndex';
import {t} from './i18n';

/** Interpreted through the gateway's own Tuya or vendor device tables. */
export const deviceTables = (resource: Json) => resource.components.some((component: Json) => component.capabilities.some((capability: Json) => /^zeesm\.(tuya|vendor)\./.test(capability.id)));
/** A profile written for this model, not standard composition, a local profile or an unresolved device. */
export const modelProfile = (profile: string) => profile !== 'unresolved' && !profile.startsWith('standard.') && !profile.startsWith('local.');

type Listing = {model: string; manufacturer: string; support: Support | null; error?: string};

/** null when the view can be used, the reason when it cannot, undefined while the device index loads. */
export function useSupportBlock(resource: Json | undefined): string | null | undefined {
  const profile = String(resource?.profile_id || ''), model = String(resource?.model || ''), manufacturer = String(resource?.manufacturer || '');
  const failed = resource?.interview === 'failed', local = profile.startsWith('local.');
  const needsIndex = resource !== undefined && !failed && !local;
  const [listing, setListing] = useState<Listing | undefined>(undefined);
  useEffect(() => {
    if (!needsIndex) return;
    let active = true;
    deviceIndex().then(index => { if (active) setListing({model, manufacturer, support: listed(index, model, manufacturer)?.s ?? null}); })
      .catch(cause => { if (active) setListing({model, manufacturer, support: null, error: (cause as Error).message}); });
    return () => { active = false; };
  }, [needsIndex, model, manufacturer]);
  if (!resource) return undefined;
  if (failed) return t('Device support needs a completed interview. Re-interview this device under Maintenance first.');
  if (local) return null;
  if (!listing || listing.model !== model || listing.manufacturer !== manufacturer) return undefined;
  if (listing.error !== undefined) return t('The device index could not be loaded: {message}', {message: listing.error});
  if (listing.support === 'partial' || listing.support === 'unsupported') return null;
  if (listing.support !== null || modelProfile(profile) || deviceTables(resource)) return t('This device is supported already. Device support is for devices that are not supported yet.');
  return null;
}
