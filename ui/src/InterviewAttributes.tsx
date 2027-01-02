import {t} from './i18n';
type Attribute = {endpoint: number; cluster: number; attribute: number; data_type: number; value: number};
const hex = (value: number) => `0x${value.toString(16).padStart(4, '0')}`;
function label(attribute: Attribute) {
  if (attribute.cluster !== 0x0300) return hex(attribute.attribute);
  return ({16394: t('Color capabilities'), 16395: t('Minimum color temperature (mired)'), 16396: t('Maximum color temperature (mired)')} as Record<number, string>)[attribute.attribute] || hex(attribute.attribute);
}
function value(attribute: Attribute) {
  if (attribute.cluster !== 0x0300 || attribute.attribute !== 0x400a) return String(attribute.value);
  const modes = [t('Hue/saturation'), t('Enhanced hue'), t('Color loop'), 'XY', t('Color temperature')].filter((_, index) => attribute.value & (1 << index));
  return `${attribute.value} (${modes.join(', ') || t('No declared modes')})`;
}
export default function InterviewAttributes({items}: {items: Attribute[]}) {
  if (!items.length) return null;
  return <section aria-label={t('Capability attributes')}><h3>{t('Capability attributes')}</h3><p>{t('Device declarations recorded during the interview. These are separate from live readings.')}</p><div class="table-scroll" tabIndex={0} role="region" aria-label={t('Capability attribute table')}><table><caption>{t('Interviewed capability attributes')}</caption><thead><tr><th scope="col">{t('Endpoint')}</th><th scope="col">{t('Cluster')}</th><th scope="col">{t('Attribute')}</th><th scope="col">{t('Wire type')}</th><th scope="col">{t('Value')}</th></tr></thead><tbody>{items.map(item => <tr key={`${item.endpoint}/${item.cluster}/${item.attribute}`}><td>{item.endpoint}</td><td>{hex(item.cluster)}</td><th scope="row">{label(item)}<br/><small>{hex(item.attribute)}</small></th><td>{hex(item.data_type)}</td><td>{value(item)}</td></tr>)}</tbody></table></div></section>;
}
