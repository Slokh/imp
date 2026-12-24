import { chartSvg } from './chart.mjs';
import { concepts } from './concepts.mjs';

const body = document.body;
const themeButton = document.getElementById('theme');
const chart = document.getElementById('chart');
const chartLink = document.getElementById('svg-link');
const copyChart = document.getElementById('copy-chart');
const chartSource = document.getElementById('chart-source');
const demo = document.querySelector('.demo');
const selector = document.getElementById('direction');
const heroParts = {
  eyebrow: document.querySelector('.hero-label'),
  title: document.getElementById('hero-title'),
  description: document.querySelector('.hero-description'),
};
const patternNodes = ['tool', 'guide', 'game'].map((name) => document.getElementById('pattern-' + name));
const defaults = {
  eyebrow: heroParts.eyebrow.textContent,
  title: heroParts.title.innerHTML,
  description: heroParts.description.textContent,
  patterns: patternNodes.map((node) => node.innerHTML),
};
const timeLabels = ['at-six', 'at-seven', 'at-eight'].map((id) => document.querySelector('label[for="' + id + '"]'));
const timeNames = timeLabels.map((label) => label.textContent);
let concept;
let activeChart;
const overridden = new Set();

function applyVariables(values) {
  for (const [name, value] of Object.entries(values)) {
    body.style.setProperty(name, value);
    overridden.add(name);
  }
}

function showConcept(key) {
  concept = concepts[key];
  if (concept) {
    body.dataset.design = key;
    heroParts.eyebrow.textContent = concept.hero.eyebrow;
    const emphasis = document.createElement('em');
    emphasis.textContent = concept.hero.headline2;
    heroParts.title.replaceChildren(concept.hero.headline1, document.createElement('br'), emphasis);
    heroParts.description.textContent = concept.hero.description;
    patternNodes.forEach((node, i) => { node.textContent = concept.examples[i]; });
  } else {
    delete body.dataset.design;
    heroParts.eyebrow.textContent = defaults.eyebrow;
    heroParts.title.innerHTML = defaults.title;
    heroParts.description.textContent = defaults.description;
    patternNodes.forEach((node, i) => { node.innerHTML = defaults.patterns[i]; });
  }
  timeLabels.forEach((label, i) => {
    label.textContent = ['porchlight', 'sleeve', 'merged'].includes(key) ? (6 + i) + ' pm' : timeNames[i];
  });
  document.getElementById('direction-summary').textContent = concept?.thesis ??
    'Warm neutral surfaces, a lilac accent, and a single focal panel. Threadlight is the shared kit.';
  const notes = document.getElementById('direction-notes');
  notes.hidden = false;
  notes.open = false;
  const review = concept?.notes ?? [
    'Keep the work first: compact list rows, native fields, clear tabs, and a result line beside the action.',
    'Use one elevated surface to set the focus. Keep the rest quiet and reserve the mascot for brand moments.',
    'Use Inter in the interface and leave room for each tool, guide, or game to set its own tone.',
  ];
  document.getElementById('direction-review').replaceChildren(...review.map((line) => {
    const li = document.createElement('li');
    li.textContent = line;
    return li;
  }));
  setTheme(body.dataset.impTheme);
}
const feedback = document.getElementById('feedback');
let hide;

function announce(text) {
  clearTimeout(hide);
  feedback.hidden = false;
  feedback.textContent = text;
  hide = setTimeout(() => { feedback.hidden = true; feedback.textContent = ''; }, 4500);
}

function setTheme(theme) {
  body.dataset.impTheme = theme;
  const light = theme === 'light';
  themeButton.setAttribute('aria-pressed', String(light));
  for (const name of overridden) body.style.removeProperty(name);
  demo.removeAttribute('style');
  overridden.clear();
  const colors = concept?.[theme];
  if (colors) {
    applyVariables(concept.vars);
    applyVariables(Object.fromEntries(Object.entries(colors).map(([name, value]) => ['--imp-color-' + name, value])));
    if (body.dataset.design === 'porchlight') {
      const panel = concept[light ? 'dark' : 'light'];
      for (const [name, value] of Object.entries(panel)) demo.style.setProperty('--imp-color-' + name, value);
    }
    activeChart = chartSvg(colors, { highlight: body.dataset.design === 'porchlight' });
    chart.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(activeChart);
  } else {
    chart.src = chartLink.href = '/design/chart-' + theme + '.svg';
  }
  chartLink.hidden = !!colors;
  copyChart.hidden = !colors;
  chartSource.hidden = true;
  const computed = getComputedStyle(body);
  for (const swatch of document.querySelectorAll('.swatch')) {
    const color = computed.getPropertyValue('--imp-color-' + swatch.dataset.token).trim().toUpperCase();
    swatch.style.setProperty('--swatch', color);
    swatch.querySelector('code').textContent = color;
    swatch.setAttribute('aria-label', 'Copy ' + swatch.querySelector('strong').textContent + ' ' + color);
  }
}

async function copy(text, { message = 'Copied: ' + text, onFailure } = {}) {
  const focus = document.activeElement;
  const field = document.createElement('textarea');
  try {
    // The viewer also runs in imp.house's cookie-free sandbox, where the async clipboard may be blocked.
    field.value = text;
    field.setAttribute('readonly', '');
    field.style.position = 'fixed';
    field.style.left = '-100vw';
    document.body.append(field);
    field.select();
    if (document.execCommand('copy')) return announce(message);
  } catch {
    // Try the Clipboard API if the browser did not allow native copy.
  } finally {
    field.remove();
    focus?.focus({ preventScroll: true });
  }
  if (navigator.clipboard) {
    const wrote = await Promise.race([
      navigator.clipboard.writeText(text).then(() => true, () => false),
      new Promise((resolve) => setTimeout(() => resolve(false), 800)),
    ]);
    if (wrote) return announce(message);
  }
  if (onFailure) onFailure();
  else announce('Copy manually: ' + text);
}

themeButton.addEventListener('click', () => setTheme(body.dataset.impTheme === 'dark' ? 'light' : 'dark'));
document.getElementById('rules-open').addEventListener('click', () => document.getElementById('rules').showModal());
document.getElementById('rules-close').addEventListener('click', () => document.getElementById('rules').close());
document.getElementById('copy-start').addEventListener('click', () => copy(document.getElementById('start-code').textContent));
for (const button of document.querySelectorAll('[data-ping]')) button.addEventListener('click', () => announce(button.dataset.ping));
for (const swatch of document.querySelectorAll('.swatch')) swatch.addEventListener('click', () => copy(swatch.querySelector('code').textContent));
document.getElementById('volume').addEventListener('input', (event) => { document.getElementById('amount').textContent = event.target.value + '%'; });
for (const [key, config] of Object.entries(concepts)) {
  selector.add(new Option(config.name, key));
}
const requested = new URLSearchParams(location.search).get('direction');
if (requested && Object.hasOwn(concepts, requested)) {
  selector.value = requested;
  document.getElementById('comparison').open = true;
}
selector.addEventListener('change', () => showConcept(selector.value));
copyChart.addEventListener('click', () => copy(activeChart, {
  message: 'SVG copied.',
  onFailure: () => {
    chartSource.hidden = false;
    chartSource.value = activeChart;
    chartSource.focus();
    chartSource.select();
    announce('Copy the selected SVG source.');
  },
}));
if (Object.keys(concepts).length) document.getElementById('comparison').hidden = false;
showConcept(selector.value);

const tabs = [...document.querySelectorAll('.demo-tabs [role="tab"]')];
function showExample(selected) {
  for (const tab of tabs) {
    const active = tab === selected;
    tab.setAttribute('aria-selected', String(active));
    tab.tabIndex = active ? 0 : -1;
    document.getElementById(tab.getAttribute('aria-controls')).hidden = !active;
  }
  selected.focus();
}

for (const [index, tab] of tabs.entries()) {
  tab.addEventListener('click', () => showExample(tab));
  tab.addEventListener('keydown', (event) => {
    const next = {
      ArrowLeft: (index + tabs.length - 1) % tabs.length,
      ArrowRight: (index + 1) % tabs.length,
      Home: 0,
      End: tabs.length - 1,
    }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    showExample(tabs[next]);
  });
}

document.getElementById('time-demo').addEventListener('submit', (event) => {
  event.preventDefault();
  const time = new FormData(event.currentTarget).get('time');
  document.getElementById('time-result').textContent = 'Selected ' + time + ' for this demo.';
});

document.getElementById('game-demo').addEventListener('submit', (event) => {
  event.preventDefault();
  const correct = document.getElementById('guess').value.trim().toLowerCase() === 'play';
  document.getElementById('game-result').textContent = correct ? 'That’s right.' : 'Not quite. Try again.';
});
