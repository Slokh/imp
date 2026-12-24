const button = document.getElementById('sign-in');
const status = document.getElementById('status');
const game = document.getElementById('game');
const embedded = /^\d+\.discordsays\.com$/.test(location.hostname);
const page = new URL(location.href);
let config;
let site = page.searchParams.get('site');

const siteId = (value) => /^[a-zA-Z0-9_-]{22}$/.test(value || '');
const b64 = (bytes) => btoa(String.fromCharCode(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
const fresh = () => b64(crypto.getRandomValues(new Uint8Array(32)));

async function api(path, body) {
  const result = await fetch('/api/' + path, body ? {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body), credentials: 'omit',
  } : { credentials: 'omit' });
  if (!result.ok) throw new Error(await result.text());
  return result.json();
}

function openGame(id, grant) {
  if (!siteId(id)) throw new Error('Open a published game from the Discord message that made it.');
  site = id;
  const url = new URL('/_game/' + id + '/', location.origin);
  if (grant) url.hash = new URLSearchParams({ imp: grant }).toString();
  game.src = url;
  game.hidden = false;
  button.hidden = Boolean(grant) || embedded;
  status.textContent = grant ? '' : 'Sign in with Discord to play with friends.';
}

async function signIn() {
  const state = fresh();
  const verifier = fresh();
  sessionStorage.setItem('arcade.oauth', JSON.stringify({ state, verifier, site }));
  const challenge = b64(new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier))));
  const url = new URL('https://discord.com/oauth2/authorize');
  url.search = new URLSearchParams({
    client_id: config.application, redirect_uri: config.redirect, response_type: 'code',
    scope: 'identify', state, code_challenge: challenge, code_challenge_method: 'S256',
  });
  location.assign(url);
}

async function webGame() {
  if (page.pathname !== '/oauth/callback') return openGame(site);
  const params = page.searchParams;
  const pending = JSON.parse(sessionStorage.getItem('arcade.oauth') || 'null');
  sessionStorage.removeItem('arcade.oauth');
  history.replaceState(null, '', siteId(pending?.site) ? '/?site=' + pending.site : '/');
  if (!siteId(pending?.site)) throw new Error('Open a published game from Discord.');
  openGame(pending.site);
  if (params.get('state') !== pending.state || !params.get('code')) {
    throw new Error('Sign-in didn’t finish. Try again.');
  }
  const session = await api('session', { entry: 'web', code: params.get('code'), verifier: pending.verifier, site });
  openGame(session.site, session.grant);
}

async function activityGame() {
  const { DiscordSDK } = await import('/discord-sdk.mjs');
  const sdk = new DiscordSDK(config.application);
  await sdk.ready();
  const { code } = await sdk.commands.authorize({ client_id: config.application, response_type: 'code', scope: ['identify'], prompt: 'none' });
  if (!code) throw new Error('Discord didn’t authorize the Activity.');
  const session = await api('session', { entry: 'activity', code });
  await sdk.commands.authenticate({ access_token: session.accessToken });
  openGame(session.site, session.grant);
}

button.addEventListener('click', async () => {
  button.disabled = true;
  try { await signIn(); } catch (error) {
    status.textContent = error.message;
    button.disabled = false;
  }
});

try {
  config = await api('config');
  await (embedded ? activityGame() : webGame());
} catch (error) {
  status.textContent = error.message;
}
