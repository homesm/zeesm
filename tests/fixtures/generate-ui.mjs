// Original fixtures. Run with Node.js from any working directory.
import { mkdir, writeFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { gzipSync, brotliCompressSync } from 'node:zlib';
const root = new URL('./ui-package/', import.meta.url);
await mkdir(new URL('assets/', root), { recursive: true });
const files = [];
for (const [path, text] of [
  ['index.html', '<!doctype html><html><body><p>UI package fixture</p><script type="module" src="/assets/app-12345678.js"></script></body></html>'],
  ['assets/app-12345678.js', 'document.documentElement.dataset.fixture = "ready";\n'],
]) {
  const original = Buffer.from(text);
  for (const [suffix, bytes] of [['', original], ['.gz', gzipSync(original)], ['.br', brotliCompressSync(original)]]) {
    await writeFile(new URL(path + suffix, root), bytes);
    files.push({ path: path + suffix, size: bytes.length,
      sha256: createHash('sha256').update(bytes).digest('hex') });
  }
}
await writeFile(new URL('zeesm-ui.json', root), JSON.stringify({
  schema_version: 1, api_major: 1, package_version: '0.1.0-test', entry: 'index.html', files,
}, null, 2) + '\n');
