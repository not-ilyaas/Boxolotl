// The logo's axolotl, built from the same shapes. How far it looks out of its
// box says what the machine is doing. The text next to it always says so too.
import { h } from './vdom.js';

let n = 0;
const art = (id) => `<svg viewBox="0 0 200 200" aria-hidden="true">
<clipPath id="${id}"><path d="M-20 -40H220V116H-20Z"/></clipPath>
<g clip-path="url(#${id})"><g class="m-body">
<path class="m-gill" d="M62 66 30 24M138 66 170 24M54 84 9 58M146 84 191 58M54 100 6 97M146 100 194 97"/>
<rect x="44" y="36" width="112" height="104" rx="38" fill="#FFB3C1"/>
<g class="m-open"><circle cx="72" cy="78" r="10"/><circle cx="128" cy="78" r="10"/></g>
<path class="m-shut" d="M61 77q11 10 22 0M117 77q11 10 22 0"/>
<path class="m-ill" d="M64 70l16 16M80 70l-16 16M120 70l16 16M136 70l-16 16"/>
<path class="m-smile" d="M86 92Q100 106 114 92"/></g></g>
<rect x="32" y="114" width="136" height="76" rx="12" fill="#FFBE4F"/>
<path d="M80 141 95 154 80 167M104 168H124" class="m-prompt"/>
<g class="m-lid"><rect x="25" y="102" width="150" height="24" rx="9" fill="#DB8A25"/><rect x="88" y="102" width="24" height="38" rx="4" fill="#FFD688"/></g>
</svg>`;

const looks = {
  off: 'hidden', saved: 'asleep-deep', paused: 'asleep', running: 'awake',
  starting: 'rising', resuming: 'rising', installing: 'rising',
  pausing: 'asleep', saving: 'asleep', stopping: 'rising', not_responding: 'ill',
};

const cache = new Map();
export function mascot(state, key, extra = '') {
  if (!cache.has(key)) cache.set(key, art(`m${n++}`));
  return h('span', { class: `mascot ${looks[state] || 'hidden'} ${extra}`, html: cache.get(key) });
}
