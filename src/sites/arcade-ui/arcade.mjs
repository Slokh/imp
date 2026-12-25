const button = document.getElementById('sign-in');
const status = document.getElementById('status');
const game = document.getElementById('game');
const activity = document.getElementById('activity');
const dock = document.getElementById('activity-dock');
const launcher = document.getElementById('launcher');
const spinner = document.getElementById('spinner');
const preview = document.getElementById('share-preview');
let launch;
let sharing = false;
const icons = {
  back: 'm15 5-7 7 7 7',
  play: 'M8 5l12 7L8 19z',
  list: 'M5 6h14M5 12h14M5 18h14',
  chart: 'M4 20h16M6 17v-5m6 5V5m6 12V9',
  book: 'M12 6v14M4 5h5l3 1 3-1h5v13h-5l-3 2-3-2H4z',
  spark: 'M12 2l2.3 7.7L22 12l-7.7 2.3L12 22l-2.3-7.7L2 12l7.7-2.3z',
};

function readNavigation(data) {
  if (!Array.isArray(data?.tabs) || data.tabs.length > 4 || data.tabs.length === 1) return;
  const tabs = [];
  for (const tab of data.tabs) {
    if (!tab || typeof tab.id !== 'string' || !/^[a-z][a-z0-9-]{0,23}$/.test(tab.id) || tabs.some(a => a.id === tab.id) ||
        typeof tab.label !== 'string' || !tab.label.trim() || Array.from(tab.label.trim()).length > 14 || /[\r\n\t]/.test(tab.label)) return;
    tabs.push({ id: tab.id, label: tab.label.trim(), icon: typeof tab.icon === 'string' && tab.icon !== 'back' && Object.hasOwn(icons, tab.icon) ? tab.icon : undefined });
  }
  const active = data.active ?? tabs[0]?.id;
  if (tabs.length && !tabs.some(tab => tab.id === active)) return;
  return { tabs, active };
}

function renderDock() {
  const current = launch;
  const focus = dock.contains(document.activeElement) ? document.activeElement.dataset.nav : null;
  const renderButton = ({ id, label, icon, select, active }) => {
    const button = document.createElement('button');
    button.type = 'button';
    button.dataset.nav = id;
    if (active) button.setAttribute('aria-current', 'page');
    if (icon) {
      const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      svg.setAttribute('viewBox', '0 0 24 24');
      svg.setAttribute('aria-hidden', 'true');
      const path = document.createElementNS(svg.namespaceURI, 'path');
      path.setAttribute('d', icons[icon]);
      svg.append(path);
      button.append(svg);
    }
    const text = document.createElement('span');
    text.textContent = label;
    button.append(text);
    button.onclick = select;
    return button;
  };
  const buttons = [];
  if (current?.back) buttons.push(renderButton({ id: '/', label: 'Back', icon: 'back', select: closeGame }));
  for (const tab of current?.navigation?.tabs ?? []) {
    buttons.push(renderButton({ ...tab, active: tab.id === current.navigation.active, select: () => current.navPort.postMessage(tab.id) }));
  }
  dock.replaceChildren(...buttons);
  dock.toggleAttribute('data-back-only', Boolean(current?.back) && buttons.length === 1);
  dock.hidden = !buttons.length || game.hidden;
  activity.classList.toggle('with-dock', !dock.hidden);
  if (focus) buttons.find(button => button.dataset.nav === focus)?.focus({ preventScroll: true });
}

window.addEventListener('message', async event => {
  // The game has an opaque origin. Check its frame and grant before accepting a private port.
  if (!launch || event.source !== game.contentWindow || event.origin !== 'null' ||
      !['imp:profile', 'imp:share', 'imp:navigation'].includes(event.data?.type) || event.data.grant !== launch.grant || event.ports.length !== 1) return;
  const port = event.ports[0];
  const current = launch;
  if (event.data.type === 'imp:navigation') {
    current.navPort?.close();
    current.navPort = port;
    port.onmessage = ({ data }) => {
      if (launch !== current) return;
      const navigation = readNavigation(data);
      if (!navigation) return;
      current.navigation = navigation;
      renderDock();
    };
    return;
  }
  try {
    if (event.data.type === 'imp:profile') {
      port.postMessage(launch.profile ?? null);
      return;
    }
    const message = event.data.message;
    if (!current.shareToken) throw new Error('Open this Imprint as a Discord Activity to share it.');
    if (navigator.userActivation && !navigator.userActivation.isActive) throw new Error('Use the Share button to open the preview.');
    if (sharing) throw new Error('A share is already open.');
    sharing = true;
    try {
      const token = current.shareToken;
      const card = await api('discord-share', { action: 'preview', token, message });
      if (launch !== current || !await confirmShare(card) || launch !== current) {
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
const discordApp = /^(\d+)\.discordsays\.com$/.exec(location.hostname)?.[1];
const embedded = Boolean(discordApp);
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

function openGame({ site: id, grant, profile, shareToken }, revision, back) {
  if (!siteId(id) || !grant) throw new Error('This Imprint couldn’t be opened. Try again from Discord.');
  const url = new URL('/_game/' + id + '/', location.origin);
  if (validVersion(revision)) url.pathname += 'v/' + revision + '/';
  url.hash = new URLSearchParams({ imp: grant, nav: '1', ...(shareToken ? { share: '1' } : {}) }).toString();
  launch = { grant, profile, shareToken, back };
  showLoading('Ready in a moment…');
  game.dataset.loading = '';
  game.onload = () => {
    delete game.dataset.loading;
    launcher.hidden = true;
    game.onload = null;
  };
  game.src = url;
  game.hidden = false;
  renderDock();
}

function closeGame() {
  if (!launch?.back) return;
  const { back, navPort } = launch;
  launch = null;
  navPort?.close();
  game.hidden = true;
  game.onload = null;
  game.removeAttribute('src');
  launcher.hidden = true;
  renderDock();
  back();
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
  status.textContent = server ? 'Sign in with Discord to see your server’s library.' : 'Sign in with Discord to continue.';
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

function showCatalog(items, play, openExternal) {
  const catalog = document.getElementById('catalog');
  const list = document.getElementById('imprints');
  const featured = document.getElementById('featured');
  const search = document.getElementById('catalog-search');
  const empty = document.getElementById('catalog-empty');
  const error = document.getElementById('catalog-error');
  const types = { game: 'Game', tool: 'Tool', guide: 'Guide', site: 'Site' };
  const labels = { game: 'Games', tool: 'Tools', guide: 'Guides', site: 'Sites' };
  let busy = false;
  document.getElementById('catalog-title').textContent = 'Library';
  document.getElementById('catalog-caption').textContent = 'Made by your server.';

  function tile(item, hero) {
    const name = item.title || item.name.replaceAll('-', ' ');
    const kind = Object.hasOwn(types, item.kind) ? item.kind : item.activity ? 'game' : 'site';
    const card = document.createElement(hero ? 'article' : 'li');
    card.className = 'store-card' + (hero ? ' store-feature' : '');
    card.dataset.kind = kind;
    const art = document.createElement('div');
    art.className = 'store-art';
    art.setAttribute('aria-hidden', 'true');
    const mark = document.createElement('span');
    mark.textContent = name.trim().split(/\s+/).slice(0, 2).map(word => Array.from(word)[0]).join('').toUpperCase();
    art.append(mark);
    if (item.cover) {
      const image = document.createElement('img');
      image.src = item.cover;
      image.alt = '';
      image.loading = hero ? 'eager' : 'lazy';
      image.decoding = 'async';
      image.onerror = () => image.remove();
      art.append(image);
    }
    const copy = document.createElement('div');
    copy.className = 'store-copy';
    const kicker = document.createElement('span');
    kicker.className = 'store-kicker';
    kicker.textContent = hero ? 'Recently updated · ' + types[kind] : types[kind];
    const title = document.createElement(hero ? 'h2' : 'h3');
    title.textContent = name;
    copy.append(kicker, title);
    if (item.summary) {
      const summary = document.createElement('p');
      summary.textContent = item.summary;
      copy.append(summary);
    }
    const action = document.createElement(play ? 'button' : 'a');
    action.className = 'imp-button store-action';
    const verb = item.activity ? 'Play' : 'Open';
    action.textContent = verb;
    action.setAttribute('aria-label', action.textContent + ' ' + name);
    if (play) {
      action.type = 'button';
      action.onclick = async () => {
        if (busy) return;
        busy = true;
        const buttons = [...catalog.querySelectorAll('button')];
        buttons.forEach(button => { button.disabled = true; });
        error.hidden = true;
        action.textContent = 'Opening…';
        try {
          if (item.activity) {
            const scroll = catalog.scrollTop;
            await play(item.id, name, () => {
              catalog.hidden = false;
              catalog.scrollTop = scroll;
              action.focus({ preventScroll: true });
            });
            catalog.hidden = true;
          } else {
            await openExternal(item.url);
          }
        } catch (failure) {
          error.textContent = failure.message || 'Couldn’t open this item.';
          error.hidden = false;
        } finally {
          action.textContent = verb;
          buttons.forEach(button => { button.disabled = false; });
          busy = false;
        }
      };
    } else {
      action.href = item.url;
      action.target = '_top';
    }
    card.append(art, copy, action);
    return card;
  }
  function render() {
    const query = search.value.toLowerCase().trim();
    const matched = items.filter(item => [item.title, item.name, item.summary, labels[item.kind]]
      .some(text => text?.toLowerCase().includes(query)));
    const hero = query || matched.length < 2 ? null : matched[0];
    featured.replaceChildren(...(hero ? [tile(hero, true)] : []));
    featured.hidden = !hero;
    list.replaceChildren(...matched.filter(item => item !== hero).map(item => tile(item, false)));
    empty.textContent = query ? 'No matches.' : 'Nothing here yet.';
    empty.hidden = matched.length !== 0;
  }
  search.oninput = render;
  render();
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
  const input = { token: session.hubToken, instance: sdk.instanceId };
  let view;
  try {
    view = await api('activity-hub', input);
  } catch (error) {
    // Discord may not have populated the new instance's roster yet.
    if (error.status !== 403) throw error;
    await new Promise(resolve => setTimeout(resolve, 750));
    view = await api('activity-hub', input);
  }
  showCatalog(view.imprints, async (site, title, back) => {
    const game = await api('activity-hub', { ...input, site });
    document.getElementById('launcher-title').textContent = title;
    launcher.hidden = false;
    openGame(game, undefined, back);
  }, url => sdk.commands.openExternalLink({ url }));
}


try {
  config = embedded ? { application: discordApp } : page.pathname === '/login' ? await api('config') : undefined;
  await (embedded ? activityGame() : webGame());
} catch (error) {
  showError(error);
}
