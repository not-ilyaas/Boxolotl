// A machine's settings.
import { h } from './vdom.js';
import * as u from './ui.js';

const { app, call, button, icon } = u;
const uuid = () => crypto.randomUUID();
const newMac = () => ['52', '54', '00', ...crypto.getRandomValues(new Uint8Array(3)).reduce((a, b) => [...a, b.toString(16).padStart(2, '0')], [])].join(':');

const pages = {
  general: 'General', processor: 'Processor', memory: 'Memory', disks: 'Disks', network: 'Network', screen: 'Screen and sound',
  shares: 'Shared folders', ports: 'Serial port', security: 'Security', guest: 'Guest services', checkpoints: 'Checkpoints', automation: 'Start and stop',
};
// What can change while the machine is on, although its hardware cannot.
const still = {
  processor: 'Only the weight can change while the machine is on.', memory: 'Only the minimum and the weight can change while the machine is on.',
  disks: 'Only the limits and the port for USB drives can change while the machine is on.', network: 'Only the rules and the forwarded ports can change while the machine is on.',
};
const stillScreen = (c) => (u.resizes(c) ? 'Only the width, the height and the zoom can change while the machine is on.'
  : c.engine === 'apple' && c.guest !== 'mac_os' ? 'Only the zoom can change while the machine is on.' : null);
const isPc = (c) => c.engine === 'qemu' && c.arch === 'x86_64';
const hasBios = (c) => c.boot.kind === 'bios';
const hardware = new Set(['processor', 'memory', 'disks', 'network', 'screen', 'shares', 'ports', 'security']);

export async function editMachine(id, page = 'general') {
  let d;
  try { d = await call('vm.get', { id }); } catch (e) { u.toast(e.message, true); return; }
  const c = structuredClone(d.config);
  const s = { page, error: null, busy: false };
  const locked = () => u.isLive(app.vms?.find((v) => v.id === id)?.state || 'off');
  const save = async (close) => {
    s.busy = true;
    u.redraw();
    try {
      const r = await call('vm.update', c);
      close(true);
      if (r?.warning) u.toast(r.warning, true);
      app.refresh();
    } catch (e) { s.error = e.message; }
    s.busy = false;
    u.redraw();
  };
  await u.dialog((close) => h('form', { class: 'edit', onsubmit: (e) => { e.preventDefault(); save(close); } },
    h('nav', { 'aria-label': 'Settings' }, h('h2', null, c.name || 'Machine'), Object.entries(pages).map(([k, l]) => h('button', {
      type: 'button', 'aria-current': s.page === k ? 'page' : null, onclick: () => { s.page = k; u.redraw(); },
    }, l))),
    h('div', { class: 'page', key: s.page },
      h('h3', null, pages[s.page]),
      hardware.has(s.page) && locked() && h('div', { class: 'notice' }, (s.page === 'screen' ? stillScreen(c) : still[s.page]) || 'Turn the machine off to change its hardware.'),
      views[s.page](c, hardware.has(s.page) && locked())),
    h('footer', null, s.error && h('p', { class: 'error', role: 'alert' }, s.error), h('span', { class: 'gap' }),
      button('Cancel', () => close()), h('button', { class: 'primary', disabled: s.busy }, 'Save'))), 'sheet');
}

const remove = (list, x, label, off) => h('button', { type: 'button', class: 'square quiet', disabled: off, 'aria-label': `Remove ${label}`, onclick: () => { list.splice(list.indexOf(x), 1); u.redraw(); } }, icon('close'));

const limit = (o, k, props = {}) => h('input', { type: 'number', min: 1, placeholder: 'None', value: o[k] ?? '', ...props, oninput: (e) => { o[k] = e.target.value ? Number(e.target.value) : null; } });

/** The first port that is likely free: 8080, 8081, and so on. */
const freePort = (c) => { let p = 8080; while (c.nics.some((n) => n.forwards.some((f) => f.mac_port === p))) p += 1; return p; };

const forwards = (c, n) => h('div', { class: 'forwards' },
  h('b', null, 'Forwarded ports'),
  h('p', { class: 'quiet' }, 'Let this Mac and other devices use a server in the machine. A port of this Mac then leads to one of the machine\'s, also while it runs.'),
  n.forwards.length > 0 && h('table', null,
    h('thead', null, h('tr', null, ['Port of this Mac', 'Port in the machine', 'Protocol', 'Who can use it', ''].map((t) => h('th', null, t)))),
    h('tbody', null, n.forwards.map((f, i) => h('tr', { key: i },
      h('td', null, u.number(f.mac_port || '', (x) => { f.mac_port = x; }, { max: 65535, 'aria-label': 'Port of this Mac' })),
      h('td', null, u.number(f.port || '', (x) => { f.port = x; }, { max: 65535, 'aria-label': 'Port in the machine' })),
      h('td', null, u.select(f.protocol, [['tcp', 'TCP'], ['udp', 'UDP']], (x) => { f.protocol = x; }, { 'aria-label': 'Protocol' })),
      h('td', null, u.select(f.local_only ? 'local' : 'all', [['all', 'The network'], ['local', 'Only this Mac']], (x) => { f.local_only = x === 'local'; }, { 'aria-label': 'Who can use it' })),
      h('td', null, remove(n.forwards, f, 'port')))))),
  h('div', { class: 'actions' }, button('Forward a port', () => { n.forwards.push({ protocol: 'tcp', mac_port: freePort(c), port: 80, local_only: false }); u.redraw(); })));

const views = {
  general: (c) => [
    u.field('Name', u.text(c.name, (x) => { c.name = x; })),
    u.field('Notes', h('textarea', { rows: 6, value: c.notes, oninput: (e) => { c.notes = e.target.value; } })),
    h('p', { class: 'quiet' }, `${u.guests[c.guest]}, ${u.engines[c.engine]}, ${u.archs[c.arch]}, ${hasBios(c) ? 'BIOS (generation 1)' : c.boot.kind === 'efi' ? 'UEFI (generation 2)' : 'starts its system directly'}`),
  ],
  processor: (c, off) => [
    u.field('Virtual processors', u.number(c.processor.count, (x) => { c.processor.count = x; }, { disabled: off, max: app.info?.max_processors }), `This Mac has ${app.info?.processors}. Machines can share them.`),
    u.field('Weight', u.number(c.processor.weight, (x) => { c.processor.weight = x; }, { max: 10000 }), 'Normally 100. A machine with a lower weight steps back when this Mac is busy. macOS lets no machine push ahead, so more than 100 changes nothing.'),
    u.toggle('Let the guest run its own virtual machines', c.processor.nested, (x) => { c.processor.nested = x; }, { disabled: off || !app.info?.nested, hint: 'Needs macOS 15 and an M3 or newer.' }),
  ],
  memory: (c, off) => {
    const m = c.memory;
    const mb = (k, l, hint, dis = off) => u.field(l, u.number(m[k], (x) => { m[k] = x; }, { disabled: dis, min: 128, step: 128 }), hint);
    return [
      mb('startup_mib', 'Startup memory in MB'),
      u.toggle('Dynamic memory', m.dynamic, (x) => { m.dynamic = x; }, { disabled: off, hint: 'The guest gives memory back when this Mac runs short, and gets it again later.' }),
      m.dynamic && h('div', { class: 'grid' }, mb('minimum_mib', 'Minimum in MB', null, false), mb('maximum_mib', 'Maximum in MB')),
      m.dynamic && u.field(`Weight: ${m.weight}`, h('input', { type: 'range', min: 0, max: 100, value: m.weight, oninput: (e) => { m.weight = Number(e.target.value); u.redraw(); } }), 'Machines with a higher weight keep their memory longer.'),
    ];
  },
  disks: (c, off) => {
    const pc = isPc(c);
    const names = { hard: 'Hard drive', dvd: 'DVD drive', floppy: 'Floppy drive' };
    const add = async (kind) => {
      const p = await u.pickPath({ title: { hard: 'Disk', dvd: 'Disc image', floppy: 'Floppy image' }[kind], extensions: kind === 'dvd' ? ['iso', 'img'] : kind === 'floppy' ? ['img', 'ima', 'vfd', 'flp'] : ['img', 'raw', ...(c.engine === 'qemu' ? ['qcow2', 'vhdx', 'vhd'] : [])] });
      if (p) c.drives.push({ id: uuid(), kind, bus: hasBios(c) ? 'ide' : kind === 'dvd' ? 'usb' : c.guest === 'windows' ? 'nvme' : 'virtio', path: p, read_only: kind === 'dvd', durability: 'full', max_iops: null });
      u.redraw();
    };
    return [
      h('p', { class: 'quiet' }, 'The machine starts from the first drive that has a system on it.'),
      c.drives.map((x, i) => h('fieldset', { key: x.id }, h('legend', null, names[x.kind]),
        h('div', { class: 'file' }, h('span', { title: x.path }, x.path ? u.fileName(x.path) : 'Empty'),
          x.kind !== 'hard' && x.path && button('Eject', () => { x.path = null; u.redraw(); }, { disabled: off }),
          button('Choose', async () => { const p = await u.pickPath({ title: 'Choose a file' }); if (p) { x.path = p; u.redraw(); } }, { disabled: off }),
          button('Up', () => { c.drives.splice(i - 1, 0, c.drives.splice(i, 1)[0]); u.redraw(); }, { disabled: off || !i, class: 'quiet' }), remove(c.drives, x, 'drive', off)),
        x.kind === 'dvd' && pc && u.field('Connection', u.select(x.bus, [['usb', 'USB'], ['ide', hasBios(c) ? 'IDE' : 'SATA']], (v) => { x.bus = v; }, { disabled: off })),
        x.kind === 'hard' && h('div', { class: 'grid' },
          u.field('Connection', u.select(x.bus, [['virtio', 'Virtio (fastest)'], ['nvme', 'NVMe'], ['usb', 'USB'], ...(pc ? [['ide', hasBios(c) ? 'IDE (for old systems)' : 'SATA']] : [])], (v) => { x.bus = v; }, { disabled: off }), x.bus === 'nvme' && c.engine === 'qemu' && 'QEMU cannot save machines with an NVMe disk'),
          c.engine === 'qemu'
            ? u.field('When the guest saves', u.select(x.durability === 'none' ? 'none' : 'full', [['full', 'Write to the drive'], ['none', 'Do not wait (scratch disks only)']], (v) => { x.durability = v; }, { disabled: off }), x.durability !== 'none' && 'QEMU cannot make the drive empty its own memory. If the power fails, what was saved last can be lost')
            : u.field('When the guest saves', u.select(x.durability, [['full', 'Write to the disk itself (safest)'], ['fsync', 'Write to the drive (faster)'], ['none', 'Do not wait (scratch disks only)']], (v) => { x.durability = v; }, { disabled: off })),
          c.engine === 'qemu' && u.field('Limit in operations per second', limit(x, 'max_iops'), 'Each started 8 KB counts as one, like in Hyper-V')),
        x.kind === 'hard' && u.toggle('Read only', x.read_only, (v) => { x.read_only = v; }, { disabled: off }))),
      c.engine === 'apple' && u.toggle('Take USB drives while it runs', c.usb_drives, (x) => { c.usb_drives = x; }, { hint: 'Needs macOS 15. The machine gets the port for them when it starts after it was shut down. A Linux system that was installed without it can then give its network adapter another name.' }),
      h('div', { class: 'actions' }, button('Add hard drive', () => add('hard'), { disabled: off }), button('Add DVD drive', () => add('dvd'), { disabled: off }),
        hasBios(c) && !c.drives.some((x) => x.kind === 'floppy') && button('Add floppy drive', () => add('floppy'), { disabled: off })),
    ];
  },
  network: (c, off) => [
    c.nics.map((n) => {
      const p = n.policy;
      const w = app.switches.find((x) => x.id === n.switch);
      return h('fieldset', { key: n.id }, h('legend', null, n.name),
        h('div', { class: 'grid' }, u.field('Name', u.text(n.name, (x) => { n.name = x; }, { disabled: off })),
          u.field('Switch', u.select(n.switch, [...app.switches.map((x) => [x.id, x.name]), [null, 'Not connected']], (x) => { n.switch = x; }, { disabled: off })),
          u.field('MAC address', u.text(n.mac, (x) => { n.mac = x; }, { disabled: off, spellcheck: 'false' }))),
        isPc(c) && u.toggle('Legacy adapter', n.legacy, (x) => { n.legacy = x; }, { disabled: off, hint: 'An Intel card that Windows and old systems have a driver for. Slower.' }),
        w && w.kind !== 'nat' ? [
          h('div', { class: 'grid' },
            u.field('VLAN', limit(p, 'vlan', { max: 4094 })),
            u.field('Limit in Mbps', limit(p, 'max_mbps')),
            u.field('Port mirroring', u.select(p.mirroring, [['none', 'Off'], ['source', 'Copy this traffic'], ['destination', 'Receive the copies']], (x) => { p.mirroring = x; }))),
          u.toggle('Allow other MAC addresses', p.allow_mac_spoofing, (x) => { p.allow_mac_spoofing = x; }),
          u.toggle('Block DHCP servers in this machine', p.dhcp_guard, (x) => { p.dhcp_guard = x; }),
          u.toggle('Block router announcements from this machine', p.router_guard, (x) => { p.router_guard = x; }),
          u.toggle('Protected: cannot reach other protected machines', p.protected, (x) => { p.protected = x; }),
        ] : w ? [forwards(c, n), h('p', { class: 'quiet' }, 'VLANs, limits and guards work on every kind of switch except NAT.')] : h('p', { class: 'quiet' }, 'Not connected.'),
        h('div', { class: 'actions' }, button('Remove adapter', () => { c.nics.splice(c.nics.indexOf(n), 1); u.redraw(); }, { disabled: off, class: 'quiet bad' })));
    }),
    button('Add network adapter', () => { c.nics.push({ id: uuid(), name: `Network adapter ${c.nics.length + 1}`, switch: app.switches[0]?.id ?? null, mac: newMac(), legacy: hasBios(c), policy: { vlan: null, max_mbps: null, allow_mac_spoofing: false, dhcp_guard: false, router_guard: false, protected: false, mirroring: 'none' }, forwards: [] }); u.redraw(); }, { disabled: off }),
  ],
  screen: (c, off) => {
    const driver = c.engine === 'qemu' && c.guest === 'windows' && !hasBios(c);
    const small = driver && !c.display.virtio;
    const fixed = small || (off && !u.resizes(c));
    // Its screen cannot follow the window.
    const stays = c.engine === 'qemu' && !u.resizes(c);
    return [
    driver && u.toggle('Large screen', !!c.display.virtio, (x) => { c.display.virtio = x; }, { disabled: off, hint: 'Windows needs a driver for it first: in Windows, open the disc "Boxolotl" in Explorer and run "Install screen driver". The first start with it can stay black for a few minutes. If it stays black, turn this off again.' }),
    driver && !small && h('p', { class: 'quiet' }, u.windowsFollows),
    h('div', { class: 'grid' }, u.field('Width', u.number(c.display.width, (x) => { c.display.width = x; }, { disabled: fixed, min: 640, max: 7680 })), u.field('Height', u.number(c.display.height, (x) => { c.display.height = x; }, { disabled: fixed, min: 480, max: 4320 })),
      c.guest === 'mac_os' && u.field('Pixels per inch', u.number(c.display.ppi, (x) => { c.display.ppi = x; }, { disabled: off, min: 72 }))),
    u.toggle('Resize the guest\'s screen with the window', c.display.auto_resize && !stays, (x) => { c.display.auto_resize = x; }, { disabled: off || stays, hint: stays ? (hasBios(c) ? 'Machines with a BIOS have a fixed size.' : 'Windows needs the large screen for it.') : c.engine === 'apple' && 'Needs macOS 14 or newer.' }),
    (c.engine === 'apple' ? c.guest !== 'mac_os' : !stays) && c.display.auto_resize && u.field('Zoom', u.select(c.display.zoom || 100, [[50, '50 % (small text, sharpest on a Retina screen)'], ...[75, 100, 125, 150, 175, 200].map((z) => [z, `${z} %`])], (x) => { c.display.zoom = Number(x); }), `Also in the View menu of the machine's window.${c.guest === 'windows' ? '' : ' Text-only Linux changes after you shut it down and start it again.'}`),
    u.toggle('Sound', c.audio, (x) => { c.audio = x; }, { disabled: off }),
    // The same rule as `VmConfig::clipboard_helper`, plus Linux with Apple's engine.
    u.toggle('Share the clipboard', c.clipboard && (c.engine === 'apple' || driver), (x) => { c.clipboard = x; }, { disabled: off || !(c.engine === 'apple' || driver), hint: c.guest === 'mac_os' || driver ? `Text and pictures, in both directions, while you use the machine's window. It needs a helper in the guest: when the machine runs, choose Set Up Shared Clipboard in the Edit menu of its window.${driver ? '' : ' Needs macOS 15 or newer on this Mac.'}` : c.engine === 'qemu' ? 'In QEMU, only Windows machines with UEFI can do that. Paste in the Edit menu of the machine\'s window types the text instead.' : 'Linux desktops with spice-vdagent. Everywhere else, use Copy and Paste in the Edit menu of the machine\'s window.' }),
    ];
  },
  shares: (c, off) => (c.engine === 'qemu' ? h('p', { class: 'quiet' }, 'Shared folders need the Apple engine. Copy files through the guest agent instead.') : [
    c.shares.map((x) => h('fieldset', { key: x.path }, h('legend', null, x.tag), h('div', { class: 'file' }, h('span', { title: x.path }, x.path), remove(c.shares, x, 'folder', off)),
      u.field('Name in the guest', u.text(x.tag, (v) => { x.tag = v; }, { disabled: off }), c.guest === 'mac_os' ? `In the guest: mount_virtiofs ${x.tag} <folder>` : `In the guest: mount -t virtiofs ${x.tag} <folder>`),
      u.toggle('Read only', x.read_only, (v) => { x.read_only = v; }, { disabled: off }))),
    button('Share a folder', async () => { const p = await u.pickPath({ title: 'Folder to share', folder: true }); if (p) { c.shares.push({ tag: u.fileName(p).replace(/[^\w.-]/g, '-').slice(0, 36) || 'share', path: p, read_only: false }); u.redraw(); } }, { disabled: off }),
    c.guest === 'linux' && u.toggle('Rosetta: run Intel programs in this ARM guest', c.rosetta, (x) => { c.rosetta = x; }, { disabled: off || app.info?.rosetta === 'unsupported', hint: 'Appears in the guest as the shared folder "rosetta".' }),
  ]),
  ports: (c, off) => {
    const p = c.serial?.path || '';
    return [
      u.field('Serial port', u.select(c.serial?.kind || null, [[null, 'None'], ['file', 'Write to a file'], ['socket', 'Unix socket']], (k) => { c.serial = k ? { kind: k, path: p || (k === 'file' ? 'serial.log' : 'serial.sock') } : null; }, { disabled: off }), 'A socket is the counterpart of Hyper-V\'s named pipe.'),
      c.serial && u.field('Path', u.text(p, (x) => { c.serial.path = x; }, { disabled: off }), c.serial.kind === 'socket' ? 'A short path is inside the machine\'s folder. To open it in Terminal, go to that folder first: macOS refuses sockets with long paths.' : 'A short path is inside the machine\'s folder.'),
    ];
  },
  security: (c, off) => {
    const q = c.engine === 'qemu' && !hasBios(c);
    const i = app.info || {};
    const arm = c.arch === 'arm64';
    const missing = !q || i.preview ? null : arm && !i.arm_tpm ? 'This version of QEMU has no TPM that works for ARM machines.' : !i.tpm ? 'Needs swtpm: brew install swtpm' : null;
    return [
      hasBios(c) ? h('p', { class: 'quiet' }, 'Secure Boot and the TPM need UEFI. This machine has a BIOS.') : !q && h('p', { class: 'quiet' }, 'Apple\'s engine has no Secure Boot or TPM for guests. Machines with the QEMU engine do.'),
      u.toggle('Secure Boot', c.security.secure_boot, (x) => { c.security.secure_boot = x; }, { disabled: off || !q || arm, hint: arm ? 'QEMU has no Secure Boot firmware for ARM guests.' : q ? 'The system sees firmware with Secure Boot. It has no keys yet, so it does not check what starts.' : null }),
      u.toggle('Virtual TPM', c.security.tpm, (x) => { c.security.tpm = x; }, { disabled: off || !q || (!!missing && !c.security.tpm), hint: missing }),
      c.guest === 'windows' && q && u.toggle('Skip Windows 11\u2019s hardware check', c.security.skip_windows_check, (x) => { c.security.skip_windows_check = x; }, { disabled: off, hint: 'For installing Windows 11 without a TPM or Secure Boot, which Microsoft does not support. You can turn it off once Windows is installed.' }),
    ];
  },
  guest: (c) => {
    const g = c.integration;
    const t = (k, l, hint) => u.toggle(l, g[k], (x) => { g[k] = x; }, { hint });
    return [
      h('p', { class: 'quiet' }, 'These need the QEMU guest agent in the guest. On Debian and Ubuntu: apt install qemu-guest-agent'),
      t('shutdown', 'Shut down cleanly'), t('time_sync', 'Correct the clock after pausing'), t('heartbeat', 'Heartbeat'), t('data_exchange', 'Show the guest\'s name and addresses'),
      t('backup', 'Freeze the disks during checkpoints'), t('guest_files', 'Copy files into the guest'),
    ];
  },
  checkpoints: (c) => {
    const k = c.checkpoints;
    return [
      u.toggle('Allow checkpoints', k.enabled, (x) => { k.enabled = x; }),
      u.field('Usual kind', u.select(k.kind, [['production', 'Disks'], ['standard', 'Disks and memory']], (x) => { k.kind = x; }, { disabled: !k.enabled })),
      u.toggle('Take one at every start', k.automatic, (x) => { k.automatic = x; }, { disabled: !k.enabled, hint: 'Only the newest of these is kept.' }),
    ];
  },
  automation: (c) => {
    const a = c.automation;
    return [
      u.field('When you log in', u.select(a.start, [['nothing', 'Do nothing'], ['if_was_running', 'Start if it was running'], ['always', 'Always start']], (x) => { a.start = x; }), app.prefs?.start_at_login ? null : 'Turn on "Start machines at login" in Boxolotl\'s settings as well.'),
      a.start !== 'nothing' && u.field('Wait this many seconds first', u.number(a.start_delay_s, (x) => { a.start_delay_s = x; }, { min: 0 })),
      u.field('When this Mac shuts down', u.select(a.stop, [['save', 'Save its memory'], ['shut_down', 'Shut the guest down'], ['turn_off', 'Turn it off']], (x) => { a.stop = x; })),
    ];
  },
};
