import { readFile, writeFile } from 'node:fs/promises';

const file = (name) => new URL(name, import.meta.url);
const tokens = JSON.parse(await readFile(file('tokens.json'), 'utf8'));
const components = await readFile(file('components.css'), 'utf8');
const vars = (prefix, values) => Object.entries(values).map(([k, v]) => `  --imp-${prefix}-${k}: ${v};`).join('\n');
const shared = ['space', 'radius', 'size', 'font', 'shadow', 'motion'].map((group) => vars(group, tokens[group])).join('\n');
const theme = (selector, color) => `${selector} {\n  color-scheme: ${color};\n${vars('color', tokens.themes[color])}\n}\n`;
const css = [
  '/* Generated from tokens.json and components.css. Run npm run build -w @imp/ui. */',
  `.imp-ui {\n${shared}\n}\n`,
  theme('.imp-ui, .imp-ui [data-imp-theme="dark"], .imp-ui[data-imp-theme="dark"]', 'dark'),
  theme(':where([data-imp-theme="light"]) .imp-ui, .imp-ui [data-imp-theme="light"], .imp-ui[data-imp-theme="light"]', 'light'),
  components.trimEnd(),
  '',
].join('\n');

if (process.argv.includes('--check')) {
  if (css !== await readFile(file('imp.css'), 'utf8')) throw new Error('imp.css is stale; run npm run build');
} else {
  await writeFile(file('imp.css'), css);
}
