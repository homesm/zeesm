import { defineConfig, type Plugin } from 'vite';
import appearance from './scripts/appearance.mjs';
// `npm run dev:mock` serves the UI against the sample gateway in mock/mock.ts instead of a daemon.
const mock = (): Plugin => ({name: 'zeesm-mock', apply: 'serve', transformIndexHtml: html => html.replace('<head>', '<head><script type="module" src="/mock/mock.ts"></script>')});
export default defineConfig(({mode}) => ({esbuild:{jsx:'automatic',jsxImportSource:'preact'},plugins:[appearance(),...(mode === 'mock' ? [mock()] : [])],build:{target:'es2022',sourcemap:false},server:{host:'127.0.0.1'}}));
