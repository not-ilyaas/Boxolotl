// Switches, disks, events and Boxolotl's own settings.
import { h } from './vdom.js';
import * as u from './ui.js';
import * as update from './update.js';
import { eventTable } from './machines.js';
import { finished } from './create.js';

const { app, call, attempt, button } = u;
const page = (title, intro, ...rest) => h('main', { class: 'plain', key: title }, h('header', null, h('h1', null, title), intro && h('p', null, intro)), rest);

// ---- Switches ---------------------------------------------------------------------

const kinds = {
  nat: ['NAT', 'Machines share this Mac\'s connection.'],
  external: ['External', 'Machines appear on your network like real computers.'],
  internal: ['Internal', 'The machines on this switch and this Mac reach each other, and nobody else.'],
  private: ['Private', 'Only the machines on this switch reach each other.'],
};

async function editSwitch(w) {
  const s = w ? { ...w } : { id: '00000000-0000-0000-0000-000000000000', name: '', notes: '', kind: 'private', interface: null };
  const nets = app.info?.interfaces || [];
  const ok = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); } },
    h('h2', null, w ? 'Edit switch' : 'New switch'),
    u.field('Name', u.text(s.name, (x) => { s.name = x; }, { ref: (e) => e.focus() })),
    u.field('Kind', u.select(s.kind, Object.entries(kinds).map(([k, [l]]) => [k, l]), (x) => {
      s.kind = x;
      s.interface ??= nets.find((n) => n.in_use)?.id ?? null;
    }), kinds[s.kind][1]),
    s.kind === 'external' && (nets.length
      ? u.field('Connection', u.select(s.interface, [[null, 'Choose'], ...nets.map((n) => [n.id, n.in_use ? n.label : `${n.label}, not connected`])], (x) => { s.interface = x; }))
      : h('div', { class: 'notice' }, 'External switches need macOS 26 or newer.')),
    s.kind === 'internal' && app.info && !app.info.internal_switch && h('div', { class: 'notice' }, 'Internal switches need macOS 26 or newer.'),
    u.field('Notes', u.text(s.notes, (x) => { s.notes = x; })),
    h('footer', null, button('Cancel', () => close()), h('button', { class: 'primary', disabled: !s.name.trim() || (s.kind === 'external' && !s.interface) }, 'Save'))), 'small');
  if (ok) await attempt(() => call('switch.save', s));
}

export const switches = () => page('Switches', 'Machines on the same switch are on the same network.',
  h('table', null, h('thead', null, h('tr', null, ['Name', 'Kind', 'Notes', ''].map((x) => h('th', null, x)))),
    h('tbody', null, app.switches.map((w) => h('tr', { key: w.id }, h('td', null, h('b', null, w.name)), h('td', null, kinds[w.kind][0], w.interface && `, ${(app.info?.interfaces || []).find((n) => n.id === w.interface)?.label || w.interface}`), h('td', null, w.notes),
      h('td', { class: 'end' }, button('Edit', () => editSwitch(w), { class: 'quiet' }), button('Delete', async () => {
        if (await u.confirm(`Delete "${w.name}"?`, 'Adapters on it are unplugged.', 'Delete')) attempt(() => call('switch.delete', { id: w.id }));
      }, { class: 'quiet bad' })))))),
  h('div', { class: 'actions' }, button('New switch', () => editSwitch(), { class: 'primary' })));

// ---- Disks ---------------------------------------------------------------------------

const formats = { raw: 'Raw', vhd: 'VHD', vhdx: 'VHDX', qcow2: 'QCOW2', iso: 'Disc image' };
const layouts = { fixed: 'fixed size', dynamic: 'grows as it fills', differencing: 'differencing' };
let shown = null;

async function look(path) {
  const p = path || await u.pickPath({ title: 'Disk', extensions: ['img', 'raw', 'vhd', 'vhdx', 'avhd', 'avhdx', 'qcow2', 'iso'] });
  if (p) await attempt(async () => { shown = await call('disk.inspect', { path: p }); });
}
async function run(method, params, done) {
  await attempt(async () => {
    const r = await call(method, params);
    const x = r.job ? await finished(r.job) : r;
    u.toast(done(x));
    await look(params.to || params.path);
  });
}
async function newDisk() {
  const s = { size: 64, format: 'raw', layout: 'dynamic', parent: null };
  const set = (k) => (x) => { s[k] = x; if (s.format === 'raw' && s.layout === 'differencing') s.layout = 'dynamic'; };
  const ok = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); } }, h('h2', null, 'New disk'),
    u.field('Format', u.select(s.format, [['raw', 'Raw, for this Mac'], ['vhdx', 'VHDX, for Hyper-V'], ['vhd', 'VHD, for old Hyper-V']], set('format'))),
    u.field('Space', u.select(s.layout, [['dynamic', 'Grows as it fills'], ['fixed', 'Reserve all of it now'], ...(s.format === 'raw' ? [] : [['differencing', 'Only the differences to another disk']])], set('layout'))),
    s.layout === 'differencing'
      ? u.field('Parent disk', h('div', { class: 'file' }, h('span', { title: s.parent }, s.parent ? u.fileName(s.parent) : 'None chosen'), button('Choose', async () => { const p = await u.pickPath({ title: 'Parent disk', extensions: [s.format, `a${s.format}`] }); if (p) { s.parent = p; u.redraw(); } })), 'Do not change the parent afterwards, or this disk becomes useless.')
      : u.field('Size in GB', u.number(s.size, (x) => { s.size = x; }, { max: 65536 })),
    h('footer', null, button('Cancel', () => close()), h('button', { class: 'primary', disabled: s.layout === 'differencing' ? !s.parent : !s.size }, 'Continue'))), 'small');
  const ext = s.format === 'raw' ? 'img' : s.format;
  const path = ok && await u.pickPath({ title: 'Save the disk as', save: `${app.prefs?.disk_folder || ''}/Disk.${ext}`, extensions: [ext] });
  const base = s.layout === 'differencing' ? { parent: s.parent } : { size_gib: s.size };
  if (path) await run('disk.create', { path, format: s.format, layout: s.layout, ...base }, () => 'Disk created.');
}
async function convertDisk() {
  const format = await u.dialog((close) => h('div', { class: 'ask' }, h('h2', null, 'Convert to'), h('p', null, 'The original stays as it is.'),
    h('div', { class: 'actions' }, button('VHDX for Hyper-V', () => close('vhdx')), button('VHD', () => close('vhd')), button('Raw for this Mac', () => close('raw'))),
    h('footer', null, button('Cancel', () => close()))), 'small');
  if (!format) return;
  const ext = format === 'raw' ? 'img' : format;
  const name = shown.path.replace(/\.[^./\\]*$/, '');
  const to = await u.pickPath({ title: 'Save as', save: `${name}${shown.path === `${name}.${ext}` ? ' copy' : ''}.${ext}`, extensions: [ext] });
  if (to) await run('disk.convert', { from: shown.path, to, format }, () => 'Converted.');
}
async function growDisk() {
  const now = Math.ceil(shown.virtual_size / 2 ** 30);
  const used = shown.layout === 'fixed' ? '' : `This disk only takes the space that the machine has used, now ${u.bytes(shown.allocated)}. `;
  const size = Math.round(parseFloat(await u.ask('Change the size', now, { label: 'New size in GB', yes: 'Change', text: `${used}A disk can only get smaller where its last partition leaves room, and most systems fill the whole disk.` })));
  if (size && size < now && !(await u.confirm('Make this disk smaller?', 'Have a copy of it first. A mistake in its partitions costs data.', 'Make it smaller'))) return;
  if (size && size !== now) await run('disk.resize', { path: shown.path, size_gib: size }, () => (size < now ? 'The disk is smaller now.' : 'The disk is larger now. If the machine does not see the new space, enlarge its partition.'));
}

async function mergeDisk() {
  const child = shown.path;
  if (!(await u.confirm('Merge into the parent?', `${shown.parent} gets everything that is in this disk. Machines that use this disk get the parent instead, and this file goes to the Trash.`, 'Merge'))) return;
  await attempt(async () => {
    const x = await finished((await call('disk.merge', { path: child })).job);
    if (!x) return;
    u.toast('Merged.');
    await look(x.parent);
  });
}
async function reconnectDisk() {
  const parent = await u.pickPath({ title: 'Parent disk', extensions: [shown.format, `a${shown.format}`] });
  if (!parent) return;
  const go = async (any) => { shown = await call('disk.reconnect', { path: shown.path, parent, any }); u.toast('Reconnected.'); };
  await attempt(async () => {
    try { await go(false); } catch (e) {
      if (e.code !== 'parent_mismatch') throw e;
      if (await u.confirm('Use this parent anyway?', `${e.message} With the wrong parent the disk's content is damaged.`, 'Use it anyway')) await go(true);
    }
  });
}

export const disks = () => page('Disks', 'Look into, convert, resize or merge disks, including the VHD and VHDX files of Hyper-V.',
  h('div', { class: 'actions' }, button('Open a disk', () => look(), { class: 'primary' }), button('New disk', newDisk)),
  app.disks?.length > 0 && h('section', null, h('h2', null, 'Disks of your machines'), h('div', { class: 'choices' },
    app.disks.map((d) => button([h('b', null, u.fileName(d.path)), h('span', null, d.machine)], () => look(d.path), { key: d.path, title: d.path, 'aria-pressed': shown?.path === d.path })))),
  shown && h('section', { class: 'disk' }, h('h2', null, u.fileName(shown.path)),
    h('dl', null, [['Kind', `${formats[shown.format]}, ${layouts[shown.layout]}`], ['Size', u.bytes(shown.virtual_size)], ['Space used', u.bytes(shown.allocated)], ['Parent', shown.parent],
      ['Sectors', `${shown.logical_sector} / ${shown.physical_sector} bytes`], ['File', shown.path]].filter((x) => x[1]).map(([k, x]) => h('div', { key: k }, h('dt', null, k), h('dd', null, x)))),
    h('div', { class: 'actions' }, ['raw', 'vhd', 'vhdx'].includes(shown.format) && button('Convert', convertDisk),
      shown.layout === 'differencing' ? [button('Merge', mergeDisk), button('Find the parent', reconnectDisk)]
        : ['raw', 'vhd', 'vhdx'].includes(shown.format) && button('Change size', growDisk),
      ['raw', 'vhd', 'vhdx'].includes(shown.format) && (shown.format === 'raw' || shown.layout !== 'fixed') && button('Compact', () => run('disk.compact', { path: shown.path }, (x) => `${u.bytes(x.freed)} freed.`)))));

export const events = () => page('Events', null, eventTable(app.events, true));

// ---- Settings ------------------------------------------------------------------------

async function addHost() {
  const address = await u.ask('Add a Mac', '', { label: 'Address, like you@studio.local', yes: 'Connect', text: 'Boxolotl connects over SSH. Remote Login has to be on there, and your key has to be accepted.' });
  if (!address) return;
  await attempt(async () => {
    await call('hosts.add', { name: address.split('@').pop().replace(/\.local$/, ''), address }, null);
    app.hosts = await call('hosts.list', null, null);
    u.toast('Connected.');
  });
}

const date = (ms) => new Date(ms).toLocaleString([], { day: 'numeric', month: 'long', year: 'numeric', hour: 'numeric', minute: '2-digit' });

function about() {
  const a = app.about;
  if (!a) return null;
  const facts = [
    ['Version', u.version(a)],
    ['Built', a.built_ms ? date(a.built_ms) : 'Developer build'],
    ['Commit', a.commit?.replace(/\+$/, ', with later changes')],
    ['Compiler', a.compiler],
    ['Made for', 'Apple silicon, macOS 14 or newer'],
    ['Runs on', `${a.system}, ${u.archs[{ aarch64: 'arm64' }[a.arch] || a.arch] || a.arch}`],
    ['Author', a.author],
    ['Source', a.source],
    ['Licence', 'Apache 2.0. The licences of the parts it is built from are in the app, in Contents/Resources'],
  ].filter((x) => x[1]);
  return h('section', null, h('h2', null, 'About Boxolotl'), h('dl', null, facts.map(([k, x]) => h('div', { key: k }, h('dt', null, k), h('dd', null, x)))),
    h('div', { class: 'actions' }, button('Check for a new version', update.check), button('Copy these details', () => u.copy(facts.map(([k, x]) => `${k}: ${x}`).join('\n')))));
}

export function settings() {
  const p = app.prefs;
  if (!p) return page('Settings');
  const s = p.settings;
  const save = () => attempt(async () => { await call('host.save_settings', { settings: s, start_at_login: p.start_at_login }); update.look(); });
  const folder = (key, label, now) => u.field(label, h('div', { class: 'file' }, h('span', { title: now }, now),
    s[key] && button('Use the default', () => { s[key] = null; save(); }, { class: 'quiet' }), button('Choose', async () => { const x = await u.pickPath({ title: label, folder: true }); if (x) { s[key] = x; save(); } })));
  const flag = (key, label, hint) => u.toggle(label, s[key], (x) => { s[key] = x; save(); }, { hint });
  const i = app.info;
  const beta = s.beta_updates ?? p.beta_updates;
  const choose = (x) => { if (x !== beta) { s.beta_updates = x; save(); u.redraw(); } };
  return page('Settings', null,
    h('section', null, h('h2', null, 'Theme'), h('div', { class: 'kinds theme', role: 'radiogroup', 'aria-label': 'Theme' }, [['light', 'Light'], ['dark', 'Dark']].map(([t, l]) => h('button', {
      type: 'button', role: 'radio', 'aria-checked': u.theme() === t, onclick: () => u.setTheme(t),
    }, l)))),
    h('section', null, h('h2', null, 'Folders'), folder('vm_folder', 'New machines', p.vm_folder), folder('disk_folder', 'New disks', p.disk_folder)),
    h('section', null, h('h2', null, 'Behaviour'),
      u.toggle('Start machines at login', p.start_at_login, (x) => { p.start_at_login = x; save(); }, { hint: 'Each machine says in its own settings whether it wants to.' }),
      flag('keep_awake', 'Keep the Mac awake while a machine runs', 'Also on battery. The screen may still turn off, and closing the lid still puts the Mac to sleep.'),
      flag('confirm_turn_off', 'Ask before turning off or resetting'),
      flag('capture_system_keys', 'Send shortcuts like \u2318Tab to the guest', 'While a machine\'s window is in front. With Windows and other QEMU machines, macOS keeps some for itself, like \u2318Tab.')),
    h('section', null, h('h2', null, 'Updates'),
      flag('check_updates', 'Tell me when a new version is out', 'Asks GitHub once a day. Like every website, GitHub sees this Mac\'s address on the internet, but nothing about you or your machines.'),
      // An older Boxolotl on another Mac has no such choice.
      beta !== undefined && h('div', { class: 'field' }, h('span', { id: 'channel' }, 'Versions'),
        h('div', { class: 'kinds theme', role: 'radiogroup', 'aria-labelledby': 'channel' }, [[false, 'Release'], [true, 'Beta']].map(([x, l]) => h('button', { type: 'button', role: 'radio', 'aria-checked': beta === x, onclick: () => choose(x) }, l))),
        h('small', null, beta ? 'Also versions that are still being tested. They bring new things earlier, but more can go wrong. Keep a copy of what matters to you.'
          : `Only finished versions.${!app.host && app.about?.test ? ` You keep ${u.version(app.about)} until a newer one is finished.` : ''}`))),
    h('section', null, h('h2', null, 'Engines'), h('dl', null, [
      ['Apple Virtualization', i?.preview ? 'Preview: machines are simulated on this computer' : i?.apple ? 'Ready' : i?.apple_reason],
      ['QEMU', i?.qemu || 'Not installed. For Windows and other processor types: brew install qemu'],
      ['TPM', i?.arch !== 'x86_64' && i?.qemu && !i.arm_tpm ? 'Not available: QEMU has none yet that works for ARM machines' : i?.tpm ? 'Ready' : 'Not installed. To get it: brew install swtpm'],
      ['Rosetta', { installed: 'Ready', available: 'Not installed. In Terminal: softwareupdate --install-rosetta', unsupported: 'Not available on this Mac' }[i?.rosetta]],
    ].map(([k, x]) => h('div', { key: k }, h('dt', null, k), h('dd', null, x))))),
    !app.host && h('section', null, h('h2', null, 'Other Macs'), app.hosts.map((x) => h('div', { class: 'file', key: x.address }, h('span', null, `${x.name} (${x.address})`), button('Remove', () => attempt(async () => { await call('hosts.remove', { address: x.address }, null); app.hosts = await call('hosts.list', null, null); }), { class: 'quiet bad' }))),
      h('div', { class: 'actions' }, button('Add a Mac', addHost))),
    about());
}
