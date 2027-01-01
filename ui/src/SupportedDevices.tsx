import {useEffect, useMemo, useState} from 'preact/hooks';
import {deviceFeatures, deviceIndex, featureLabel, groupHelp, groupLabel, groupLevels, supportLabel, type DeviceIndex, type SupportGroup} from './deviceIndex';
import ChipRow from './ChipRow';
import {routeParam, setRouteParams} from './route';
import {formatNumber, t, tn} from './i18n';
import {useSettings} from './appSettings';

const PAGE = 50, FEW_IDS = 6, FEW_MODELS = 3;

// Searchable list of known devices with their support level in zeesm.
export default function SupportedDevices() {
  const [index, setIndex] = useState<DeviceIndex | null>(null), [error, setError] = useState('');
  // Filters start from the address and are kept there, so a filtered view can be bookmarked.
  const [query, setQuery] = useState(routeParam('q')), [group, setGroup] = useState<'' | SupportGroup>(() => (routeParam('support') in groupLevels ? routeParam('support') : '') as '' | SupportGroup), [feature, setFeature] = useState(routeParam('feature')), [brand, setBrand] = useState(routeParam('brand')), [shown, setShown] = useState(PAGE);
  // The layout is saved with the person's settings.
  const {settings, update} = useSettings(), layout = settings.layouts.supported_devices;
  useEffect(() => { deviceIndex().then(setIndex).catch(cause => setError((cause as Error).message)); }, []);
  const bit = index && feature ? 1 << (index.features ?? []).indexOf(feature) : 0;
  // Filtering tests a bit and a few strings per device; nothing per device is kept besides the index.
  // Support group and brand first, so feature counts describe that selection.
  const inGroup = useMemo(() => index ? index.devices.filter(device => (!group || groupLevels[group].includes(device.s)) && (!brand || device.v === brand)) : [], [index, group, brand]);
  const matches = useMemo(() => {
    const words = query.toLowerCase().split(/\s+/).filter(Boolean);
    return inGroup.filter(device => (!bit || ((device.e ?? 0) & bit)) &&
      words.every(word => `${device.v} ${device.m} ${device.d} ${device.z.join(' ')} ${device.f.join(' ')}`.toLowerCase().includes(word)));
  }, [inGroup, query, bit]);
  // Devices per feature within the chosen support group: one count per feature.
  const featureCounts = useMemo(() => {
    const keys = index?.features ?? [], counts = keys.map(() => 0);
    for (const device of inGroup) for (let i = 0; i < keys.length; i++) if ((device.e ?? 0) & (1 << i)) counts[i]++;
    return counts;
  }, [index, inGroup]);
  useEffect(() => setShown(PAGE), [query, group, feature, brand]);
  useEffect(() => setRouteParams({support: group, feature, brand, q: query}), [query, group, feature, brand]);
  if (error) return <p class="error" role="alert">{error}</p>;
  if (!index) return <p role="status">{t('Loading…')}</p>;
  const total = index.devices.length;
  const count = (item: SupportGroup) => groupLevels[item].reduce((sum, level) => sum + (index.counts[level] ?? 0), 0);
  const groups: SupportGroup[] = ['standard', 'brand', 'datapoints', 'manufacturer', 'pipeline'];
  const features = (index.features ?? []).map((key, i) => ({key, count: featureCounts[i]})).filter(item => item.count > 0 || item.key === feature).sort((a, b) => b.count - a.count);
  return <section class="panel supported" aria-label={t('Supported devices')}>
    <p>{t('{total} devices from {vendors} vendors are known. Support levels come from device definitions and what this gateway implements; they are not physical test results.', {total: formatNumber(total), vendors: index.vendors})}</p>
    <div class="supported-filters">
      <ChipRow heading={t('Support')} label={t('Filter by support level')} wrap value={group} onChange={key => setGroup(key as '' | SupportGroup)} items={[
        {key: '', label: t('All'), count: formatNumber(total)},
        ...groups.map(item => ({key: item, label: groupLabel(item), count: formatNumber(count(item)), title: groupHelp(item)})),
      ]}/>
      {group && <p class="supported-help">{groupHelp(group)}</p>}
      {brand && <div class="chip-row"><span class="chip-heading" aria-hidden="true">{t('Brand')}</span><div class="chips" role="group" aria-label={t('Filter by brand')}>
        <button type="button" class="active" aria-label={t('Show all brands instead of {brand}', {brand})} onClick={() => setBrand('')}>{brand} <span>{formatNumber(inGroup.length)}</span> <span aria-hidden="true">×</span></button>
      </div></div>}
      {features.length > 0 && <ChipRow heading={t('Feature')} label={t('Filter by feature')} value={feature} onChange={setFeature} items={[
        {key: '', label: t('Any feature'), count: formatNumber(inGroup.length)},
        ...features.map(item => ({key: item.key, label: featureLabel(item.key), count: formatNumber(item.count)})),
      ]}/>}
    </div>
    <input class="supported-search" aria-label={t('Search supported devices')} placeholder={t('Search by vendor, model, description or manufacturer ID')} value={query} onInput={event => setQuery(event.currentTarget.value)}/>
    <div class="supported-bar"><p class="muted" role="status">{tn(matches.length, '{count} matching device', '{count} matching devices')}</p>
      <div class="view-switch layout-switch" role="group" aria-label={t('Layout')}>{(['list', 'tiles'] as const).map(value => <button key={value} type="button" class={layout === value ? 'active' : ''} aria-pressed={layout === value} onClick={() => update(old => ({...old, layouts: {...old.layouts, supported_devices: value}}))}>{value === 'list' ? t('List') : t('Tiles')}</button>)}</div></div>
    <ul role="list" class={`supported-list${layout === 'tiles' ? ' tiles' : ''}`}>{matches.slice(0, shown).map(device => <li key={`${device.v}/${device.m}`}>
      <div><strong>{brand ? device.v : <button type="button" class="link brand-link" title={t('Show only {brand} devices', {brand: device.v})} onClick={() => setBrand(device.v)}>{device.v}</button>} {device.m}</strong><span class={`badge level-${device.s}`}>{supportLabel(device.s)}</span></div>
      <p>{device.d}</p>
      {device.e ? <small class="supported-features">{t('Reports and controls: {features}', {features: deviceFeatures(index, device).map(featureLabel).join(' · ')})}</small> : null}
      <IdList ids={device.z} query={query} few={FEW_MODELS} label={models => t('Zigbee model: {models}', {models})}/>
      {device.f.length > 0 && <IdList ids={device.f} query={query} few={FEW_IDS} label={ids => t('Manufacturer IDs: {ids}', {ids})}/>}
      {device.x?.length ? <small>{t('Not yet implemented: {features}', {features: device.x.join(', ')})}</small> : null}
    </li>)}</ul>
    {matches.length > shown && <button onClick={() => setShown(shown + PAGE)}>{t('Show more')}</button>}
  </section>;
}
/** A device's IDs (Zigbee models a definition covers, or manufacturer IDs, which tell Tuya
 * variants of one model apart). Long lists show the first few, and always the IDs a search
 * matched, until expanded. */
function IdList({ids, query, few, label}: {ids: string[]; query: string; few: number; label: (ids: string) => string}) {
  const [all, setAll] = useState(false);
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  const matched = ids.filter(id => words.some(word => id.toLowerCase().includes(word)));
  const shown = all || ids.length <= few ? ids : [...new Set([...matched, ...ids.slice(0, few)])];
  return <small class="id-list">{label(shown.join(', '))}{shown.length < ids.length && <> <button type="button" class="link" onClick={() => setAll(true)}>{t('+{count} more', {count: ids.length - shown.length})}</button></>}</small>;
}
