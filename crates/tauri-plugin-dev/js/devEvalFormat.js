// @ts-nocheck: plain JavaScript; the JSDoc below types the export.
// The one serializer of developer CLI `eval` results. The app injects this very function into the
// page (crates/tauri-plugin-dev/src/dev_eval.rs includes this file and removes the `export`), so it must
// stay a single self-contained function without imports.

/**
 * @param {unknown} value the value the evaluated code produced
 * @param {number} maxChars cap of the serialized output
 * @returns {{ type: string, json_serializable: boolean, value: unknown, display: string, truncated: boolean }}
 */
export function formatEvalValue(value, maxChars) {
  const MAX_DEPTH = 6;
  const MAX_ITEMS = 200;
  let truncated = false;

  const typeOf = (v) => {
    if (v === null) return 'null';
    if (typeof v !== 'object') return typeof v;
    try {
      if (Array.isArray(v)) return 'array';
      return Object.prototype.toString.call(v).slice(8, -1).toLowerCase();
    } catch {
      return 'object';
    }
  };

  const isPlain = (v) => {
    if (Array.isArray(v)) return true;
    const proto = Object.getPrototypeOf(v);
    return proto === null || Object.getPrototypeOf(proto) === null;
  };

  // A JSON copy of the value, or a thrown marker when JSON cannot represent it exactly.
  const NOT_JSON = {};
  let size = 0;
  const spend = (n) => {
    size += n;
    if (size > maxChars) {
      truncated = true;
      throw NOT_JSON;
    }
  };
  const copy = (v, ancestors) => {
    if (v === null || typeof v === 'boolean') {
      spend(5);
      return v;
    }
    if (typeof v === 'string') {
      spend(v.length + 2);
      return v;
    }
    if (typeof v === 'number' && Number.isFinite(v)) {
      spend(String(v).length);
      return v;
    }
    if (typeof v !== 'object' || ancestors.has(v) || ancestors.size > 64 || !isPlain(v)) throw NOT_JSON;
    ancestors.add(v);
    let result;
    if (Array.isArray(v)) {
      result = [];
      for (let i = 0; i < v.length; i++) {
        spend(1);
        result.push(copy(v[i], ancestors));
      }
    } else {
      result = Object.fromEntries(
        Object.keys(v).map((key) => {
          spend(key.length + 4);
          return [key, copy(v[key], ancestors)];
        }),
      );
    }
    ancestors.delete(v);
    return result;
  };

  // A readable description for everything else.
  let budget = maxChars;
  const take = (text) => {
    if (text.length > budget) {
      truncated = true;
      const cut = text.slice(0, Math.max(0, budget)).replace(/[\uD800-\uDBFF]$/, '');
      budget = 0;
      return cut;
    }
    budget -= text.length;
    return text;
  };
  const describe = (v, ancestors, depth) => {
    if (budget <= 0) {
      truncated = true;
      return '';
    }
    try {
      if (typeof v === 'string') return take(depth ? JSON.stringify(v.slice(0, maxChars)) : v);
      if (typeof v === 'bigint') return take(`${v}n`);
      if (typeof v === 'function') return take(`[Function: ${v.name || 'anonymous'}]`);
      if (typeof v !== 'object' || v === null) return take(String(v));
      if (v instanceof Error) return take(`${v.name}: ${v.message}`);
      if (typeof v.nodeType === 'number' && typeof v.nodeName === 'string') {
        if (v.nodeType !== 1) return take(`[${v.nodeName}]`);
        const id = v.id ? `#${v.id}` : '';
        const classes = [...v.classList].map((c) => `.${c}`).join('');
        return take(`<${v.localName}${id}${classes}>`);
      }
      const type = typeOf(v);
      if (type === 'date') return take(Number.isNaN(v.getTime()) ? 'Invalid Date' : v.toISOString());
      if (type === 'regexp') return take(String(v));
      if (ancestors.has(v)) return take('[Circular]');
      if (depth >= MAX_DEPTH) return take(type === 'array' ? '[Array]' : '[Object]');
      ancestors.add(v);
      const items = [];
      const add = (make) => {
        if (items.length >= MAX_ITEMS || budget <= 0) {
          truncated = true;
          return false;
        }
        items.push(make());
        return true;
      };
      let open = '{ ';
      let close = ' }';
      const child = (x) => describe(x, ancestors, depth + 1);
      if (type === 'map') {
        open = `Map(${v.size}) { `;
        for (const [k, x] of v) if (!add(() => `${child(k)} => ${child(x)}`)) break;
      } else if (type === 'set') {
        open = `Set(${v.size}) { `;
        for (const x of v) if (!add(() => child(x))) break;
      } else if (Array.isArray(v)) {
        open = '[';
        close = ']';
        for (let i = 0; i < v.length; i++) if (!add(() => child(v[i]))) break;
      } else {
        const name = isPlain(v) ? '' : (v.constructor && v.constructor.name) || type;
        if (name) open = `${name} { `;
        for (const key in v) {
          const read = () => {
            try {
              return child(v[key]);
            } catch {
              return '[Thrown]';
            }
          };
          if (!add(() => `${take(key)}: ${read()}`)) break;
        }
      }
      ancestors.delete(v);
      return `${open}${items.join(', ')}${truncated && items.length >= MAX_ITEMS ? ', …' : ''}${close}`;
    } catch {
      return take('[Unreadable]');
    }
  };

  const type = typeOf(value);
  try {
    const json = copy(value, new Set());
    const display = typeof json === 'string' ? json : JSON.stringify(json);
    return { type, json_serializable: true, value: json, display, truncated: false };
  } catch {
    const tooLarge = truncated;
    const display = describe(value, new Set(), 0);
    return { type, json_serializable: false, value: null, display, truncated: truncated || tooLarge };
  }
}
