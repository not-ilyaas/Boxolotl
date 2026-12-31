// USB drives of this Mac that a running machine can have for itself.
import { h } from './vdom.js';
import * as u from './ui.js';

const { app, call, attempt, button } = u;

/** Like the Finder and the label on the drive, not in powers of two. */
const size = (b) => (b >= 1e12 ? `${+(b / 1e12).toFixed(1)} TB` : b >= 1e9 ? `${+(b / 1e9).toFixed(b < 1e10 ? 1 : 0)} GB` : `${Math.ceil(b / 1e6)} MB`);
const about = (d) => [size(d.size), d.volumes.join(', ')].filter(Boolean).join(', ');

/** What is missing before the machine can take a drive. */
async function prepare(v) {
  const port = v.status?.drive_port;
  if (port === 'next_start') {
    await u.tell('Start the machine once more', `"${v.name}" gets its port for USB drives at the next start. Shut it down, not just save it, and start it again.`);
  } else if (port === 'too_old') {
    await u.tell('This needs a newer macOS', 'Machines can take USB drives from macOS 15 on.');
  } else if (port === 'off') {
    const text = `"${v.name}" has no port for USB drives yet. It gets one when you turn this on, shut it down and start it again. Some Linux systems then give their network adapter another name, and the network has to be set up again. You can turn it off again in the settings under Disks.`;
    if (await u.confirm('Turn on USB drives?', text, 'Turn on', false)) {
      await attempt(async () => {
        const { config } = await call('vm.get', { id: v.id });
        await call('vm.update', { ...config, usb_drives: true });
        u.toast('Turned on. Shut the machine down and start it again.');
      });
    }
  }
  return port === 'ready';
}

export async function connect(v) {
  if (!(await prepare(v))) return;
  const s = { all: null, id: null, readOnly: false };
  const look = async () => {
    s.all = await attempt(() => call('usb.list')) || [];
    const free = s.all.filter((d) => !d.machine);
    if (!free.some((d) => d.id === s.id)) s.id = free.length === 1 ? free[0].id : null;
    u.redraw();
  };
  look();
  const chosen = () => s.all?.find((d) => d.id === s.id);
  const ok = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); } },
    h('h2', null, `Connect a USB drive to "${v.name}"`),
    !s.all ? h('p', null, 'Looking for drives.')
      : !s.all.length ? h('p', null, 'There is none. Plug a USB stick or drive into this Mac and look again.')
        : h('div', { class: 'choices' }, s.all.map((d) => h('button', { type: 'button', key: d.id, 'aria-pressed': String(d.id === s.id), disabled: !!d.machine, onclick: () => { s.id = d.id; u.redraw(); } },
          d.name, h('span', null, d.machine ? `In use by "${d.machine.name}"` : about(d))))),
    s.all?.length > 0 && [
      u.toggle('Only read it', s.readOnly || !!chosen()?.locked, (x) => { s.readOnly = x; }, { disabled: !!chosen()?.locked, hint: chosen()?.locked ? 'The drive is locked against writing.' : 'The machine cannot change anything on the drive.' }),
      h('p', null, 'The machine gets the whole drive and can also erase it. Until you disconnect it, this Mac cannot use it, and the machine cannot be saved.'),
      h('p', null, 'macOS asks for the password of an administrator, because this goes past its own protection of drives.'),
    ],
    h('footer', null, button('Look again', look), button('Cancel', () => close()), h('button', { class: 'primary', disabled: !chosen() }, 'Connect'))));
  const d = ok && chosen();
  if (!d) return;
  const { machine, ...drive } = d;
  await attempt(async () => {
    await call('vm.connect_drive', { id: v.id, drive, read_only: s.readOnly || d.locked });
    u.toast(`"${v.name}" has "${d.name}" now.`);
  });
  app.refresh();
}

async function disconnect(v, d) {
  if (!(await u.confirm(`Disconnect "${d.name}"?`, 'Eject it in the machine first, or something that is not written yet can be lost. After that, this Mac has the drive again.', 'Disconnect'))) return;
  await attempt(async () => {
    await call('vm.disconnect_drive', { id: v.id, drive: d.id });
    u.toast(`This Mac has "${d.name}" again.`);
  });
  app.refresh();
}

/** The drives that the machine has now. */
export const connected = (v) => v.status?.drives?.length > 0 && h('div', { class: 'notes' }, h('h2', null, 'USB drives'),
  v.status.drives.map((d) => h('div', { class: 'file', key: d.id }, h('span', null, [d.name, about(d), d.read_only && 'only to read'].filter(Boolean).join(', ')), button('Disconnect', () => disconnect(v, d)))));
