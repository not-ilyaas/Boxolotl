// Making and importing machines.
import { h } from './vdom.js';
import * as u from './ui.js';

const { app, call, attempt, button } = u;

const presets = {
  linux: { cpus: 4, gb: 4, disk: 64, about: 'Fastest. Take a ready-made system, or install any ARM64 distribution yourself.' },
  mac_os: { cpus: 4, gb: 8, disk: 80, about: 'Boxolotl downloads macOS from Apple and installs it.' },
  windows: { cpus: 4, gb: 8, disk: 100, about: 'Runs in QEMU. You need the ARM64 version of Windows 11 from Microsoft and your own licence.' },
  other: { cpus: 2, gb: 2, disk: 32, about: 'BSD, an appliance, or anything else that starts from UEFI.' },
};

/** As Linux calls them. The first letters of the Mac's language choose one. */
const keyboards = { us: 'US', gb: 'British', be: 'Belgian', br: 'Brazilian', ca: 'Canadian', cz: 'Czech', dk: 'Danish', nl: 'Dutch', fi: 'Finnish', fr: 'French', de: 'German', it: 'Italian', jp: 'Japanese', latam: 'Latin American', no: 'Norwegian', pl: 'Polish', pt: 'Portuguese', es: 'Spanish', se: 'Swedish', ch: 'Swiss', tr: 'Turkish' };
const keyboard = () => {
  const [language, country] = (navigator.language || 'en').toLowerCase().split('-');
  const near = { da: 'dk', cs: 'cz', sv: 'se', ja: 'jp', nb: 'no', nn: 'no', en: country === 'gb' ? 'gb' : 'us' };
  return ['be', 'br', 'ca', 'ch'].find((c) => c === country && language !== 'en') || near[language] || (keyboards[language] ? language : 'us');
};
/** The systems that come without an installation. */
const systems = [['ubuntu', 'Ubuntu, ready-made'], ['fedora', 'Fedora, ready-made'], [null, 'Install it myself']];

/** `template`: the id of the one to start from. */
export async function create(template) {
  const i = app.info || {};
  const [known, kept] = await Promise.all([call('vm.ready_made').catch(() => ({ keys: [] })), call('templates.list').catch(() => [])]);
  const templates = kept.filter((t) => !t.problem);
  const most = i.max_processors || 64;
  // macOS keeps its part. The settings allow more, with a warning at the start.
  const room = Math.max(1, Math.floor(Math.min(i.max_memory_mib || 1 << 20, (i.memory_total_mib || 1 << 20) - (i.memory_reserve_mib || 0)) / 1024));
  const s = { start: true, system: 'ubuntu', desktop: false, user: known.user || '', password: '', again: '', key: known.keys[0]?.key ?? null, typedKey: '', keyboard: keyboard(), source: 'new', media: null, drivers: null, skip: true, restore: null, path: null, engine: null, arch: null, bios: false, name: '', named: false, switch: app.switches[0]?.id ?? null };
  const pick = (guest) => {
    const p = presets[guest];
    const share = i.shares?.[guest];
    Object.assign(s, { guest, cpus: Math.min(share?.processors || p.cpus, most), gb: Math.min(Math.ceil(share?.memory_mib / 1024) || p.gb, room), disk: p.disk });
    if (!s.named) s.name = fresh(u.guests[guest]);
    if (guest === 'linux' && s.desktop) withDesktop(true);
    if (guest === 'mac_os') Object.assign(s, { source: 'new', engine: null, arch: null, bios: false });
  };
  const take = (id) => {
    const t = templates.find((x) => x.id === id);
    const plugged = !t.switch || app.switches.some((w) => w.id === t.switch);
    Object.assign(s, { guest: 'template', template: t, cpus: Math.min(t.processors, most), gb: Math.min(t.memory_mib / 1024, room), switch: plugged ? t.switch : app.switches[0]?.id ?? null });
    if (!s.named) s.name = fresh(t.name);
  };
  const from = () => s.guest === 'template';
  pick('linux');
  if (templates.some((t) => t.id === template)) take(template);
  const setBios = (on) => { s.bios = on; if (on) Object.assign(s, { engine: 'qemu', arch: 'x86_64' }); };
  const windows = () => s.guest === 'windows' && !s.bios;
  const ready = () => s.guest === 'linux' && !s.bios && s.system;
  const least = () => (s.desktop ? known.least_desktop_gib : known.least_gib) || 1;
  /** What the makers recommend. */
  const comfortable = () => (s.system === 'fedora' ? 4 : 6);
  const withDesktop = (on) => {
    const share = (key) => Math.min(Math.ceil(i.shares?.[key]?.memory_mib / 1024) || presets.linux.gb, room);
    // Not if someone chose another size.
    if (s.gb === share(on ? 'linux' : 'desktop')) s.gb = share(on ? 'desktop' : 'linux');
    s.desktop = on;
    s.disk = Math.max(s.disk, least());
  };
  const missing = () => (!ready() ? null : s.desktop && !s.switch ? 'A desktop is downloaded, so the machine needs a network' : !s.user.trim() ? 'Choose a user name' : !s.password ? 'Choose a password' : s.password !== s.again ? 'The passwords differ' : s.key === 'other' && !s.typedKey.trim() ? 'Paste the SSH key' : null);
  const secret = (key) => h('input', { type: 'password', value: s[key], autocomplete: 'new-password', oninput: (e) => { s[key] = e.target.value; u.redraw(); } });
  const arm = () => (s.arch ? s.arch === 'arm64' : i.arch !== 'x86_64');
  const blocked = (g) => (g === 'mac_os' && !i.macos_guests ? 'Needs a Mac with Apple silicon'
    : g === 'windows' && !i.qemu && !i.preview ? 'Needs QEMU: brew install qemu' : null);
  const file = async (key, title, extensions) => { const p = await u.pickPath({ title, extensions }); if (p) { s[key] = p; u.redraw(); } };
  const chooser = (key, title, ext, none) => h('div', { class: 'file' }, h('span', { title: s[key] }, s[key] ? u.fileName(s[key]) : none),
    s[key] && button('Clear', () => { s[key] = null; u.redraw(); }, { class: 'quiet' }), button('Choose', () => file(key, title, ext)));
  const make = async (close) => {
    const mib = s.gb * 1024;
    Object.assign(s, { busy: true, error: null });
    u.redraw();
    try {
      close(from() ? await call('template.use', { template: s.template.id, name: s.name, processors: s.cpus, memory_mib: Math.round(mib), switch: s.switch }) : await call('vm.create', {
        name: s.name, guest: s.guest, engine: s.engine, arch: s.arch, bios: s.bios, processors: s.cpus, switch: s.switch,
        memory: { startup_mib: mib, maximum_mib: mib, minimum_mib: Math.min(1024, mib) },
        disk: ready() ? { ready: { system: s.system, size_gib: s.disk, desktop: s.desktop, user: s.user.trim(), password: s.password, keyboard: s.keyboard, ssh_key: s.key === 'other' ? s.typedKey : s.key } }
          : s.source === 'none' ? 'none' : s.source === 'import' ? { import: { path: s.path } } : { new: { size_gib: s.disk } },
        media: s.guest === 'mac_os' || ready() ? null : s.media, restore_image: s.restore,
        drivers: windows() && arm() ? s.drivers : null, skip_windows_check: windows() && s.skip,
      }));
    } catch (e) { s.error = e.message; }
    s.busy = false;
    u.redraw();
  };
  const r = await u.dialog((close) => h('form', { class: 'create', onsubmit: (e) => { e.preventDefault(); make(close); } },
    h('h2', null, 'New machine'),
    h('div', { class: 'kinds', role: 'radiogroup', 'aria-label': 'What it runs' }, [...Object.keys(presets), ...(templates.length ? ['template'] : [])].map((g) => h('button', {
      type: 'button', role: 'radio', 'aria-checked': s.guest === g, disabled: !!blocked(g), title: blocked(g), onclick: () => { if (g === 'template') take(s.template?.id || templates[0].id); else pick(g); u.redraw(); },
    }, g === 'template' ? 'Template' : g === 'other' ? 'Other' : u.guests[g]))),
    h('p', { class: 'about' }, blocked(s.guest) || (from() ? s.template.notes || `A copy of the machine as you saved it. It runs ${u.guests[s.template.guest]}.` : presets[s.guest].about)),
    h('div', { class: 'grid' },
      from() && u.field('Template', u.select(s.template.id, templates.map((t) => [t.id, t.name]), take)),
      u.field('Name', u.text(s.name, (x) => { s.name = x; s.named = true; }, { ref: (e) => e.select() })),
      s.guest === 'linux' && !s.bios && u.field('System', u.select(s.system, systems, (x) => { s.system = x; if (x) s.disk = Math.max(s.disk, least()); }), s.system && 'Downloaded from its makers, about 1 GB the first time'),
      ready() || from() ? null : s.guest === 'mac_os'
        ? u.field('Restore image', chooser('restore', 'macOS restore image', ['ipsw'], 'Latest from Apple'))
        : u.field('Installer', chooser('media', 'Installer image', ['iso', 'img'], 'None')),
      ready() && [
        u.field('User name', u.text(s.user, (x) => { s.user = x; }), 'Small letters. This user is the administrator'),
        u.field('Keyboard', u.select(s.keyboard, Object.entries(keyboards), (x) => { s.keyboard = x; }), 'For typing in the machine\u2019s window'),
        u.field('Password', secret('password')),
        u.field('Password again', secret('again'), s.again && s.password !== s.again && 'The passwords differ'),
        u.field('SSH key', u.select(s.key, [[null, 'None'], ...known.keys.map((k) => [k.key, k.name]), ['other', 'Paste one']], (x) => { s.key = x; }), s.key ? 'Signing in over SSH then needs this key, not the password' : 'Signing in over SSH uses the password'),
        s.key === 'other' && u.field('Public key', u.text(s.typedKey, (x) => { s.typedKey = x; }, { placeholder: 'ssh-ed25519 \u2026' })),
      ],
      windows() && arm() && u.field('Drivers', chooser('drivers', 'Disc with drivers', ['iso'], 'None'), 'Windows needs virtio-win.iso for its network. Get it from fedorapeople.org/groups/virt/virtio-win'),
      u.field('Processors', u.number(s.cpus, (x) => { s.cpus = x; }, { max: most }), i.processors && `This Mac has ${i.processors}`),
      u.field('Memory in GB', u.number(s.gb, (x) => { s.gb = x; }, { max: room, ...(from() ? { min: 0.25, step: 'any' } : {}) }), i.memory_total_mib && `This Mac has ${u.memory(i.memory_total_mib)}${i.memory_reserve_mib ? `, ${u.memory(i.memory_reserve_mib)} stay with macOS` : ''}`),
      s.guest !== 'mac_os' && !ready() && !from() && u.field('Disk', u.select(s.source, [['new', 'New disk'], ['import', 'Copy an existing disk'], ['none', 'No disk']], (x) => { s.source = x; })),
      from() ? null : s.source === 'new' || ready() ? u.field('Disk size in GB', u.number(s.disk, (x) => { s.disk = x; }, { min: ready() ? least() : 1, max: 65536 }), 'Grows as it fills')
        : s.source === 'import' && u.field('Disk to copy', chooser('path', 'Disk', ['vhdx', 'vhd', 'avhdx', 'avhd', 'qcow2', 'img', 'raw'], 'None chosen'), 'VHD and VHDX from Hyper-V work, and QCOW2 from QEMU and UTM'),
      u.field('Network', u.select(s.switch, [...app.switches.map((w) => [w.id, w.name]), [null, 'Not connected']], (x) => { s.switch = x; }))),
    ready() && u.toggle('With a desktop', s.desktop, withDesktop, { hint: `${s.system === 'fedora' ? 'Fedora Workstation' : 'Ubuntu Desktop'} with a browser${s.engine === 'qemu' || arm() !== (i.arch !== 'x86_64') ? '' : ' and a shared clipboard'}. The first start downloads and installs it, which can take 10 to 30 minutes.${!s.desktop ? ' Without it, the machine shows text only.' : !s.switch ? ' It needs a network for that.' : s.gb < comfortable() ? ` It runs well with ${comfortable()} GB of memory or more.` : ''}` }),
    windows() && u.toggle('Skip Windows 11\u2019s hardware check', s.skip, (x) => { s.skip = x; }, { hint: 'Setup refuses machines without a TPM and Secure Boot, and this one lacks at least one of them. Microsoft does not support Windows 11 without them, so some updates may not install.' }),
    !from() && h('details', null, h('summary', null, 'Engine and processor type'),
      h('div', { class: 'grid' },
        u.field('Engine', u.select(s.engine, [[null, 'Choose for me'], ...(s.guest === 'windows' || s.bios ? [] : [['apple', 'Apple Virtualization']]), ...(s.guest === 'mac_os' ? [] : [['qemu', 'QEMU']])], (x) => { s.engine = x; })),
        s.guest !== 'mac_os' && u.field('Processor type', u.select(s.arch, s.bios ? [['x86_64', 'Intel / AMD']] : [[null, 'Same as this Mac'], ['arm64', 'ARM'], ['x86_64', 'Intel / AMD']], (x) => { s.arch = x; }), 'Another type is emulated, which is much slower'),
        s.guest !== 'mac_os' && u.field('Starts with', u.select(s.bios ? 'bios' : null, [[null, 'UEFI (like generation 2)'], ['bios', 'BIOS (like generation 1)']], (x) => setBios(!!x)), 'A BIOS is for old systems, such as Windows XP or 7'))),
    s.error && h('p', { class: 'error', role: 'alert' }, s.error),
    h('footer', null, u.toggle('Start it right away', s.start, (x) => { s.start = x; }), h('span', { class: 'gap' }),
      button('Cancel', () => close()), h('button', { class: 'primary', disabled: s.busy || !s.name.trim() || !!blocked(s.guest) || !!missing() || (!ready() && !from() && s.source === 'import' && !s.path), title: missing() }, 'Create'))), 'wide');
  if (!r) return;
  await attempt(async () => {
    const id = r.id || (await finished(r.job))?.id;
    if (!id) return;
    app.view = 'machines';
    app.filter = '';
    app.selected = new Set([id]);
    if (s.start) await u.start([{ id, name: s.name }]);
  });
}

/** The name, with a number if another machine has it already. */
function fresh(base) {
  const used = new Set((app.vms || []).map((v) => v.name.toLowerCase()));
  let n = base;
  for (let i = 2; used.has(n.toLowerCase()); i++) n = `${base} ${i}`;
  return n;
}

/** Waits for a task, which another view also shows. */
export async function finished(job, host = app.host) {
  let j = job;
  while (j?.state === 'running') {
    await new Promise((r) => { setTimeout(r, 300); });
    const id = j.id;
    j = (await call('jobs.list', null, host)).find((x) => x.id === id);
  }
  if (j?.state === 'failed') throw j.error;
  return j?.result;
}

const summary = (c) => `${c.processor.count} processors, ${u.memory(c.memory.startup_mib)}, ${c.boot.kind === 'bios' ? 'generation 1' : 'generation 2'}`;

/** Hyper-V does not store what a machine runs, so that is a guess to check. */
async function importHyperv(first) {
  let x = first;
  const s = { guest: x.config.guest, arch: x.config.arch, busy: false };
  const again = async () => {
    s.busy = true;
    u.redraw();
    await attempt(async () => { x = await call('vm.inspect_import', { path: x.path, guest: s.guest, arch: s.arch }); });
    s.busy = false;
    u.redraw();
  };
  const ok = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); } },
    h('h2', null, `Import "${x.config.name}" from Hyper-V`),
    h('p', null, summary(x.config)),
    h('div', { class: 'grid' },
      u.field('What it runs', u.select(s.guest, ['windows', 'linux', 'other'].map((g) => [g, u.guests[g]]), (g) => { s.guest = g; again(); })),
      u.field('Made for', u.select(s.arch, Object.entries(u.archs), (a) => { s.arch = a; again(); }, { disabled: x.config.boot.kind === 'bios' }))),
    renamed(x.config.name),
    h('p', { class: 'quiet' }, x.disks.length ? `Copies ${x.disks.map(u.fileName).join(', ')}. The original stays as it is.` : 'It has no disk to copy.'),
    x.issues.map((i) => h('div', { class: 'notice', key: i }, i)),
    h('footer', null, button('Cancel', () => close()), h('button', { class: 'primary', disabled: s.busy }, 'Import'))), 'small');
  if (!ok) return;
  const r = await call('vm.import', { path: x.path, guest: s.guest, arch: s.arch });
  const id = r.id || (await finished(r.job))?.id;
  if (id) { app.view = 'machines'; app.selected = new Set([id]); u.toast('Imported.'); }
}

const renamed = (name) => fresh(name) !== name && h('p', { class: 'quiet' }, `There is already a machine with this name, so the copy is called "${fresh(name)}".`);

export async function importMachine() {
  const folder = await u.pickPath({ title: 'Machine to import, from Boxolotl or Hyper-V', folder: true });
  if (!folder) return;
  await attempt(async () => {
    let x = await call('vm.inspect_import', { path: folder });
    if (x.machines) {
      const one = await u.dialog((close) => h('div', { class: 'ask' }, h('h2', null, 'Which machine?'),
        h('div', { class: 'choices' }, x.machines.map((m) => button(m.name, () => close(m.path), { key: m.path }))),
        h('footer', null, button('Cancel', () => close()))), 'small');
      if (!one) return;
      x = await call('vm.inspect_import', { path: one });
    }
    if (x.hyperv) { await importHyperv(x); return; }
    const path = x.path || folder;
    const how = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close('copy'); } },
      h('h2', null, `Import "${x.config.name}"`),
      h('p', null, `${u.guests[x.config.guest]}, ${x.config.processor.count} processors, ${u.memory(x.config.memory.startup_mib)}`),
      renamed(x.config.name),
      x.issues.map((i) => h('div', { class: 'notice' }, i)),
      h('footer', null, button('Cancel', () => close()), !x.already_here && button('Use it where it is', () => close('here')), h('button', { class: 'primary' }, 'Import a copy'))), 'small');
    if (!how) return;
    const r = await call('vm.import', { path, copy: how === 'copy' });
    const id = r.id || (await finished(r.job))?.id;
    if (id) { app.view = 'machines'; app.selected = new Set([id]); u.toast('Imported.'); }
  });
}
