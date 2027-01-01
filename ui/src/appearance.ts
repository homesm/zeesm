// The boot script (styles/boot.js) owns the saved choice and applies it before the first paint.
export type Mode = 'system' | 'light' | 'dark';
interface Appearance { styles: string[]; get(): {mode: Mode; style: string}; set(mode: Mode, style: string): void }
const boot = () => (window as unknown as {zeesmAppearance?: Appearance}).zeesmAppearance;
export const appearanceStyles = (): string[] => boot()?.styles ?? ['classic'];
export const currentAppearance = (): {mode: Mode; style: string} => boot()?.get() ?? {mode: 'system', style: 'classic'};
export function setAppearance(mode: Mode, style: string) { boot()?.set(mode, style); }
