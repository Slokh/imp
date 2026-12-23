import { readFile } from 'node:fs/promises';
import assert from 'node:assert/strict';
import test from 'node:test';

const tokens = JSON.parse(await readFile(new URL('tokens.json', import.meta.url), 'utf8'));
function luminance(hex) {
  const [r, g, b] = hex.slice(1).match(/../g).map((byte) => {
    const value = parseInt(byte, 16) / 255;
    return value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4;
  });
  return .2126 * r + .7152 * g + .0722 * b;
}
function ratio(a, b) {
  const [light, dark] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (light + .05) / (dark + .05);
}

for (const [theme, colors] of Object.entries(tokens.themes)) {
  test(theme + ' keeps text and UI contrast across intended pairings', () => {
    assert.deepEqual(Object.keys(colors).sort(), Object.keys(tokens.themes.dark).sort());
    for (const color of Object.values(colors)) assert.match(color, /^#[0-9a-f]{6}$/i);
    for (const pair of [
      ['ink', 'canvas'], ['ink', 'surface'], ['ink', 'raised'], ['muted', 'canvas'], ['muted', 'surface'], ['muted', 'raised'],
      ['link', 'canvas'], ['link', 'surface'], ['link', 'raised'], ['link', 'selected'], ['on-accent', 'accent'],
      ['success', 'success-bg'], ['danger', 'danger-bg'], ['danger', 'canvas'],
    ]) {
      assert.ok(ratio(...pair.map((key) => colors[key])) >= 4.5, pair.join(' / ') + ' must reach 4.5:1');
    }
    assert.ok(ratio(colors.focus, colors.selected) >= 3, 'selected outline must reach 3:1');
    for (const key of ['control', 'focus', ...tokens.chart.category]) {
      for (const surface of ['canvas', 'surface', 'raised']) {
        assert.ok(ratio(colors[key], colors[surface]) >= 3, key + ' / ' + surface + ' must reach 3:1');
      }
    }
  });
}
test('main input target is at least 44 pixels', () => assert.ok(parseInt(tokens.size.tap, 10) >= 44));
