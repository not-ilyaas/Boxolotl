// Collects the licences of everything that is built into the Mac programs, in
// THIRD-PARTY-LICENCES.txt. Run it after a change of Cargo.lock:
//   node scripts/licences.mjs           writes the file
//   node scripts/licences.mjs --check   only says whether it still fits
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

process.chdir(join(import.meta.dirname, '..'));
const out = 'THIRD-PARTY-LICENCES.txt';
const meta = JSON.parse(execFileSync('cargo', ['metadata', '--format-version', '1', '--locked', '--filter-platform', 'aarch64-apple-darwin'], { maxBuffer: 1 << 28, stdio: ['ignore', 'pipe', 'ignore'] }));

// What the programs contain, without the tools and tests that only build them.
const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]));
const seen = new Set();
const visit = (id) => {
  if (seen.has(id)) return;
  seen.add(id);
  for (const d of nodes.get(id).deps) if (d.dep_kinds.some((k) => k.kind === null)) visit(d.pkg);
};
meta.workspace_members.forEach(visit);
const parts = meta.packages.filter((p) => p.source && seen.has(p.id)).sort((a, b) => a.name.localeCompare(b.name, 'en') || a.version.localeCompare(b.version, 'en'));

const tidy = (s) => s.replace(/^\uFEFF/, '').replace(/\r/g, '').replace(/[ \t]+$/gm, '').trim();
const read = (f) => tidy(readFileSync(f, 'utf8'));
const standard = {
  'Apache-2.0': () => read('LICENSE'),
  MIT: (p) => `Copyright (c) ${p.authors.map((a) => a.replace(/ *<.*>/, '')).join(', ') || `the authors of ${p.name}`}\n\n${mit}`,
};
const mit = `Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.`;

/** The texts that a part comes with. Where it offers a choice, this takes MIT. */
function texts(p) {
  const dir = dirname(p.manifest_path);
  const files = readdirSync(dir).filter((f) => /^(licen[sc]e|copying|copyright|notice|unlicense)/i.test(f) && statSync(join(dir, f)).isFile() && !/\.spdx$/i.test(f)).sort();
  if (p.license_file && existsSync(join(dir, p.license_file)) && !files.includes(p.license_file)) files.push(p.license_file);
  const choice = /( OR |\/)/.test(p.license || '') && !/ AND /.test(p.license);
  const free = choice && files.filter((f) => /mit/i.test(f) || /Permission is hereby granted, free of charge/.test(read(join(dir, f))));
  const kept = free?.length ? [...new Set([free[0], ...files.filter((f) => /^(notice|copyright)/i.test(f))])] : files;
  if (kept.length) return kept.map((f) => read(join(dir, f)));
  // Published without its text, which another part has: one from the same
  // source, or one with a licence that names nobody.
  const twin = parts.find((x) => x !== p && x.license === p.license && (p.license === 'MPL-2.0' || (p.repository && x.repository === p.repository)) && readdirSync(dirname(x.manifest_path)).some((f) => /^licen[sc]e/i.test(f)));
  if (twin) return texts(twin);
  const name = /\bMIT\b/.test(p.license) ? 'MIT' : /Apache-2\.0/.test(p.license) ? 'Apache-2.0' : null;
  if (!name) throw new Error(`${p.name} has the licence ${p.license} and no text for it.`);
  missing.push(`${p.name} (${name})`);
  return [standard[name](p)];
}
const missing = [];
const groups = new Map();
for (const p of parts) {
  for (const t of texts(p)) {
    const key = t.replace(/\s+/g, ' ').toLowerCase();
    if (!groups.has(key)) groups.set(key, { text: t, parts: [] });
    groups.get(key).parts.push(`${p.name} ${p.version}`);
  }
}
const line = '='.repeat(78);
const wrap = (words) => words.reduce((all, w) => { const l = all.at(-1); if (l && (l + ', ' + w).length < 78) all[all.length - 1] = `${l}, ${w}`; else all.push(w); return all; }, []).join(',\n');
const whole = `Boxolotl is made with the work of others. These are the licences of the ${parts.length} parts
that are built into its programs. Their sources are on https://crates.io, under
the names and versions given here. Rust's standard library is also part of them:
https://github.com/rust-lang/rust, under the MIT licence and the Apache License 2.0.

${[...groups.values()].map((g) => `${line}\n${wrap(g.parts)}\n${line}\n\n${g.text}\n`).join('\n')}`;

if (process.argv.includes('--check')) {
  if (!existsSync(out) || read(out) !== tidy(whole)) { console.error(`${out} is out of date. Run: node scripts/licences.mjs`); process.exit(1); }
} else {
  writeFileSync(out, `${tidy(whole)}\n`);
}
console.log(`${parts.length} parts, ${groups.size} texts${missing.length ? `, standard text for ${missing.join(', ')}` : ''}`);
