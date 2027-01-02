// Extract English UI source text and check language packs.
//   node scripts/i18n.mjs extract   writes i18n/source.json
//   node scripts/i18n.mjs check     fails on non-literal keys, stale source.json,
//                                   missing/unknown pack keys, broken placeholders or plural
//                                   forms, text left in English and terms that differ from
//                                   the language's glossary (i18n/glossary/)
//   node scripts/i18n.mjs index     writes dist-languages/ (packs + index.json) for hosting
import {readFileSync, readdirSync, writeFileSync, mkdirSync, existsSync, renameSync} from 'node:fs';
import {createHash, randomUUID} from 'node:crypto';
import {join} from 'node:path';

const root = new URL('..', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1');
const src = join(root, 'src'), packs = join(root, 'i18n', 'packs'), glossaries = join(root, 'i18n', 'glossary');
const literal = String.raw`'((?:[^'\\]|\\.)*)'`;
const unescape = text => JSON.parse('"' + text.replace(/\\'/g, "'").replace(/"/g, '\\"') + '"');

function extract() {
  const keys = new Map(), problems = [];
  for (const file of readdirSync(src).filter(f => /\.(ts|tsx)$/.test(f) && f !== 'i18n.ts')) {
    const code = readFileSync(join(src, file), 'utf8');
    for (const match of code.matchAll(/\btn?\(/g)) {
      const at = code.slice(match.index);
      const single = at.match(new RegExp(String.raw`^t\(\s*` + literal));
      const plural = at.match(new RegExp(String.raw`^tn\(\s*[^,]+?,\s*` + literal + String.raw`\s*,\s*` + literal));
      if (single) keys.set(unescape(single[1]), file);
      else if (plural) { keys.set(unescape(plural[2]), file); keys.set('\u0000one\u0000' + unescape(plural[2]), unescape(plural[1])); }
      else problems.push(`${file}: non-literal text at ${at.slice(0, 60).replace(/\s+/g, ' ')}`);
    }
  }
  const messages = {}, plurals = {};
  for (const [key, value] of keys) {
    if (key.startsWith('\u0000one\u0000')) plurals[key.slice(5)] = value;
    else messages[key] = null;
  }
  const source = Object.keys(messages).sort().map(key => key in plurals ? {text: key, one: plurals[key]} : {text: key});
  return {source, problems};
}

const placeholders = text => [...String(text).matchAll(/\{([a-z_]+)\}/g)].map(m => m[1]).sort().join(',');
// Placeholder names are English identifiers; terms are looked for in the words around them.
const words = text => String(text).replace(/\{[a-z_]+\}/g, ' ');
const pattern = (source, where, flags = 'iu') => {
  try { return new RegExp(source, flags); } catch (cause) { throw Error(`${where}: invalid pattern ${JSON.stringify(source)}: ${cause.message}`); }
};
// Whole words only: a letter, digit or underscore on either side means another word.
const word = text => new RegExp(String.raw`(?<![\p{L}\p{N}_])${text}(?![\p{L}\p{N}_])`, 'iu');

/** Plural forms the locale's CLDR rules select, the English {count} kept where a form covers
 * more than the number one (French and Portuguese use "one" for zero too). */
function pluralProblems(file, locale, key, entry, value) {
  const problems = [];
  if (typeof value !== 'object') return entry.one !== undefined ? [`${file}: "${key}" needs plural forms`] : [];
  if (entry.one === undefined) return [`${file}: "${key}" has plural forms, but the English text has none`];
  if (typeof value.other !== 'string') problems.push(`${file}: "${key}" has no other form`);
  const rules = new Intl.PluralRules(locale), categories = rules.resolvedOptions().pluralCategories;
  for (const form of Object.keys(value)) if (!categories.includes(form)) problems.push(`${file}: "${key}" has a "${form}" form, which ${locale} does not use`);
  for (const form of categories) if (['one', 'other'].includes(form) && typeof value[form] !== 'string') problems.push(`${file}: "${key}" has no ${form} form`);
  if (key.includes('{count}')) {
    const numbers = [...Array(1001).keys(), 1e6, 1e9];
    for (const [form, text] of Object.entries(value))
      if (numbers.some(n => n !== 1 && rules.select(n) === form) && !text.includes('{count}')) problems.push(`${file}: the ${form} form of "${key}" also counts numbers other than one but has no {count}`);
  }
  return problems;
}

/** The terms and English words every language glossary covers (i18n/glossary/terms.json). */
function sharedGlossary(shared) {
  const terms = new Map(Object.entries(shared.terms).map(([term, source]) => [term, pattern(source, `terms.json "${term}"`)]));
  // Commands and file names stay as written in every language and are not checked as words.
  const plain = text => shared.verbatim.reduce((rest, snippet) => rest.split(snippet).join(' '), words(text));
  return {terms, plain, verbatim: shared.verbatim, english: shared.english.map(text => [text, word(text)]), same: new Set(shared.same_everywhere)};
}

/** One term per English term: text whose English names a glossary term uses the language's term
 * and none of the variants it avoids; nothing is left in English unless listed as the same. */
function glossaryProblems(file, pack, glossary, wanted, shared) {
  const name = `glossary/${pack.locale}.json`, problems = [];
  if (glossary.locale !== pack.locale) problems.push(`${name}: locale ${glossary.locale} does not match the file name`);
  const terms = [];
  for (const [term, english] of shared.terms) {
    const entry = glossary.terms[term];
    if (!entry) { problems.push(`${name}: no entry for "${term}"`); continue; }
    terms.push({term, english, use: entry.use, match: pattern(entry.match, `${name} "${term}"`), avoid: (entry.avoid ?? []).map(text => [text, pattern(text, `${name} "${term}"`)])});
  }
  for (const term of Object.keys(glossary.terms)) if (!shared.terms.has(term)) problems.push(`${name}: "${term}" is not a term in terms.json`);
  // How the pack addresses the reader (for example formal "Sie" in German): one form throughout.
  // Case matters here: German "Gib" is an informal imperative, "GiB" a unit.
  if (!glossary.address?.use) problems.push(`${name}: no address form`);
  const address = (glossary.address?.avoid ?? []).map(text => [text, pattern(text, `${name} address`, 'u')]);
  const same = new Set([...shared.same, ...glossary.same_as_english]), excepted = new Map();
  for (const {term, text, reason} of glossary.exceptions) {
    if (!wanted.has(text)) problems.push(`${name}: exception for unknown text "${text}"`);
    if (!shared.terms.has(term) && term !== 'address') problems.push(`${name}: exception for unknown term "${term}"`);
    if (!reason) problems.push(`${name}: exception for "${text}" gives no reason`);
    excepted.set(`${term}\u0000${text}`, false);
  }
  const flag = (term, key, message) => {
    const id = `${term}\u0000${key}`;
    if (excepted.has(id)) excepted.set(id, true); else problems.push(`${file}: "${key}" ${message}`);
  };
  for (const [key, value] of Object.entries(pack.messages)) {
    const entry = wanted.get(key);
    if (!entry) continue;
    // Each translated form with the English it stands for: a plural's one form translates the English one form.
    const forms = typeof value === 'string' ? [[value, key]] : Object.entries(value).map(([form, text]) => [text, form === 'one' && entry.one !== undefined ? entry.one : key]);
    for (const [text, english] of forms) {
      const source = shared.plain(english), translated = shared.plain(text);
      for (const {term, english: names, use, match, avoid} of terms) {
        if (names.test(source) && !match.test(translated)) flag(term, key, `does not use "${use}" for "${term}"`);
        for (const [variant, found] of avoid) if (found.test(translated)) flag(term, key, `uses ${JSON.stringify(translated.match(found)[0])} (avoided: ${variant}); the term for "${term}" is "${use}"`);
      }
      for (const [variant, found] of address) if (found.test(translated)) flag('address', key, `uses ${JSON.stringify(translated.match(found)[0])} (avoided: ${variant}); this pack addresses the reader with ${glossary.address.use}`);
      if (same.has(key)) continue;
      if (/\p{L}{2}/u.test(words(key)) && words(text).trim() === words(english).trim()) problems.push(`${file}: "${key}" is left in English`);
      else for (const [word, found] of shared.english) {
        const hit = translated.match(found);
        if (hit && !terms.some(({match}) => match.test(hit[0]))) { problems.push(`${file}: "${key}" has the English word "${word}"`); break; }
      }
    }
  }
  for (const text of glossary.same_as_english) if (!wanted.has(text)) problems.push(`${name}: same_as_english lists unknown text "${text}"`);
  for (const [id, used] of excepted) if (!used) problems.push(`${name}: the exception for "${id.split('\u0000')[1]}" (${id.split('\u0000')[0]}) is no longer needed`);
  return problems;
}

/** Everything wrong with one pack: missing or unknown text, plural forms, placeholders and terms. */
function packProblems(file, pack, glossary, wanted, shared) {
  const problems = [];
  if (`${pack.locale}.json` !== file) problems.push(`${file}: locale ${pack.locale} does not match the file name`);
  for (const key of wanted.keys()) if (!(key in pack.messages)) problems.push(`${file}: missing "${key}"`);
  for (const [key, value] of Object.entries(pack.messages)) {
    const entry = wanted.get(key);
    if (!entry) { problems.push(`${file}: unknown "${key}"`); continue; }
    problems.push(...pluralProblems(file, pack.locale, key, entry, value));
    // Every placeholder of the English text stays; {count} is checked with the plural forms.
    const expected = placeholders(key).split(',').filter(Boolean);
    for (const form of typeof value === 'string' ? [value] : Object.values(value)) {
      const got = placeholders(form).split(',').filter(Boolean);
      if (got.some(name => !expected.includes(name)) || expected.some(name => name !== 'count' && !got.includes(name)))
        problems.push(`${file}: placeholders differ in "${key}"`);
    }
  }
  return [...problems, ...glossaryProblems(file, pack, glossary, wanted, shared)];
}

/** A small pack with one fault of each kind: the check must report exactly these, so a change
 * that stops it from finding a fault fails here instead of passing every real pack. */
function controlProblems() {
  const wanted = new Map([
    {text: 'Remove the coordinator'}, {text: 'Open pairing'}, {text: 'Choose a radio'}, {text: 'Remove {network}'},
    {text: 'Pair it with the gateway'}, {text: 'Close'}, {text: 'Use zeesm backup restore'}, {text: '{count} devices', one: '{count} device'},
  ].map(entry => [entry.text, entry]));
  const shared = sharedGlossary({terms: {coordinator: String.raw`\bcoordinators?\b`, pairing: String.raw`\bpair(?:s|ed|ing)?\b`, backup: String.raw`\bbackups?\b`}, english: ['the'], same_everywhere: [], verbatim: ['zeesm backup restore']});
  const glossary = {locale: 'de', address: {use: 'Sie', avoid: ['Wähle']}, same_as_english: [], exceptions: [], terms: {
    coordinator: {use: 'Koordinator', match: 'koordinator', avoid: ['Coordinator']}, pairing: {use: 'koppeln', match: 'koppel', avoid: []}, backup: {use: 'Sicherung', match: 'sicherung', avoid: []}}};
  const pack = {locale: 'de', messages: {'Remove the coordinator': 'Den Coordinator entfernen', 'Open pairing': 'Open pairing', 'Choose a radio': 'Wähle ein Funkmodul',
    'Remove {network}': '{netzwerk} entfernen', 'Pair it with the gateway': 'Koppeln Sie es mit the Gateway', Close: 'Schließen', 'Use zeesm backup restore': 'zeesm backup restore verwenden',
    '{count} devices': {one: 'Ein Gerät', other: 'Geräte'}}};
  return packProblems('de.json', pack, glossary, wanted, shared);
}
const CONTROLS = [
  'de.json: placeholders differ in "Remove {network}"',
  'de.json: the other form of "{count} devices" also counts numbers other than one but has no {count}',
  'de.json: "Remove the coordinator" does not use "Koordinator" for "coordinator"',
  'de.json: "Remove the coordinator" uses "Coordinator" (avoided: Coordinator); the term for "coordinator" is "Koordinator"',
  'de.json: "Open pairing" does not use "koppeln" for "pairing"',
  'de.json: "Open pairing" is left in English',
  'de.json: "Choose a radio" uses "Wähle" (avoided: Wähle); this pack addresses the reader with Sie',
  'de.json: "Pair it with the gateway" has the English word "the"',
];

function check() {
  const {source, problems} = extract();
  const controls = controlProblems();
  if (JSON.stringify(controls) !== JSON.stringify(CONTROLS)) problems.push(`the check reports for its control pack:\n  ${controls.join('\n  ')}\ninstead of:\n  ${CONTROLS.join('\n  ')}`);
  const stored = JSON.parse(readFileSync(join(root, 'i18n', 'source.json'), 'utf8'));
  if (JSON.stringify(stored) !== JSON.stringify(source)) problems.push('i18n/source.json is stale: run `node scripts/i18n.mjs extract`');
  const wanted = new Map(source.map(s => [s.text, s]));
  const shared = sharedGlossary(JSON.parse(readFileSync(join(glossaries, 'terms.json'), 'utf8')));
  for (const text of shared.same) if (!wanted.has(text)) problems.push(`glossary/terms.json: same_everywhere lists unknown text "${text}"`);
  for (const snippet of shared.verbatim) if (!source.some(entry => entry.text.includes(snippet))) problems.push(`glossary/terms.json: no English text contains the verbatim "${snippet}"`);
  for (const file of readdirSync(packs).filter(f => f.endsWith('.json'))) {
    const pack = JSON.parse(readFileSync(join(packs, file), 'utf8'));
    const glossaryFile = join(glossaries, `${pack.locale}.json`);
    if (!existsSync(glossaryFile)) { problems.push(`${file}: no glossary/${pack.locale}.json`); continue; }
    problems.push(...packProblems(file, pack, JSON.parse(readFileSync(glossaryFile, 'utf8')), wanted, shared));
  }
  if (problems.length) { console.error(problems.join('\n')); process.exit(1); }
  console.log(`${source.length} source strings; packs complete and consistent with their glossaries; the control pack's ${CONTROLS.length} faults are reported`);
}

const command = process.argv[2];
if (command === 'extract') {
  const {source, problems} = extract();
  if (problems.length) { console.error(problems.join('\n')); process.exit(1); }
  writeFileSync(join(root, 'i18n', 'source.json'), JSON.stringify(source, null, 1) + '\n');
  console.log(`${source.length} source strings`);
} else if (command === 'check') check();
else if (command === 'index') {
  const out = join(root, 'dist-languages'); mkdirSync(out, {recursive: true});
  // Browser specs regenerate the index while others serve it: a file is replaced whole, never seen half-written.
  // Parallel browser containers share this folder and their processes can have the same ID, so each
  // temporary file has a name of its own.
  const replace = (file, bytes) => { const part = join(out, `.${file}.${randomUUID()}.part`); writeFileSync(part, bytes); renameSync(part, join(out, file)); };
  const languages = [];
  for (const file of readdirSync(packs).filter(f => f.endsWith('.json')).sort()) {
    const pack = JSON.parse(readFileSync(join(packs, file), 'utf8'));
    const bytes = Buffer.from(JSON.stringify(pack));
    replace(file, bytes);
    languages.push({locale: pack.locale, name: pack.name, file, size: bytes.length, sha256: createHash('sha256').update(bytes).digest('hex'), machine_translated: !!pack.machine_translated});
  }
  replace('index.json', JSON.stringify({schema_version: 1, languages}) + '\n');
  console.log(`${languages.length} language packs in dist-languages/`);
} else { console.error('usage: node scripts/i18n.mjs extract|check|index'); process.exit(2); }
