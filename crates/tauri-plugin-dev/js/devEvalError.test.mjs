import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { formatEvalError } from './devEvalError.js';

describe('formatEvalError', () => {
  it('keeps the message and the stack of an error', () => {
    const error = new TypeError('cause');
    error.stack = 'at here:1';
    assert.deepEqual(formatEvalError(error, 100), {
      ok: false,
      message: 'TypeError: cause',
      stack: 'at here:1',
      truncated: false,
    });
  });

  it('describes a thrown value that is not an error', () => {
    assert.deepEqual(formatEvalError('plain', 100), {
      ok: false,
      message: 'plain',
      stack: null,
      truncated: false,
    });
    const unreadable = {
      toString() {
        throw new Error('no');
      },
    };
    assert.equal(formatEvalError(unreadable, 100).message, '[Unreadable]');
  });

  it('cuts the message and the stack to one shared cap and says so', () => {
    const error = new Error('x'.repeat(10));
    error.stack = 'y'.repeat(10);
    assert.deepEqual(formatEvalError(error, 20), {
      ok: false,
      message: 'Error: xxxxxxxxxx',
      stack: 'yyy',
      truncated: true,
    });
    assert.deepEqual(formatEvalError(error, 8), {
      ok: false,
      message: 'Error: x',
      stack: '',
      truncated: true,
    });
    // Never half of a surrogate pair
    assert.deepEqual(formatEvalError('a😀', 2), {
      ok: false,
      message: 'a',
      stack: null,
      truncated: true,
    });
  });
});
