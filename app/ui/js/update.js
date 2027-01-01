// Says when a newer Boxolotl is out, and installs it.
import { h } from './vdom.js';
import * as u from './ui.js';
import { finished } from './create.js';

const { app, call, attempt, button, icon } = u;

const HOUR = 60 * 60 * 1000;
/** This is always about the Boxolotl on this Mac, also while the window shows another one. */
const here = (method, more = {}) => call(method, { tag: app.news.update.tag, ...more }, null);
let loading = false;

async function ask(now) {
  app.news = await call('app.update', { now }, null);
  u.redraw();
  const o = app.news.outcome;
  if (o?.worked) u.toast(`Boxolotl ${o.version} is installed.`);
  else if (o) u.tell(`Boxolotl ${o.version} did not open`, 'So you have the version before it again, with all your machines and settings. Please tell us about it: the guide says how, under "When something goes wrong".');
}

/** The core decides whether it is time to ask GitHub again. */
export const look = () => ask(false).catch(() => {});
export function watch() {
  setTimeout(look, 3000);
  setInterval(look, HOUR);
}

const hide = () => attempt(async () => { await here('app.hide_update'); app.news.hidden = true; u.redraw(); });

/** The notes are written for GitHub. Here they are plain text. */
const plain = (s) => s.replace(/```\w*\n?/g, '').replace(/\*\*|`/g, '').replace(/^#+ */gm, '').replace(/^[-*] /gm, '• ').replace(/\[([^\]]+)\]\([^)]+\)/g, '$1');

/** Loads the new version next to this one. Nothing changes until the restart. */
const install = () => attempt(async () => {
  loading = true;
  u.redraw();
  try {
    const { job } = await here('app.install_update');
    app.news.ready = Boolean((await finished(job, null))?.ready);
  } finally { loading = false; }
  if (app.news.ready) restart();
});

function restart() {
  const s = { busy: false, error: '' };
  const go = async (e) => {
    e.preventDefault();
    Object.assign(s, { busy: true, error: '' });
    u.redraw();
    // When this works, the window closes and the new one opens.
    try { await here('app.finish_update'); } catch (x) { Object.assign(s, { busy: false, error: x.message || String(x) }); }
    u.redraw();
  };
  return u.dialog((close) => h('form', { class: 'ask', onsubmit: go },
    h('h2', null, `Boxolotl ${app.news.update.version} is ready`),
    h('p', null, 'Boxolotl closes for a moment and opens again as the new version. Your machines have to be off or saved.'),
    s.error && h('p', { class: 'error', role: 'alert' }, s.error),
    h('footer', null, button('Later', () => close(), { disabled: s.busy }),
      h('button', { class: 'primary', disabled: s.busy, ref: (e) => e.focus() }, s.busy ? 'Installing…' : 'Restart Boxolotl'))), 'small');
}

function show() {
  if (app.news.ready) return restart();
  const { update: n, install: can } = app.news;
  const a = app.about;
  const page = () => attempt(() => here('app.open_update'));
  const how = can ? 'Boxolotl loads the new version and tries it, and then opens again with it.' : 'Download the new version, shut down your machines, and install it like this one.';
  return u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(); (can ? install : page)(); } },
    h('h2', null, `Boxolotl ${n.version} is out`),
    a && h('p', null, `You have ${a.version}${a.test ? `, test ${a.test}` : ''}. ${how} Your machines and settings stay.`),
    n.notes && h('div', { class: 'news', tabindex: '0' }, plain(n.notes)),
    h('footer', null, button('Close', () => close()), can && button('Open the download page', page), h('button', { class: 'primary' }, can ? 'Install' : 'Open the download page'))));
}

export function strip() {
  const n = app.news;
  if (!n?.update || (n.hidden && !loading && !n.ready)) return null;
  const say = (text, ...more) => h('div', { class: 'strip news-strip', role: 'status', key: 'news' }, h('span', null, `Boxolotl ${n.update.version} ${text}`), more);
  if (loading) return say('is being loaded…');
  if (n.ready) return say('is ready.', button('Restart Boxolotl', restart));
  return say('is out.', button('See what is new', show), h('button', { type: 'button', class: 'square quiet', 'aria-label': 'Close', onclick: hide }, icon('close')));
}

export const check = () => attempt(async () => {
  await ask(true);
  if (loading) return;
  if (app.news.update) show();
  else u.toast('You have the newest version.');
});
