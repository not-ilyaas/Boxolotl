// Says when a newer Boxolotl is out.
import { h } from './vdom.js';
import * as u from './ui.js';

const { app, call, attempt, button, icon } = u;

const HOUR = 60 * 60 * 1000;
const ask = async (now) => { app.news = await call('app.update', { now }, null); u.redraw(); };

/** The core decides whether it is time to ask GitHub again. */
export const look = () => ask(false).catch(() => {});
export function watch() {
  setTimeout(look, 3000);
  setInterval(look, HOUR);
}

const hide = () => attempt(async () => { await call('app.hide_update', { tag: app.news.update.tag }, null); app.news.hidden = true; u.redraw(); });

/** The notes are written for GitHub. Here they are plain text. */
const plain = (s) => s.replace(/```\w*\n?/g, '').replace(/\*\*|`/g, '').replace(/^#+ */gm, '').replace(/^[-*] /gm, '• ').replace(/\[([^\]]+)\]\([^)]+\)/g, '$1');

function show() {
  const n = app.news.update;
  const a = app.about;
  return u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(); attempt(() => call('app.open_update', { tag: n.tag }, null)); } },
    h('h2', null, `Boxolotl ${n.version} is out`),
    a && h('p', null, `You have ${a.version}${a.test ? `, test ${a.test}` : ''}. Download the new version, shut down your machines, and install it like this one. Your machines and settings stay.`),
    n.notes && h('div', { class: 'news', tabindex: '0' }, plain(n.notes)),
    h('footer', null, button('Close', () => close()), h('button', { class: 'primary' }, 'Open the download page'))));
}

export const strip = () => app.news?.update && !app.news.hidden && h('div', { class: 'strip news-strip', role: 'status', key: 'news' },
  h('span', null, `Boxolotl ${app.news.update.version} is out.`), button('See what is new', show), h('button', { type: 'button', class: 'square quiet', 'aria-label': 'Close', onclick: hide }, icon('close')));

export const check = () => attempt(async () => {
  await ask(true);
  if (app.news.update) show();
  else u.toast('You have the newest version.');
});
