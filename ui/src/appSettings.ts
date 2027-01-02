import {createContext} from 'preact';
import {useCallback, useContext, useLayoutEffect, useRef, useState} from 'preact/hooks';
import {api, ApiError} from './api';
import {currentAppearance, type Mode} from './appearance';
import {savedLanguage, t} from './i18n';

// The signed-in person's settings live on the gateway, so they follow them to any browser. This
// browser keeps a copy of the language and appearance only to draw the sign-in page and the first
// paint; after sign-in the gateway's settings win.
export type Level = 'important' | 'normal' | 'off';
export type Presentation = 'mixed' | 'cards' | 'panel' | 'highlights' | 'off';
export const CATEGORIES = ['switches', 'buttons', 'doors_motion', 'sensors', 'command_failures', 'network'] as const;
export type Category = typeof CATEGORIES[number];
export type NotificationSettings = {presentation: Presentation; categories: Record<Category, Level>; always: string[]; never: string[]; networks: string[]};
/** The Logs view's choices: the lowest level shown, one network's lines or all, and following. */
export type LogSettings = {level: 'error' | 'warn' | 'info' | 'debug' | 'trace'; network: string | null; follow: boolean};
/** How the device lists show each device: cards, a table row, or smaller cards. */
export type DeviceView = 'default' | 'list' | 'compact';
export type AppSettings = {language: string | null; appearance: {mode: Mode; style: string}; layouts: {supported_devices: 'list' | 'tiles'; devices: DeviceView}; notifications: NotificationSettings; logs: LogSettings};
type Stored = {revision: number; settings: AppSettings};
/** Lists the gateway accepts: devices always or never shown, and networks to notify about. */
export const NOTIFY_DEVICES = 64, NOTIFY_NETWORKS = 16;

export const DEFAULT_SETTINGS: AppSettings = {
  language: null,
  appearance: {mode: 'system', style: 'classic'},
  layouts: {supported_devices: 'list', devices: 'default'},
  notifications: {
    presentation: 'mixed',
    categories: {switches: 'important', buttons: 'important', doors_motion: 'important', sensors: 'normal', command_failures: 'important', network: 'important'},
    always: [], never: [], networks: [],
  },
  logs: {level: 'info', network: null, follow: true},
};

/** The gateway's own filter for the feed: kinds of change and networks. Finer choices stay in the browser. */
export function feedFilter(settings: NotificationSettings): {kinds: string[]; networks?: string[]} | null {
  if (settings.presentation === 'off') return null;
  const on = (category: Category) => settings.categories[category] !== 'off';
  const kinds = [
    ...(on('switches') || on('doors_motion') || on('sensors') || settings.always.length ? ['state'] : []),
    ...(on('buttons') || on('doors_motion') || settings.always.length ? ['event'] : []),
    ...(on('command_failures') ? ['operation'] : []),
    ...(on('network') ? ['network'] : []),
  ];
  if (!kinds.length) return null;
  return {kinds: kinds.sort(), ...(settings.networks.length ? {networks: [...settings.networks].sort()} : {})};
}

const LAYOUT = 'zeesm.supported.layout';
/** Choices this browser made before settings moved to the gateway, carried over once. */
function fromBrowser(base: AppSettings): AppSettings {
  const appearance = currentAppearance();
  let layout: string | null = null;
  try { layout = localStorage.getItem(LAYOUT); } catch { /* nothing to carry over */ }
  return {...base, language: savedLanguage() ?? base.language, appearance: {mode: appearance.mode, style: appearance.style},
    layouts: {...base.layouts, supported_devices: layout === 'tiles' ? 'tiles' : base.layouts.supported_devices}};
}

export type SettingsState = {settings: AppSettings; loaded: boolean; error: string; update: (change: (settings: AppSettings) => AppSettings) => void};
export const SettingsContext = createContext<SettingsState>({settings: DEFAULT_SETTINGS, loaded: false, error: '', update: () => {}});
export const useSettings = () => useContext(SettingsContext);

/** Loads the signed-in principal's settings and saves changes in order. A change is shown at once;
 * one made while the settings still load is saved on top of them once they arrive, and when another
 * page saved in between, the change is applied again to what that page saved. A credential without
 * `read` keeps no settings on the gateway: its choices stay in this browser. */
export function useAppSettings(active: boolean): SettingsState {
  const [shown, setShown] = useState<AppSettings>(DEFAULT_SETTINGS), [loaded, setLoaded] = useState(false), [error, setError] = useState('');
  const stored = useRef<Stored | null>(null), queue = useRef<Promise<void>>(Promise.resolve()), loading = useRef<Promise<void>>(Promise.resolve()), generation = useRef(0), saving = useRef(active);
  saving.current = active;
  const save = useCallback((change: (settings: AppSettings) => AppSettings) => {
    const mine = generation.current;
    queue.current = queue.current.then(() => loading.current).then(async () => {
      for (let attempt = 0; attempt < 2; attempt++) {
        if (mine !== generation.current) return;
        if (!stored.current) { setError(t('Your settings are not loaded, so this change applies to this page only.')); return; }
        const base = stored.current, next = change(base.settings);
        try {
          const saved: Stored = await api('ui/settings', {method: 'PUT', body: JSON.stringify({expected_revision: base.revision, settings: next})});
          if (mine !== generation.current) return;
          stored.current = saved; setShown(saved.settings); setError(''); return;
        } catch (cause) {
          if (mine !== generation.current) return;
          if (cause instanceof ApiError && cause.code === 'revision_conflict' && attempt === 0) {
            stored.current = await api('ui/settings'); continue;
          }
          setShown(stored.current!.settings);
          setError(t('Your settings could not be saved: {reason}', {reason: (cause as Error).message}));
          return;
        }
      }
    }).catch(cause => { if (mine === generation.current) setError(t('Your settings could not be saved: {reason}', {reason: (cause as Error).message})); });
  }, []);
  const update = useCallback((change: (settings: AppSettings) => AppSettings) => {
    setShown(old => change(old)); if (saving.current) save(change);
  }, [save]);
  // Starts in the render's own task, so no change can be made before the load it waits for begins.
  useLayoutEffect(() => {
    const mine = ++generation.current;
    stored.current = null; setLoaded(false); setError('');
    if (!active) { setShown(fromBrowser(DEFAULT_SETTINGS)); return; }
    setShown(DEFAULT_SETTINGS);
    loading.current = api('ui/settings').then((value: Stored) => {
      if (mine !== generation.current) return;
      stored.current = value; setShown(value.settings); setLoaded(true);
      // Nothing saved yet: keep what this browser had chosen before, under any change made meanwhile.
      if (value.revision === 0 && JSON.stringify(fromBrowser(value.settings)) !== JSON.stringify(value.settings)) update(current => fromBrowser(current));
    }).catch(cause => { if (mine === generation.current) { setLoaded(true); setError(t('Your settings could not be loaded: {reason}', {reason: (cause as Error).message})); } });
  }, [active]);
  return {settings: shown, loaded, error, update};
}
