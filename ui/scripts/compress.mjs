import { readdir, readFile, writeFile } from 'node:fs/promises';
import { join, relative } from 'node:path';
import { createHash } from 'node:crypto';
import { gzipSync, brotliCompressSync, constants } from 'node:zlib';
// Integrity and compatibility metadata.
const root = 'dist';
const files = [];
async function record(path, bytes) {
  if (!bytes.length || bytes.length > 4 * 1024 * 1024) throw Error('UI asset exceeds file bounds');
  files.push({ path: relative(root, path).replaceAll('\\', '/'), size: bytes.length,
    sha256: createHash('sha256').update(bytes).digest('hex') });
}
async function visit(dir) {
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) { await visit(path); continue; }
    if (!entry.isFile()) throw Error('UI package contains a non-regular file');
    if (entry.name === 'zeesm-ui.json' || /\.(br|gz)$/.test(entry.name)) continue;
    const bytes = await readFile(path);
    await record(path, bytes);
    if (/\.(js|css|html|svg)$/.test(path)) {
      for (const [suffix, compressed] of [
        ['gz', gzipSync(bytes, { level: 9 })],
        ['br', brotliCompressSync(bytes, { params: { [constants.BROTLI_PARAM_QUALITY]: 11 } })],
      ]) {
        await writeFile(`${path}.${suffix}`, compressed);
        await record(`${path}.${suffix}`, compressed);
      }
    }
  }
}
await visit(root);
files.sort((a, b) => a.path < b.path ? -1 : a.path > b.path ? 1 : 0);
if (files.length > 256 || files.reduce((sum, file) => sum + file.size, 0) > 16 * 1024 * 1024)
  throw Error('UI package exceeds validation bounds');
const pkg = JSON.parse(await readFile('package.json', 'utf8'));
// A release's number, as build.rs takes it.
const version = process.env.MODULE_VERSION || pkg.version;
const manifest = JSON.stringify({ schema_version: 1, api_major: 1, package_version: version,
  entry: 'index.html', files }, null, 2) + '\n';
if (Buffer.byteLength(manifest) > 64 * 1024) throw Error('UI manifest exceeds byte limit');
await writeFile(join(root, 'zeesm-ui.json'), manifest);
