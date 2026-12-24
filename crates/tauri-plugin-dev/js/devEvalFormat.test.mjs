import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { formatEvalValue } from './devEvalFormat.js';

const format = (value, max = 512 * 1024) => formatEvalValue(value, max);
const json = (value) => ({ json_serializable: true, value, truncated: false });
const other = (display) => ({ json_serializable: false, value: null, display, truncated: false });

describe('formatEvalValue', () => {
  for (const [value, type] of [
    [null, 'null'],
    [true, 'boolean'],
    [1.5, 'number'],
    ['text', 'string'],
    [[1, ['a']], 'array'],
    [{ a: { b: [null] } }, 'object'],
  ]) {
    it(`keeps JSON values: ${JSON.stringify(value)}`, () => {
      const res = format(value);
      assert.equal(res.type, type);
      assert.deepEqual(res.value, value);
      assert.equal(res.json_serializable, true);
      assert.equal(res.truncated, false);
    });
  }

  it('displays a string as it is and other JSON values as JSON', () => {
    assert.equal(format('a"b').display, 'a"b');
    assert.equal(format({ a: 1 }).display, '{"a":1}');
  });

  for (const [value, type, display] of [
    [undefined, 'undefined', 'undefined'],
    [Number.NaN, 'number', 'NaN'],
    [Number.POSITIVE_INFINITY, 'number', 'Infinity'],
    [Number.NEGATIVE_INFINITY, 'number', '-Infinity'],
    [123n, 'bigint', '123n'],
    [Symbol('s'), 'symbol', 'Symbol(s)'],
    [function foo() {}, 'function', '[Function: foo]'],
    [new TypeError('bad'), 'error', 'TypeError: bad'],
    [new Date(0), 'date', '1970-01-01T00:00:00.000Z'],
    [/a+/g, 'regexp', '/a+/g'],
    [new Map([['k', 1]]), 'map', 'Map(1) { "k" => 1 }'],
    [new Set([1, 2]), 'set', 'Set(2) { 1, 2 }'],
    [{ a: undefined }, 'object', '{ a: undefined }'],
  ]) {
    it(`describes what JSON cannot hold: ${display}`, () => {
      assert.deepEqual(format(value), { type, ...other(display) });
    });
  }

  it('describes elements', () => {
    class FakeElement {
      constructor() {
        this.nodeType = 1;
        this.nodeName = 'DIV';
        this.localName = 'div';
        this.id = 'app';
        this.classList = ['shell'];
      }
    }
    const res = format(new FakeElement());
    assert.equal(res.json_serializable, false);
    assert.equal(res.value, null);
    assert.equal(res.display, '<div#app.shell>');
    assert.equal(res.truncated, false);
  });

  it('marks circular references, and allows shared ones', () => {
    const loop = { a: 1 };
    loop.self = loop;
    assert.deepEqual(format(loop), { type: 'object', ...other('{ a: 1, self: [Circular] }') });
    const shared = { n: 1 };
    assert.deepEqual(format([shared, shared]), {
      type: 'array',
      display: '[{"n":1},{"n":1}]',
      ...json([{ n: 1 }, { n: 1 }]),
    });
  });

  it('keeps a __proto__ key as data', () => {
    const parsed = JSON.parse('{"__proto__": 1}');
    assert.equal(JSON.stringify(format(parsed).value), '{"__proto__":1}');
  });

  it('caps the output size', () => {
    for (const value of ['x'.repeat(10_000), Array.from({ length: 10_000 }, () => 'abc'), globalThis]) {
      const result = format(value, 1000);
      assert.equal(result.truncated, true);
      assert.equal(result.value, null);
      assert.ok(result.display.length < 3000);
    }
  });
});
