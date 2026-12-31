// The list of machines and everything about the selected one.
import { h } from './vdom.js';
import { mascot } from './mascot.js';
import * as u from './ui.js';
import { create, importMachine } from './create.js';
import { editMachine } from './edit.js';
import { saveTemplate } from './templates.js';
import { connect as connectDrive, connected as drives } from './drives.js';
import { replication, rests, send } from './partner.js';

const { app, call, attempt, button, icon } = u;

export const visible = () => (app.vms || []).filter((v) => v.name.toLowerCase().includes(app.filter.toLowerCase()));
export const chosen = () => (app.vms || []).filter((v) => app.selected.has(v.id));

export function choose(id, how = 'only') {
  const all = visible().map((v) => v.id);
  if (how === 'toggle') {
    if (!app.selected.delete(id)) app.selected.add(id);
  } else if (how === 'range' && app.selected.size) {
    const from = all.indexOf([...app.selected].at(-1));
    const to = all.indexOf(id);
    for (const x of all.slice(Math.min(from, to), Math.max(from, to) + 1)) app.selected.add(x);
  } else {
    app.selected = new Set([id]);
  }
  if (app.selected.size !== 1 || app.detail?.summary.id !== [...app.selected][0]) app.detail = null;
  app.refresh();
  u.redraw();
}

// ---- Actions -------------------------------------------------------------------

const live = (v) => u.isLive(v.state);
/** Between two states, where no other step can begin. */
const changing = (v) => ['starting', 'pausing', 'resuming', 'saving', 'stopping', 'installing', 'not_responding'].includes(v.state);
const idle = (v) => v.state === 'off' || v.state === 'saved';
const names = (all) => (all.length === 1 ? `"${all[0].name}"` : `${all.length} machines`);

/** Everything that can be done, and when. The menus, keys and palette share it. */
export const actions = [
  { id: 'start', label: 'Start', icon: 'start', can: (v) => (idle(v) || v.state === 'paused') && !v.problem && !rests(v) },
  { id: 'connect', label: 'Open screen', icon: 'screen', one: true, can: (v) => live(v) && v.state !== 'not_responding' },
  { id: 'pause', label: 'Pause', icon: 'pause', hint: 'Stops it for a while. It stays in memory.', can: (v) => v.state === 'running' },
  { id: 'resume', label: 'Resume', icon: 'start', can: (v) => v.state === 'paused' },
  { id: 'save', label: 'Save', icon: 'save', hint: 'Writes its memory to the disk and turns it off. Start continues exactly here.', done: 'Saved and turned off. Start continues where you were.', can: (v) => v.state === 'running' || v.state === 'paused' },
  { id: 'shut_down', label: 'Shut down', icon: 'shutdown', hint: 'Asks the guest to shut down.', can: (v) => v.state === 'running' },
  { id: 'turn_off', label: 'Turn off', icon: 'off', danger: true, can: live, sure: (all) => (app.prefs?.settings.confirm_turn_off !== false) && [`Turn off ${names(all)}?`, 'This is like pulling the plug. Unsaved work in the guest is lost.', 'Turn off'] },
  { id: 'reset', label: 'Reset', icon: 'reset', danger: true, can: (v) => v.state === 'running' || v.state === 'paused', sure: (all) => (app.prefs?.settings.confirm_turn_off !== false) && [`Reset ${names(all)}?`, 'The guest restarts at once. Unsaved work in it is lost.', 'Reset'] },
  { id: 'delete_saved_state', label: 'Delete saved state', danger: true, can: (v) => v.state === 'saved', sure: (all) => [`Delete the saved state of ${names(all)}?`, 'The next start is like the start after a power cut.', 'Delete saved state'] },
];
export const action = (id) => actions.find((a) => a.id === id);

export async function act(id, all = chosen()) {
  const a = action(id);
  const on = all.filter(a.can);
  if (!on.length) return;
  const sure = a.sure?.(on);
  if (sure && !(await u.confirm(...sure))) return;
  if (id === 'start') {
    for (const v of on) v.state = 'starting';
    u.redraw();
    await u.start(on);
    return;
  }
  const went = await Promise.all(on.map((v) => attempt(async () => {
    const quick = { pause: 'pausing', resume: 'resuming', save: 'saving', turn_off: 'stopping' }[id];
    if (quick) { v.state = quick; u.redraw(); }
    await call('vm.action', { id: v.id, action: id });
    return true;
  })));
  if (a.done && went.every(Boolean)) u.toast(a.done);
}

export async function checkpoint(v) {
  const prefer = app.detail?.config.checkpoints.kind || 'production';
  const s = { name: '', kind: prefer };
  const running = v.state === 'running' || v.state === 'paused';
  const ok = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); } },
    h('h2', null, `Checkpoint of "${v.name}"`),
    u.field('Name', u.text(s.name, (x) => { s.name = x; }, { placeholder: `Checkpoint, ${u.when(Date.now())}`, ref: (e) => e.focus() })),
    running && u.field('What to keep', u.select(s.kind, [['production', 'Disks'], ['standard', 'Disks and memory']], (x) => { s.kind = x; }),
      s.kind === 'production' ? 'Quick. Going back is like starting after a clean shutdown when the guest agent is installed.' : 'Going back continues exactly here. The machine pauses while its memory is written.'),
    h('footer', null, button('Cancel', () => close()), h('button', { class: 'primary' }, 'Take checkpoint'))), 'small');
  if (!ok) return;
  await attempt(async () => {
    await call('checkpoint.create', { id: v.id, name: s.name.trim() || `Checkpoint, ${u.when(Date.now())}`, kind: running ? s.kind : null });
    u.toast('Checkpoint taken.');
  });
}

export async function remove(all = chosen()) {
  const on = all.filter(idle);
  if (!on.length) { if (all.length) u.toast('Turn the machine off first.', true); return; }
  if (!(await u.confirm(`Delete ${names(on)}?`, 'The machine, its checkpoints and the disks in its folder go to the Trash. Disks kept elsewhere stay.', 'Move to Trash'))) return;
  for (const v of on) await attempt(() => call('vm.delete', { id: v.id }));
  app.selected.clear();
}

/** Types text into the guest, which also works at a login prompt. */
async function paste(v) {
  const s = { text: '', busy: false, error: null };
  await u.dialog((close) => h('form', {
    class: 'ask', onsubmit: async (e) => {
      e.preventDefault();
      s.busy = true;
      s.error = null;
      u.redraw();
      try { await call('vm.type_text', { id: v.id, text: s.text }); close(); u.toast('Pasted.'); } catch (x) { s.error = x.message; }
      s.busy = false;
      u.redraw();
    },
  },
  h('h2', null, `Paste into "${v.name}"`),
  h('p', null, 'Boxolotl types this text into the machine. In a terminal, every line but the last runs right away.'),
  u.field('Text', h('textarea', { rows: 6, value: s.text, spellcheck: 'false', disabled: s.busy, ref: (e) => e.focus(), oninput: (e) => { s.text = e.target.value; u.redraw(); } })),
  s.error && h('div', { class: 'notice bad', role: 'alert' }, s.error),
  h('footer', null, button('Cancel', () => close(), { disabled: s.busy }), h('button', { class: 'primary', disabled: s.busy || !s.text.trim() }, s.busy ? 'Typing' : 'Paste'))), 'wide');
}

const sizes = [[1280, 800], [1440, 900], [1600, 1000], [1680, 1050], [1920, 1080], [1920, 1200], [2560, 1440], [2560, 1600]];

/** Another size for the guest's screen, which also works while it runs. */
async function screenSize(v) {
  const d = await attempt(() => call('vm.get', { id: v.id }));
  if (!d) return;
  const c = structuredClone(d.config);
  const now = [c.display.width, c.display.height];
  const all = sizes.some((x) => x.join() === now.join()) ? sizes : [now, ...sizes];
  const s = { to: now.join(), busy: false, error: null };
  const change = async (close) => {
    s.busy = true;
    u.redraw();
    try {
      [c.display.width, c.display.height] = s.to.split(',').map(Number);
      const r = await call('vm.update', c);
      close();
      if (r?.warning) u.toast(r.warning, true);
      app.refresh();
    } catch (e) { s.error = e.message; }
    s.busy = false;
    u.redraw();
  };
  await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); change(close); } },
    h('h2', null, `Screen size of "${v.name}"`),
    u.field('Width and height in pixels', u.select(s.to, all.map((x) => [x.join(), x.join(' × ')]), (x) => { s.to = x; }, { disabled: s.busy }), 'You can type any other size in the settings, under Screen and sound.'),
    v.guest === 'windows' && h('p', { class: 'quiet' }, u.windowsFollows),
    s.error && h('div', { class: 'notice bad', role: 'alert' }, s.error),
    h('footer', null, button('Cancel', () => close(), { disabled: s.busy }), h('button', { class: 'primary', disabled: s.busy || s.to === now.join() }, 'Change'))));
}

/** The text console of a Linux guest, as text. */
async function screenText(v) {
  const r = await attempt(() => call('vm.screen_text', { id: v.id }));
  if (!r) return;
  let box;
  await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); u.copy(box.value.slice(box.selectionStart, box.selectionEnd) || r.text); close(); } },
    h('h2', null, `Text on the screen of "${v.name}"`), h('p', null, 'Copy takes what you select, or everything if you select nothing.'),
    h('textarea', { class: 'console', rows: 18, readonly: true, wrap: 'off', 'aria-label': 'Text on the screen', value: r.text, ref: (e) => { box = e; e.scrollTop = e.scrollHeight; } }),
    h('footer', null, button('Cancel', () => close()), h('button', { class: 'primary' }, 'Copy'))), 'wide');
}

const later = (r, done) => { if (r?.job?.state === 'done' || !r?.job) u.toast(done); };

/** What a clone has for itself, and what it still has in common with the first one. */
function shared(v, c) {
  if (c.drives.some((x) => x.path === 'Disks/First start.iso')) return 'The clone gets its own network adapter, and its own host name and SSH keys when it first starts. The user and the password stay the same.';
  const same = { windows: 'computer name, users and licence', mac_os: 'computer name and users', linux: 'host name, users and SSH keys' }[v.guest] || 'computer name and users';
  return `The clone gets its own network adapter. The system in it still has the same ${same}, so change them there if both run in one network.`;
}

export const more = (v) => [
  { label: 'Settings', run: () => editMachine(v.id), disabled: !!v.problem || rests(v) },
  { label: 'Take checkpoint', run: () => checkpoint(v), disabled: !!v.problem || changing(v) || rests(v) },
  '-',
  { label: 'Screen size', disabled: !v.resizes || !!v.problem || rests(v) || !['off', 'running', 'paused'].includes(v.state), run: () => screenSize(v) },
  ...(v.engine === 'qemu' ? [{ label: 'Open in Screen Sharing', disabled: !live(v) || v.state === 'not_responding', run: () => attempt(() => call('vm.action', { id: v.id, action: 'screen_sharing' })) }] : []),
  { label: 'Clone', disabled: !idle(v), run: async () => {
    const d = await attempt(() => call('vm.get', { id: v.id }));
    const name = d && await u.ask(`Clone "${v.name}"`, `${v.name} copy`, { yes: 'Clone', text: shared(v, d.config) });
    if (name) await attempt(async () => later(await call('vm.clone', { id: v.id, name }), 'Cloned.'));
  } },
  { label: 'Save as template', disabled: v.state !== 'off' || !!v.problem || rests(v), why: v.state !== 'off' ? 'Shut the machine down first' : null, run: () => saveTemplate(v) },
  { label: 'Export', disabled: !idle(v), run: async () => {
    const to = await u.pickPath({ title: 'Export to', folder: true });
    if (to) await attempt(async () => later(await call('vm.export', { id: v.id, to }), 'Exported.'));
  } },
  { label: 'Move to another folder', disabled: !idle(v), run: async () => {
    const to = await u.pickPath({ title: 'Move to', folder: true });
    if (to) await attempt(async () => later(await call('vm.move', { id: v.id, to }), 'Moved.'));
  } },
  { label: 'Move to another Mac', disabled: !!v.problem || !!v.replication || !['off', 'saved', 'running', 'paused'].includes(v.state), run: () => send(v) },
  { label: 'Copy a file into the guest', disabled: v.state !== 'running', run: async () => {
    const from = await u.pickPath({ title: 'File to copy' });
    const to = from && await u.ask('Copy into the guest', `/tmp/${u.fileName(from)}`, { label: 'Path in the guest', yes: 'Copy' });
    if (to) await attempt(async () => { await call('vm.copy_file', { id: v.id, from, to }); u.toast('Copied.'); });
  } },
  { label: 'Connect a USB drive', disabled: v.state !== 'running' || !!app.host, why: app.host ? 'Only on this Mac itself' : v.state !== 'running' ? 'Start the machine first' : null, run: () => connectDrive(v) },
  { label: 'Paste text into the guest', disabled: v.state !== 'running', run: () => paste(v) },
  { label: 'Copy text from the screen', disabled: v.state !== 'running', run: () => screenText(v) },
  '-',
  ...['reset', 'turn_off', 'delete_saved_state'].filter((a) => action(a).can(v)).map((a) => ({ label: action(a).label, danger: true, run: () => act(a, [v]) })),
  { label: 'Delete', danger: true, disabled: !idle(v), run: () => remove([v]) },
];

// ---- The list --------------------------------------------------------------------

function line(v, long = false) {
  const s = v.status;
  if (v.problem) return 'Cannot be read';
  if (rests(v)) return `Replica from ${v.replication.partner}`;
  if (v.interrupted) return 'Off, was interrupted';
  if (v.trouble) return 'Off, stopped by itself';
  if (v.state === 'installing') return `Installing macOS, ${Math.round((s?.progress || 0) * 100)}%`;
  if (v.state === 'saving' && s?.saving_ms != null) {
    const written = s.saved_bytes ? `, ${u.bytes(s.saved_bytes)}` : '';
    return long ? `Saving its memory for ${u.uptime(s.saving_ms)}${written && `${written} written`}` : `Saving${written}`;
  }
  const late = v.replication?.role === 'primary' && ['warning', 'critical'].includes(v.replication.health) ? ', replica is behind' : '';
  if (v.state === 'running') return `Running for ${u.uptime(s?.uptime_ms || 0)}${late}`;
  if (v.state === 'saved' && long) return `Saved, Start continues where you were${late}`;
  return u.states[v.state] + late;
}

function row(v) {
  const on = app.selected.has(v.id);
  const cpu = v.status?.cpu;
  return h('li', {
    key: v.id, id: `vm-${v.id}`, role: 'option', 'aria-selected': on, class: `row ${v.state}`,
    onclick: (e) => choose(v.id, e.metaKey || e.ctrlKey ? 'toggle' : e.shiftKey ? 'range' : 'only'),
    ondblclick: () => act(live(v) ? 'connect' : 'start', [v]),
    oncontextmenu: (e) => { if (!on) choose(v.id); u.menu(e, [...actions.filter((a) => a.can(v) && !a.danger).map((a) => ({ label: a.label, run: () => act(a.id, [v]) })), '-', ...more(v)]); },
  },
  mascot(v.state, v.id),
  h('div', { class: 'who' }, h('b', null, v.name), h('span', { class: 'state' }, line(v))),
  v.state === 'running' && h('div', { class: 'load' },
    u.chart((app.history.get(v.id) || []).map((p) => p.cpu), 100, { points: 30 }),
    h('span', null, cpu === null || cpu === undefined ? '' : `${Math.round(cpu)}%`)),
  h('div', { class: 'size' }, !v.problem && [h('span', null, u.memory(v.status?.memory_assigned_mib || v.memory_mib)), h('span', null, `${v.processors} CPU${v.processors === 1 ? '' : 's'}`)]));
}

export function machines() {
  if (!app.vms) return h('main', { class: 'empty' }, h('p', null, app.offline ? '' : 'Looking for machines'));
  if (!app.vms.length) return welcome();
  const all = visible();
  return h('main', { class: 'split' },
    h('section', { class: 'list' },
      h('header', { class: 'bar' },
        h('label', { class: 'find' }, icon('search'), h('input', { id: 'find', placeholder: 'Find a machine', 'aria-label': 'Find a machine', value: app.filter, oninput: (e) => { app.filter = e.target.value; u.redraw(); } })),
        h('button', { type: 'button', class: 'primary', onclick: create }, icon('plus'), 'New')),
      h('ul', {
        id: 'list', role: 'listbox', tabindex: 0, 'aria-label': 'Machines', 'aria-multiselectable': true,
        'aria-activedescendant': app.selected.size ? `vm-${[...app.selected].at(-1)}` : null, onkeydown: keys,
      }, all.map(row), !all.length && h('li', { class: 'none' }, 'No machine has that name.')),
      h('footer', null, button('Import a machine', importMachine, { class: 'link' }))),
    app.selected.size > 1 ? several() : detail());
}

function keys(e) {
  const all = visible().map((v) => v.id);
  const i = all.indexOf([...app.selected].at(-1));
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    const id = all[Math.max(0, Math.min(all.length - 1, i + (e.key === 'ArrowDown' ? 1 : -1)))];
    if (id) { choose(id, e.shiftKey ? 'range' : 'only'); document.getElementById(`vm-${id}`)?.scrollIntoView({ block: 'nearest' }); }
  } else if (e.key === 'Enter') {
    const v = chosen()[0];
    if (v) act(live(v) ? 'connect' : 'start');
  } else if (e.key === 'Backspace' || e.key === 'Delete') remove();
  else if (e.key === 'a' && (e.metaKey || e.ctrlKey)) { app.selected = new Set(all); u.redraw(); } else return;
  e.preventDefault();
}

function welcome() {
  return h('main', { class: 'empty' }, mascot('running', 'welcome', 'big'),
    h('h1', null, 'Nothing in the box yet'),
    h('p', null, 'Make a Linux, macOS or Windows machine, or bring one over from Hyper-V with its VHDX disk.'),
    h('div', { class: 'actions' }, button('New machine', create, { class: 'primary' }), button('Import a machine', importMachine)));
}

function several() {
  const all = chosen();
  const sum = (f) => all.reduce((n, v) => n + f(v), 0);
  return h('section', { class: 'detail', key: 'several' },
    h('header', { class: 'hero' }, h('div', { class: 'pile' }, all.slice(0, 4).map((v) => mascot(v.state, `s${v.id}`))),
      h('div', null, h('h1', null, `${all.length} machines`),
        h('p', { class: 'state' }, `${all.filter((v) => v.state === 'running').length} running, ${u.memory(sum((v) => v.memory_mib))} of memory, ${sum((v) => v.processors)} processors`))),
    h('div', { class: 'actions' }, actions.filter((a) => !a.one && all.some(a.can)).map((a) => button(a.label, () => act(a.id), { class: a.danger ? 'quiet bad' : '', title: a.hint || null })),
      button('Delete', () => remove(), { class: 'quiet bad', disabled: !all.some(idle) })));
}

// ---- One machine -------------------------------------------------------------------

function detail() {
  const v = chosen()[0];
  if (!v) return h('section', { class: 'detail blank', key: 'blank' }, h('p', null, 'Choose a machine to see how it is doing.'));
  const d = app.detail?.summary.id === v.id ? app.detail : null;
  const tab = (id, label) => h('button', { type: 'button', role: 'tab', 'aria-selected': app.tab === id, onclick: () => { app.tab = id; u.redraw(); } }, label);
  const first = v.state === 'paused' ? 'resume' : live(v) ? 'connect' : 'start';
  const rest = ['pause', 'save', 'shut_down'].filter((a) => action(a).can(v));
  return h('section', { class: 'detail', key: v.id },
    h('header', { class: 'hero' }, mascot(v.state, `big${v.id}`, 'large'),
      h('div', null, h('h1', null, v.name),
        h('p', { class: `state ${v.state}` }, line(v, true), v.status?.preview && h('span', { class: 'tag' }, 'Preview')),
        v.state === 'installing' && h('progress', { max: 1, value: v.status?.progress || 0 })),
      !v.problem && h('div', { class: 'tools' },
        h('button', { type: 'button', disabled: rests(v), onclick: () => editMachine(v.id) }, icon('gear'), 'Settings'),
        h('button', { type: 'button', class: 'square', 'aria-label': 'More actions', onclick: (e) => u.menu(e, more(v).slice(3)) }, icon('more')))),
    v.problem ? h('div', { class: 'notice bad' }, v.problem) : [
      !rests(v) && h('div', { class: 'actions' },
        h('button', { type: 'button', class: 'primary', disabled: !action(first).can(v), onclick: () => act(first, [v]) }, icon(action(first).icon), action(first).label),
        rest.map((a) => h('button', { type: 'button', key: a, title: action(a).hint, onclick: () => act(a, [v]) }, icon(action(a).icon), action(a).label)),
        h('button', { type: 'button', key: 'checkpoint', title: live(v) ? 'Keeps a point to come back to. The machine stays on.' : 'Keeps a point to come back to.', disabled: changing(v), onclick: () => checkpoint(v) }, icon('camera'), 'Checkpoint')),
      v.trouble && h('div', { class: 'notice bad' }, v.trouble),
      v.interrupted && h('div', { class: 'notice' }, 'This machine was running when the Mac or its process went down. Start it to let the guest check its disks.'),
      h('nav', { class: 'tabs', role: 'tablist' }, tab('overview', 'Overview'), tab('checkpoints', v.checkpoints ? `Checkpoints (${v.checkpoints})` : 'Checkpoints'), tab('replication', 'Replication'), tab('events', 'Events')),
      d && (app.tab === 'checkpoints' ? checkpoints(v, d) : app.tab === 'replication' ? replication(v) : app.tab === 'events' ? eventTable(app.events.filter((e) => e.vm === v.id)) : overview(v, d)),
    ]);
}

function overview(v, d) {
  const c = d.config;
  const s = v.status;
  const past = app.history.get(v.id) || [];
  const switchName = (id) => app.switches.find((x) => x.id === id)?.name;
  const beat = { true: 'Answering', false: 'Not answering' }[s?.heartbeat] || 'No guest agent found';
  const facts = [
    ['Address', s?.guest?.addresses?.join(', ')],
    ['Guest', s?.guest?.system || u.guests[c.guest]],
    live(v) && ['Guest agent', beat],
    live(v) && ['Clipboard', { next_start: 'Shared after you shut this machine down and start it again', waiting: 'Not connected. To share it, choose Set Up Shared Clipboard in the Edit menu of the machine\'s window', shared: 'Shared with this Mac', old: 'Shared, with an old helper. Choose Set Up Shared Clipboard in the Edit menu of the machine\'s window again', forbidden: 'macOS does not let this machine read it. In System Settings, under Privacy & Security, allow it for Boxolotl or for the machine\'s name' }[s?.clipboard]],
    live(v) && s && ['The Mac', s.awake ? 'Stays awake' : 'May fall asleep'],
    ['Engine', `${u.engines[c.engine]}, ${u.archs[c.arch]}${c.boot.kind === 'bios' ? ', BIOS' : ''}`],
    ['Processors', c.processor.count],
    ['Memory', c.memory.dynamic ? `${u.memory(c.memory.minimum_mib)} to ${u.memory(c.memory.maximum_mib)}, dynamic` : u.memory(c.memory.startup_mib)],
    ...c.drives.map((x) => [{ dvd: 'DVD', floppy: 'Floppy' }[x.kind] || 'Disk', x.path ? u.fileName(x.path) : 'Empty']),
    ...c.nics.map((n) => [n.name, `${switchName(n.switch) || 'Unplugged'}, ${n.mac}`]),
    ...u.ports(c).map((f) => {
      const now = s?.ports?.find((p) => p.mac_port === f.mac_port && p.protocol === f.protocol);
      const state = !live(v) ? 'Closed while the machine is off.' : now?.problem || u.places(f);
      return [`Port ${f.mac_port}${f.protocol === 'udp' ? ' (UDP)' : ''}`, `Leads to port ${f.port} in the machine. ${state}`];
    }),
    ['Folder', d.folder],
  ];
  const picture = live(v) && app.picture?.id === v.id && app.picture.src;
  return h('div', { class: 'overview' },
    picture && h('button', { type: 'button', class: 'screen', title: 'Open screen', onclick: () => act('connect', [v]) }, h('img', { src: picture, alt: 'The screen of the machine' })),
    v.state === 'running' && h('div', { class: 'graphs' },
      h('figure', null, h('figcaption', null, 'Processor', h('b', null, s?.cpu == null ? 'Measuring' : `${Math.round(s.cpu)}%`)), u.chart(past.map((p) => p.cpu), 100)),
      h('figure', null, h('figcaption', null, 'Memory in use', h('b', null, s?.memory_used_mib == null ? 'Measuring' : `${u.memory(s.memory_used_mib)} of ${u.memory(s.memory_assigned_mib)}`)), u.chart(past.map((p) => p.mem), s?.memory_assigned_mib || 1))),
    h('dl', null, facts.filter((f) => f && f[1]).map(([k, x], i) => h('div', { key: `${k}${i}` }, h('dt', null, k), h('dd', null, String(x))))),
    drives(v),
    c.notes && h('div', { class: 'notes' }, h('h2', null, 'Notes'), h('p', null, c.notes)));
}

function checkpoints(v, d) {
  const all = d.checkpoints;
  if (!all.length) {
    return h('div', { class: 'blank' }, h('p', null, 'A checkpoint keeps this machine as it is now, so you can come back to it after an update or an experiment.'),
      button('Take checkpoint', () => checkpoint(v)));
  }
  const known = new Set(all.map((k) => k.id));
  const under = (p) => all.filter((k) => (known.has(k.parent) ? k.parent : null) === p);
  const now = d.config.parent_checkpoint;
  const node = (k) => h('li', { key: k.id }, h('div', { class: 'point' },
    h('div', null, h('b', null, k.name), h('span', null, `${u.when(k.created_ms)}, ${k.has_state ? 'disks and memory' : 'disks'}, up to ${u.bytes(k.size)}`)),
    button('Go back', () => goBack(v, k), { disabled: live(v) || rests(v), title: live(v) ? 'Turn the machine off first' : null }),
    h('button', { type: 'button', class: 'square quiet', 'aria-label': `More for ${k.name}`, onclick: (e) => u.menu(e, [
      { label: 'Rename', run: async () => { const name = await u.ask('Rename checkpoint', k.name, { yes: 'Rename' }); if (name) attempt(() => call('checkpoint.rename', { id: v.id, checkpoint: k.id, name })); } },
      { label: 'Export as a machine', run: async () => { const to = await u.pickPath({ title: 'Export to', folder: true }); if (to) attempt(async () => later(await call('checkpoint.export', { id: v.id, checkpoint: k.id, to }), 'Exported.')); } },
      '-',
      { label: 'Delete', danger: true, run: () => forget(v, k, false) },
      under(k.id).length && { label: 'Delete with everything after it', danger: true, run: () => forget(v, k, true) },
    ]) }, icon('more'))),
  (under(k.id).length > 0 || now === k.id) && h('ul', null, under(k.id).map(node), now === k.id && here(v)));
  return h('ul', { class: 'tree' }, under(null).map(node), !known.has(now) && here(v));
}
const here = (v) => h('li', { key: 'now' }, h('div', { class: 'point now' }, mascot(v.state, `now${v.id}`), h('div', null, h('b', null, 'Now'))));

async function goBack(v, k) {
  const keep = { on: true };
  const ok = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); } },
    h('h2', null, `Go back to "${k.name}"?`), h('p', null, 'The machine\'s disks and settings become what they were then.'),
    u.toggle('Keep how it is now as a new checkpoint', keep.on, (x) => { keep.on = x; }),
    h('footer', null, button('Cancel', () => close()), h('button', { class: keep.on ? 'primary' : 'danger' }, 'Go back'))), 'small');
  if (ok) await attempt(async () => { await call('checkpoint.apply', { id: v.id, checkpoint: k.id, checkpoint_first: keep.on }); u.toast(`Went back to "${k.name}".`); });
}
async function forget(v, k, tree) {
  if (!(await u.confirm(`Delete "${k.name}"${tree ? ' and everything after it' : ''}?`, 'The machine itself does not change. A deleted checkpoint cannot be brought back.', 'Delete'))) return;
  await attempt(() => call('checkpoint.delete', { id: v.id, checkpoint: k.id, tree }));
}

export function eventTable(all, names = false) {
  if (!all.length) return h('div', { class: 'blank' }, h('p', null, 'Nothing has happened yet.'));
  return h('table', null, h('tbody', null, all.map((e, i) => h('tr', { key: `${e.at_ms}${i}`, class: e.level },
    h('td', { class: 'time' }, u.when(e.at_ms)), names && h('td', null, h('b', null, e.vm_name || 'Boxolotl')), h('td', null, e.message)))));
}
