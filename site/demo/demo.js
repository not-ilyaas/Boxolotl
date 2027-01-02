// A pretend Boxolotl for the website. The window is the app's own, from app/ui. Only
// what answers it is made up here, and all of it stays in the visitor's browser: this
// file talks to no server. The answers look like those of crates/boxolotl-core.
'use strict';
(() => {
  const MINUTE = 60e3;
  const HOUR = 60 * MINUTE;
  const DAY = 24 * HOUR;
  const MIB = 2 ** 20;
  const GIB = 2 ** 30;
  const RESERVE = 4096;
  const born = Date.now();
  const copyOf = structuredClone;
  const uuid = () => crypto.randomUUID();
  const fail = (code, message) => { throw { code, message }; };
  const fileName = (p) => p.split('/').pop();
  const extension = (p) => (/\.([^./]+)$/.exec(p)?.[1] || '').toLowerCase();
  const gb = (mib) => `${Math.round(mib / 102.4) / 10} GB`;
  const mac = () => `7a:${Array.from(crypto.getRandomValues(new Uint8Array(5)), (b) => b.toString(16).padStart(2, '0')).join(':')}`;
  const live = (m) => m.state !== 'off' && m.state !== 'saved';

  // ---- Macs ---------------------------------------------------------------------

  const NAT = { id: 'b0c01071-0000-4000-8000-000000000001', kind: 'nat', name: 'Default Switch', notes: 'Shares this Mac\'s internet connection with VMs.', interface: null };

  function newMac(name, home, processors, memory, address) {
    return {
      name, home, processors, memory, address, machines: [], switches: [copyOf(NAT)], events: [], jobs: [], templates: [], files: new Map(), usb: [], atLogin: true,
      settings: { beta_updates: null, capture_system_keys: false, check_updates: true, confirm_turn_off: true, disk_folder: null, keep_awake: true, qemu_path: null, vm_folder: null },
    };
  }
  const here = newMac('Anna\u2019s Mac', '/Users/anna', 12, 32768, '192.168.1.20');
  const studio = newMac('Studio', '/Users/anna', 16, 65536, '192.168.1.30');
  const studioAddress = 'anna@studio.local';
  const macs = new Map([[null, here], [studioAddress, studio]]);
  let hosts = [{ name: 'studio', address: studioAddress }];
  const other = (w) => (w === here ? studio : here);

  const vmFolder = (w) => w.settings.vm_folder || `${w.home}/Virtual Machines`;
  const diskFolder = (w) => w.settings.disk_folder || `${w.home}/Virtual Disks`;
  const placeOf = (m, path) => (path.startsWith('/') ? path : `${m.folder}/${path}`);

  function log(w, m, message, level = 'info', at = Date.now()) {
    w.events.unshift({ at_ms: at, level, message, vm: m?.config.id ?? null, vm_name: m?.config.name ?? null });
    w.events.length = Math.min(w.events.length, 200);
  }

  /** A task that takes a while, which the window shows in its corner. */
  function work(w, title, ms, finish) {
    const j = { id: uuid(), title, state: 'running', progress: 0, started_ms: Date.now(), finished_ms: null, error: null, result: null, ms };
    const end = (state) => Object.assign(j, { state, finished_ms: Date.now() });
    j.timer = setTimeout(() => {
      try { j.result = finish() ?? null; end('done'); j.progress = 1; } catch (e) { j.error = { code: e.code || 'io', message: e.message || String(e) }; end('failed'); }
    }, ms);
    w.jobs.push(j);
    return { job: jobView(j) };
  }
  const jobView = ({ ms, timer, ...j }) => ({ ...j, progress: j.state === 'running' ? Math.min(0.98, (Date.now() - j.started_ms) / ms) : j.progress });

  // ---- Machines -------------------------------------------------------------------

  const disk = (gib, used, more = {}) => ({ format: 'raw', layout: 'dynamic', virtual_size: gib * GIB, allocated: Math.round(used * GIB), parent: null, logical_sector: 512, physical_sector: 4096, block_size: null, attachable: true, ...more });

  function configOf({ name, guest, engine, arch = 'arm64', bios = false, cpus = 4, mib = 4096, plug = NAT.id, notes = '', skip = false, desktop = false, created = Date.now(), dynamic = false }) {
    const qemu = engine === 'qemu';
    return {
      version: 1, id: uuid(), name, guest, engine, arch, notes, created_ms: created, audio: guest !== 'linux' || desktop, clipboard: true, clipboard_devices: guest === 'mac_os',
      automation: { start: 'if_was_running', start_delay_s: 0, stop: qemu ? 'shut_down' : 'save' }, boot: { kind: bios ? 'bios' : guest === 'mac_os' ? 'mac_os' : 'efi' },
      checkpoints: { automatic: false, enabled: true, kind: 'production' },
      display: { auto_resize: true, width: guest === 'mac_os' ? 1920 : 1280, height: guest === 'mac_os' ? 1200 : 800, ppi: 110, virtio: qemu && guest !== 'windows', zoom: 100 },
      drives: [], integration: { backup: true, data_exchange: true, guest_files: false, heartbeat: true, shutdown: true, time_sync: true },
      memory: { dynamic, startup_mib: mib, maximum_mib: mib, minimum_mib: Math.min(1024, mib), weight: 50 },
      nics: [{ id: uuid(), name: 'Network adapter', mac: mac(), legacy: bios, switch: plug, forwards: [], policy: { allow_mac_spoofing: false, dhcp_guard: false, max_mbps: null, mirroring: 'none', protected: false, router_guard: false, vlan: null } }],
      parent_checkpoint: null, pending_restore_image: null, processor: { count: cpus, nested: false, weight: 100 }, rosetta: false,
      security: { secure_boot: false, skip_windows_check: skip, tpm: false }, serial: null, shares: [], usb_drives: !qemu, usb_port: !qemu,
    };
  }
  const drive = (kind, path, bus = kind === 'dvd' ? 'usb' : 'virtio') => ({ id: uuid(), kind, bus, path, read_only: kind === 'dvd', durability: 'full', max_iops: null });

  let count = 0;
  /** `shows`: text, desktop or installer. */
  function machine(w, config, { shows = 'text', system = null, load = 8, used = 0.35, size = null, user = 'anna', installed = true } = {}) {
    const m = {
      config, shows, system, load, used, user, installed, pulse: (count += 1) * 2, folder: `${vmFolder(w)}/${config.name}.boxvm`,
      state: 'off', since: 0, ran: 0, at: 0, timer: 0, points: [], replication: null, drives: [], disks: new Map(), lines: [], number: 6 + count,
    };
    if (size) {
      const d = drive('hard', `Disks/${config.name}.img`, config.boot.kind === 'bios' ? 'ide' : config.guest === 'windows' ? 'nvme' : 'virtio');
      config.drives.unshift(d);
      m.disks.set(d.id, size);
    }
    w.machines.push(m);
    return m;
  }

  const hostName = (m) => (m.config.name === 'Web server' ? 'web' : m.config.name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'linux');
  const address = (m) => (m.config.nics.some((n) => n.switch) ? `192.168.64.${m.number}` : null);
  const age = (m, now = Date.now()) => (m.state === 'running' ? now - m.since : m.ran);

  /** Looks like a machine at work, and is the same for everyone who asks. */
  function cpu(m, now = Date.now()) {
    const t = now / 1000;
    const young = Math.max(0, 1 - (now - m.since) / 12e3) * 55;
    const waves = 9 * Math.sin(t * 0.23 + m.pulse) + 5 * Math.sin(t * 0.71 + m.pulse / 2) + 6 * Math.sin(t * 1.9 + m.pulse * 1.5);
    return Math.min(98, Math.max(1.5, m.load + young + waves * Math.min(1, m.load / 14)));
  }
  const memoryUsed = (m, now = Date.now()) => Math.round(m.config.memory.startup_mib * (m.used + 0.01 * Math.sin(now / 9e3 + m.pulse)) * Math.min(1, 0.4 + (now - m.since) / 20e3));
  const resizes = (c) => c.engine === 'qemu' && c.boot.kind !== 'bios' && (c.guest !== 'windows' || c.display.virtio);

  function status(w, m) {
    const c = m.config;
    const on = m.state === 'running';
    const up = age(m);
    const awake = up > 2500 && m.shows !== 'installer' && m.installed;
    const agent = awake && c.guest !== 'mac_os' && (on || m.state === 'paused');
    const forwards = c.nics.filter((n) => w.switches.find((s) => s.id === n.switch)?.kind === 'nat').flatMap((n) => n.forwards);
    return {
      state: m.state, preview: false, uptime_ms: up, awake: on && w.settings.keep_awake, cpu: on ? cpu(m) : null,
      clipboard: awake && c.clipboard && m.shows === 'desktop' ? 'shared' : null, drive_port: c.engine === 'qemu' || c.usb_port ? 'ready' : c.usb_drives ? 'next_start' : 'off', drives: m.drives,
      guest: agent ? { addresses: address(m) ? [address(m)] : [], hostname: hostName(m), system: m.system } : null, heartbeat: agent ? on : null,
      memory_assigned_mib: c.memory.startup_mib, memory_used_mib: on ? memoryUsed(m) : null, ports: forwards.map((f) => ({ mac_port: f.mac_port, protocol: f.protocol, problem: null })),
      progress: m.state === 'installing' ? Math.min(0.99, (Date.now() - m.at) / m.takes) : null,
      saving_ms: m.state === 'saving' ? Date.now() - m.at : null, saved_bytes: m.state === 'saving' ? Math.round(Math.min(1, (Date.now() - m.at) / m.takes) * memoryUsed(m) * MIB) : null,
    };
  }

  function replicationOf(m) {
    const r = m.replication;
    if (!r) return null;
    const every = r.interval_min * MINUTE;
    // Nobody waits for it here, so the changes went out on time.
    if (r.role === 'primary' && r.last_ms && !r.paused && live(m)) r.last_ms += Math.floor((Date.now() - r.last_ms) / every) * every;
    const health = r.role === 'replica' ? (r.failed_over ? 'failed_over' : 'good') : r.paused ? 'paused' : r.last_ms ? 'good' : 'waiting';
    return { ...r, health };
  }

  function summary(w, m) {
    const c = m.config;
    return {
      id: c.id, name: c.name, guest: c.guest, engine: c.engine, arch: c.arch, notes: c.notes, created_ms: c.created_ms, state: m.state, status: live(m) ? status(w, m) : null,
      processors: c.processor.count, memory_mib: c.memory.startup_mib, memory_max_mib: c.memory.dynamic ? c.memory.maximum_mib : c.memory.startup_mib, checkpoints: m.points.length,
      replication: replicationOf(m), resizes: resizes(c), problem: null, trouble: null, interrupted: false,
    };
  }

  // ---- What a machine does ----------------------------------------------------------

  const find = (w, id) => w.machines.find((m) => m.config.id === id) || fail('not_found', 'This machine is not here any more.');
  const stopped = (m, to) => { if (live(m)) fail('state', `Turn the machine off to ${to}.`); };
  const noDrives = (m, to) => { if (m.drives.length) fail('state', `The machine has the USB drive "${m.drives[0].name}". Eject it in the machine and disconnect it to ${to}.`); };

  /** Changes the state now, and goes on after a moment. */
  function step(m, state, ms, then) {
    clearTimeout(m.timer);
    Object.assign(m, { state, at: Date.now(), takes: ms });
    m.timer = setTimeout(then, ms);
  }
  const soon = (m, state, ms) => new Promise((done) => { step(m, state, ms, done); });
  function off(m, state = 'off') {
    clearTimeout(m.timer);
    Object.assign(m, { state, drives: [] });
    if (state === 'off') m.ran = 0;
    closeScreen(m);
  }
  function run(w, m, { fresh = false } = {}) {
    clearTimeout(m.timer);
    Object.assign(m, { state: 'running', since: Date.now() - (fresh ? 0 : m.ran) });
    m.config.usb_port = m.config.usb_drives;
    if (fresh) m.lines = greeting(m);
    if (guest?.m === m) guest.draw();
  }

  function start(w, m, force) {
    if (m.state === 'paused') return resume(w, m);
    if (live(m)) fail('state', 'The machine is already running.');
    if (m.replication?.role === 'replica' && !m.replication.failed_over) fail('state', 'This is a replica. Fail over to use it.');
    if (!force) {
      const used = w.machines.filter((x) => x !== m && live(x)).reduce((n, x) => n + x.config.memory.startup_mib, 0);
      const need = m.config.memory.startup_mib;
      const left = Math.max(0, w.memory - RESERVE - used);
      if (need > left) {
        const others = used ? ` and ${gb(used)} are taken by running machines` : '';
        fail('memory_short', `${m.config.name} can take ${gb(need)} of memory. This Mac has ${gb(w.memory)}, of which ${gb(RESERVE)} should stay with macOS${others}. That leaves ${gb(left)}.`);
      }
    }
    const saved = m.state === 'saved';
    if (!m.installed) {
      step(m, 'installing', 15e3, () => { m.installed = true; run(w, m, { fresh: true }); log(w, m, 'macOS is installed.'); });
      log(w, m, 'Installing macOS.');
      return null;
    }
    step(m, 'starting', saved ? 700 : 1400, () => { run(w, m, { fresh: !saved }); log(w, m, saved ? 'Restored from its saved state.' : 'Started.'); });
    return null;
  }
  async function resume(w, m) {
    await soon(m, 'resuming', 250);
    run(w, m);
    log(w, m, 'Resumed.');
  }

  const act = {
    start: (w, m, p) => start(w, m, p.force),
    resume,
    async pause(w, m) {
      if (m.state !== 'running') fail('state', 'The machine is not running.');
      m.ran = age(m);
      await soon(m, 'pausing', 250);
      m.state = 'paused';
      log(w, m, 'Paused.');
    },
    async save(w, m) {
      noDrives(m, 'save it');
      if (m.config.engine === 'qemu' && m.config.drives.some((d) => d.bus === 'nvme')) {
        fail('unsupported', 'QEMU cannot save the memory of a machine with an NVMe disk. Shut it down instead, or change the disk to virtio once the guest has the driver.');
      }
      const size = memoryUsed(m);
      m.ran = age(m);
      await soon(m, 'saving', 2200);
      off(m, 'saved');
      log(w, m, `Saved and turned off. Its memory took ${size} MB and 2.2 seconds.`);
    },
    shut_down(w, m) {
      if (m.state !== 'running') fail('state', 'The machine is not running.');
      log(w, m, 'Shutdown requested.');
      m.ran = age(m);
      step(m, 'stopping', 2000, () => { off(m); log(w, m, 'Shut down.'); });
    },
    turn_off(w, m) { off(m); log(w, m, 'Turned off.'); },
    reset(w, m) { run(w, m, { fresh: true }); log(w, m, 'Reset.'); },
    delete_saved_state(w, m) { if (m.state === 'saved') { off(m); log(w, m, 'Saved state deleted.'); } },
    connect: (w, m) => openScreen(w, m),
    screen_sharing: () => fail('unsupported', 'The demo cannot open other apps. In Boxolotl, this opens the machine in Screen Sharing.'),
  };

  // ---- Checkpoints --------------------------------------------------------------------

  const frozen = (m) => copyOf({ config: m.config, lines: m.lines, disks: m.disks, ran: age(m) });
  function addPoint(w, m, name, kind, { at = Date.now(), size = null, memory = false } = {}) {
    const k = { id: uuid(), name, kind, created_ms: at, automatic: false, parent: m.config.parent_checkpoint, has_state: memory, size: size ?? (memory ? memoryUsed(m) * MIB : 40 * MIB), kept: frozen(m) };
    m.points.push(k);
    m.config.parent_checkpoint = k.id;
    log(w, m, `Checkpoint "${name}" created.`, 'info', at);
    return k;
  }
  const point = (m, id) => m.points.find((k) => k.id === id) || fail('not_found', 'This checkpoint is not here any more.');

  // ---- Copies -----------------------------------------------------------------------------

  /** A copy of a machine on a Mac. With `same`, it stays the same machine. */
  function duplicate(from, to, { name = from.config.name, same = false, plug } = {}) {
    const config = copyOf(from.config);
    const disks = new Map();
    config.name = name;
    for (const d of config.drives) {
      const old = from.disks.get(d.id);
      if (!same) d.id = uuid();
      if (old) { d.path = `Disks/${name}.${old.format === 'raw' ? 'img' : old.format}`; disks.set(d.id, copyOf(old)); }
    }
    if (!same) {
      Object.assign(config, { id: uuid(), created_ms: Date.now(), parent_checkpoint: null });
      for (const n of config.nics) Object.assign(n, { id: uuid(), mac: mac(), forwards: [] });
    }
    for (const n of config.nics) {
      if (plug !== undefined) n.switch = plug;
      if (!to.switches.some((s) => s.id === n.switch)) n.switch = plug === null ? null : to.switches[0]?.id ?? null;
    }
    const m = machine(to, config, { shows: from.shows, system: from.system, load: from.load, used: from.used, user: from.user, installed: from.installed });
    m.disks = disks;
    if (same) m.points = copyOf(from.points);
    return m;
  }
  const drop = (w, m) => { off(m); w.machines.splice(w.machines.indexOf(m), 1); };
  const moment = (now = Date.now()) => ({ last_ms: now, tried_ms: now, sent_bytes: Math.round((40 + Math.random() * 260) * MIB), took_ms: 2100 + Math.round(Math.random() * 3000) });
  const notThere = (to) => { if (to !== studioAddress) fail('offline', `The demo cannot connect to real Macs. Use ${studioAddress}, which is made up too.`); return studio; };

  // ---- Disks -------------------------------------------------------------------------------

  function allDisks(w) {
    return w.machines.flatMap((m) => m.config.drives.filter((d) => d.kind === 'hard' && d.path).map((d) => ({ m, d, path: placeOf(m, d.path), disk: m.disks.get(d.id) || w.files.get(d.path) })));
  }
  function diskAt(w, path) {
    const own = allDisks(w).find((x) => x.path === path);
    const found = own?.disk || w.files.get(path);
    if (!found) fail('not_found', `There is no file at ${path} on this pretend Mac.`);
    return { disk: found, m: own?.m };
  }
  function inspect(w, path) {
    const { disk: d } = diskAt(w, path);
    return { path, ...d };
  }
  function notInUse(w, path) {
    const { m, disk: d } = diskAt(w, path);
    if (m && m.state !== 'off') fail('state', `${m.config.name} ${m.state === 'saved' ? 'has a saved state that needs' : 'is using'} this disk. Shut it down first.`);
    return d;
  }

  // ---- Everything the window can ask for ---------------------------------------------------------

  const calls = {
    'app.about': () => {
      const { version, test, built } = document.documentElement.dataset;
      return { version, test: Number(test) || null, built_ms: Date.parse(built) || null, commit: null, compiler: null, system: 'macOS 27.2, in this demo', arch: 'aarch64', author: 'not-ilyaas', source: 'github.com/not-ilyaas/Boxolotl' };
    },
    'app.update': () => ({ update: null, hidden: false }),
    'app.hide_update': () => null,
    'app.open_update': () => null,

    'hosts.list': () => hosts,
    'hosts.add': (w, p) => { notThere(p.address); hosts = [{ name: p.name, address: p.address }]; },
    'hosts.remove': (w, p) => { hosts = hosts.filter((x) => x.address !== p.address); },

    'host.info': (w) => {
      const running = w.machines.filter(live);
      const gib = w.memory / 1024;
      const half = Math.min(8, Math.max(2, Math.floor(w.processors / 2)));
      const share = (n, g) => ({ processors: n, memory_mib: g * 1024 });
      const large = share(half, Math.min(8, Math.max(4, Math.floor(gib / 2))));
      return {
        name: w.name, address: w.address, system: 'macOS 27.2', arch: 'aarch64', processors: w.processors, max_processors: w.processors, memory_total_mib: w.memory, max_memory_mib: w.memory, memory_reserve_mib: RESERVE,
        cpu: Math.min(96, 3 + running.filter((m) => m.state === 'running').reduce((n, m) => n + cpu(m) * m.config.processor.count, 0) / w.processors),
        memory_used_mib: Math.min(w.memory, 2900 + running.reduce((n, m) => n + m.config.memory.startup_mib, 0)),
        shares: { linux: share(half, Math.min(8, Math.max(2, Math.floor(gib / 4)))), desktop: large, mac_os: large, windows: large, other: share(Math.min(4, Math.max(1, Math.floor(w.processors / 4))), Math.min(4, Math.max(1, Math.floor(gib / 8)))) },
        apple: true, apple_reason: null, macos_guests: true, preview: false, nested: false, qemu: 'QEMU 11.2', tpm: true, arm_tpm: false, rosetta: 'installed', save_state: true, internal_switch: true, external_switch: true,
        interfaces: [{ id: 'en0', label: 'Wi-Fi', in_use: true }, { id: 'en5', label: 'USB Ethernet', in_use: false }],
      };
    },
    'host.settings': (w) => ({ settings: w.settings, start_at_login: w.atLogin, vm_folder: vmFolder(w), disk_folder: diskFolder(w), beta_updates: false }),
    'host.save_settings': (w, p) => { w.settings = p.settings; w.atLogin = p.start_at_login; },

    'jobs.list': (w) => w.jobs.map(jobView),
    'jobs.cancel': (w, p) => { const j = w.jobs.find((x) => x.id === p.id); if (j?.state === 'running') { clearTimeout(j.timer); Object.assign(j, { state: 'cancelled', finished_ms: Date.now() }); } },
    'events.list': (w) => w.events,

    'vms.list': (w) => w.machines.map((m) => summary(w, m)).sort((a, b) => a.name.localeCompare(b.name, 'en', { sensitivity: 'base' })),
    'vm.get': (w, p) => { const m = find(w, p.id); return { config: m.config, folder: m.folder, checkpoints: m.points.map(({ kept, ...k }) => k), summary: summary(w, m) }; },
    'vm.action': (w, p) => {
      const m = find(w, p.id);
      const go = act[p.action] || fail('invalid', 'The demo does not know this action.');
      try { return go(w, m, p); } catch (e) { if (e.code !== 'memory_short' && e.message) log(w, m, e.message, 'error'); throw e; }
    },
    'vm.picture': (w, p) => {
      const m = find(w, p.id);
      if (!['running', 'paused'].includes(m.state)) fail('state', 'The machine is not running.');
      return { mime: 'image/svg+xml', data: btoa(String.fromCharCode(...new TextEncoder().encode(picture(m)))) };
    },
    'vm.screen_text': (w, p) => { const m = find(w, p.id); if (m.shows === 'desktop') fail('unsupported', 'This only works with machines that show text. Use the shared clipboard instead.'); return { text: [...m.lines, m.shows === 'text' ? prompt(m) : ''].join('\n') }; },
    'vm.type_text': (w, p) => {
      const m = find(w, p.id);
      if (m.shows === 'text') {
        const all = p.text.split('\n');
        m.typed = (m.typed || '') + all[0];
        for (const line of all.slice(1)) { enter(w, m, m.typed); m.typed = line; }
        guest?.draw();
      }
      log(w, m, `Typed ${p.text.length} pasted character${p.text.length === 1 ? '' : 's'} into the machine.`);
    },
    'vm.copy_file': (w, p) => { const m = find(w, p.id); if (!m.config.integration.guest_files) fail('unsupported', 'Copying files is off. Turn it on in the settings of the machine, under Guest agent.'); log(w, m, `Copied ${fileName(p.from)} to ${p.to}.`); },

    'vm.ready_made': () => ({ user: 'anna', keys: [{ name: 'anna@studio.local', key: 'ssh-ed25519 AAAA-this-key-is-made-up anna@studio.local' }], least_gib: 10, least_desktop_gib: 25 }),
    'vm.create': (w, p) => {
      const name = p.name.trim();
      const ready = p.disk.ready;
      if (ready && !/^[a-z][a-z0-9_-]{0,31}$/.test(ready.user)) fail('invalid', 'A user name in Linux has up to 32 small letters, digits, - and _, and starts with a letter.');
      const arch = p.arch || 'arm64';
      const engine = p.engine || (p.guest === 'windows' || p.bios || arch !== 'arm64' ? 'qemu' : 'apple');
      const add = (made) => {
        const config = configOf({ name, guest: p.guest, engine, arch, bios: p.bios, cpus: p.processors, mib: p.memory.startup_mib, plug: p.switch, skip: p.skip_windows_check, desktop: ready?.desktop });
        const size = p.disk === 'none' ? null : disk(ready?.size_gib || p.disk.new?.size_gib || 64, ready ? 1.8 : p.disk.import ? 9.4 : 0);
        const word = ready && (ready.system === 'fedora' ? 'Fedora 43' : 'Ubuntu 26.04');
        const m = machine(w, config, {
          size, user: ready?.user || 'anna', shows: ready ? (ready.desktop ? 'desktop' : 'text') : p.guest === 'mac_os' ? 'desktop' : 'installer', installed: p.guest !== 'mac_os',
          system: word || { linux: 'Linux', windows: 'Windows 11', mac_os: 'macOS', other: 'Another system' }[p.guest], load: ready?.desktop || p.guest !== 'linux' ? 12 : 5, used: 0.3,
        });
        if (p.media) config.drives.push(drive('dvd', p.media));
        if (p.drivers) config.drives.push(drive('dvd', p.drivers));
        if (ready) config.drives.push(drive('dvd', 'Disks/First start.iso'));
        log(w, m, made);
        if (p.skip_windows_check) log(w, m, 'Windows Setup will not check this machine\'s hardware, as you chose.');
        return { id: config.id };
      };
      if (ready) return work(w, `Getting ${ready.system === 'fedora' ? 'Fedora' : 'Ubuntu'} for ${name}`, 4200, () => add(`Created from ${ready.system === 'fedora' ? 'Fedora' : 'Ubuntu'}. Sign in as ${ready.user}.${ready.desktop ? ' The first start installs the desktop.' : ''}`));
      if (p.disk.import) return work(w, `Copying ${fileName(p.disk.import.path)}`, 2600, () => add('Created.'));
      return add('Created.');
    },
    'vm.update': (w, p) => {
      const m = find(w, p.id);
      if (!p.name.trim()) fail('invalid', 'The machine needs a name.');
      if (m.state === 'saved' && JSON.stringify([p.processor.count, p.memory.startup_mib, p.drives, p.nics.length]) !== JSON.stringify([m.config.processor.count, m.config.memory.startup_mib, m.config.drives, m.config.nics.length])) {
        fail('state', 'The saved state only fits the current hardware. Start the machine, or delete its saved state.');
      }
      const ports = p.nics.flatMap((n) => n.forwards).map((f) => f.mac_port);
      const twice = ports.find((x, i) => ports.indexOf(x) !== i);
      if (twice) fail('invalid', `Port ${twice} of this Mac is used twice.`);
      if (p.nics.flatMap((n) => n.forwards).some((f) => !f.mac_port || !f.port)) fail('invalid', 'A port is a number from 1 to 65535.');
      const port = m.config.usb_port;
      m.config = { ...p, name: p.name.trim(), parent_checkpoint: m.config.parent_checkpoint, usb_port: port };
      m.folder = m.folder.replace(/[^/]+$/, `${m.config.name}.boxvm`);
      log(w, m, 'Settings changed.');
      return { warning: null };
    },
    'vm.delete': (w, p) => { const m = find(w, p.id); stopped(m, 'delete it'); log(w, m, 'Deleted.'); drop(w, m); },
    'vm.clone': (w, p) => { const m = find(w, p.id); stopped(m, 'clone it'); return work(w, `Cloning ${p.name}`, 900, () => { const c = duplicate(m, w, { name: p.name.trim() }); log(w, c, 'Created as a copy.'); return { id: c.config.id }; }); },
    'vm.export': (w, p) => { const m = find(w, p.id); return work(w, `Exporting ${m.config.name}`, 2600, () => log(w, m, `Exported to ${p.to}/${m.config.name}.boxvm.`)); },
    'vm.move': (w, p) => { const m = find(w, p.id); return work(w, `Moving ${m.config.name}`, 2200, () => { m.folder = `${p.to}/${m.config.name}.boxvm`; log(w, m, `Moved to ${m.folder}.`); }); },
    'vm.inspect_import': (w, p) => {
      const hyperv = /Hyper-V/.test(p.path);
      if (!hyperv && !/\.boxvm$/.test(p.path)) fail('not_found', `${p.path} holds no virtual machine.`);
      const config = configOf(hyperv ? { name: 'File server', guest: p.guest || 'windows', engine: 'qemu', arch: p.arch || 'x86_64', cpus: 2, mib: 4096 } : { name: fileName(p.path).replace('.boxvm', ''), guest: 'linux', engine: 'apple', cpus: 2, mib: 2048 });
      if (!hyperv) return { path: p.path, config, already_here: false, issues: [] };
      const issues = (p.arch || 'x86_64') === 'x86_64' ? ['It was made for Intel and AMD processors. On this Mac they are emulated, which is much slower.'] : ['ARM was chosen. A system that was made for Intel and AMD processors does not start then.'];
      return { hyperv: true, path: p.path, config, disks: [`${p.path}/Virtual Hard Disks/File server.vhdx`], issues };
    },
    'vm.import': (w, p) => {
      const x = calls['vm.inspect_import'](w, p);
      const base = x.config.name;
      const taken = () => w.machines.some((m) => m.config.name.toLowerCase() === x.config.name.toLowerCase());
      if (x.hyperv || p.copy !== false) for (let i = 2; taken(); i += 1) x.config.name = `${base} ${i}`;
      return work(w, `Importing ${x.config.name}`, 3000, () => {
        const m = machine(w, x.config, { size: disk(40, 11.2), shows: x.hyperv ? 'installer' : 'text', system: x.hyperv ? 'Windows' : 'Debian GNU/Linux 13', load: 6 });
        if (!x.hyperv && p.copy === false) m.folder = p.path;
        log(w, m, x.hyperv ? 'Imported from Hyper-V.' : 'Imported.');
        return { id: x.config.id };
      });
    },
    'vm.send': (w, p) => {
      const m = find(w, p.id);
      const to = w === here ? notThere(p.address) : here;
      noDrives(m, 'move it');
      return work(w, `Moving ${m.config.name} to ${p.address}`, 4200, () => {
        const was = m.state;
        const moved = duplicate(m, to, { same: true });
        Object.assign(moved, { lines: m.lines, ran: age(m), state: was === 'saved' ? 'off' : was });
        if (live(m)) run(to, moved, { fresh: m.config.engine !== 'qemu' });
        drop(w, m);
        log(w, m, `Moved to ${p.address}.`);
        log(to, moved, `Arrived from ${w.name}.`);
        return { notes: [] };
      });
    },

    'vm.connect_drive': (w, p) => {
      const m = find(w, p.id);
      if (m.state !== 'running') fail('state', 'Start the machine first. It takes USB drives while it runs.');
      if (w.machines.some((x) => x.drives.some((d) => d.id === p.drive.id))) fail('state', 'Another machine has this drive.');
      m.drives.push({ ...p.drive, read_only: p.read_only });
      log(w, m, `Got the USB drive "${p.drive.name}"${p.read_only ? ', only to read' : ''}.`);
    },
    'vm.disconnect_drive': (w, p) => {
      const m = find(w, p.id);
      const d = m.drives.find((x) => x.id === p.drive);
      m.drives = m.drives.filter((x) => x !== d);
      if (d) log(w, m, `Gave the USB drive "${d.name}" back.`);
    },
    'usb.list': (w) => w.usb.map((d) => { const m = w.machines.find((x) => x.drives.some((y) => y.id === d.id)); return { ...d, machine: m ? { id: m.config.id, name: m.config.name } : null }; }),

    'checkpoint.create': async (w, p) => {
      const m = find(w, p.id);
      if (!m.config.checkpoints.enabled) fail('state', 'Checkpoints are turned off in the settings of this machine.');
      const on = m.state === 'running' || m.state === 'paused';
      const memory = m.state === 'saved' || (on && p.kind === 'standard');
      if (on && memory) {
        noDrives(m, 'keep its memory');
        if (m.config.drives.some((d) => d.bus === 'nvme')) fail('unsupported', 'QEMU cannot save the memory of a machine with an NVMe disk. Take a checkpoint of its disks instead.');
        const was = m.state;
        m.ran = age(m);
        await soon(m, 'pausing', 1300);
        m.state = was;
        m.since = Date.now() - m.ran;
      }
      return { checkpoint: addPoint(w, m, p.name, p.kind || 'production', { memory }).id };
    },
    'checkpoint.rename': (w, p) => { point(find(w, p.id), p.checkpoint).name = p.name; },
    'checkpoint.apply': (w, p) => {
      const m = find(w, p.id);
      stopped(m, 'go back');
      const k = point(m, p.checkpoint);
      if (p.checkpoint_first) addPoint(w, m, `Before "${k.name}"`, 'production');
      const old = copyOf(k.kept);
      m.config = { ...old.config, id: m.config.id, name: m.config.name, parent_checkpoint: k.id };
      Object.assign(m, { disks: old.disks, lines: old.lines, ran: k.has_state ? old.ran : 0, state: k.has_state ? 'saved' : 'off' });
      log(w, m, `Went back to "${k.name}".`);
    },
    'checkpoint.delete': (w, p) => {
      const m = find(w, p.id);
      const k = point(m, p.checkpoint);
      const gone = new Set([k.id]);
      if (p.tree) for (let n = 0; n !== gone.size;) { n = gone.size; for (const x of m.points) if (gone.has(x.parent)) gone.add(x.id); }
      for (const x of m.points) if (x.parent === k.id) x.parent = k.parent;
      if (gone.has(m.config.parent_checkpoint)) m.config.parent_checkpoint = k.parent;
      m.points = m.points.filter((x) => !gone.has(x.id));
      log(w, m, `${gone.size} checkpoint(s) deleted.`);
    },
    'checkpoint.export': (w, p) => { const m = find(w, p.id); const k = point(m, p.checkpoint); return work(w, `Exporting ${k.name}`, 2400, () => log(w, m, `Exported "${k.name}" to ${p.to}.`)); },

    'switches.list': (w) => w.switches,
    'switch.save': (w, p) => {
      const name = p.name.trim();
      if (w.switches.some((s) => s.id !== p.id && s.name.toLowerCase() === name.toLowerCase())) fail('exists', `There already is a switch called "${name}".`);
      const s = { ...p, name, interface: p.kind === 'external' ? p.interface : null };
      const i = w.switches.findIndex((x) => x.id === p.id);
      if (i < 0) w.switches.push({ ...s, id: uuid() });
      else w.switches[i] = s;
    },
    'switch.delete': (w, p) => {
      w.switches = w.switches.filter((s) => s.id !== p.id);
      for (const m of w.machines) for (const n of m.config.nics) if (n.switch === p.id) n.switch = null;
    },

    'templates.list': (w) => w.templates.map(({ from, ...t }) => t),
    'template.save': (w, p) => {
      const m = find(w, p.id);
      const name = p.name.trim();
      stopped(m, 'save it as a template');
      if (!p.replace && w.templates.some((t) => t.name.toLowerCase() === name.toLowerCase())) fail('exists', `There is already a template called "${name}".`);
      return work(w, `Making the template ${name}`, 1200, () => {
        w.templates = w.templates.filter((t) => t.name.toLowerCase() !== name.toLowerCase());
        const t = templateOf(m, name);
        w.templates.push(t);
        log(w, m, `Kept as the template "${name}".`);
        return { template: t.id };
      });
    },
    'template.rename': (w, p) => {
      if (w.templates.some((t) => t.id !== p.id && t.name.toLowerCase() === p.name.trim().toLowerCase())) fail('exists', `There is already a template called "${p.name.trim()}".`);
      w.templates.find((t) => t.id === p.id).name = p.name.trim();
    },
    'template.delete': (w, p) => { w.templates = w.templates.filter((t) => t.id !== p.id); },
    'template.use': (w, p) => {
      const t = w.templates.find((x) => x.id === p.template) || fail('not_found', 'This template is not here any more.');
      return work(w, `Making ${p.name.trim()}`, 900, () => {
        const m = duplicate(t.from, w, { name: p.name.trim(), plug: p.switch });
        m.config.processor.count = p.processors;
        Object.assign(m.config.memory, { startup_mib: p.memory_mib, maximum_mib: p.memory_mib, minimum_mib: Math.min(1024, p.memory_mib) });
        log(w, m, `Created from the template "${t.name}".`);
        return { id: m.config.id };
      });
    },

    'disks.list': (w) => allDisks(w).map((x) => ({ machine: x.m.config.name, path: x.path })).sort((a, b) => a.machine.localeCompare(b.machine)),
    'disk.inspect': (w, p) => inspect(w, p.path),
    'disk.create': (w, p) => {
      if (w.files.has(p.path)) fail('exists', `${p.path} already exists. Choose another name.`);
      const parent = p.parent && diskAt(w, p.parent).disk;
      const size = parent ? parent.virtual_size : p.size_gib * GIB;
      return work(w, `Creating ${fileName(p.path)}`, 900, () => { w.files.set(p.path, disk(0, 0, { format: p.format, layout: p.layout, virtual_size: size, allocated: p.layout === 'fixed' ? size : 4 * MIB, parent: p.parent || null })); });
    },
    'disk.convert': (w, p) => {
      if (w.files.has(p.to)) fail('exists', `${p.to} already exists. Choose another name.`);
      const d = diskAt(w, p.from).disk;
      return work(w, `Converting ${fileName(p.from)}`, 2600, () => { w.files.set(p.to, { ...d, format: p.format, layout: 'dynamic', parent: null }); });
    },
    'disk.resize': (w, p) => {
      const d = notInUse(w, p.path);
      if (p.size_gib * GIB < d.allocated) fail('in_use', `This disk cannot be smaller than ${Math.ceil(d.allocated / GIB)} GB, because there is data up to there.`);
      return work(w, `Resizing ${fileName(p.path)}`, 900, () => { d.virtual_size = p.size_gib * GIB; });
    },
    'disk.compact': (w, p) => { const d = notInUse(w, p.path); return work(w, `Compacting ${fileName(p.path)}`, 1800, () => { const freed = Math.round(d.allocated * 0.12); d.allocated -= freed; return { freed }; }); },
    'disk.merge': (w, p) => {
      const d = notInUse(w, p.path);
      const parent = diskAt(w, d.parent).disk;
      return work(w, `Merging ${fileName(p.path)}`, 2200, () => { parent.allocated += d.allocated; w.files.delete(p.path); return { parent: d.parent }; });
    },
    'disk.reconnect': (w, p) => {
      const d = diskAt(w, p.path).disk;
      if (!p.any && p.parent !== d.parent) fail('parent_mismatch', `${p.parent} is not the disk that this one was made from, or it was changed since. They do not fit together.`);
      d.parent = p.parent;
      return inspect(w, p.path);
    },

    'replica.enable': (w, p) => {
      const m = find(w, p.id);
      const to = w === here ? notThere(p.address) : here;
      const points = { interval_min: p.interval_min, points: p.points };
      if (m.replication) { Object.assign(m.replication, points); return null; }
      m.replication = { role: 'primary', partner: p.address, ...points, paused: false, generation: null, last_ms: null, tried_ms: null, sent_bytes: 0, took_ms: 0, error: null, failed_over: null, recovery_points: [] };
      return work(w, `Replicating ${m.config.name}`, 3600, () => { replicate(w, m, to); log(w, m, `The first copy is on ${p.address}.`); });
    },
    'replica.sync': (w, p) => { const m = find(w, p.id); return work(w, `Replicating ${m.config.name}`, 1500, () => replicate(w, m, other(w))); },
    'replica.pause': (w, p) => { find(w, p.id).replication.paused = p.paused; },
    'replica.disable': (w, p) => {
      const m = find(w, p.id);
      const twin = other(w).machines.find((x) => x.config.id === p.id);
      m.replication = null;
      // Two machines with one identity only make sense as a pair.
      if (twin) twin.replication = null;
      log(w, m, 'Replication ended.');
    },
    'replica.failover': (w, p) => {
      const m = find(w, p.id);
      if (p.test) return work(w, `Testing the replica of ${m.config.name}`, 1200, () => { const t = duplicate(m, w, { name: `${m.config.name} (test)`, plug: null }); log(w, t, 'Created as a test of the replica.'); return { id: t.config.id }; });
      m.replication.failed_over = p.point;
      log(w, m, `Failed over from ${m.replication.partner}.`, 'warning');
      return null;
    },
    'replica.cancel_failover': (w, p) => { const m = find(w, p.id); stopped(m, 'cancel the failover'); m.replication.failed_over = null; log(w, m, 'The failover was cancelled. Replication can go on.'); },
    'replica.complete': (w, p) => { const m = find(w, p.id); m.replication = null; log(w, m, 'The failover is complete. This is a machine of its own now.'); },
    'replica.accept': (w, p) => { find(w, p.id).replication.role = 'replica'; },
    'replica.hand_over': (w, p) => {
      const m = find(w, p.id);
      const to = other(w);
      return work(w, `Handing ${m.config.name} over`, 2600, () => {
        replicate(w, m, to);
        const twin = to.machines.find((x) => x.config.id === p.id);
        const back = { ...m.replication, role: 'primary', partner: w === here ? 'anna@annas-mac.local' : studioAddress };
        m.replication = { ...twin.replication, partner: to.name };
        twin.replication = back;
        if (p.start) start(to, twin, true);
        log(w, m, `Handed over to ${to.name}. This is the replica now.`);
        log(to, twin, `Took over from ${w.name}.`);
      });
    },
  };

  /** Brings the copy on the other Mac up to date. */
  function replicate(w, m, to) {
    Object.assign(m.replication, moment());
    let twin = to.machines.find((x) => x.config.id === m.config.id);
    const older = [m.replication.last_ms - HOUR, m.replication.last_ms - 2 * HOUR].slice(0, m.replication.points);
    if (!twin) {
      twin = duplicate(m, to, { same: true });
      twin.replication = { ...m.replication, role: 'replica', partner: w.name, recovery_points: twin.points.length ? older : [] };
    }
    twin.replication.last_ms = m.replication.last_ms;
  }

  function templateOf(m, name, at = Date.now()) {
    const c = m.config;
    return { id: uuid(), name, guest: c.guest, notes: c.notes, created_ms: at, problem: null, processors: c.processor.count, memory_mib: c.memory.startup_mib, switch: c.nics[0]?.switch ?? null, size: [...m.disks.values()].reduce((n, d) => n + d.allocated, 0), from: copyOf({ ...m, timer: 0 }) };
  }

  // ---- The screen of a machine ----------------------------------------------------------------

  const release = (m) => (/Ubuntu|Debian|Fedora/.test(m.system || '') ? m.system : 'Linux');
  const prompt = (m) => `${m.user}@${hostName(m)}:~$ `;
  function greeting(m) {
    if (m.shows === 'text') return [`${release(m)} ${hostName(m)} tty1`, '', `${hostName(m)} login: ${m.user}`, 'Password:', ''];
    if (m.shows !== 'installer') return [];
    const disc = m.config.drives.find((d) => d.kind === 'dvd' && d.path);
    return [disc ? `Starting from ${fileName(disc.path)}` : 'There is no installer in this machine.', '', disc ? 'The installer would show here. The demo has no real machines.' : 'Choose one in its settings, under Disks.'];
  }

  const two = (n) => String(n).padStart(2, '0');
  const pages = { 'notes.txt': ['Update the web server on Friday.', 'Take a checkpoint first.'], 'backup.sh': ['#!/bin/sh', 'tar -czf /mnt/backup/www.tar.gz ~/www'] };
  const shell = {
    help: () => ['This pretend machine knows:', `  ${Object.keys(shell).sort().join('  ')}`],
    ls: (w, m, a) => [/www/.test(a[0]) ? 'index.html' : 'backup.sh  notes.txt  www'],
    cat: (w, m, a) => (Object.hasOwn(pages, a[0]) ? pages[a[0]] : [`cat: ${a[0] || 'which file?'}: No such file or directory`]),
    pwd: (w, m) => [`/home/${m.user}`],
    whoami: (w, m) => [m.user],
    hostname: (w, m) => [hostName(m)],
    date: () => [new Date().toString().replace(/ \(.*/, '')],
    echo: (w, m, a) => [a.join(' ')],
    uname: (w, m, a) => [a[0] === '-a' ? `Linux ${hostName(m)} 6.18.2 SMP ${m.config.arch === 'arm64' ? 'aarch64' : 'x86_64'} GNU/Linux` : 'Linux'],
    uptime: (w, m) => { const s = Math.floor(age(m) / 1000); return [`up ${s >= 3600 ? `${Math.floor(s / 3600)} hours, ` : ''}${Math.floor(s / 60) % 60} minutes`]; },
    free: (w, m) => { const all = m.config.memory.startup_mib; const used = memoryUsed(m); return ['        total    used    free', `Mem:  ${String(all).padStart(7)} ${String(used).padStart(7)} ${String(all - used).padStart(7)}`]; },
    df: (w, m) => { const d = [...m.disks.values()][0]; return d ? ['Filesystem      Size  Used  Use%', `/dev/vda1      ${String(Math.round(d.virtual_size / GIB)).padStart(4)}G ${String(Math.ceil(d.allocated / GIB)).padStart(4)}G  ${String(Math.round((d.allocated / d.virtual_size) * 100)).padStart(3)}%`] : ['df: no disk']; },
    lsblk: (w, m) => ['NAME   SIZE TYPE', ...[...m.disks.values()].map((d, i) => `vd${'abcdefgh'[i]}  ${String(Math.round(d.virtual_size / GIB)).padStart(4)}G disk`), ...m.drives.map((d, i) => `sd${'abcdefgh'[i]}  ${String(Math.round(d.size / GIB)).padStart(4)}G disk  ${d.volumes[0] || ''}`)],
    ip: (w, m) => [address(m) ? `enp0s1  UP  ${address(m)}/24` : 'enp0s1  DOWN'],
    ping: (w, m, a) => [address(m) ? `64 bytes from ${a[0] || '1.1.1.1'}: time=${(8 + Math.random() * 9).toFixed(1)} ms` : 'ping: Network is unreachable'],
    curl: (w, m, a) => (hostName(m) === 'web' && /localhost|127\.0\.0\.1/.test(a.join()) ? ['<h1>It works</h1>'] : ['curl: this pretend machine only reaches localhost']),
    systemctl: (w, m, a) => [hostName(m) === 'web' && a.includes('nginx') ? 'active' : 'inactive'],
    clear: (w, m) => { m.lines = []; return null; },
    poweroff: () => ['Only root can do that. Try: sudo poweroff'],
    reboot: () => ['Only root can do that. Try: sudo reboot'],
    sudo: (w, m, a) => {
      if (a[0] === 'poweroff' || a[0] === 'shutdown') { act.shut_down(w, m); return ['The system will power off now!']; }
      if (a[0] === 'reboot') { act.reset(w, m); return null; }
      return Object.hasOwn(shell, a[0] || '') ? shell[a[0]](w, m, a.slice(1)) : [`sudo: ${a[0] || 'what'}: command not found`];
    },
  };
  function enter(w, m, line) {
    m.lines.push(prompt(m) + line);
    const [name, ...rest] = line.trim().split(/\s+/);
    const said = !name ? [] : Object.hasOwn(shell, name) ? shell[name](w, m, rest) : [`${name}: command not found. Try: help`];
    if (said) m.lines.push(...said);
    m.lines = m.lines.slice(-300);
  }

  const xml = (s) => s.replace(/[&<>]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' }[c]));
  const title = (m) => ({ windows: 'Windows 11', mac_os: 'macOS' }[m.config.guest] || release(m));
  /** Small, for the overview. A desktop is only hinted at: those of others are not ours to draw. */
  function picture(m) {
    if (m.shows === 'desktop') {
      return `<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 640 400'><rect width='640' height='400' fill='#3a3f47'/><rect x='150' y='92' width='340' height='196' rx='12' fill='#f4f4f4'/><path d='M150 124V104a12 12 0 0 1 12-12H478a12 12 0 0 1 12 12V124Z' fill='#d9d9d9'/><g fill='#1a1a1a' font-family='-apple-system,Segoe UI,system-ui,sans-serif' text-anchor='middle'><text x='320' y='205' font-size='30' font-weight='600'>${xml(title(m))}</text><text x='320' y='238' font-size='17' fill='#5e5e5e'>Its desktop would be here</text></g></svg>`;
    }
    const all = [...m.lines, ...(m.shows === 'text' ? [`${prompt(m)}${m.typed || ''}\u2588`] : [])].slice(-16);
    return `<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 640 400'><rect width='640' height='400' fill='#0c0c0c'/><g fill='#d0d0d0' font-family='Consolas,Menlo,monospace' font-size='17' xml:space='preserve'>${all.map((t, i) => `<text x='18' y='${34 + i * 22}'>${xml(t)}</text>`).join('')}</g></svg>`;
  }

  /** The machine's own window, which the app opens beside its main one. */
  let guest = null;
  const make = (tag, props = {}, ...kids) => { const e = Object.assign(document.createElement(tag), props); e.append(...kids); return e; };
  function openScreen(w, m) {
    if (!live(m)) fail('state', 'Start the machine first.');
    guest?.close();
    const box = make('dialog', { className: 'guest' });
    const shut = make('button', { type: 'button', className: 'quit', title: 'Close', onclick: () => box.close() });
    shut.setAttribute('aria-label', 'Close the window');
    const bar = make('header', {}, shut, make('b', { textContent: m.config.name }));
    const note = make('footer', { textContent: 'Close this window and the machine keeps running, like in the app.' });
    const g = { m, box, close: () => box.close(), draw() {} };
    if (m.shows === 'desktop') {
      box.append(bar, make('div', { className: 'desk' }, make('div', {}, make('h2', { textContent: title(m) }),
        make('p', { textContent: 'In the app, you see and use its desktop here: with sound, a shared clipboard, and a screen that follows the window.' }),
        make('p', { textContent: 'This demo runs in your browser, so there is no real system behind it.' }))), note);
    } else {
      const text = make('pre', { tabIndex: 0 });
      const line = make('input', { autocomplete: 'off', spellcheck: false, value: m.typed || '', oninput: () => { m.typed = line.value; } });
      line.setAttribute('autocapitalize', 'off');
      line.setAttribute('aria-label', 'Command');
      const label = make('span');
      const form = make('form', { onsubmit: (e) => { e.preventDefault(); enter(w, m, line.value); m.typed = ''; g.draw(); } }, label, line);
      const term = make('div', { className: 'term', onclick: () => { if (!getSelection().toString()) line.focus(); } }, text, ...(m.shows === 'text' ? [form] : []));
      if (m.shows === 'text' && !m.hinted) { m.hinted = true; m.lines.push('This machine is made up, but you can type. Try: help'); }
      g.draw = () => { text.textContent = m.lines.join('\n'); label.textContent = prompt(m); if (line.value !== (m.typed || '')) line.value = m.typed || ''; term.scrollTop = term.scrollHeight; };
      box.append(bar, term, note);
      setTimeout(() => line.focus());
    }
    box.onclose = () => { box.remove(); if (guest === g) guest = null; };
    box.onclick = (e) => { if (e.target === box) box.close(); };
    document.body.append(box);
    box.showModal();
    guest = g;
    g.draw();
    return null;
  }
  function closeScreen(m) { if (guest?.m === m) guest.close(); }

  // ---- The doorway that Tauri has in the app ----------------------------------------------------

  const parts = Promise.all(['./js/ui.js', './js/vdom.js'].map((x) => import(new URL(x, document.baseURI))));
  const home = here.home;
  const found = {
    iso: [`${home}/Downloads/debian-13-arm64-netinst.iso`, `${home}/Downloads/Win11_ARM64.iso`, `${home}/Downloads/virtio-win.iso`],
    ipsw: [`${home}/Downloads/macOS_27.2_Restore.ipsw`],
  };
  function files({ directory, title: what, filters }) {
    if (directory) return /import/i.test(what) ? [`${home}/Downloads/File server, exported from Hyper-V`, '/Volumes/Backup/Old Debian.boxvm'] : [`${home}/Documents`, '/Volumes/Backup', `${home}/Projects`];
    const wanted = filters?.[0]?.extensions;
    if (!wanted) return [`${home}/Documents/Report.pdf`, `${home}/Documents/notes.txt`];
    // An installer is no disk, although some end in .img too.
    const disks = wanted.join() === 'iso,img' ? [] : [...here.files.keys(), ...allDisks(here).map((x) => x.path)].filter((p) => wanted.includes(extension(p)));
    return [...Object.entries(found).flatMap(([e, all]) => (wanted.includes(e) ? all : [])), ...disks];
  }
  async function open(o) {
    const [u, { h }] = await parts;
    const all = files(o);
    return (await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(); } },
      h('h2', null, o.title),
      h('p', null, all.length ? 'The demo does not look at your own files. Choose one of these, which are made up:' : 'There is no such file on this pretend Mac.'),
      h('div', { class: 'choices' }, all.map((p) => h('button', { type: 'button', key: p, title: p, onclick: () => close(p) }, h('b', null, fileName(p)), h('span', null, p.slice(0, p.lastIndexOf('/')))))),
      h('footer', null, u.button('Cancel', () => close()))), 'small pick')) ?? null;
  }
  async function save({ title: what, defaultPath }) {
    const [u] = await parts;
    return (await u.ask(what, defaultPath, { label: 'File', yes: 'Save', text: 'The demo writes nothing to your computer.' })) ?? null;
  }
  window.__TAURI__ = {
    core: {
      async invoke(door, { host, method, params }) {
        const w = macs.get(host ?? null) || fail('offline', 'This Mac does not answer.');
        const f = Object.hasOwn(calls, method) ? calls[method] : fail('unsupported', 'The demo cannot do that. The app can.');
        return copyOf((await f(w, copyOf(params) || {})) ?? null);
      },
    },
    window: { getCurrentWindow: () => ({ setTheme() {} }) },
    dialog: { open, save },
  };

  // ---- What is there at first ----------------------------------------------------------------------

  const day = (n, h, min) => { const d = new Date(born - n * DAY); d.setHours(h, min, 0, 0); return d.getTime(); };
  const goes = (m, ago) => { Object.assign(m, { state: 'running', since: born - ago, lines: greeting(m) }); };

  here.switches.push({ id: uuid(), kind: 'external', name: 'Home network', notes: 'For machines that others should reach.', interface: 'en0' }, { id: uuid(), kind: 'private', name: 'Lab', notes: 'For trying things out.', interface: null });
  here.usb.push({ id: 'disk4', name: 'USB stick', size: 64e9, sector: 512, volumes: ['PHOTOS'], locked: false }, { id: 'disk5', name: 'Portable drive', size: 1e12, volumes: ['Backup'], locked: false });
  here.files.set(`${home}/Virtual Disks/Old server.vhdx`, disk(127, 38.6, { format: 'vhdx', block_size: 32 * MIB }));
  here.files.set(`${home}/Virtual Disks/Old server, changes.vhdx`, disk(127, 2.3, { format: 'vhdx', layout: 'differencing', parent: `${home}/Virtual Disks/Old server.vhdx`, block_size: 2 * MIB }));

  const fedora = machine(here, configOf({ name: 'Fedora desktop', guest: 'linux', engine: 'apple', mib: 6144, desktop: true, created: day(6, 15, 12) }), { shows: 'desktop', system: 'Fedora Linux 43 (Workstation Edition)', load: 9, used: 0.52, size: disk(64, 14.8) });
  goes(fedora, 2 * HOUR + 14 * MINUTE);
  log(here, fedora, 'Started.', 'info', fedora.since);

  machine(here, configOf({ name: 'macOS', guest: 'mac_os', engine: 'apple', mib: 8192, created: day(4, 11, 40), notes: 'For trying new versions before they go on this Mac.' }), { shows: 'desktop', system: 'macOS', load: 12, used: 0.55, size: disk(80, 31.2) });

  const web = machine(here, configOf({ name: 'Web server', guest: 'linux', engine: 'apple', mib: 4096, created: day(20, 10, 5), notes: 'The website for the club. Updates on Fridays, after a checkpoint.' }), { system: 'Debian GNU/Linux 13', load: 30, used: 0.38, size: disk(40, 6.1) });
  web.config.nics[0].forwards.push({ protocol: 'tcp', mac_port: 8080, port: 80, local_only: false });
  addPoint(here, web, 'Fresh installation', 'production', { at: day(20, 10, 20), size: 1.9 * GIB });
  addPoint(here, web, 'Web server works', 'production', { at: day(13, 17, 5), size: 0.4 * GIB });
  addPoint(here, web, 'Before the update', 'standard', { at: day(2, 20, 41), size: 2.6 * GIB, memory: true });
  goes(web, 2 * HOUR + 57 * MINUTE);
  log(here, web, 'Started.', 'info', web.since);
  enter(here, web, 'systemctl is-active nginx');
  enter(here, web, 'uptime');
  web.replication = { role: 'primary', partner: studioAddress, interval_min: 15, points: 4, paused: false, generation: null, error: null, failed_over: null, recovery_points: [], ...moment() };
  replicate(here, web, studio);
  Object.assign(web.replication, moment(born - 6 * MINUTE));

  const windows = machine(here, configOf({ name: 'Windows 11', guest: 'windows', engine: 'qemu', mib: 8192, skip: true, created: day(9, 9, 30) }), { shows: 'desktop', system: 'Windows 11 Pro', load: 24, used: 0.61, size: disk(64, 29.4) });
  windows.config.display.virtio = true;
  goes(windows, 3 * HOUR + 19 * MINUTE);
  log(here, windows, 'Started.', 'info', windows.since);

  const ubuntu = machine(here, configOf({ name: 'Ubuntu', guest: 'linux', engine: 'apple', mib: 4096, notes: 'Updated, with Docker and my settings.' }), { system: 'Ubuntu 26.04', load: 5, size: disk(40, 4.7) });
  ubuntu.config.drives.push(drive('dvd', 'Disks/First start.iso'));
  here.templates.push(templateOf(ubuntu, 'Ubuntu with Docker', day(8, 14, 20)));
  drop(here, ubuntu);

  const builds = machine(studio, configOf({ name: 'Build server', guest: 'linux', engine: 'apple', cpus: 8, mib: 16384, created: day(30, 12, 0) }), { system: 'Ubuntu 26.04', load: 46, used: 0.58, size: disk(200, 88) });
  goes(builds, 5 * DAY + 3 * HOUR);
  log(studio, builds, 'Started.', 'info', builds.since);
  here.events.sort((a, b) => b.at_ms - a.at_ms);
  studio.events.sort((a, b) => b.at_ms - a.at_ms);

  // The web server is open, and the graphs begin with the last minute.
  parts.then(([{ app, redraw }]) => {
    app.selected = new Set([web.config.id]);
    for (const m of here.machines.filter((x) => x.state === 'running')) {
      const past = Array.from({ length: 59 }, (_, i) => Date.now() - (59 - i) * 1000);
      app.history.set(m.config.id, [...past.map((t) => ({ cpu: cpu(m, t), mem: memoryUsed(m, t) })), ...(app.history.get(m.config.id) || [])].slice(-60));
    }
    const p = calls['vm.picture'](here, { id: web.config.id });
    app.picture = { id: web.config.id, src: `data:${p.mime};base64,${p.data}` };
    app.refresh?.();
    redraw();
  });
  if (window.top !== window) document.documentElement.classList.add('inside');
})();
