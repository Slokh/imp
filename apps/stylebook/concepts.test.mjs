import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import { concepts } from './public/concepts.mjs';

const colors = JSON.parse(await readFile(new URL('../../packages/ui/tokens.json', import.meta.url), 'utf8'));

function luminance(hex) {
  const [r, g, b] = hex.slice(1).match(/../g).map((byte) => {
    const value = parseInt(byte, 16) / 255;
    return value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4;
  });
  return .2126 * r + .7152 * g + .0722 * b;
}

function ratio(a, b) {
  const [lo, hi] = [luminance(a), luminance(b)].sort((x, y) => x - y);
  return (hi + .05) / (lo + .05);
}

test('comparison includes three alternatives and the previous design', () => {
  assert.equal(Object.keys(concepts).length, 4);
  assert.ok(concepts.current);
  assert.ok(!concepts.merged, "the default kit must have one token source");
  assert.equal(new Set(Object.values(concepts).map((concept) => concept.name)).size, 4);
});

for (const [name, concept] of Object.entries(concepts)) {
  for (const mode of ['dark', 'light']) test(name + ' has readable ' + mode + ' tokens', () => {
    const palette = concept[mode];
    assert.deepEqual(Object.keys(palette).sort(), Object.keys(colors.themes[mode]).sort());
    for (const value of Object.values(palette)) assert.match(value, /^#[0-9a-f]{6}$/i);
    const check = (min, fg, bg) => assert.ok(ratio(palette[fg], palette[bg]) >= min, `${fg} vs ${bg} needs ${min}:1`);
    for (const bg of ['canvas', 'surface', 'raised']) {
      for (const token of ['ink', 'muted', 'link']) check(4.5, token, bg);
      for (const token of ['control', 'focus', ...colors.chart.category]) check(3, token, bg);
    }
    check(4.5, 'on-accent', 'accent');
    check(4.5, 'link', 'selected');
    check(3, 'focus', 'selected');
    check(4.5, 'success', 'success-bg');
    check(4.5, 'danger', 'danger-bg');
  });
}
