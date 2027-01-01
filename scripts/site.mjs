// Puts the website together: copies site/, adds the app's window for the demo, makes
// the pages of the guide, and fills in the newest version.
//   node scripts/site.mjs <folder>
import { cpSync, existsSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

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
const all = (await r.json())
  .filter((x) => !x.draft && number(x.tag_name) && x.assets.some((a) => a.name === file && a.state === 'uploaded'))
  .sort((a, b) => later(number(a.tag_name), number(b.tag_name)));
// Strangers get a finished version, also while the next one is being tested.
const newest = all.find((x) => number(x.tag_name)[3] === Infinity) ?? all[0];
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

// ---- The guide --------------------------------------------------------------------
// Each file in site/guide has only its text. This is their order.
const parts = {
  'Begin here': ['start', 'linux', 'windows', 'macos'],
  'Use your machines': ['checkpoints', 'networks', 'usb', 'copies', 'disks', 'macs', 'keys'],
  Help: ['problems', 'data', 'limits'],
};
const guide = join(out, 'guide');
const around = readFileSync(join(guide, 'page.html'), 'utf8').replace(/<!-- What is around.*?-->\n/s, '');
rmSync(join(guide, 'page.html'));
const plain = (s) => s.replace(/<[^>]+>/g, '').replace(/"/g, '&quot;').trim();
const one = (name, text, what) => { const m = what.exec(text); if (!m) throw new Error(`guide/${name}.html has no ${what}`); return m[1]; };
const pages = new Map(['index', ...Object.values(parts).flat()].map((name) => {
  const text = readFileSync(join(guide, `${name}.html`), 'utf8');
  return [name, { text, title: plain(one(name, text, /<h1>(.*?)<\/h1>/)), about: one(name, text, /<p class="lead">(.*?)<\/p>/) }];
}));
for (const f of readdirSync(guide)) if (f.endsWith('.html') && !pages.has(f.slice(0, -5))) throw new Error(`guide/${f} is in no part of the guide.`);
const order = [...pages.keys()].slice(1);
const list = Object.entries(parts).map(([part, names]) => `<h2>${part}</h2>\n<dl>\n${names.map((n) => `<div><dt><a href="${n}.html">${pages.get(n).title}</a></dt><dd>${pages.get(n).about.replace(/<[^>]+>/g, '')}</dd></div>`).join('\n')}\n</dl>`).join('\n');
for (const [name, p] of pages) {
  const here = (n) => (n === name ? ' aria-current="page"' : '');
  const beside = (n, label) => (n ? `<a href="${n}.html"><span>${label}</span><b>${pages.get(n).title}</b></a>` : '');
  const i = order.indexOf(name);
  const fill = {
    title: name === 'index' ? 'Guide to Boxolotl' : `${p.title} - Boxolotl guide`,
    about: plain(p.about),
    file: name === 'index' ? '' : `${name}.html`,
    source: `${name}.html`,
    pages: `<a class="all" href="./"${here('index')}>All pages</a>\n${Object.entries(parts).map(([part, names]) => `<b>${part}</b>\n${names.map((n) => `<a href="${n}.html"${here(n)}>${pages.get(n).title}</a>`).join('\n')}`).join('\n')}`,
    text: p.text.replace('<!-- pages -->', () => `<div class="list">\n${list}\n</div>`).trim(),
    next: i < 0 ? '' : `<div class="next">${beside(order[i - 1], 'Before')}${beside(order[i + 1], 'Next')}</div>`,
  };
  writeFileSync(join(guide, `${name}.html`), around.replace(/\{(\w+)\}/g, (_, k) => { if (!(k in fill)) throw new Error(`{${k}}`); return fill[k]; }));
}

// A link that leads nowhere stops the website here, and not a visitor later.
const look = ['index.html', 'demo/index.html', ...[...pages.keys()].map((n) => `guide/${n}.html`)];
const ids = new Map();
const broken = [];
for (const from of look) {
  for (const [, to] of readFileSync(join(out, from), 'utf8').matchAll(/(?:href|src|srcset)="([^"]*)"/g)) {
    if (/^(https:|data:)/.test(to)) continue;
    const [path, id] = to.split('#');
    let file = path ? join(dirname(from), path) : from;
    if (/[/\\]$|^\.$/.test(file)) file = join(file, 'index.html');
    if (!existsSync(join(out, file))) { broken.push(`${from}: ${to}`); continue; }
    if (!id) continue;
    if (!ids.has(file)) ids.set(file, new Set([...readFileSync(join(out, file), 'utf8').matchAll(/ id="([^"]+)"/g)].map((m) => m[1])));
    if (!ids.get(file).has(id)) broken.push(`${from}: ${to}`);
  }
}
if (broken.length) throw new Error(`These links lead nowhere:\n${broken.join('\n')}`);
console.log(`${newest.tag_name}, ${links} links, ${pages.size} pages in the guide`);
