import {useSettings, type DeviceView} from './appSettings';
import {t} from './i18n';

const VIEWS: DeviceView[] = ['default', 'list', 'compact'];
const viewLabel = (view: DeviceView) => ({default: t('Default'), list: t('List'), compact: t('Compact')})[view];

/** The device lists' view, one choice for all of them, saved with the person's settings. */
export function DeviceViewSwitch() {
  const {settings, update} = useSettings(), current = settings.layouts.devices;
  return <div class="view-switch layout-switch" role="group" aria-label={t('Layout')}>{VIEWS.map(view => <button key={view} type="button" class={current === view ? 'active' : ''} aria-pressed={current === view} onClick={() => update(old => ({...old, layouts: {...old.layouts, devices: view}}))}>{viewLabel(view)}</button>)}</div>;
}
