const DAY = 24 * 60 * 60 * 1000;
const ORDER = ['waiting', 'approved', 'suspended', 'removed'];
const TONE = { waiting: 'accent', approved: 'success', suspended: 'danger' };
const KIND = { reply: 'Replies', compaction: 'Summing up long reply chains', web_search: 'Web search', read_page: 'Reading pages', history: 'Reading chat history', image: 'Images',
  model_3d: '3D models', mercator: 'Paid data (Mercator)' };
const ACTIVITY = { message: 'Messages to imp', again: 'Try again', ask: 'Ask imp', change: 'Changing an event or schedule', schedule: 'Schedules and watches',
  imprint: 'Making and updating Imprints', none: 'Not tied to a reply' };
const BASIS = { charged: 'The provider said', list: 'Tokens at list price', quote: 'Mercator’s quote', unknown: 'Unknown' };
const PROVIDER = { anthropic: 'Anthropic', fal: 'fal', google: 'Google', mercator: 'Mercator', openai: 'OpenAI', openrouter: 'OpenRouter' };
const UNREAD = { anthropic: 'its bill needs an admin key', fal: 'its answers don’t say what they charged', google: 'its bill needs access to Cloud Billing', openai: 'its bill needs an admin key' };
const error = document.getElementById('error');
const range = document.getElementById('range');

const day = time => new Date(time).toLocaleDateString(undefined, { day: 'numeric', month: 'short', timeZone: 'UTC' });
const date = time => new Date(time).toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric', timeZone: 'UTC' });
const moment = time => new Date(time).toLocaleString(undefined, { day: 'numeric', month: 'short', hour: 'numeric', minute: '2-digit' });
const times = (count, one, many = one + 's') => count.toLocaleString() + ' ' + (count === 1 ? one : many);
const short = count => count.toLocaleString('en-US', { notation: 'compact', maximumFractionDigits: 1 });
const percent = share => share > 0 && share < 0.01 ? 'under 1%' : Math.round(share * 100) + '%';
const list = parts => parts.filter(Boolean).join(' · ');

function dollars(usd) {
  if (usd > 0 && usd < 0.0001) return 'under $0.0001';
  const digits = Math.abs(usd) >= 1 || usd === 0 ? 2 : 4;
  return usd.toLocaleString('en-US', { style: 'currency', currency: 'USD', minimumFractionDigits: digits, maximumFractionDigits: digits });
}

// A price nobody reported is never drawn as free.
const price = ({ usd, calls, unknown }) => calls > 0 && unknown === calls ? 'Price unknown' : dollars(usd ?? 0);
const unpriced = ({ calls, unknown }) => unknown > 0 && unknown < calls && 'and ' + times(unknown, 'call') + ' of unknown price';

function make(tag, className, ...children) {
  const element = document.createElement(tag);
  if (className) element.className = className;
  element.append(...children);
  return element;
}

const card = (title, ...children) => make('section', 'imp-card imp-stack', make('h2', '', title), ...children);
const hint = text => make('p', 'imp-hint', text);

function bar(...shares) {
  const parts = make('div', 'bar wide', ...shares.map(share => {
    const part = make('span');
    part.style.inlineSize = Math.max(0, share) * 100 + '%';
    return part;
  }));
  parts.setAttribute('aria-hidden', 'true');
  return parts;
}

/// The rows of a list that shows a few, and the rest when asked.
function some(className, rows, row) {
  const few = rows.length > 6 ? 5 : rows.length;
  const shown = make('ul', className, ...rows.slice(0, few).map(row));
  if (rows.length === few) return [shown];
  const rest = make('details', '', make('summary', '', make('span', '', times(rows.length - few, 'more', 'more')), make('span', 'usd')), make('ul', className, ...rows.slice(few).map(row)));
  return [shown, rest];
}

function shares(title, rows, total, name, more = () => '') {
  return card(title, ...some('rows', rows, row => {
    const said = list([total.usd > 0 && row.usd !== 0 && percent(row.usd / total.usd), more(row), unpriced(row)]);
    return make('li', '', make('span', '', name(row)), make('span', 'usd', price(row)), bar(total.usd > 0 ? row.usd / total.usd : 0), make('p', 'imp-hint wide', said));
  }));
}

function chart(spent, from, today) {
  const usd = new Map(spent.map(one => [one.day, one.usd]));
  const days = Array.from({ length: (today - from) / DAY + 1 }, (_, index) => from + index * DAY);
  const most = Math.max(...usd.values());
  const bars = make('div', days.length > 60 ? 'days many' : 'days', ...days.map(at => {
    const one = make('span');
    one.style.blockSize = usd.get(at) > 0 ? 'max(2px, ' + usd.get(at) / most * 100 + '%)' : '0';
    one.title = day(at) + ': ' + dollars(usd.get(at) ?? 0);
    return one;
  }));
  bars.setAttribute('role', 'img');
  bars.setAttribute('aria-label', 'Spend per day from ' + day(from) + ' to ' + day(today) + ', at most ' + dollars(most));
  return make('div', 'imp-stack', bars, make('div', 'ends imp-hint', make('span', '', day(from)), make('span', '', dollars(most) + ' at most'), make('span', '', day(today))));
}

/// What a view calls its servers and channels.
function names(view) {
  const known = new Map(view.known.map(item => [item.id, item.about.name || item.address || item.id]));
  const server = id => id === null ? 'Deleted servers' : known.get(id) ?? id;
  const channel = row => row.channelId === null ? 'Not tied to a channel' : row.channel ? '#' + row.channel : 'A channel imp can’t see';
  return { server, channel, where: row => list([!range.server.value && server(row.server), row.server !== null && channel(row)]) };
}

function link(row, message = row.message) {
  if (!row.channelId) return '';
  const open = make('a', 'imp-link', message ? 'Open in Discord' : 'Open the channel in Discord');
  open.href = 'https://discord.com/channels/' + [row.server, row.channelId, message].filter(Boolean).join('/');
  open.target = '_blank';
  open.rel = 'noreferrer';
  return open;
}

const tokens = row => list([short(row.input) + ' tokens in' + (row.input > 0 ? ', ' + percent(row.cached / row.input) + ' from cache' : ''), short(row.output) + ' out']);

function costliest(title, about, rows, view, { where }) {
  const sum = rows.reduce((all, row) => all + (row.usd ?? 0), 0);
  return card(title, make('p', 'imp-copy', about + (view.total.usd > 0 ? ' The ' + (rows.length === 1 ? 'one' : rows.length) + ' here came to ' + percent(sum / view.total.usd) + ' of the total.' : '')), ...some('rows lined', rows, row => {
    const kinds = Object.entries(row.kinds).sort((a, b) => b[1] - a[1]);
    return make('li', '', make('details', '',
      make('summary', '', make('span', '', (row.who ?? 'Someone') + (row.schedule ? '’s schedule' : '')), make('span', 'usd', price(row)),
        make('span', 'imp-hint wide', list([moment(row.at), where(row), row.turns > 1 && times(row.turns, 'turn')]))),
      make('div', 'imp-stack',
        make('ul', 'rows', ...kinds.map(([kind, usd]) => make('li', '', make('span', '', KIND[kind]), make('span', 'usd', usd === null ? 'Price unknown' : dollars(usd))))),
        hint(list([row.models?.join(', '), row.input > 0 && tokens(row), unpriced(row)])),
        ...(row.tools ? [hint('Tools: ' + [...new Set(row.tools.split(','))].join(', '))] : []), link(row))));
  }));
}

function total(view, from) {
  const { total: spent, today } = view;
  const said = [];
  if (spent.turns > 0) said.push(times(spent.turns, 'reply', 'replies') + ', ' + dollars(spent.turnsUsd / spent.turns) + ' each on average.');
  if (spent.unknown > 0) said.push(times(spent.unknown, 'call') + ' of unknown price ' + (spent.unknown === 1 ? 'isn’t' : 'aren’t') + ' in this, so the real total is higher.');
  if (spent.failed > 0) said.push(dollars(spent.failedUsd) + ' went to ' + times(spent.failed, 'reply', 'replies') + ' that failed.');
  return card('Spend', make('strong', 'amount', price(spent)), ...(from < today ? [chart(view.days, from, today)] : []), make('p', 'imp-copy', said.join(' ')));
}

function models(view) {
  const rows = view.models.filter(row => row.input > 0);
  if (!rows.length) return [];
  return [card('What a model’s cost is made of', make('p', 'imp-copy', 'New input is what a model reads for the first time; cached input is what it was sent before, at a lower price. The split is at list price.'),
    make('ul', 'rows lined', ...rows.map(({ parts, ...row }) => {
      const all = parts.input + parts.cached + parts.output;
      return make('li', '', make('span', '', row.model),
        make('span', 'usd', row.replies > 0 ? dollars(row.repliesUsd / row.replies) + ' a reply' : ''),
        ...(all > 0 ? [bar(parts.input / all, parts.cached / all, parts.output / all)] : []),
        make('p', 'imp-hint wide', list(all > 0 ? ['New input ' + percent(parts.input / all), 'cached input ' + percent(parts.cached / all), 'output ' + percent(parts.output / all), tokens(row)]
          : [tokens(row), 'no list price'])));
    })))];
}

function imprints(view, { server }) {
  const about = 'What the replies that made and changed each one cost, from the first message to the finished page. Opening and playing them costs nothing: no model runs.';
  return card('Imprints and Activities', make('p', 'imp-copy', about), ...some('rows lined', view.imprints, row => make('li', '',
    make('span', '', row.name), make('span', 'usd', price(row)),
    make('p', 'imp-hint wide', list([!range.server.value && server(row.server), row.activity ? 'Discord Activity' : 'web page', row.built !== null && dollars(row.built) + ' to make',
      row.updated !== null && dollars(row.updated) + ' in updates', unpriced(row)])))));
}

function every(row) {
  if (!row.live) return 'finished';
  if (row.trigger) return 'on matching messages';
  const hours = row.every / 3_600_000;
  const often = !row.every ? 'once' : hours % 24 === 0 ? 'every ' + (hours === 24 ? 'day' : hours / 24 + ' days') : hours >= 1 ? 'every ' + times(Math.round(hours * 10) / 10, 'hour') : 'every ' + times(Math.round(hours * 60), 'minute');
  return row.watch ? 'watch, checks ' + often : often;
}

function schedules(view, { where }) {
  return card('Schedules and watches', make('p', 'imp-copy', 'What the replies each one started cost. A plain reminder, and a watch’s checks, cost nothing.'), ...some('rows lined', view.schedules, row => make('li', '',
    make('span', '', (row.who ?? 'Someone') + '’s, ' + every(row)), make('span', 'usd', price(row)),
    make('p', 'imp-hint wide', list([where(row), times(row.turns, 'run') + ', ' + dollars((row.usd ?? 0) / row.turns) + ' each', 'last ' + moment(row.last), unpriced(row)])))));
}

function data(view, { where }) {
  const spent = view.kinds.find(({ name }) => name === 'mercator');
  return [shares('Paid data by source', view.endpoints, spent, row => row.name ?? 'Deleted servers', row => times(row.calls, 'run')),
    card('Paid data runs', ...(view.runs.length === 100 ? [hint('The latest 100.')] : []), ...some('rows lined', view.runs, row => make('li', '',
      make('span', '', row.name ?? 'Deleted servers'), make('span', 'usd', row.usd === null ? 'Price unknown' : dollars(row.usd)),
      make('p', 'imp-hint wide', list([moment(row.at), where(row), row.basis === 'quote' && 'as quoted']), ' ', link(row, row.message ?? row.chain)))))];
}

function counted(view) {
  const said = [];
  if (view.since !== null) said.push('Every paid call since ' + date(view.since) + ', the ones for failed and retried replies included. Nothing from before then is here.');
  said.push('An answer cut off midway can cost something no provider reports to imp; the check against the providers is where that would show.');
  said.push('Hosting and the domain aren’t here: they belong to no server, and nothing imp can read says what they cost.');
  said.push('Days are in UTC. Deleting a server’s data keeps its dollars, dates and kinds, under Deleted servers.');
  return card('What’s counted', make('ul', 'imp-stack', ...said.map(text => make('li', 'imp-copy', text))));
}

function spending(view) {
  const called = names(view);
  const first = view.days[0]?.day ?? view.today;
  // Days before the first record are left out rather than drawn as free.
  const from = Math.max(range.days.value === 'all' ? 0 : view.today - (range.days.value - 1) * DAY, Math.min(first, dayOf(view.since ?? view.today)));
  if (!view.total.calls) return [card('Spend', make('strong', 'amount', dollars(0)), hint('Nothing was spent here in this time.')), counted(view)];
  const parts = make('div', 'halves',
    ...(range.server.value ? [] : [shares('By server', view.servers, view.total, row => called.server(row.server))]),
    shares('By what started it', view.activities, view.total, row => ACTIVITY[row.name], row => row.turns > 0 && times(row.turns, 'turn')),
    shares('By what was paid for', view.kinds, view.total, row => KIND[row.name], row => times(row.calls, 'call')),
    shares('By model', view.models, view.total, row => row.model ?? (row.provider === 'mercator' ? KIND.mercator : 'Deleted servers'), row => PROVIDER[row.provider]),
    shares('By channel', view.channels, view.total, called.where),
    shares('How each price is known', view.bases, view.total, row => BASIS[row.name], row => times(row.calls, 'call')));
  return [total(view, from), parts,
    ...(view.chains.length ? [costliest('Costliest reply chains', 'A chain is a first message and every reply under it.', view.chains, view, called)] : []),
    ...(view.turns.length ? [costliest('Costliest single replies', 'One turn each: one message, and all imp did to answer it.', view.turns, view, called)] : []),
    ...models(view),
    ...(view.imprints.length ? [imprints(view, called)] : []),
    ...(view.schedules.length ? [schedules(view, called)] : []),
    ...(view.runs.length ? data(view, called) : []),
    counted(view)];
}

const dayOf = time => Math.floor(time / DAY) * DAY;

function bills({ recorded, openrouter, mercator }) {
  const beside = (name, charged, kept, note) => make('li', '', make('span', '', name), make('span', 'usd', charged === null ? 'Not checked' : dollars(charged) + ' charged'),
    make('p', 'imp-hint wide', list([dollars(kept) + ' recorded', charged !== null && (Math.abs(charged - kept) < 0.0001 ? 'no difference' : dollars(Math.abs(charged - kept)) + (charged > kept ? ' more charged than recorded' : ' more recorded than charged')), note])));
  const rows = recorded.providers.flatMap(({ name, usd, unknown }) => {
    const [answer, called] = [{ openrouter, mercator }[name], PROVIDER[name] ?? name];
    const missing = unknown > 0 && times(unknown, 'call') + ' of unknown price';
    if (!answer || answer.error) return [beside(called, null, usd, list([UNREAD[name] ?? (answer ? 'it couldn’t be read: ' + answer.error : 'imp has no key for it'), missing]))];
    if (name === 'mercator') return [beside(called + (answer.since ? ' since ' + date(answer.since) : ''), answer.charged - answer.missingUsd, answer.recorded, list([
      times(answer.jobs - answer.missing, 'run'), answer.missing > 0 && times(answer.missing, 'other run') + ' on this wallet, ' + dollars(answer.missingUsd) + ', not in imp’s records: from before these records, a deleted server’s, or someone else’s use']))];
    return [['day', 'today'], ['week', 'this week'], ['month', 'this month']].map(([span, when]) => {
      const { usd, unknown, whole } = recorded.spans[span];
      return beside(called + ' ' + when, answer[span], usd, list([!whole && 'it began before these records', unknown > 0 && times(unknown, 'call') + ' of unknown price']));
    });
  });
  return make('ul', 'rows lined', ...rows);
}

function errors(failures) {
  if (!failures.length) return hint('No errors in the last 30 days.');
  return make('ul', 'rows lined', ...failures.map(({ event, count, last }) => {
    const time = make('time', 'imp-hint wide', 'last ' + moment(last));
    time.dateTime = new Date(last).toISOString();
    return make('li', '', make('span', 'imp-mono', event), make('span', '', times(count, 'time')), time);
  }));
}

/// What was spent of a daily limit, and a field to change it. `id` is empty for the limit all servers share.
function limit(id, name, { limit, spent }) {
  const input = make('input', 'imp-input');
  Object.assign(input, { id: 'limit-' + id, type: 'number', min: 0, step: 'any', required: true, inputMode: 'decimal', value: limit });
  input.setAttribute('aria-label', 'Daily limit in dollars for ' + name);
  const label = make('label', '', 'Daily limit in dollars');
  label.htmlFor = input.id;
  const save = make('button', 'imp-button', 'Save');
  save.dataset.variant = 'secondary';
  save.setAttribute('aria-label', 'Save the daily limit for ' + name);
  const form = make('form', 'imp-field', label, make('div', 'imp-row', input, save), hint(dollars(spent) + ' spent today' + (spent >= limit ? '. It’s reached, so imp answers nobody until midnight UTC.' : '')));
  form.onsubmit = event => {
    event.preventDefault();
    change({ server: id, action: 'limit', usd: input.valueAsNumber }, input.id);
  };
  return form;
}

function server(item) {
  const name = item.about.name || item.address || item.id;
  const icon = make('span', 'icon', [...name][0].toUpperCase());
  icon.setAttribute('aria-hidden', 'true');
  if (item.about.icon) {
    const image = make('img');
    image.alt = '';
    image.onload = () => icon.replaceChildren(image);
    image.src = item.about.icon;
  }
  const badge = make('span', 'imp-badge', item.state);
  if (TONE[item.state]) badge.dataset.tone = TONE[item.state];
  const header = make('header', '', icon, make('div', '', make('h3', '', name), badge));
  if (item.state !== 'removed') {
    const button = make('button', 'imp-button', { waiting: 'Approve', approved: 'Suspend', suspended: 'Resume' }[item.state]);
    button.type = 'button';
    if (item.state === 'approved') button.dataset.variant = 'secondary';
    button.setAttribute('aria-label', button.textContent + ' ' + name);
    button.id = 'turn-' + item.id;
    button.onclick = () => change({ server: item.id, action: item.state === 'approved' ? 'suspend' : 'approve' }, button.id);
    header.append(button);
  }
  const card = make('article', 'server imp-card imp-stack', header);
  if (item.goes) card.append(hint('imp was removed. Its data ' + (item.goes > Date.now() ? 'is deleted on ' + date(item.goes) : 'is being deleted') + '.'));
  else card.append(limit(item.id, name, item));
  card.append(errors(item.failures));
  return card;
}

function show(view) {
  const picked = range.server.value;
  range.server.replaceChildren(new Option('All servers', ''), ...view.known.map(item => new Option(item.about.name || item.address || item.id, item.id)));
  range.server.value = picked;
  document.getElementById('spend').replaceChildren(...spending(view));
  const known = view.known.filter(({ id }) => !picked || id === picked).sort((a, b) => ORDER.indexOf(a.state) - ORDER.indexOf(b.state));
  document.getElementById('servers').replaceChildren(...known.map(server));
  document.getElementById('limit').replaceChildren(limit('', 'every server together', { limit: view.limit.usd, spent: view.limit.spent }));
  const waiting = view.known.filter(({ state }) => state === 'waiting').length;
  document.getElementById('waiting').hidden = !waiting;
  document.querySelector('#waiting a').textContent = times(waiting, 'server is', 'servers are') + ' waiting for approval';
  if (!known.length) document.getElementById('servers').append(make('p', 'imp-empty', 'imp isn’t in any server.'));
  document.getElementById('rest').replaceChildren(errors(view.failures));
  for (const section of document.querySelectorAll('section')) section.hidden = false;
}

async function ask(path, options) {
  const reply = await fetch(path, options);
  if (!reply.ok) throw new Error(reply.status === 404 ? 'You’re signed out. Sign in again.' : await reply.text());
  return reply.json();
}

let latest = 0;
async function load(order) {
  error.hidden = true;
  const asked = ++latest;
  const query = new URLSearchParams([...new FormData(range)].filter(([, value]) => value)).toString();
  history.replaceState(null, '', location.pathname + (query && '?' + query));
  const view = await ask('/api/console?' + query, order && { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(order) });
  if (asked === latest) show(view);
}

async function change(order, focus) {
  const buttons = document.querySelectorAll('#limit button, #servers button');
  for (const button of buttons) button.disabled = true;
  try {
    await load(order);
    document.getElementById(focus)?.focus();
  } catch (failure) {
    fail(failure);
    for (const button of buttons) button.disabled = false;
  }
}

function fail(failure) {
  error.textContent = failure.message || 'That didn’t work. Try again.';
  error.hidden = false;
}

const asked = new URLSearchParams(location.search);
range.days.value = asked.get('days') ?? '30';
range.days.value ||= '30';
if (asked.get('server')) {
  range.server.append(new Option('', asked.get('server')));
  range.server.value = asked.get('server');
}
range.onchange = () => load().catch(fail);
range.onsubmit = event => event.preventDefault();
load().then(async () => {
  const answer = document.querySelector('#bills > div');
  answer.replaceChildren(await ask('/api/console/providers').then(bills, failure => hint(failure.message)));
}).catch(fail);
