import assert from 'node:assert/strict';
import { test } from 'node:test';

import { QR_MAX_BYTES, qrMatrix, qrSvgPath } from './qr';

/** A short fingerprint of a code. The values below were taken from codes an independent decoder read back correctly. */
function fingerprint(m: boolean[][]): string {
  let h = 0x811c9dc5;
  for (const row of m) {
    for (const cell of row) {
      h ^= cell ? 1 : 0;
      h = Math.imul(h, 0x01000193) >>> 0;
    }
  }
  return h.toString(16);
}

test('a link becomes the same code every time', () => {
  const link = 'http://192.168.1.23:7780/p/abcdefgh23456789';
  const small = qrMatrix('a');
  const code = qrMatrix(link);
  const large = qrMatrix('x'.repeat(QR_MAX_BYTES));
  assert.deepEqual([small.length, code.length, large.length], [21, 33, 57]);
  assert.deepEqual([fingerprint(small), fingerprint(code), fingerprint(large)], ['f80ad171', 'd2e23da0', '71ace1a3']);
  assert.equal(fingerprint(qrMatrix(link)), fingerprint(code));

  // The three corner squares a camera looks for.
  const finder = ['#######', '#.....#', '#.###.#', '#.###.#', '#.###.#', '#.....#', '#######'];
  for (const [ox, oy] of [[0, 0], [code.length - 7, 0], [0, code.length - 7]]) {
    const seen = finder.map((_, y) => finder.map((__, x) => (code[oy + y][ox + x] ? '#' : '.')).join(''));
    assert.deepEqual(seen, finder);
  }

  const svg = qrSvgPath(code);
  assert.equal(svg.size, 41, 'four quiet modules on each side');
  assert.equal(svg.path.split('M').length - 1, code.flat().filter(Boolean).length);
  assert.throws(() => qrMatrix('x'.repeat(QR_MAX_BYTES + 1)));
});
