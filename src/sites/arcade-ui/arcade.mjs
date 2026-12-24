const button = document.getElementById('sign-in');
const status = document.getElementById('status');
const game = document.getElementById('game');
const launcher = document.getElementById('launcher');
const notice = document.getElementById('profile-notice');
let launch;
let awaitingPlay;
window.addEventListener('message', event => {
  // The game has an opaque origin. Check its frame and grant before accepting a private port.
  if (!launch || event.source !== game.contentWindow || event.origin !== 'null' ||
      event.data?.type !== 'imp:profile' || event.data.grant !== launch.grant || event.ports.length !== 1) return;
  const port = event.ports[0];
  port.postMessage(launch.profile ?? null);
  port.close();
});
const embedded = /^\d+\.discordsays\.com$/.test(location.hostname);
const page = new URL(location.href);
let config;
let site = page.searchParams.get('site');
let version = page.searchParams.get('v');

const siteId = (value) => /^[a-zA-Z0-9_-]{22}$/.test(value || '');
const validVersion = (value) => /^[1-9][0-9]{0,9}$/.test(value || '') && Number(value) <= 2147483647;
const b64 = (bytes) => btoa(String.fromCharCode(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
const fresh = () => b64(crypto.getRandomValues(new Uint8Array(32)));

async function api(path, body) {
  const result = await fetch('/api/' + path, body ? {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body), credentials: 'omit',
  } : { credentials: 'omit' });
  if (!result.ok) throw new Error(await result.text());
  return result.json();
}

function openGame({ site: id, grant, profile }, revision) {
  if (!siteId(id) || !grant) throw new Error('This game couldn’t be opened. Try again from Discord.');
  const url = new URL('/_game/' + id + '/', location.origin);
  if (validVersion(revision)) url.pathname += 'v/' + revision + '/';
  url.hash = new URLSearchParams({ imp: grant }).toString();
  launch = { grant, profile };
  game.src = url;
  game.hidden = false;
  launcher.hidden = true;
}

function requireSignIn() {
  if (!siteId(site)) throw new Error('Open a published game from Discord.');
  status.textContent = 'Sign in with Discord to play.';
  notice.hidden = false;
  button.hidden = false;
}

async function signIn() {
  const state = fresh();
  const verifier = fresh();
  sessionStorage.setItem('arcade.oauth', JSON.stringify({ state, verifier, site, version }));
  const challenge = b64(new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier))));
  const url = new URL('https://discord.com/oauth2/authorize');
  url.search = new URLSearchParams({
    client_id: config.application, redirect_uri: config.redirect, response_type: 'code',
    scope: 'identify', state, code_challenge: challenge, code_challenge_method: 'S256',
  });
  location.assign(url);
}

async function webGame() {
  if (page.pathname !== '/oauth/callback') return requireSignIn();
  const params = page.searchParams;
  const pending = JSON.parse(sessionStorage.getItem('arcade.oauth') || 'null');
  sessionStorage.removeItem('arcade.oauth');
  site = siteId(pending?.site) ? pending.site : null;
  version = validVersion(pending?.version) ? pending.version : null;
  history.replaceState(null, '', site ? '/?site=' + site + (version ? '&v=' + version : '') : '/');
  requireSignIn();
  if (params.get('state') !== pending.state || !params.get('code')) {
    throw new Error('Sign-in didn’t finish. Try again.');
  }
  button.hidden = true;
  status.textContent = 'Signing in…';
  try {
    const session = await api('session', { entry: 'web', code: params.get('code'), verifier: pending.verifier, site });
    openGame(session, version);
  } catch (error) {
    button.hidden = false;
    throw error;
  }
}

async function activityGame() {
  const { DiscordSDK } = await import('/discord-sdk.mjs');
  const sdk = new DiscordSDK(config.application);
  await sdk.ready();
  const { code } = await sdk.commands.authorize({ client_id: config.application, response_type: 'code', scope: ['identify'], prompt: 'none' });
  if (!code) throw new Error('Discord didn’t authorize the Activity.');
  const session = await api('session', { entry: 'activity', code });
  await sdk.commands.authenticate({ access_token: session.accessToken });
  if (session.disclosed) return openGame(session);
  // A card posted before the disclosure still works, but explains sharing before opening.
  awaitingPlay = session;
  status.textContent = '';
  notice.hidden = false;
  button.textContent = 'Play';
  button.hidden = false;
}

button.addEventListener('click', async () => {
  button.disabled = true;
  try {
    if (awaitingPlay) openGame(awaitingPlay);
    else await signIn();
  } catch (error) {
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
