// Puts the website together: copies site/, adds the app's window for the demo, and
// fills in the newest version.
//   node scripts/site.mjs <folder>
import { cpSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

process.chdir(join(import.meta.dirname, '..'));
const out = process.argv[2];
if (!out) throw new Error('usage: node scripts/site.mjs <folder>');
const repo = 'not-ilyaas/Boxolotl';
const file = 'Boxolotl-mac.tar.gz';

const token = process.env.GITHUB_TOKEN;
const r = await fetch(`https://api.github.com/repos/${repo}/releases?per_page=100`, { headers: token ? { authorization: `Bearer ${token}` } : {} });
if (!r.ok) throw new Error(`GitHub answered ${r.status}.`);

/** As in crates/boxolotl-core/src/update.rs: a finished version comes after its tests. */
const number = (tag) => { const m = /^v(\d+)\.(\d+)\.(\d+)(?:-test\.(\d+))?$/.exec(tag); return m && [+m[1], +m[2], +m[3], m[4] ? +m[4] : Infinity]; };
const later = (a, b) => { const i = a.findIndex((x, n) => x !== b[n]); return i < 0 ? 0 : b[i] - a[i]; };
const newest = (await r.json())
  .filter((x) => !x.draft && number(x.tag_name) && x.assets.some((a) => a.name === file && a.state === 'uploaded'))
  .sort((a, b) => later(number(a.tag_name), number(b.tag_name)))[0];
if (!newest) throw new Error('There is no version to download.');
const [x, y, z, test] = number(newest.tag_name);

cpSync('site', out, { recursive: true });
for (const part of ['js', 'img', 'style.css']) cpSync(join('app/ui', part), join(out, 'demo', part), { recursive: true });
const page = join(out, 'index.html');
let links = 0;
let names = 0;
const html = readFileSync(page, 'utf8')
  .replace(/data-file href="[^"]*"/g, () => { links++; return `href="https://github.com/${repo}/releases/download/${newest.tag_name}/${file}"`; })
  .replace(/<span data-version>[^<]*<\/span>/g, () => { names++; return test === Infinity ? `version ${x}.${y}.${z}` : `test version ${test} of ${x}.${y}.${z}`; });
if (!links || !names) throw new Error('The page has no place for the version.');
writeFileSync(page, html);

const demo = join(out, 'demo', 'index.html');
const old = readFileSync(demo, 'utf8');
const filled = old.replace('data-version="0.1.0" data-test="" data-built=""', `data-version="${x}.${y}.${z}" data-test="${test === Infinity ? '' : test}" data-built="${newest.published_at}"`);
if (filled === old) throw new Error('The demo has no place for the version.');
writeFileSync(demo, filled);
console.log(`${newest.tag_name}, ${links} links`);
