import type {Json} from './api';
import {formatDate, t} from './i18n';

/** A device that left the network. When it joins again it is simply back, so nothing shows. */
export function DeviceLeft({resource}: {resource: Json}) {
  if (!resource.left_at) return null;
  return <p class="interview-notice" role="note"><span class="badge warning">{t('Left network')}</span> {t('This device left the network on {date}. zeesm keeps its name, groups and settings in case it joins again.', {date: formatDate(resource.left_at)})}</p>;
}
