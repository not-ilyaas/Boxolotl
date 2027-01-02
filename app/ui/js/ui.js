// Shared state, talking to the core, and small building blocks.
import { h } from './vdom.js';

export const app = {
  host: null, hosts: [], info: null, prefs: null, about: null, news: null,
  view: 'machines', vms: null, selected: new Set(), detail: null, tab: 'overview', filter: '',
  history: new Map(), picture: null, jobs: [], switches: [], events: [], templates: null, offline: null,
  dialogs: [], toasts: [], menu: null,
};

let draw = () => {};
let queued = false;
export const onDraw = (f) => { draw = f; };
export function redraw() {
  if (queued) return;
  queued = true;
  requestAnimationFrame(() => { queued = false; draw(); });
}

// ---- The core ---------------------------------------------------------------

const tauri = window.__TAURI__;

export async function call(method, params = null, host = app.host) {
  if (tauri) return tauri.core.invoke('rpc', { host, method, params });
  const r = await fetch('/rpc', { method: 'POST', body: JSON.stringify({ host, method, params }) });
  const v = await r.json();
  if (v.error) throw v.error;
  return v.ok;
}

// ---- Theme --------------------------------------------------------------------

export const theme = () => document.documentElement.dataset.theme;
export function setTheme(t) {
  document.documentElement.dataset.theme = t;
  localStorage.setItem('theme', t);
  windowTheme();
  redraw();
}
/** The title bar and the file dialogs are drawn by macOS and need telling. */
export const windowTheme = () => tauri?.window.getCurrentWindow().setTheme(theme());

/** Runs something the user asked for, and tells them when it fails. */
export async function attempt(f) {
  try {
    return await f();
  } catch (e) {
    toast(e.message || String(e), true);
    return undefined;
  } finally {
    app.refresh?.();
  }
}

/** Starts machines, and asks first when macOS would keep too little memory. */
export async function start(all) {
  const short = [];
  const go = (force) => (v) => attempt(async () => {
    try { await call('vm.action', { id: v.id, action: 'start', force }); } catch (e) {
      if (force || e.code !== 'memory_short') throw e;
      short.push([v, e.message]);
    }
  });
  await Promise.all(all.map(go(false)));
  if (!short.length) return;
  const title = short.length === 1 ? `Start "${short[0][0].name}" anyway?` : `Start ${short.length} machines anyway?`;
  if (await confirm(title, `${short[0][1]} Below that, the whole Mac can become slow.`, 'Start anyway')) await Promise.all(short.map(([v]) => go(true)(v)));
}

export function toast(text, bad = false) {
  // A task that fails says so itself, and so does whoever waited for it.
  if (app.toasts.some((t) => t.text === text)) return;
  const t = { text, bad, id: Symbol('toast') };
  app.toasts.push(t);
  setTimeout(() => dismiss(t), bad ? 12000 : 4000);
  redraw();
}
export function dismiss(t) {
  app.toasts = app.toasts.filter((x) => x !== t);
  redraw();
}

// ---- Dialogs ------------------------------------------------------------------

/** Shows `body(close)` as a dialog. The promise gives what `close` was called with. */
export function dialog(body, cls = '') {
  return new Promise((done) => {
    const d = { id: Symbol('dialog'), cls };
    d.close = (v) => {
      app.dialogs = app.dialogs.filter((x) => x !== d);
      redraw();
      done(v);
    };
    d.body = () => body(d.close);
    app.dialogs.push(d);
    redraw();
  });
}

export function dialogs() {
  return app.dialogs.map((d) => h('dialog', {
    key: d.id, class: d.cls, ref: (e) => e.showModal(),
    oncancel: (e) => { e.preventDefault(); d.close(); },
  }, d.body()));
}

export const confirm = (title, text, yes, danger = true) => dialog((close) => h('form', {
  class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); },
}, h('h2', null, title), text && h('p', null, text),
h('footer', null, button('Cancel', () => close(false)),
  h('button', { class: danger ? 'danger' : 'primary', ref: (e) => e.focus() }, yes))), 'small');

export const tell = (title, text) => dialog((close) => h('form', {
  class: 'ask', onsubmit: (e) => { e.preventDefault(); close(); },
}, h('h2', null, title), h('p', null, text), h('footer', null, h('button', { class: 'primary', ref: (e) => e.focus() }, 'OK'))), 'small');

export function ask(title, value = '', { label = 'Name', yes = 'OK', text = '' } = {}) {
  const s = { value: String(value) };
  return dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(s.value.trim()); } },
    h('h2', null, title), text && h('p', null, text),
    field(label, h('input', { value: s.value, ref: (e) => e.select(), oninput: (e) => { s.value = e.target.value; redraw(); } })),
    h('footer', null, button('Cancel', () => close()), h('button', { class: 'primary', disabled: !s.value.trim() }, yes))), 'small');
}

/** Gives text to the clipboard. The old way also works where the new one is not allowed. */
export async function copy(s) {
  try { await navigator.clipboard.writeText(s); } catch {
    const e = document.createElement('textarea');
    e.value = s;
    ([...document.querySelectorAll('dialog:modal')].pop() || document.body).append(e);
    e.select();
    document.execCommand('copy');
    e.remove();
  }
  toast('Copied.');
}

/** Files of another Mac cannot be browsed, so their path is typed in. */
export async function pickPath({ title, folder = false, save = null, extensions = null }) {
  if (tauri && !app.host) {
    const filters = extensions ? [{ name: 'Files', extensions }] : undefined;
    return save !== null
      ? tauri.dialog.save({ title, defaultPath: save, filters })
      : tauri.dialog.open({ title, directory: folder, multiple: false, filters });
  }
  return ask(title, save || '', { label: folder ? 'Full path of the folder' : 'Full path of the file', yes: 'Choose' });
}

// ---- Pieces -------------------------------------------------------------------

export const button = (label, onclick, props = {}) => h('button', { type: 'button', onclick, ...props }, label);

const icons = {
  start: 'M7 4.5v15l12-7.5z', pause: 'M7 5h3.5v14H7zM13.5 5H17v14h-3.5z', off: 'M12 3v9M6.5 6.5a8 8 0 1 0 11 0',
  screen: 'M3 5h18v11H3zM9 20h6M12 16v4', save: 'M5 4h11l3 3v13H5zM8 4v5h7V4M8 20v-6h8v6', reset: 'M20 12a8 8 0 1 1-2.5-5.8M20 3v5h-5',
  camera: 'M4 8h3l2-3h6l2 3h3v11H4zM12 10.5a3 3 0 1 0 0 6 3 3 0 0 0 0-6', gear: 'M4 7h9M17 7h3M4 17h3M11 17h9M15 5v4M9 15v4',
  more: 'M5 12h.01M12 12h.01M19 12h.01', plus: 'M12 5v14M5 12h14', close: 'M6 6l12 12M18 6 6 18', templates: 'M9 9h11v11H9zM15 9V4H4v11h5', machines: 'M4 8l8-4 8 4v8l-8 4-8-4zM4 8l8 4 8-4M12 12v8',
  switches: 'M12 4v5M6 20v-5h12v5M12 9v6M9 4h6', disks: 'M4 7c0-4 16-4 16 0v10c0 4-16 4-16 0zM4 7c0 4 16 4 16 0', events: 'M5 6h14M5 12h14M5 18h9',
  settings: 'M4 7h9M17 7h3M4 17h3M11 17h9M15 5v4M9 15v4', search: 'M10.5 4a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13M15.5 15.5 20 20', shutdown: 'M12 3v9M6.5 6.5a8 8 0 1 0 11 0',
};
export const icon = (name) => h('span', {
  class: `icon ${name === 'start' || name === 'pause' ? 'solid' : ''} ${name === 'more' ? 'dots' : ''}`,
  html: `<svg viewBox="0 0 24 24" aria-hidden="true"><path d="${icons[name]}"/></svg>`,
});

/** The same rule as `VmConfig::resizes`: the screen can change its size while the machine runs. */
export const resizes = (c) => c.engine === 'qemu' && c.boot.kind !== 'bios' && (c.guest !== 'windows' || c.display.virtio);
export const windowsFollows = 'If Windows does not follow a new size right away, open the disc "Boxolotl" in its Explorer and run "Install screen driver" once more. Until then, a new size waits for the next start.';
export const field = (label, control, hint) => h('label', { class: 'field' }, h('span', null, label), control, hint && h('small', null, hint));
export const toggle = (label, on, set, { hint, disabled } = {}) => h('label', { class: `toggle ${disabled ? 'dim' : ''}` },
  h('input', { type: 'checkbox', checked: on, disabled, onchange: (e) => { set(e.target.checked); redraw(); } }),
  h('span', null, label, hint && h('small', null, hint)));
export const select = (value, options, set, props = {}) => h('select', { value: value ?? '', onchange: (e) => { set(e.target.value || null); redraw(); }, ...props },
  options.map(([v, l]) => h('option', { value: v ?? '' }, l)));
export const number = (value, set, props = {}) => h('input', {
  type: 'number', value, min: 1, step: 1, ...props,
  oninput: (e) => { set(e.target.value === '' ? 0 : Number(e.target.value)); redraw(); },
});

/** What people call the Boxolotl that `about` describes. */
export const version = (about) => `${about.version}${about.test ? ` beta ${about.test}` : ''}`;

/** The same rule as in the core: only a NAT switch needs them. */
export const ports = (c) => c.nics.filter((n) => app.switches.find((w) => w.id === n.switch)?.kind === 'nat').flatMap((n) => n.forwards);
/** Where people find a port of this Mac. */
export const places = (f) => {
  const here = `On this Mac: localhost:${f.mac_port}.`;
  return f.local_only || !app.info?.address ? here : `${here} On phones and other devices: ${app.info.address}:${f.mac_port}.`;
};
export const text = (value, set, props = {}) => h('input', { value: value ?? '', ...props, oninput: (e) => { set(e.target.value); redraw(); } });

export function menu(e, items) {
  const r = e.currentTarget.getBoundingClientRect();
  const x = e.type === 'contextmenu' ? e.clientX : r.left;
  const y = e.type === 'contextmenu' ? e.clientY : r.bottom + 4;
  e.preventDefault();
  app.menu = { x, y, items: items.filter(Boolean) };
  redraw();
}
export function menuView() {
  const m = app.menu;
  if (!m) return null;
  const close = () => { app.menu = null; redraw(); };
  return h('div', { class: 'veil', onmousedown: close, oncontextmenu: (e) => { e.preventDefault(); close(); } },
    h('div', {
      class: 'menu', role: 'menu', onmousedown: (e) => e.stopPropagation(),
      ref: (el) => {
        const b = el.getBoundingClientRect();
        el.style.left = `${Math.max(8, Math.min(m.x, innerWidth - b.width - 8))}px`;
        el.style.top = `${Math.max(8, Math.min(m.y, innerHeight - b.height - 8))}px`;
        el.querySelector('button:not(:disabled)')?.focus();
      },
      onkeydown: (e) => {
        const all = [...e.currentTarget.querySelectorAll('button:not(:disabled)')];
        const i = all.indexOf(document.activeElement);
        if (e.key === 'Escape') close();
        else if (e.key === 'ArrowDown') all[(i + 1) % all.length]?.focus();
        else if (e.key === 'ArrowUp') all[(i - 1 + all.length) % all.length]?.focus();
        else return;
        e.preventDefault();
        e.stopPropagation();
      },
    }, m.items.map((i) => (i === '-' ? h('hr') : h('button', {
      role: 'menuitem', class: i.danger ? 'bad' : '', disabled: i.disabled, title: i.why || null, onclick: () => { close(); i.run(); },
    }, i.label)))));
}

// ---- Words and numbers ----------------------------------------------------------

export const states = {
  off: 'Off', starting: 'Starting', running: 'Running', pausing: 'Pausing', paused: 'Paused', resuming: 'Resuming', saving: 'Saving',
  saved: 'Saved', stopping: 'Turning off', installing: 'Installing macOS', not_responding: 'Not responding',
};
export const guests = { linux: 'Linux', mac_os: 'macOS', windows: 'Windows', other: 'Other system' };
export const engines = { apple: 'Apple Virtualization', qemu: 'QEMU' };
export const archs = { arm64: 'ARM', x86_64: 'Intel / AMD' };
export const isLive = (s) => s !== 'off' && s !== 'saved';
export const memory = (mib) => (mib >= 1024 ? `${+(mib / 1024).toFixed(mib % 1024 ? 1 : 0)} GB` : `${mib} MB`);
export const bytes = (b) => (b >= 2 ** 40 ? `${(b / 2 ** 40).toFixed(1)} TB` : b >= 2 ** 30 ? `${(b / 2 ** 30).toFixed(1)} GB` : `${Math.ceil(b / 2 ** 20)} MB`);
export function uptime(ms) {
  const s = Math.floor(ms / 1000);
  const d = Math.floor(s / 86400);
  const two = (n) => String(n).padStart(2, '0');
  const t = `${Math.floor(s / 3600) % 24}:${two(Math.floor(s / 60) % 60)}:${two(s % 60)}`;
  return d ? `${d} d ${t}` : t;
}
export function when(ms) {
  const d = new Date(ms);
  const today = new Date().toDateString() === d.toDateString();
  return today ? d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })
    : d.toLocaleString([], { day: 'numeric', month: 'short', hour: 'numeric', minute: '2-digit' });
}
export const fileName = (p) => p?.split(/[\\/]/).pop() || '';

/** A filled line chart. `values` run from 0 to `max`; the newest is last. */
export function chart(values, max, { points = 60, cls = '' } = {}) {
  const v = values.slice(-points);
  const x = (i) => ((points - v.length + i) / (points - 1)) * 100;
  const y = (n) => 30 - (Math.min(n, max) / max) * 28;
  const line = v.map((n, i) => `${i ? 'L' : 'M'}${x(i).toFixed(2)} ${y(n).toFixed(2)}`).join('');
  return h('svg', { class: `chart ${cls}`, viewBox: '0 0 100 30', preserveAspectRatio: 'none', 'aria-hidden': 'true' },
    v.length > 1 && h('path', { class: 'area', d: `${line}L100 30L${x(0).toFixed(2)} 30Z` }),
    v.length > 1 && h('path', { class: 'line', d: line }));
}
