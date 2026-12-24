// @ts-nocheck: plain JavaScript; the JSDoc below types the export.
// What developer CLI `eval` reports about a thrown value. The app injects this very function into the
// page (crates/tauri-plugin-dev/src/dev_eval.rs includes this file and removes the `export`), so it must
// stay a single self-contained function without imports.

/**
 * @param {unknown} error what the evaluated code threw
 * @param {number} maxChars cap of the message and the stack together
 * @returns {{ ok: false, message: string, stack: string | null, truncated: boolean }}
 */
export function formatEvalError(error, maxChars) {
  const read = (get) => {
    try {
      const value = get();
      return typeof value === 'string' ? value : String(value);
    } catch {
      return '[Unreadable]';
    }
  };
  const message = read(() => (error instanceof Error ? `${error.name}: ${error.message}` : error));
  let stack = null;
  try {
    if (error instanceof Error && typeof error.stack === 'string') stack = error.stack;
  } catch {
    // A stack that cannot be read is left out
  }
  let left = maxChars;
  let truncated = false;
  const cut = (text) => {
    if (text.length <= left) {
      left -= text.length;
      return text;
    }
    truncated = true;
    const part = text.slice(0, left).replace(/[\uD800-\uDBFF]$/, '');
    left = 0;
    return part;
  };
  return { ok: false, message: cut(message), stack: stack === null ? null : cut(stack), truncated };
}
