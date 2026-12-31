// Puts the screen together and keeps it up to date.
import { h, patch } from './vdom.js';
import * as u from './ui.js';
import { machines, chosen, actions, act, choose, checkpoint } from './machines.js';
import { create, importMachine } from './create.js';
import { editMachine } from './edit.js';
import { rests } from './partner.js';
import * as views from './views.js';
import { saveTemplate, templates } from './templates.js';
import * as update from './update.js';

const { app, call, icon } = u;
const mac = /Mac/.test(navigator.platform);
const nav = { machines: 'Machines', templates: 'Templates', switches: 'Switches', disks: 'Disks', events: 'Events', settings: 'Settings' };

// ---- Keeping up to date --------------------------------------------------------------

let turn = 0;
let working = false;
let again = false;

async function refresh() {
  if (working) { again = true; return; }
  working = true;
  const host = app.host;
  try {
    const one = app.selected.size === 1 ? [...app.selected][0] : null;
    const slow = turn++ % 3 === 0 || again;
    again = false;
    const [vms, detail, jobs, info, switches, events, prefs, disks, kept] = await Promise.all([
      call('vms.list'),
      one && call('vm.get', { id: one }).catch(() => null),
      call('jobs.list'),
      slow ? call('host.info') : app.info,
      slow ? call('switches.list') : app.switches,
      slow || app.tab === 'events' ? call('events.list') : app.events,
      app.prefs && app.view !== 'settings' ? app.prefs : call('host.settings'),
      app.view === 'disks' ? call('disks.list').catch(() => []) : app.disks,
      app.view === 'templates' ? call('templates.list').catch(() => []) : app.templates,
    ]);
    if (host !== app.host) return;
    const old = new Map(app.jobs.map((j) => [j.id, j.state]));
    for (const j of jobs) if (j.state === 'failed' && old.get(j.id) === 'running') u.toast(j.error.message, true);
    Object.assign(app, { vms, jobs, info, switches, events, prefs, disks, templates: kept, offline: null });
    if (detail && app.selected.has(detail.summary.id)) app.detail = detail;
    for (const id of app.selected) if (!vms.some((v) => v.id === id)) app.selected.delete(id);
    if (!app.selected.size && vms.length) { app.selected.add(vms[0].id); again = true; }
    for (const v of vms) {
      if (v.state !== 'running') { app.history.delete(v.id); continue; }
      const past = app.history.get(v.id) || [];
      past.push({ cpu: v.status?.cpu || 0, mem: v.status?.memory_used_mib || 0 });
      app.history.set(v.id, past.slice(-60));
    }
  } catch (e) {
    if (host === app.host) app.offline = e.message || String(e);
  } finally {
    working = false;
    u.redraw();
    if (again) setTimeout(refresh);
  }
}
// A picture of the selected machine's screen, less often because it costs more.
let looking = false;
async function look() {
  const v = app.view === 'machines' && app.tab === 'overview' && chosen().length === 1 && chosen()[0];
  if (looking || document.hidden || !v || !['running', 'paused'].includes(v.state)) return;
  looking = true;
  const p = await call('vm.picture', { id: v.id }).catch(() => null);
  app.picture = p && { id: v.id, src: `data:${p.mime};base64,${p.data}` };
  looking = false;
  u.redraw();
}
setInterval(look, 3000);

app.refresh = () => { again = true; refresh(); };

function goTo(host) {
  Object.assign(app, { host, vms: null, detail: null, info: null, prefs: null, switches: [], events: [], jobs: [], disks: [], templates: null, offline: null });
  app.selected.clear();
  app.history.clear();
  app.picture = null;
  app.refresh();
}

// ---- The screen -----------------------------------------------------------------------

function meter(label, part, words) {
  return h('div', { class: 'meter' }, h('span', null, label), h('b', null, words),
    h('i', { role: 'meter', 'aria-label': label, 'aria-valuenow': Math.round(part * 100) }, h('i', { style: `width:${Math.min(100, part * 100).toFixed(1)}%` })));
}

function side() {
  const i = app.info;
  const running = (app.vms || []).filter((v) => v.state === 'running').length;
  const busy = app.jobs.filter((j) => j.state === 'running');
  return h('aside', { 'data-tauri-drag-region': true },
    h('div', { class: 'logo' }, h('img', { src: `img/logo-${u.theme()}.svg`, alt: 'Boxolotl' })),
    app.hosts.length > 0 && u.select(app.host, [[null, 'This Mac'], ...app.hosts.map((x) => [x.address, x.name])], goTo, { 'aria-label': 'Mac to manage' }),
    h('nav', { 'aria-label': 'Main' }, Object.entries(nav).map(([k, l]) => h('button', {
      type: 'button', 'aria-current': app.view === k ? 'page' : null, onclick: () => { app.view = k; app.refresh(); u.redraw(); },
    }, icon(k), l, k === 'machines' && running > 0 && h('span', { class: 'count', title: `${running} running` }, running)))),
    h('span', { class: 'gap' }),
    busy.map((j) => h('div', { class: 'job', key: j.id }, h('span', null, j.title), h('button', { type: 'button', class: 'quiet square', 'aria-label': `Stop: ${j.title}`, onclick: () => u.attempt(() => call('jobs.cancel', { id: j.id })) }, icon('close')), h('progress', { max: 1, value: j.progress }))),
    i && h('div', { class: 'host' }, h('b', { title: i.system }, app.host ? i.name : `${i.name}`),
      meter('Processor', i.cpu / 100, `${Math.round(i.cpu)}%`), meter('Memory', i.memory_used_mib / i.memory_total_mib, `${Math.round(i.memory_used_mib / 1024)} of ${Math.round(i.memory_total_mib / 1024)} GB`)));
}

function screen() {
  const i = app.info;
  const top = app.offline ? h('div', { class: 'strip bad', role: 'alert' }, app.offline)
    : i?.preview ? h('div', { class: 'strip' }, 'Preview. This computer cannot run Mac virtual machines, so they are simulated.')
      : i && !i.apple ? h('div', { class: 'strip bad' }, i.apple_reason) : null;
  return h('div', { class: 'app' }, side(), h('div', { class: 'body' }, top, update.strip(), app.view === 'machines' ? machines() : { ...views, templates }[app.view]()));
}

u.onDraw(() => patch(document.getElementById('root'), screen(), u.dialogs(), palette(), u.menuView(),
  h('div', { class: 'toasts', role: 'status', 'aria-live': 'polite', popover: 'manual', ref: (e) => e.showPopover?.() },
    app.toasts.map((t) => h('div', { key: t.id, class: `toast ${t.bad ? 'bad' : ''}` }, h('span', null, t.text), h('button', { type: 'button', class: 'square quiet', 'aria-label': 'Close', onclick: () => u.dismiss(t) }, icon('close')))))));

// ---- Command palette --------------------------------------------------------------------

let pal = null;
function commands() {
  const out = [
    { label: 'New machine', run: create }, { label: 'Import a machine', run: importMachine },
    u.theme() === 'dark' ? { label: 'Use the light theme', run: () => u.setTheme('light') } : { label: 'Use the dark theme', run: () => u.setTheme('dark') },
    ...Object.entries(nav).map(([k, l]) => ({ label: `Go to ${l}`, run: () => { app.view = k; app.refresh(); } })),
  ];
  for (const v of app.vms || []) {
    if (v.problem) continue;
    for (const a of actions) if (a.can(v)) out.push({ label: `${a.label}: ${v.name}`, run: () => act(a.id, [v]) });
    out.push({ label: `Settings: ${v.name}`, run: () => editMachine(v.id) }, { label: `Checkpoint: ${v.name}`, run: () => checkpoint(v) },
      ...(v.state === 'off' && !rests(v) ? [{ label: `Save as template: ${v.name}`, run: () => saveTemplate(v) }] : []),
      { label: `Show ${v.name}`, run: () => { app.view = 'machines'; app.filter = ''; choose(v.id); } });
  }
  return out;
}
function matches() {
  const words = pal.q.toLowerCase().split(/\s+/).filter(Boolean);
  return commands().filter((c) => words.every((w) => c.label.toLowerCase().includes(w))).slice(0, 9);
}
function palette() {
  if (!pal) return null;
  const found = matches();
  pal.i = Math.max(0, Math.min(pal.i, found.length - 1));
  const close = () => { pal = null; u.redraw(); };
  const go = (c) => { close(); c?.run(); };
  return h('dialog', { class: 'palette', ref: (e) => e.showModal(), oncancel: (e) => { e.preventDefault(); close(); }, onclick: (e) => { if (e.target === e.currentTarget) close(); } },
    h('input', {
      placeholder: 'What do you want to do?', 'aria-label': 'Command', value: pal.q, ref: (e) => e.focus(), oninput: (e) => { pal.q = e.target.value; pal.i = 0; u.redraw(); },
      onkeydown: (e) => {
        if (e.key === 'ArrowDown') pal.i++;
        else if (e.key === 'ArrowUp') pal.i--;
        else if (e.key === 'Enter') go(found[pal.i]);
        else return;
        e.preventDefault();
        u.redraw();
      },
    }),
    h('ul', { role: 'listbox' }, found.map((c, n) => h('li', { role: 'option', 'aria-selected': n === pal.i, onclick: () => go(c) }, c.label)), !found.length && h('li', { class: 'none' }, 'No such command.')));
}

addEventListener('keydown', (e) => {
  if (!(mac ? e.metaKey : e.ctrlKey) || e.altKey) return;
  const k = e.key.toLowerCase();
  if (app.dialogs.length) return;
  if (k === 'k') { pal = pal ? null : { q: '', i: 0 }; u.redraw(); } else if (pal) return;
  else if (k === 'n') create();
  else if (k === ',') { app.view = 'settings'; app.refresh(); u.redraw(); } else if (k === 'f' && app.view === 'machines') document.getElementById('find')?.focus();
  else if (k === 'i' && chosen().length === 1) editMachine(chosen()[0].id);
  else if (/^[1-6]$/.test(k)) { app.view = Object.keys(nav)[k - 1]; app.refresh(); u.redraw(); } else return;
  e.preventDefault();
});

setInterval(() => { if (!document.hidden) refresh(); }, 1000);
document.addEventListener('visibilitychange', () => { if (!document.hidden) app.refresh(); });
call('hosts.list', null, null).then((x) => { app.hosts = x; }, () => {});
call('app.about', null, null).then((x) => { app.about = x; u.redraw(); }, () => {});
update.watch();
u.windowTheme();
app.refresh();
u.redraw();
