import {useEffect, useState} from 'preact/hooks';
import {deviceFeatures, deviceIndex, featureLabel, identify, supportLabel, type DeviceIndex, type KnownDevice as Known} from './deviceIndex';
import {t} from './i18n';

// What the device index knows about this device's reported model and manufacturer. A model the
// index lists without identifying the device is shared by several products, none of them listed
// for this manufacturer: the exact product is unknown, so none of them is named.
export function KnownDevice({model, manufacturer}: {model: string; manufacturer: string}) {
  const [found, setFound] = useState<{index: DeviceIndex; known: Known | null; shared: boolean} | undefined>(undefined);
  useEffect(() => { let active = true; deviceIndex().then(index => { if (!active) return; const known = identify(index, model, manufacturer) ?? null; setFound({index, known, shared: !known && index.devices.some(device => device.z.includes(model))}); }).catch(() => { if (active) setFound({index: {note: '', counts: {} as DeviceIndex['counts'], vendors: 0, devices: [], source: {commit: ''}}, known: null, shared: false}); }); return () => { active = false; }; }, [model, manufacturer]);
  if (found === undefined) return null;
  const {index, known, shared} = found, features = known ? deviceFeatures(index, known) : [];
  return <section class="known-device" aria-label={t('Device identification')}>
    <h2>{t('Device identification')}</h2>
    {known ? <><p><strong>{known.v} {known.m}</strong> · {known.d}</p><p><span class={`badge level-${known.s}`}>{supportLabel(known.s)}</span>{known.x?.length ? ' ' + t('Not yet implemented: {features}', {features: known.x.join(', ')}) : ''}</p>
      {features.length > 0 && <p class="muted">{t('Reports and controls: {features}', {features: features.map(featureLabel).join(' · ')})}</p>}</>
      : <p class="muted">{!shared ? t('This model is not in the device index. Standard Zigbee features still work.')
        : manufacturer ? t('Several products in the device index report model {model}, and none of them lists manufacturer {manufacturer}, so the exact product is not known. Standard Zigbee features still work.', {model, manufacturer})
        : t('Several products in the device index report model {model}, and this device did not report its manufacturer, so the exact product is not known. Standard Zigbee features still work.', {model})}</p>}
  </section>;
}
