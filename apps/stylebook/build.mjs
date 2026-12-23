import { readFile, writeFile } from 'node:fs/promises';
import { chartSvg } from './public/chart.mjs';

const file = (name) => new URL(name, import.meta.url);
const tokens = JSON.parse(await readFile(file('../../packages/ui/tokens.json'), 'utf8'));
for (const [theme, colors] of Object.entries(tokens.themes)) {
  const svg = chartSvg(colors, { highlight: true });
  const destination = file('public/chart-' + theme + '.svg');
  if (process.argv.includes('--check')) {
    if (svg !== await readFile(destination, 'utf8')) throw new Error(theme + ' SVG is stale; run npm run build');
  } else {
    await writeFile(destination, svg);
  }
}
