import {t} from './i18n';
type Json = Record<string, any>;
const fieldLabel = (title: string) => ({'Brightness (0–254)': t('Brightness (0–254)'), 'X coordinate': t('X coordinate'), 'Y coordinate': t('Y coordinate'), 'Hue (degrees)': t('Hue (degrees)'), 'Saturation (%)': t('Saturation (%)'), 'Color temperature (mired)': t('Color temperature (mired)')} as Record<string, string>)[title] ?? title;
export const sceneControls: Record<string, { defaults: Json; fields: [string, string, number, number][] }> = {
  'zeesm.switch': { defaults: { on: true }, fields: [] },
  'zeesm.level': { defaults: { level: 127 }, fields: [['level', 'Brightness (0–254)', 0, 254]] },
  'zeesm.color_xy': { defaults: { color_x: 0.3, color_y: 0.3 }, fields: [['color_x', 'X coordinate', 0, 65279 / 65536], ['color_y', 'Y coordinate', 0, 65279 / 65536]] },
  'zeesm.color_hs': { defaults: { hue: 180, saturation: 50 }, fields: [['hue', 'Hue (degrees)', 0, 360], ['saturation', 'Saturation (%)', 0, 100]] },
  'zeesm.color_temperature': { defaults: { color_temperature_mired: 250 }, fields: [['color_temperature_mired', 'Color temperature (mired)', 1, 65279]] },
};
export function sceneControl(c: Json, mode: string) {
  const cap = c.capabilities.find((v: Json) => sceneControls[v.id] && (mode === 'host' || ['zeesm.switch','zeesm.level','zeesm.color_xy','zeesm.color_hs','zeesm.color_temperature'].includes(v.id)));
  if (!cap) return null;
  const control = sceneControls[cap.id];
  if (cap.id !== 'zeesm.color_temperature') return control;
  const command = cap.commands['color.temperature.set'];
  if (command.available === false) return null;
  const { minimum, maximum } = command.arguments.mired;
  return { defaults: { color_temperature_mired: Math.max(minimum, Math.min(maximum, 250)) }, fields: [['color_temperature_mired', 'Color temperature (mired)', minimum, maximum]] as [string, string, number, number][] };
}
export function sceneDescription(v: Json) {
  if ('on' in v) return v.on ? t('On') : t('Off');
  if ('level' in v) return t('Brightness {level}/254', {level: v.level});
  if ('color_x' in v) return t('XY {color_x}, {color_y}', {color_x: v.color_x, color_y: v.color_y});
  if ('hue' in v) return t('Hue {hue}°, saturation {saturation}%', {hue: v.hue, saturation: v.saturation});
  return t('{value} mired', {value: v.color_temperature_mired});
}
export function SceneValueInputs({component,mode,values,update}:{component:Json;mode:string;values:Json;update:(key:string,value:any)=>void}) {
  const control=sceneControl(component,mode)!;
  return 'on' in values ? <select aria-label={t('Scene value {component}', {component: component.label})} value={values.on?'on':'off'} onChange={e=>update('on',e.currentTarget.value==='on')}><option value="on">{t('On')}</option><option value="off">{t('Off')}</option></select> : <>{control.fields.map(([key,title,minimum,maximum])=><label key={key}>{fieldLabel(title)}<input aria-label={t('Scene {field} for {component}', {field: fieldLabel(title), component: component.label})} type="number" required min={minimum} max={maximum} step={key==='level'||key==='color_temperature_mired'?'1':'any'} value={values[key]} onInput={e=>update(key,e.currentTarget.value===''?'':Number(e.currentTarget.value))}/></label>)}</>;
}
