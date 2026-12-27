const body = document.body;
const themeButton = document.getElementById('theme');
const chart = document.getElementById('chart');
const chartLink = document.getElementById('svg-link');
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
  chart.src = chartLink.href = '/hex/chart-' + theme + '.svg';
  const computed = getComputedStyle(body);
  for (const swatch of document.querySelectorAll('.swatch')) {
    const color = computed.getPropertyValue('--imp-color-' + swatch.dataset.token).trim().toUpperCase();
    swatch.style.setProperty('--swatch', color);
    swatch.querySelector('code').textContent = color;
    swatch.setAttribute('aria-label', 'Copy ' + swatch.querySelector('strong').textContent + ' ' + color);
  }
}

async function copy(text) {
  const message = 'Copied: ' + text;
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
  announce('Copy manually: ' + text);
}

themeButton.addEventListener('click', () => setTheme(body.dataset.impTheme === 'dark' ? 'light' : 'dark'));
document.getElementById('rules-open').addEventListener('click', () => document.getElementById('rules').showModal());
document.getElementById('rules-close').addEventListener('click', () => document.getElementById('rules').close());
document.getElementById('copy-start').addEventListener('click', () => copy(document.getElementById('start-code').textContent));
for (const button of document.querySelectorAll('[data-ping]')) button.addEventListener('click', () => announce(button.dataset.ping));
for (const swatch of document.querySelectorAll('.swatch')) swatch.addEventListener('click', () => copy(swatch.querySelector('code').textContent));
document.getElementById('volume').addEventListener('input', (event) => { document.getElementById('amount').textContent = event.target.value + '%'; });
setTheme(body.dataset.impTheme);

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
