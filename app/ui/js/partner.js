// Replicas on other Macs, and moving machines there.
import { h } from './vdom.js';
import * as u from './ui.js';
import { finished } from './create.js';

const { app, call, attempt, button } = u;

/** A replica only mirrors another machine until it is failed over. */
export const rests = (v) => v.replication?.role === 'replica' && !v.replication.failed_over;

const healths = {
  good: 'Up to date', waiting: 'Waiting for the first copy', warning: 'Behind', critical: 'Not working', paused: 'Paused', failed_over: 'In use after a failover',
};
const every = [[5, 'Every 5 minutes'], [15, 'Every 15 minutes'], [60, 'Every hour']];
const kept = [[0, 'Only the newest'], [4, 'The last 4 hours'], [12, 'The last 12 hours'], [24, 'The last 24 hours']];

/** Asks for another Mac. Addresses count from the Mac that is shown. */
const macField = (s) => u.field('Other Mac', [
  h('input', { value: s.address, list: 'macs', placeholder: 'you@studio.local', spellcheck: 'false', autocapitalize: 'off', ref: (e) => e.focus(), oninput: (e) => { s.address = e.target.value; u.redraw(); } }),
  h('datalist', { id: 'macs' }, app.hosts.filter((x) => x.address !== app.host).map((x) => h('option', { value: x.address }, x.name))),
], 'It needs Boxolotl, Remote Login and an SSH key of yours.');

async function job(method, params, done) {
  return attempt(async () => {
    const r = await call(method, params);
    const x = r?.job ? await finished(r.job) : r;
    if (x === undefined && r?.job) return; // cancelled
    if (done) u.toast(done);
    return x || {};
  });
}

export async function send(v) {
  const s = { address: '' };
  const live = u.isLive(v.state);
  // Apple ties saved memory to the Mac that wrote it.
  const memory = app.detail?.config.engine === 'qemu';
  const ok = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); } },
    h('h2', null, `Move "${v.name}" to another Mac`), macField(s),
    h('p', { class: 'quiet' }, live
      ? `It keeps running while its disks are copied. Then it ${memory ? 'pauses for a moment and goes on over there' : 'shuts down here and starts over there'}.`
      : 'Its disks and checkpoints go along.'),
    h('p', { class: 'quiet' }, 'When everything has arrived, the machine here goes to the Trash.'),
    h('footer', null, button('Cancel', () => close()), h('button', { class: 'primary', disabled: !s.address.trim() }, 'Move'))), 'small');
  if (!ok) return;
  const r = await job('vm.send', { id: v.id, address: s.address.trim() }, `"${v.name}" is on ${s.address.trim()} now.`);
  if (r?.notes?.length) {
    await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(); } }, h('h2', null, 'Good to know'),
      r.notes.map((n) => h('div', { class: 'notice' }, n)), h('footer', null, h('button', { class: 'primary' }, 'OK'))), 'small');
  }
}

async function setUp(v) {
  const r = v.replication;
  const s = { address: r?.partner || '', interval: r?.interval_min || 15, points: r?.points ?? 4 };
  const ok = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); } },
    h('h2', null, r ? 'Change the replication' : `Replicate "${v.name}"`), macField(s),
    u.field('Send changes', u.select(s.interval, every, (x) => { s.interval = Number(x); })),
    u.field('Older states to keep there', u.select(s.points, kept, (x) => { s.points = Number(x || 0); }), 'One for each hour, in case damage is noticed late.'),
    h('footer', null, button('Cancel', () => close()), h('button', { class: 'primary', disabled: !s.address.trim() }, r ? 'Save' : 'Start replicating'))), 'small');
  if (ok) await job('replica.enable', { id: v.id, address: s.address.trim(), interval_min: s.interval, points: s.points }, 'The replica is up to date.');
}

async function failOver(v, test) {
  const r = v.replication;
  const s = { point: r.last_ms };
  const ok = await u.dialog((close) => h('form', { class: 'ask', onsubmit: (e) => { e.preventDefault(); close(true); } },
    h('h2', null, test ? 'Test the replica' : `Fail over to this Mac?`),
    h('p', null, test ? 'Makes a copy of the replica that you can start. It is not connected to any network, and replication goes on.'
      : `Use this when the machine on ${r.partner} is gone. Changes it made after the chosen state are not here.`),
    u.field('State', u.select(s.point, [[r.last_ms, `Newest, ${u.when(r.last_ms)}`], ...r.recovery_points.map((p) => [p, u.when(p)])], (x) => { s.point = Number(x); })),
    h('footer', null, button('Cancel', () => close()), h('button', { class: test ? 'primary' : 'danger' }, test ? 'Make a test copy' : 'Fail over'))), 'small');
  if (ok) await job('replica.failover', { id: v.id, point: s.point, test }, test ? 'The test copy is ready.' : 'Failed over. You can start the machine now.');
}

const facts = (all) => h('dl', null, all.filter((f) => f && f[1]).map(([k, x]) => h('div', { key: k }, h('dt', null, k), h('dd', null, String(x)))));

export function replication(v) {
  const r = v.replication;
  if (!r) {
    return h('div', { class: 'blank' },
      h('p', null, 'A replica is a copy of this machine on another Mac that follows it every few minutes. When this Mac fails, you go on there.'),
      button('Set up a replica', () => setUp(v)));
  }
  const busy = app.jobs.some((j) => j.state === 'running' && j.title === `Replicating ${v.name}`);
  const state = ['State', busy ? 'Sending changes' : healths[r.health]];
  const live = u.isLive(v.state);
  const simple = (method, params, done) => () => job(method, { id: v.id, ...params }, done);
  if (r.role === 'primary') {
    return h('div', { class: 'overview' },
      r.error && h('div', { class: 'notice bad' }, r.error),
      facts([['Replica on', r.partner], state, ['Last copy', r.last_ms && u.when(r.last_ms)],
        ['Sent then', r.last_ms && `${u.bytes(r.sent_bytes)} in ${Math.max(1, Math.round(r.took_ms / 1000))} s`],
        ['Changes', every.find(([m]) => m === r.interval_min)?.[1] || `Every ${r.interval_min} minutes`],
        ['Older states', kept.find(([n]) => n === r.points)?.[1] || r.points]]),
      h('div', { class: 'actions' },
        button('Replicate now', simple('replica.sync', {}, 'The replica is up to date.'), { disabled: busy }),
        button(r.paused ? 'Resume' : 'Pause', simple('replica.pause', { paused: !r.paused })),
        button('Change', () => setUp(v)),
        button('Hand over', async () => {
          if (await u.confirm(`Continue on ${r.partner}?`, 'The last changes are sent and the machine starts there. This one becomes the replica. Nothing is lost.', 'Hand over', false)) {
            await job('replica.hand_over', { id: v.id, start: true }, `The machine runs on ${r.partner} now.`);
          }
        }, { disabled: v.state !== 'off' || busy, title: v.state !== 'off' ? 'Shut the machine down first' : null }),
        r.error && button('Make this the replica', async () => {
          if (await u.confirm('Make this machine the replica?', `For when you go on using the copy on ${r.partner}. Its next replication to this Mac replaces the disks here.`, 'Make it the replica')) await job('replica.accept', { id: v.id });
        }, { disabled: live }),
        button('Stop replicating', async () => {
          if (await u.confirm('Stop replicating?', `The copy on ${r.partner} stays until you delete it there.`, 'Stop replicating')) await job('replica.disable', { id: v.id });
        }, { class: 'quiet bad' })));
  }
  if (r.failed_over) {
    return h('div', { class: 'overview' },
      h('div', { class: 'notice' }, `This is the replica from ${r.partner}, in use since a failover to its state of ${u.when(r.failed_over)}. It gets no changes until you decide.`),
      h('div', { class: 'actions' },
        button('Keep it for good', simple('replica.complete', {}, 'This is a machine of its own now.'), { class: 'primary' }),
        button('Cancel the failover', async () => {
          if (await u.confirm('Cancel the failover?', 'The replica goes back to how it was before. What happened in it since then is lost.', 'Cancel the failover')) await job('replica.cancel_failover', { id: v.id });
        }, { disabled: live, title: live ? 'Turn the machine off first' : null })));
  }
  return h('div', { class: 'overview' },
    facts([['Replica of', `${v.name} on ${r.partner}`], state, ['Last copy', r.last_ms && u.when(r.last_ms)], ['Older states', r.recovery_points.length]]),
    h('div', { class: 'actions' },
      button('Test', () => failOver(v, true)), button('Fail over', () => failOver(v, false), { class: 'bad' }),
      button('Stop being a replica', async () => {
        if (await u.confirm('Stop being a replica?', 'It becomes a machine of its own and gets no more changes.', 'Stop')) await job('replica.disable', { id: v.id });
      }, { class: 'quiet bad' })));
}
