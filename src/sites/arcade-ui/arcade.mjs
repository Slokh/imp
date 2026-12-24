const button = document.getElementById('sign-in');
const status = document.getElementById('status');
const game = document.getElementById('game');
const launcher = document.getElementById('launcher');
const spinner = document.getElementById('spinner');
const preview = document.getElementById('share-preview');
let launch;
let sharing = false;
window.addEventListener('message', async event => {
  // The game has an opaque origin. Check its frame and grant before accepting a private port.
  if (!launch || event.source !== game.contentWindow || event.origin !== 'null' ||
      !['imp:profile', 'imp:share'].includes(event.data?.type) || event.data.grant !== launch.grant || event.ports.length !== 1) return;
  const port = event.ports[0];
  try {
    if (event.data.type === 'imp:profile') {
      port.postMessage(launch.profile ?? null);
      return;
    }
    const message = typeof event.data.message === 'string' ? event.data.message.trim() : '';
    if (!launch.shareToken) throw new Error('Open this Imprint as a Discord Activity to share it.');
    if (!message || message.length > 400) throw new Error('Use a message between 1 and 400 characters.');
    if (navigator.userActivation && !navigator.userActivation.isActive) throw new Error('Use the Share button to open Discord’s composer.');
    if (sharing) throw new Error('A share is already open.');
    sharing = true;
    try {
      const token = launch.shareToken;
      const card = await api('discord-share', { action: 'preview', token });
      if (!await confirmShare(card, message)) {
        port.postMessage({ shared: false });
        return;
      }
      const result = await api('discord-share', {
        action: 'post', token, channel: card.channel, message, nonce: fresh().slice(0, 22),
      });
      port.postMessage({ shared: result?.shared === true });
    } finally {
      sharing = false;
    }
  } catch (error) {
    port.postMessage({ error: error.message || 'Could not share in Discord.' });
  } finally {
    port.close();
  }
});
const embedded = /^\d+\.discordsays\.com$/.test(location.hostname);
if (embedded) document.body.classList.add('discord-activity');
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

function confirmShare({ title, channelName }, message) {
  document.getElementById('share-title').textContent = title;
  document.getElementById('share-channel').textContent = 'Post to #' + channelName;
  document.getElementById('share-message').textContent = message;
  return new Promise(resolve => {
    const cancel = document.getElementById('share-cancel');
    const post = document.getElementById('share-post');
    preview.returnValue = '';
    cancel.onclick = () => preview.close();
    post.onclick = () => preview.close('post');
    preview.showModal();
    const expired = setTimeout(() => preview.close(), 100_000);
    preview.addEventListener('close', () => {
      clearTimeout(expired);
      resolve(preview.returnValue === 'post');
    }, { once: true });
  });
}

function openGame({ site: id, grant, profile, shareToken }, revision) {
  if (!siteId(id) || !grant) throw new Error('This Imprint couldn’t be opened. Try again from Discord.');
  const url = new URL('/_game/' + id + '/', location.origin);
  if (validVersion(revision)) url.pathname += 'v/' + revision + '/';
  url.hash = new URLSearchParams({ imp: grant, ...(shareToken ? { share: '1' } : {}) }).toString();
  launch = { grant, profile, shareToken };
  showLoading('Opening Imprint…');
  game.dataset.loading = '';
  game.addEventListener('load', () => {
    delete game.dataset.loading;
    launcher.hidden = true;
  }, { once: true });
  game.src = url;
  game.hidden = false;
}

function showLoading(message) {
  status.textContent = message;
  spinner.hidden = false;
  button.hidden = true;
}

function showError(error) {
  status.textContent = error.message;
  spinner.hidden = true;
}

function requireSignIn() {
  if (!siteId(site)) throw new Error('Open an Imprint from Discord.');
  status.textContent = 'Sign in with Discord to open this Imprint.';
  spinner.hidden = true;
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
  showLoading('Signing in…');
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
  const sharedSite = siteId(sdk.customId) ? sdk.customId : undefined;
  const session = await api('session', { entry: 'activity', code, site: sharedSite, instance: sdk.instanceId });
  await sdk.commands.authenticate({ access_token: session.accessToken });
  openGame(session);
}

button.addEventListener('click', async () => {
  button.disabled = true;
  try { await signIn(); } catch (error) {
    showError(error);
    button.disabled = false;
  }
});

try {
  config = await api('config');
  await (embedded ? activityGame() : webGame());
} catch (error) {
  showError(error);
}
