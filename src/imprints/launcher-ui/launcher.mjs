import { drawPoster, encodePoster } from '/poster.mjs';

const button = document.getElementById('sign-in');
const status = document.getElementById('status');
const frame = document.getElementById('imprint');
const activity = document.getElementById('activity');
const dock = document.getElementById('dock');
const home = document.getElementById('home');
const launcher = document.getElementById('launcher');
const preview = document.getElementById('share');
let launch;
let sharing = false;
let place;

function readNavigation(data) {
  if (!Array.isArray(data?.tabs) || data.tabs.length > 4 || data.tabs.length === 1) return;
  const tabs = [];
  for (const tab of data.tabs) {
    if (!tab || typeof tab.id !== 'string' || !/^[a-z][a-z0-9-]{0,23}$/.test(tab.id) || tabs.some(a => a.id === tab.id) ||
        typeof tab.label !== 'string' || !tab.label.trim() || Array.from(tab.label.trim()).length > 14 || /[\r\n\t]/.test(tab.label)) return;
    tabs.push({ id: tab.id, label: tab.label.trim() });
  }
  const active = data.active ?? tabs[0]?.id;
  if (tabs.length && !tabs.some(tab => tab.id === active)) return;
  return { tabs, active };
}

function face(url, name) {
  const mark = document.createElement('span');
  mark.className = 'face';
  mark.setAttribute('aria-hidden', 'true');
  mark.textContent = Array.from(name || '?')[0].toUpperCase();
  if (url) {
    const image = document.createElement('img');
    image.src = url;
    image.alt = '';
    image.onerror = () => image.remove();
    mark.append(image);
  }
  return mark;
}

// An Imprint's look colors its tile, the sheet it opens into and the frame around it if it chose one.
function dress(element, look) {
  for (const key of ['paper', 'ink']) {
    if (look) element.style.setProperty('--' + key, look[key]);
    else element.style.removeProperty('--' + key);
  }
  if (look) element.dataset.voice = look.voice;
  else delete element.dataset.voice;
}

function renderDock() {
  const current = launch;
  const focus = dock.contains(document.activeElement) ? document.activeElement.dataset.nav : null;
  const buttons = [];
  const add = (id, label, select) => {
    const button = document.createElement('button');
    button.type = 'button';
    button.dataset.nav = id;
    button.onclick = select;
    if (label) {
      const text = document.createElement('span');
      text.textContent = label;
      button.append(text);
    }
    buttons.push(button);
    return button;
  };
  if (current?.back) {
    const button = add('/', null, closeImprint);
    button.setAttribute('aria-label', 'Back to ' + place.name);
    button.append(face(place.icon, place.name));
  }
  for (const tab of current?.navigation?.tabs ?? []) {
    const button = add(tab.id, tab.label, () => current.navPort.postMessage(tab.id));
    if (tab.id === current.navigation.active) button.setAttribute('aria-current', 'page');
  }
  dock.replaceChildren(...buttons);
  dock.hidden = !buttons.length;
  if (focus) buttons.find(button => button.dataset.nav === focus)?.focus({ preventScroll: true });
}

// Grow a tile into the page it opens, and shrink it back. Without support or with reduced motion, just switch.
async function morph(from, change) {
  if (!document.startViewTransition || matchMedia('(prefers-reduced-motion: reduce)').matches) return void change();
  from?.classList.add('sheet');
  let to;
  const transition = document.startViewTransition(() => {
    from?.classList.remove('sheet');
    to = change();
    to?.classList.add('sheet');
  });
  await transition.finished.catch(() => {});
  to?.classList.remove('sheet');
}

window.addEventListener('message', async event => {
  // The Imprint has an opaque origin. Check its frame and grant before accepting a private port.
  if (!launch || event.source !== frame.contentWindow || event.origin !== 'null' ||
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
      const card = await api('share', { action: 'preview', token, message });
      const poster = await drawPoster(card, await artwork(event.data.art) ?? await artwork(card.image.path));
      if (launch !== current) return port.postMessage({ shared: false });
      const nonce = fresh().slice(0, 22);
      const shared = await confirmShare(card, poster, async () => {
        if (launch !== current) throw new Error('This Imprint was closed.');
        await api('share', { action: 'post', token, channel: card.channel, message, nonce, poster: await encodePoster(poster) });
      });
      port.postMessage({ shared });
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
let imprint = page.searchParams.get('imprint');
let version = page.searchParams.get('v');
let server = page.searchParams.get('server');
const serverSlug = value => /^[a-z0-9](?:[a-z0-9-]{0,38}[a-z0-9])?$/.test(value || '');
const target = () => server ? {server} : imprint ? {imprint, ...(validVersion(version) ? {v:version} : {})} : {};

const imprintId = (value) => /^[a-zA-Z0-9_-]{22}$/.test(value || '');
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

/// A picture from the page or a published file, or nothing when it can't be read.
async function artwork(source) {
  try {
    if (source instanceof Blob) return await createImageBitmap(source);
    if (typeof source !== 'string') return;
    const reply = await fetch(source);
    if (reply.ok) return await createImageBitmap(await reply.blob());
  } catch { /* The card is drawn without it. */ }
}

/// Shows the card and posts it when the player says so. A post that fails can be tried again. True once posted.
function confirmShare({ title, channelName, headline, detail }, poster, send) {
  const [picture, about, said, cancel, post] = ['poster', 'message', 'status', 'cancel', 'post'].map(id => document.getElementById('share-' + id));
  document.getElementById('share-channel').textContent = 'Share to #' + channelName;
  picture.setAttribute('aria-label', headline ? title + ': ' + headline : title);
  picture.replaceChildren(poster);
  about.textContent = detail ?? '';
  about.hidden = !detail;
  said.hidden = true;
  post.textContent = 'Post';
  cancel.disabled = post.disabled = false;
  return new Promise(resolve => {
    let busy = false;
    let shared = false;
    const expired = setTimeout(() => preview.close(), 100_000);
    cancel.onclick = () => preview.close();
    preview.oncancel = event => { if (busy) event.preventDefault(); };
    post.onclick = async () => {
      busy = cancel.disabled = post.disabled = true;
      said.hidden = true;
      post.textContent = 'Posting…';
      try {
        await send();
        shared = true;
        post.textContent = 'Posted';
        setTimeout(() => preview.close(), 900);
      } catch (error) {
        said.textContent = error.message || 'Could not share in Discord.';
        said.hidden = false;
        post.textContent = 'Try again';
        cancel.disabled = post.disabled = false;
      }
      busy = false;
    };
    preview.addEventListener('close', () => {
      clearTimeout(expired);
      resolve(shared);
    }, { once: true });
    preview.showModal();
  });
}

function showSheet(title, look) {
  dress(launcher, look);
  document.getElementById('launcher-title').textContent = title ?? '';
  showLoading('Opening…');
  home.hidden = true;
  launcher.hidden = false;
}

function openImprint({ imprint: id, grant, profile, shareToken, title, look }, revision, back, shown) {
  if (!imprintId(id) || !grant) throw new Error('This Imprint couldn’t be opened. Try again from Discord.');
  const url = new URL('/_imprint/' + id + '/', location.origin);
  if (validVersion(revision)) url.pathname += 'v/' + revision + '/';
  url.hash = new URLSearchParams({ imp: grant, nav: '1', ...(shareToken ? { share: '1' } : {}) }).toString();
  const current = launch = { grant, profile, shareToken, back };
  dress(activity, look);
  if (!shown) showSheet(title, look);
  if (title) frame.title = title;
  frame.dataset.loading = '';
  frame.onload = async () => {
    frame.onload = null;
    await shown;
    if (launch !== current) return;
    delete frame.dataset.loading;
    launcher.hidden = true;
    frame.focus();
  };
  frame.src = url;
  frame.hidden = false;
  renderDock();
}

function closeImprint() {
  if (!launch?.back) return;
  const { back, navPort } = launch;
  launch = null;
  navPort?.close();
  frame.onload = null;
  back(() => {
    frame.hidden = true;
    frame.removeAttribute('src');
    launcher.hidden = true;
    dress(activity);
    renderDock();
  });
}

function showLoading(message) {
  status.textContent = message;
  launcher.dataset.waiting = '';
  button.hidden = true;
}

function showError(error) {
  status.textContent = error.message;
  delete launcher.dataset.waiting;
}

function requireSignIn() {
  // Only a sign-in that was started from /login itself has nothing to open.
  if (page.pathname !== '/oauth/callback' && !(serverSlug(server) || imprintId(imprint))) throw new Error('Open an Imprint from Discord.');
  status.textContent = server ? 'Sign in with Discord to see your server’s library.' : 'Sign in with Discord to continue.';
  delete launcher.dataset.waiting;
  button.href = '/login?' + new URLSearchParams(target());
  button.target = '_top';
  button.hidden = false;
}

async function signIn() {
  const state = fresh();
  const verifier = fresh();
  sessionStorage.setItem('launcher.oauth', JSON.stringify({ state, verifier, imprint, version, server }));
  const challenge = b64(new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier))));
  const url = new URL('https://discord.com/oauth2/authorize');
  url.search = new URLSearchParams({
    client_id: config.application, redirect_uri: config.redirect, response_type: 'code',
    scope: 'identify', state, code_challenge: challenge, code_challenge_method: 'S256',
  });
  location.assign(url);
}

async function webLibrary() {
  if (!serverSlug(server)) throw new Error('Open this library from its server link.');
  let view;
  try {
    view = await api('library', {server});
  } catch (error) {
    if (error.status !== 401) throw error;
    requireSignIn();
    return;
  }
  showHome(view);
}

// Two weeks of quiet moves an Imprint from the table to the shelf, unless the table would look bare.
const QUIET = 14 * 24 * 60 * 60 * 1000;

function showHome({ server: identity, imprints }, actions) {
  const table = document.getElementById('table');
  const shelf = document.getElementById('shelf');
  const error = document.getElementById('home-error');
  const focus = home.contains(document.activeElement) ? document.activeElement.dataset.imprint : null;
  place = identity?.name ? identity : { name: 'Home' };
  document.getElementById('server-name').textContent = place.name;
  document.getElementById('server-icon').replaceChildren(face(place.icon, place.name));
  document.getElementById('home-empty').hidden = imprints.length > 0;
  const fresh = imprints.filter((item, index) => index < 4 || Date.now() - item.updated < QUIET);

  async function open(item, name, element) {
    if (launch) return;
    error.hidden = true;
    if (!item.activity) {
      try {
        await actions.external(item.url);
      } catch {
        error.textContent = 'Couldn’t open ' + name + '.';
        error.hidden = false;
      }
      return;
    }
    const scroll = home.scrollTop;
    const at = () => home.querySelector('[data-imprint="' + item.id + '"]');
    const back = async hide => {
      await morph(launcher.hidden ? frame : launcher, () => {
        hide();
        home.hidden = false;
        home.scrollTop = scroll;
        at()?.focus({ preventScroll: true });
        return at();
      });
      actions.refresh?.();
    };
    const opening = launch = { back };
    const shown = morph(element, () => {
      showSheet(name, item.look);
      renderDock();
      return launcher;
    });
    try {
      const session = await actions.play(item.id);
      await shown;
      if (launch === opening) openImprint({ ...session, title: name }, undefined, back, shown);
    } catch (failure) {
      await shown;
      if (launch !== opening) return;
      closeImprint();
      error.textContent = failure.message || 'Couldn’t open ' + name + '.';
      error.hidden = false;
      home.scrollTop = 0;
    }
  }

  function tile(item, small) {
    const name = item.title || item.name.replaceAll('-', ' ');
    const row = document.createElement('li');
    const element = document.createElement(actions ? 'button' : 'a');
    element.dataset.imprint = item.id ?? item.name;
    element.className = small ? 'small' : 'tile';
    dress(element, item.look);
    if (actions) {
      element.type = 'button';
      element.onclick = () => open(item, name, element);
    } else {
      element.href = item.url;
      element.target = '_top';
    }
    const art = document.createElement('span');
    art.className = 'art';
    const image = document.createElement('img');
    image.src = item.cover;
    image.alt = '';
    image.decoding = 'async';
    image.onerror = () => image.remove();
    art.append(image);
    element.append(art);
    const line = (kind, text) => {
      const part = document.createElement('span');
      part.className = kind;
      part.textContent = text;
      element.append(part);
      return part;
    };
    if (small) line('name', name);
    else {
      const words = document.createElement('span');
      words.className = 'words';
      words.append(line('say', item.tile?.text || name));
      const about = item.tile ? name : item.summary;
      if (about) {
        const part = line(item.tile ? 'who' : 'about', about);
        if (item.tile?.face) part.prepend(face(item.tile.face));
        words.append(part);
      }
      element.append(words);
    }
    row.append(element);
    return row;
  }

  // One big tile, then half, half, wide. A short last group stretches, so no layout leaves a hole.
  table.replaceChildren(...fresh.map((item, index) => {
    const row = tile(item);
    const group = Math.floor((index - 1) / 3);
    const left = fresh.length - 1 - group * 3;
    if (index === 0) row.className = fresh.length === 1 ? 'big only' : 'big';
    else if (left < 3) row.className = (left === 1 ? 'last-one' : 'last-two') + (group === 0 ? ' beside' : '');
    else if (index % 3 === 0) row.className = 'wide';
    return row;
  }));
  shelf.replaceChildren(...imprints.filter(item => !fresh.includes(item)).map(item => tile(item, true)));
  shelf.hidden = !shelf.children.length;
  if (launch) return;
  home.hidden = false;
  launcher.hidden = true;
  renderDock();
  if (focus) home.querySelector('[data-imprint="' + focus + '"]')?.focus({ preventScroll: true });
}

function showPeople(people) {
  const here = document.getElementById('here');
  const names = people.map(person => person.nickname || person.global_name || person.username);
  document.getElementById('faces').replaceChildren(...people.slice(0, 3).map((person, index) => face(
    person.avatar && 'https://cdn.discordapp.com/avatars/' + person.id + '/' + person.avatar + '.png?size=64', names[index])));
  const rest = names.length - 2;
  const list = names.length < 3 ? names.join(' and ') : names.slice(0, 2).join(', ') + ' and ' + rest + ' more';
  here.textContent = list + (names.length === 1 ? ' is here' : ' are here');
  here.hidden = !names.length;
}

async function webEntry() {
  if (page.pathname === '/library') return webLibrary();
  if (page.pathname === '/embed') {
    if (!imprintId(imprint)) throw new Error('Open an Imprint from Discord.');
    try {
      openImprint(await api('resume', { imprint }), version);
    } catch (error) {
      if (error.status !== 401) throw error;
      requireSignIn();
    }
    return;
  }
  if (page.pathname === '/login') {
    if (window.top !== window) throw new Error('Open an Imprint from Discord.');
    showLoading('Connecting to Discord…');
    await signIn();
    return;
  }
  if (page.pathname !== '/oauth/callback') return requireSignIn();
  const params = page.searchParams;
  const pending = JSON.parse(sessionStorage.getItem('launcher.oauth') || 'null');
  sessionStorage.removeItem('launcher.oauth');
  imprint = imprintId(pending?.imprint) ? pending.imprint : null;
  version = validVersion(pending?.version) ? pending.version : null;
  server = serverSlug(pending?.server) ? pending.server : null;
  history.replaceState(null, '', '/login?' + new URLSearchParams(target()));
  requireSignIn();
  if (!pending || params.get('state') !== pending.state || !params.get('code')) {
    throw new Error('Sign-in didn’t finish. Try again.');
  }
  showLoading('Signing in…');
  try {
    const session = await api('session', { code: params.get('code'), verifier: pending.verifier,
      ...(server ? { entry: 'library', server } : imprint ? { entry: 'web', imprint } : { entry: 'browser' }) });
    location.replace(session.canonical + (version ? 'v/' + version + '/' : ''));
  } catch (error) {
    button.hidden = false;
    throw error;
  }
}

async function activityEntry() {
  const { DiscordSDK } = await import('/discord-sdk.mjs');
  const sdk = new DiscordSDK(config.application);
  await sdk.ready();
  const { code } = await sdk.commands.authorize({ client_id: config.application, response_type: 'code', scope: ['identify'], prompt: 'none' });
  if (!code) throw new Error('Discord didn’t authorize the Activity.');
  const shared = imprintId(sdk.customId) ? sdk.customId : undefined;
  const session = await api('session', { entry: 'activity', code, imprint: shared, instance: sdk.instanceId, server: sdk.guildId });
  const { user } = await sdk.commands.authenticate({ access_token: session.accessToken });
  if (!session.library) return openImprint(session);
  const input = { token: session.libraryToken, instance: sdk.instanceId };
  let view;
  try {
    view = await api('activity-library', input);
  } catch (error) {
    // Discord may not have populated the new instance's roster yet.
    if (error.status !== 403) throw error;
    await new Promise(resolve => setTimeout(resolve, 750));
    view = await api('activity-library', input);
  }
  const actions = {
    play: imprint => api('activity-library', { ...input, imprint }),
    external: url => sdk.commands.openExternalLink({ url }),
    // What someone just did may have changed a tile.
    refresh: () => api('activity-library', input).then(view => showHome(view, actions)).catch(() => {}),
  };
  showHome(view, actions);
  // Who else is in this Activity is a nicety: without it, home works the same.
  const people = ({ participants }) => showPeople(participants.filter(person => person.id !== user.id && !person.bot));
  sdk.subscribe('ACTIVITY_INSTANCE_PARTICIPANTS_UPDATE', people).catch(() => {});
  sdk.commands.getInstanceConnectedParticipants().then(people).catch(() => {});
}

try {
  config = embedded ? { application: discordApp } : page.pathname === '/login' ? await api('config') : undefined;
  await (embedded ? activityEntry() : webEntry());
} catch (error) {
  showError(error);
}
