// A very small virtual DOM: enough to describe the screen as a function of the
// state, without losing focus or restarting animations on every update.
const SVG = 'http://www.w3.org/2000/svg';

export function h(tag, props, ...kids) {
  return {
    tag,
    props: props || {},
    key: props?.key,
    kids: kids.flat(Infinity)
      .filter((k) => k !== null && k !== undefined && k !== false && k !== '')
      .map((k) => (typeof k === 'object' ? k : { text: String(k) })),
  };
}

export function patch(root, ...kids) {
  children(root, h('x', null, kids).kids, false);
}

function create(v, svg) {
  if (v.text !== undefined) return Object.assign(document.createTextNode(v.text), { _v: v });
  svg = svg || v.tag === 'svg';
  const el = svg ? document.createElementNS(SVG, v.tag) : document.createElement(v.tag);
  el._v = { tag: v.tag, key: v.key, props: {}, kids: [] };
  update(el, v, svg);
  if (v.props.ref) queueMicrotask(() => el.isConnected && v.props.ref(el));
  return el;
}

const same = (a, b) => a && a.tag === b.tag && a.key === b.key;

function update(el, v, svg) {
  if (v.text !== undefined) {
    if (el._v.text !== v.text) el.data = v.text;
    el._v = v;
    return;
  }
  // Children that come later need the same kind of element as the first ones.
  svg = svg || v.tag === 'svg';
  const old = el._v.props;
  for (const k in { ...old, ...v.props }) {
    if (k !== 'value' && old[k] !== v.props[k]) set(el, k, v.props[k]);
  }
  if (v.props.html === undefined) children(el, v.kids, svg);
  // Last, because a <select> needs its options first.
  if ('value' in v.props) {
    const want = String(v.props.value ?? '');
    if (el.value !== want) el.value = want;
  }
  if ('checked' in v.props && el.checked !== !!v.props.checked) el.checked = !!v.props.checked;
  el._v = v;
}

function set(el, k, v) {
  if (k === 'key' || k === 'ref' || k === 'checked') return;
  if (k.startsWith('on')) el[k] = v || null;
  else if (k === 'html') el.innerHTML = v ?? '';
  else if (k === 'disabled' || k === 'indeterminate') el[k] = !!v;
  else if (v === null || v === undefined) el.removeAttribute(k);
  // ARIA wants the words "true" and "false".
  else if (k.startsWith('aria-')) el.setAttribute(k, String(v));
  else if (v === false) el.removeAttribute(k);
  else el.setAttribute(k, v === true ? '' : v);
}

function children(el, kids, svg) {
  const keyed = new Map();
  const free = [];
  for (const c of el.childNodes) {
    if (c._v?.key !== undefined) keyed.set(c._v.key, c);
    else free.push(c);
  }
  let at = el.firstChild;
  for (const v of kids) {
    let c;
    if (v.key !== undefined) {
      c = keyed.get(v.key);
      if (same(c?._v, v)) keyed.delete(v.key);
      else c = undefined;
    } else {
      const i = free.findIndex((f) => same(f._v, v));
      if (i >= 0) [c] = free.splice(i, 1);
    }
    if (c) update(c, v, svg);
    else c = create(v, svg);
    if (c === at) at = at.nextSibling;
    else el.insertBefore(c, at);
  }
  for (const c of [...keyed.values(), ...free]) c.remove();
}
