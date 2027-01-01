import {useEffect, useRef, useState} from 'preact/hooks';
import type {Json} from './api';
import {t} from './i18n';

type Barcode = {rawValue: string};
type Detector = {detect: (source: HTMLVideoElement) => Promise<Barcode[]>};
type DetectorClass = new (options: {formats: string[]}) => Detector;

/** The browser's barcode detector, when it has one and a camera can be opened. */
function barcodeDetector(): DetectorClass | null {
  const found = (globalThis as unknown as {BarcodeDetector?: DetectorClass}).BarcodeDetector;
  // Browsers expose no camera outside secure contexts (HTTPS or localhost).
  const camera = typeof navigator.mediaDevices?.getUserMedia === 'function';
  return found && camera ? found : null;
}
// The gateway accepts at most 256 characters; a scan gives up after a minute.
const MAX_TEXT = 256, SCAN_MS = 60000, LOOK_MS = 300, SECONDS = 180;

/** Pair one device with the code printed on it or under its QR code. The code is a secret:
 * it is entered in a hidden field, sent once and cleared, and never shown back. */
export default function PairWithCode({network, act, close}: {network: Json; act: (target: Json, action: string, args: Json) => Promise<boolean>; close: () => void}) {
  const [code, setCode] = useState(''), [ieee, setIeee] = useState(''), [busy, setBusy] = useState(false);
  const [scanning, setScanning] = useState(false), [status, setStatus] = useState('');
  const video = useRef<HTMLVideoElement>(null);
  const Detector = barcodeDetector();
  useEffect(() => {
    if (!scanning || !Detector) return;
    // One explicit scan: a detection every 300 ms until a code is found, the person stops
    // it or a minute passes; the camera is released in every case.
    let stopped = false, timer = 0, stream: MediaStream | null = null;
    const finish = (message: string) => { if (!stopped) { setStatus(message); setScanning(false); } };
    (async () => {
      try {
        const opened = await navigator.mediaDevices.getUserMedia({video: {facingMode: 'environment'}, audio: false});
        stream = opened;
        const element = video.current;
        if (stopped || !element) { opened.getTracks().forEach(track => track.stop()); return; }
        element.srcObject = opened;
        await element.play();
        const reader = new Detector({formats: ['qr_code']});
        const until = Date.now() + SCAN_MS;
        const look = async () => {
          if (stopped) return;
          const found = (await reader.detect(element).catch((): Barcode[] => [])).find(item => item.rawValue)?.rawValue;
          if (found) {
            if (found.length > MAX_TEXT) { finish(t('This QR code is not a pairing code.')); return; }
            setCode(found);
            finish(t('Code read from the camera.'));
            return;
          }
          if (Date.now() > until) { finish(t('No code found. Try again or enter the code.')); return; }
          timer = window.setTimeout(() => void look(), LOOK_MS);
        };
        void look();
      } catch {
        finish(t('The camera is not available. Enter the code instead.'));
      }
    })();
    return () => { stopped = true; clearTimeout(timer); stream?.getTracks().forEach(track => track.stop()); };
  }, [scanning]);
  async function submit(event: Event) {
    event.preventDefault();
    const text = code.trim(), address = ieee.trim();
    if (!text || busy) return;
    setCode(''); setScanning(false); setStatus(''); setBusy(true);
    const accepted = await act({kind: 'network', id: network.id}, 'network.permit_join', {seconds: SECONDS, install_code: {code: text, ...(address ? {ieee: address} : {})}});
    setBusy(false);
    if (accepted) close();
  }
  return <section class="management-form" aria-label={t('Pair with a code')}>
    <h3>{t('Pair with a code')}</h3>
    <p>{t('Some devices only join with the code printed on them or on their box.')}</p>
    <form class="management-form" onSubmit={event => void submit(event)}>
      <label>{t('Code')}<input type="password" autoComplete="off" spellcheck={false} maxLength={MAX_TEXT} required value={code} onInput={event => setCode(event.currentTarget.value)}/></label>
      <p class="hint">{t('Paste the text under the QR code or type the code printed on the device.')}</p>
      <label>{t('Device address (IEEE)')}<input autoComplete="off" spellcheck={false} maxLength={32} placeholder="00124b0001234567" value={ieee} onInput={event => setIeee(event.currentTarget.value)}/></label>
      <p class="hint">{t('Only needed when the code does not include it.')}</p>
      {scanning && <><video ref={video} class="code-camera" aria-label={t('Camera')} muted playsInline/><p role="status">{t('Point the camera at the QR code on the device or its box.')}</p></>}
      {status && <p role="status">{status}</p>}
      <p>{t('Pairing opens on the whole network for 3 minutes.')}</p>
      <div class="actions">
        <button type="submit" class="primary" disabled={busy || !code.trim()}>{t('Pair this device')}</button>
        {Detector && <button type="button" aria-pressed={scanning} disabled={busy} onClick={() => { setStatus(''); setScanning(!scanning); }}>{scanning ? t('Stop scanning') : t('Scan QR code')}</button>}
        <button type="button" disabled={busy} onClick={close}>{t('Cancel')}</button>
      </div>
    </form>
  </section>;
}
