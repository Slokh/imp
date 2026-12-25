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
    const message = event.data.message;
    if (!launch.shareToken) throw new Error('Open this Imprint as a Discord Activity to share it.');
    if (navigator.userActivation && !navigator.userActivation.isActive) throw new Error('Use the Share button to open the preview.');
    if (sharing) throw new Error('A share is already open.');
    sharing = true;
    try {
      const token = launch.shareToken;
      const card = await api('discord-share', { action: 'preview', token, message });
      if (!await confirmShare(card)) {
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
let server = page.searchParams.get('server');
const serverSlug = value => /^[a-z0-9](?:[a-z0-9-]{0,38}[a-z0-9])?$/.test(value || '');
const target = () => server ? {server} : {site, ...(validVersion(version) ? {v:version} : {})};

const siteId = (value) => /^[a-zA-Z0-9_-]{22}$/.test(value || '');
const validVersion = (value) => /^[1-9][0-9]{0,9}$/.test(value || '') && Number(value) <= 2147483647;
const b64 = (bytes) => btoa(String.fromCharCode(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '');
const fresh = () => b64(crypto.getRandomValues(new Uint8Array(32)));

async function api(path, body) {
  const credentials = embedded ? 'omit' : 'same-origin';
  const result = await fetch('/api/' + path, body ? {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body), credentials,
  } : { credentials });
  if (!result.ok) {
    const error = new Error(await result.text());
    error.status = result.status;
    throw error;
  }
  return result.json();
}

function confirmShare({ title, channelName, headline, detail, image }) {
  document.getElementById('share-title').textContent = title;
  document.getElementById('share-channel').textContent = 'Post to #' + channelName;
  for (const [id, value] of [['share-headline', headline], ['share-message', detail]]) {
    const element = document.getElementById(id);
    element.textContent = value ?? '';
    element.hidden = !value;
  }
  const artwork = document.getElementById('share-image');
  artwork.removeAttribute('src');
  artwork.hidden = !image;
  if (image) {
    artwork.alt = image.alt;
    artwork.src = image.path;
  }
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
  if (!(serverSlug(server) || siteId(site))) throw new Error('Open an Imprint from Discord.');
  status.textContent = server ? 'Sign in with Discord to see this server’s Imprints.' : 'Sign in with Discord to open this Imprint.';
  spinner.hidden = true;
  button.href = '/login?' + new URLSearchParams(target());
  button.target = '_top';
  button.hidden = false;
}

async function signIn() {
  const state = fresh();
  const verifier = fresh();
  sessionStorage.setItem('arcade.oauth', JSON.stringify({ state, verifier, site, version, server }));
  const challenge = b64(new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier))));
  const url = new URL('https://discord.com/oauth2/authorize');
  url.search = new URLSearchParams({
    client_id: config.application, redirect_uri: config.redirect, response_type: 'code',
    scope: 'identify', state, code_challenge: challenge, code_challenge_method: 'S256',
  });
  location.assign(url);
}

async function webCatalog() {
  document.getElementById('launcher-title').textContent = 'Server Imprints';
  if (!serverSlug(server)) throw new Error('Open this catalog from its server link.');
  let view;
  try {
    view = await api('catalog', {server});
  } catch (error) {
    if (error.status !== 401) throw error;
    requireSignIn();
    return;
  }
  showCatalog(view.imprints);
}

function showCatalog(items, play) {
  const catalog = document.getElementById('catalog');
  const list = document.getElementById('imprints');
  const error = document.getElementById('catalog-error');
  document.getElementById('catalog-title').textContent = play ? 'Server Games' : 'Server Imprints';
  document.getElementById('catalog-empty').textContent = play ? 'No games to show yet.' : 'No Imprints to show yet.';
  list.replaceChildren();
  for (const item of items) {
    const name = item.name.replaceAll('-', ' ');
    if (play) {
      const row = document.createElement('li');
      const title = document.createElement('span');
      title.textContent = name;
      const open = document.createElement('button');
      open.className = 'imp-button';
      open.type = 'button';
      open.textContent = 'Play';
      open.setAttribute('aria-label', 'Play ' + name);
      open.onclick = async () => {
        const buttons = [...list.querySelectorAll('button')];
        buttons.forEach(button => { button.disabled = true; });
        error.hidden = true;
        try {
          await play(item.id);
          catalog.hidden = true;
        } catch (failure) {
          error.textContent = failure.message || 'This game couldn’t be opened.';
          error.hidden = false;
          buttons.forEach(button => { button.disabled = false; });
        }
      };
      row.append(title, open);
      list.append(row);
      continue;
    }
    const row = document.createElement('li');
    const link = document.createElement('a');
    link.className = 'imp-link';
    link.href = item.url;
    link.target = '_top';
    link.textContent = name;
    const type = document.createElement('span');
    type.className = 'imp-label';
    type.textContent = item.activity ? 'Activity' : 'Website';
    row.append(link, type);
    list.append(row);
  }
  document.getElementById('catalog-empty').hidden = items.length !== 0;
  catalog.hidden = false;
  launcher.hidden = true;
}

async function webGame() {
  if (page.pathname === '/catalog') return webCatalog();
  if (page.pathname === '/embed') {
    if (!siteId(site)) throw new Error('Open an Imprint from Discord.');
    try {
      openGame(await api('resume', { site }), version);
    } catch (error) {
      if (error.status !== 401) throw error;
      requireSignIn();
    }
    return;
  }
  if (page.pathname === '/login') {
    if (!(serverSlug(server) || siteId(site)) || window.top !== window) throw new Error('Open an Imprint from Discord.');
    showLoading('Connecting to Discord…');
    await signIn();
    return;
  }
  if (page.pathname !== '/oauth/callback') return requireSignIn();
  const params = page.searchParams;
  const pending = JSON.parse(sessionStorage.getItem('arcade.oauth') || 'null');
  sessionStorage.removeItem('arcade.oauth');
  site = siteId(pending?.site) ? pending.site : null;
  version = validVersion(pending?.version) ? pending.version : null;
  server = serverSlug(pending?.server) ? pending.server : null;
  history.replaceState(null, '', site || server ? '/login?' + new URLSearchParams(target()) : '/');
  requireSignIn();
  if (!pending || params.get('state') !== pending.state || !params.get('code')) {
    throw new Error('Sign-in didn’t finish. Try again.');
  }
  showLoading('Signing in…');
  try {
    const session = await api('session', { code: params.get('code'), verifier: pending.verifier,
      ...(server ? { entry: 'catalog', server } : { entry: 'web', site }) });
    if (!session.canonical) {
      // A callback that was already in flight on the older browser hostname.
      openGame(session, version);
      return;
    }
    location.replace(session.canonical + (version ? 'v/' + version + '/' : ''));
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
  if (!session.hub) return openGame(session);
  const input = { token: session.accessToken, instance: sdk.instanceId };
  let view;
  try {
    view = await api('activity-hub', input);
  } catch (error) {
    // Discord may not have populated the new instance's roster yet.
    if (error.status !== 403) throw error;
    await new Promise(resolve => setTimeout(resolve, 750));
    view = await api('activity-hub', input);
  }
  showCatalog(view.imprints, async site => {
    const game = await api('activity-hub', { ...input, site });
    launcher.hidden = false;
    openGame(game);
  });
}


try {
  config = await api('config');
  await (embedded ? activityGame() : webGame());
} catch (error) {
  showError(error);
}
