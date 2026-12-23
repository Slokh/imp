const $ = (id) => document.getElementById(id);
const shade = $('shade');
const action = $('action');
const status = $('status');
const stops = [[244, 114, 171], [250, 128, 114], [255, 162, 84]];
const embedded = /^\d+\.discordsays\.com$/.test(location.hostname);
let config;
let grant;
let voted = false;

function color(value) {
  const i = value < 50 ? 0 : 1;
  const amount = (value - i * 50) / 50;
  return '#' + stops[i].map((n, j) => Math.round(n + amount * (stops[i + 1][j] - n)).toString(16).padStart(2, '0')).join('').toUpperCase();
}
function paint() {
  $('hex').textContent = color(Number(shade.value));
  $('chip').style.backgroundColor = $('hex').textContent;
}
shade.addEventListener('input', paint);
paint();

async function api(path, body) {
  const headers = { ...(grant ? { authorization: 'Bearer ' + grant } : {}) };
  if (body) headers['content-type'] = 'application/json';
  const result = await fetch('/api/' + path, {
    headers, credentials: 'omit', ...(body ? { method: 'POST', body: JSON.stringify(body) } : {}),
  });
  if (!result.ok) throw Object.assign(new Error(await result.text()), { status: result.status });
  return result.json();
}

const b64 = (bytes) => btoa(String.fromCharCode(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
const fresh = () => b64(crypto.getRandomValues(new Uint8Array(32)));

async function webSignIn() {
  const state = fresh();
  const verifier = fresh();
  sessionStorage.setItem('salmon.oauth', JSON.stringify({ state, verifier, shade: shade.value }));
  const challenge = b64(new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier))));
  const url = new URL('https://discord.com/oauth2/authorize');
  url.search = new URLSearchParams({
    client_id: config.application, redirect_uri: config.redirect, response_type: 'code',
    scope: 'identify', state, code_challenge: challenge, code_challenge_method: 'S256',
  });
  location.assign(url);
}

async function webSession() {
  if (location.pathname === '/oauth/callback') {
    const params = new URLSearchParams(location.search);
    history.replaceState(null, '', '/');
    const pending = JSON.parse(sessionStorage.getItem('salmon.oauth') || 'null');
    sessionStorage.removeItem('salmon.oauth');
    if (!pending || params.get('state') !== pending.state || !params.get('code')) {
      throw new Error('Sign-in didn’t finish. Try again.');
    }
    shade.value = pending.shade;
    paint();
    const session = await api('session', { entry: 'web', code: params.get('code'), verifier: pending.verifier });
    sessionStorage.setItem('salmon.grant', session.grant);
    return session.grant;
  }
  return sessionStorage.getItem('salmon.grant');
}

async function activitySession() {
  const { DiscordSDK } = await import('/discord-sdk.mjs');
  const sdk = new DiscordSDK(config.application);
  await sdk.ready();
  const { code } = await sdk.commands.authorize({ client_id: config.application, response_type: 'code', scope: ['identify'], prompt: 'none' });
  if (!code) throw new Error('Discord didn’t authorize the Activity.');
  const { grant: session, accessToken } = await api('session', { entry: 'activity', code });
  await sdk.commands.authenticate({ access_token: accessToken });
  return session;
}

function results(result) {
  if (result.mine === null) return;
  voted = true;
  shade.value = result.mine;
  shade.disabled = true;
  paint();
  const total = result.counts.reduce((sum, [, count]) => sum + count, 0);
  const chosen = [];
  let seen = 0;
  for (const [value, count] of result.counts) {
    if (!chosen.length && seen + count >= Math.ceil(total / 2)) chosen.push(value);
    if (seen + count >= Math.floor(total / 2) + 1 && chosen.length === 1) { chosen.push(value); break; }
    seen += count;
  }
  const hex = color((chosen[0] + chosen[1]) / 2);
  $('winner').style.backgroundColor = hex;
  $('winner-hex').textContent = hex;
  const dots = result.counts.flatMap(([value, count]) => Array.from({ length: Math.min(count, 10) }, () => {
    const dot = document.createElement('span');
    dot.style.backgroundColor = color(value);
    return dot;
  }));
  $('votes').replaceChildren(...dots);
  $('total').textContent = total + (total === 1 ? ' vote so far' : ' votes so far');
  $('verdict').hidden = false;
}

function ready() {
  action.textContent = grant ? (voted ? 'Refresh votes' : 'Lock in my salmon') : 'Sign in with Discord to vote';
  action.disabled = false;
}

function failed(error) {
  if (error.status === 401) {
    grant = null;
    if (!embedded) sessionStorage.removeItem('salmon.grant');
  }
  status.textContent = error.message || 'Couldn’t connect. Try again.';
  if (config) ready();
}

action.addEventListener('click', async () => {
  action.disabled = true;
  status.textContent = '';
  try {
    if (!grant && !embedded) return await webSignIn();
    if (!grant) {
      grant = await activitySession();
      results(await api('vote'));
    } else {
      results(await api('vote', voted ? undefined : { shade: Number(shade.value) }));
    }
    ready();
  } catch (error) { failed(error); }
});

try {
  config = await api('config');
  grant = await (embedded ? activitySession() : webSession());
  if (grant) results(await api('vote'));
  ready();
} catch (error) { failed(error); }
