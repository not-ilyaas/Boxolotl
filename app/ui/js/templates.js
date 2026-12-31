// Machines that are kept as the start of new ones.
import { h } from './vdom.js';
import * as u from './ui.js';
import { create, finished } from './create.js';

const { app, call, attempt, button, icon } = u;

const sysprep = 'C:\\Windows\\System32\\Sysprep\\sysprep.exe /generalize /oobe /shutdown';
const forget = 'sudo truncate -s 0 /etc/machine-id';
const command = (text) => h('div', { class: 'file' }, h('code', null, text), button('Copy', () => u.copy(text)));

/** What a copy of this system shares with the others, and what helps. */
function before(v, ready) {
  if (v.guest === 'windows') {
    return [h('p', null, 'Windows has to forget first which computer it is on, and Microsoft requires that. Take a checkpoint, then run this in Windows as an administrator. It shuts down when it is done:'), command(sysprep),
      h('p', null, `Then save the template, and go back to the checkpoint to keep using "${v.name}". Every new machine asks the first questions of Windows again and needs its own licence.`)];
  }
  if (ready) return h('p', null, 'New machines get a host name and SSH keys of their own when they first start. The user and the password stay the same.');
  if (v.guest === 'linux') {
    return [h('p', null, 'New machines have the same host name, users, passwords and SSH keys. Some systems, such as Ubuntu, also ask for the same network address, unless you run this right before you shut down:'), command(forget)];
  }
  return h('p', null, 'New machines have the same users, passwords and computer name.');
}

export async function saveTemplate(v) {
  const d = await attempt(() => call('vm.get', { id: v.id }));
  if (!d) return;
  const ready = d.config.drives.some((x) => x.path === 'Disks/First start.iso');
  const s = { name: v.name };
  const ok = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); } },
    h('h2', null, `Save "${v.name}" as a template`),
    h('p', null, 'Boxolotl keeps a copy of the machine as it is now. New machines start from it. The machine itself stays, and what you change in it later is not in the template.'),
    before(v, ready),
    u.field('Name of the template', u.text(s.name, (x) => { s.name = x; }, { ref: (e) => e.select() })),
    h('footer', null, button('Cancel', () => close()), h('button', { class: 'primary', disabled: !s.name.trim() }, 'Save'))));
  if (!ok) return;
  const save = async (replace) => finished((await call('template.save', { id: v.id, name: s.name, replace })).job);
  await attempt(async () => {
    try { await save(false); } catch (e) {
      if (e.code !== 'exists') throw e;
      if (!(await u.confirm(`Replace the template "${s.name.trim()}"?`, 'The old one goes to the Trash. Machines that were made from it stay.', 'Replace'))) return;
      await save(true);
    }
    u.toast('Saved. "New" can now start from this template.');
  });
}

async function rename(t) {
  const name = await u.ask(`Rename "${t.name}"`, t.name, { yes: 'Rename' });
  if (name && name !== t.name) await attempt(() => call('template.rename', { id: t.id, name }));
}
async function remove(t) {
  if (await u.confirm(`Delete the template "${t.name}"?`, 'It goes to the Trash. Machines that were made from it stay.', 'Move to Trash')) await attempt(() => call('template.delete', { id: t.id }));
}

export function templates() {
  const all = app.templates;
  return h('main', { class: 'plain', key: 'Templates' },
    h('header', null, h('h1', null, 'Templates'), h('p', null, 'Set up a machine once, then make new ones from it.')),
    all?.length === 0 && h('p', null, 'There are none yet. Shut down a machine that is set up the way you like it, then choose "Save as template" in its menu.'),
    all?.length > 0 && h('table', null, h('thead', null, h('tr', null, ['Name', 'System', 'Size', ''].map((x) => h('th', null, x)))),
      h('tbody', null, all.map((t) => h('tr', { key: t.id },
        h('td', null, h('b', null, t.name), t.problem ? h('small', { class: 'bad' }, t.problem) : t.notes && h('small', null, t.notes)),
        h('td', null, !t.problem && [`${u.guests[t.guest]}, ${u.memory(t.memory_mib)}`, h('small', null, `Saved ${u.when(t.created_ms)}`)]),
        h('td', { class: 'amount' }, u.bytes(t.size)),
        h('td', { class: 'end' }, button('New machine', () => create(t.id), { disabled: !!t.problem }),
          h('button', { type: 'button', class: 'quiet square', 'aria-label': `More for ${t.name}`, onclick: (e) => u.menu(e, [{ label: 'Rename', disabled: !!t.problem, run: () => rename(t) }, { label: 'Delete', danger: true, run: () => remove(t) }]) }, icon('more'))))))));
}
