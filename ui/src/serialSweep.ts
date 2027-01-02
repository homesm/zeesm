import {t} from './i18n';

export type Flow = 'none' | 'software' | 'hardware';
/** One question to a serial radio, as the daemon's firmware reading asks it
 * (`POST configuration/coordinators/read`): a protocol at a speed and flow control, or its text
 * console. */
export type Step = {ask: 'driver' | 'console'; backend: string; baud: number; flow: Flow};

const PROTOCOLS: Record<string, string> = {znp: 'Z-Stack (ZNP)', ezsp: 'EmberZNet (EZSP)', ember: 'EmberZNet (EZSP)', deconz: 'deCONZ', espzb: 'ESPZB', zhs: 'OpenThread RCP (Spinel)', xbee: 'XBee'};
/** A step's protocol by name, or the text console. */
export const protocolName = (step: Step) => step.ask === 'console' ? t('Text console') : PROTOCOLS[step.backend] ?? step.backend;
/** A flow control as the coordinator form's field names it. */
export const flowLabel = (flow: Flow) => ({none: t('None'), software: t('Software (XON/XOFF)'), hardware: t('Hardware (RTS/CTS)')})[flow];
