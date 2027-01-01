(() => {
  'use strict';
  if (window.imp) return;
  const version = document.currentScript?.dataset.version;
  const page = new URL(location.href);
  const parts = page.pathname.split('/');
  const base = parts.slice(0, 3).join('/');
  const api = new URL(base + '/_imp/', page);
  const fragment = new URLSearchParams(page.hash.slice(1));
  const grant = fragment.get('imp');
  let profile = null;
  const framed = grant && parts[1] === '_imprint' && window.parent !== window;
  const canShare = Boolean(framed && fragment.get('share') === '1' && /^\d+\.discordsays\.com$/.test(page.hostname));
  const canNavigate = Boolean(framed && fragment.get('nav') === '1');
  let navPort, onSelect, navIds = [];

  if (framed) {
    const channel = new MessageChannel();
    channel.port1.onmessage = ({ data }) => {
      const next = data && typeof data.displayName === 'string' && typeof data.username === 'string'
        ? Object.freeze({
          displayName: data.displayName,
          username: data.username,
          avatarUrl: typeof data.avatarUrl === 'string' && data.avatarUrl.startsWith(base + '/_imp/avatar/') &&
            /^[A-Za-z0-9_-]{43}$/.test(data.avatarUrl.slice((base + '/_imp/avatar/').length)) ? data.avatarUrl : null
        })
        : null;
      if (!profile && !next) return;
      profile = next;
      window.dispatchEvent(new Event('imp:profile'));
    };
    // Use the document URL's origin (not the sandbox's opaque security origin).
    window.parent.postMessage({ type: 'imp:profile', grant }, page.origin, [channel.port2]);
  }

  async function state(op, key, value) {
    if (!grant) throw new Error('Open this Imprint from Discord to use shared state');
    const reply = await fetch(new URL('state', api), {
      method: 'POST',
      credentials: 'omit',
      headers: { authorization: 'Bearer ' + grant, 'content-type': 'application/json' },
      body: JSON.stringify({ op, key, value })
    });
    if (!reply.ok) {
      const why = await reply.text();
      // Pages often catch this and carry on, so a save that never works would go unseen.
      if (reply.status < 500 && reply.status !== 401) report(`imp ${op}${key ? ' ' + key : ''}: ${why}`);
      throw new Error(why);
    }
    return reply.json();
  }

  // The launcher draws the picture into the card. A canvas that can't be read leaves the cover.
  const picture = canvas => new Promise(resolve => {
    try { canvas.toBlob(resolve, 'image/png'); } catch { resolve(null); }
  });

  async function share(fields = {}) {
    if (!canShare) throw new Error('Open this Imprint as a Discord Activity to share it.');
    if (navigator.userActivation && !navigator.userActivation.isActive) throw new Error('Use the Share button to open the preview.');
    if (!fields || typeof fields !== 'object' || Array.isArray(fields) ||
        Object.keys(fields).some(key => !['headline', 'detail', 'image', 'action'].includes(key))) throw new Error('Use a short share card.');
    const card = {
      title: document.title.trim().replace(/\s+/g, ' ').slice(0, 100),
      ...fields,
      version: Number(version),
    };
    let art;
    if (card.image instanceof HTMLCanvasElement) {
      art = await picture(card.image) ?? undefined;
      delete card.image;
    }
    return new Promise((resolve, reject) => {
      const channel = new MessageChannel();
      const close = () => { clearTimeout(timer); channel.port1.close(); };
      const timer = setTimeout(() => { close(); reject(new Error('The share didn’t finish.')); }, 120_000);
      channel.port1.onmessage = ({ data }) => {
        close();
        if (typeof data?.error === 'string') reject(new Error(data.error));
        else resolve(data?.shared === true);
      };
      window.parent.postMessage({ type: 'imp:share', grant, message: card, art }, page.origin, [channel.port2]);
    });
  }

  function navigation(options) {
    if (!canNavigate) return;
    const tabs = options?.tabs.map(({ id, label }) => ({ id, label })) ?? [];
    onSelect = options?.onSelect;
    navIds = tabs.map(tab => tab.id);
    if (!navPort) {
      if (!options) return;
      const channel = new MessageChannel();
      navPort = channel.port1;
      navPort.onmessage = ({ data }) => {
        if (typeof data === 'string' && navIds.includes(data)) onSelect?.(data);
      };
      window.parent.postMessage({ type: 'imp:navigation', grant }, page.origin, [channel.port2]);
    }
    navPort.postMessage({ tabs, active: options?.active });
  }

  window.imp = Object.freeze({
    me: grant ? (grant.split('.')[1] || null) : null,
    get profile() { return profile; },
    get: key => state('get', key),
    set: (key, value) => state('set', key, value),
    list: () => state('list'),
    loadProgress: () => state('load_progress'),
    saveProgress: value => state('save_progress', undefined, value),
    tile: text => state('tile', undefined, text ?? null),
    canNavigate,
    navigation,
    canShare,
    share
  });

  let last = 0;
  function report(error) {
    if (!version || !error || Date.now() - last < 60_000) return;
    last = Date.now();
    let message = String(error);
    if (grant) message = message.replaceAll(grant, '[player link]');
    // Use a simple no-credentials POST from the page's opaque origin. No stack, page address or query is sent.
    fetch(new URL('error/' + version, api), {
      method: 'POST',
      credentials: 'omit',
      keepalive: true,
      body: JSON.stringify({ message: message.slice(0, 240) })
    }).catch(() => {});
  }
  // A file that doesn't load raises an error on its own element, which only a capturing listener hears.
  addEventListener('error', e => {
    if (e.target === window) return report(e.error?.message ?? e.message);
    let url;
    try { url = new URL(e.target.src || e.target.href?.baseVal || e.target.href, page); } catch { return; }
    if (/^https?:$/.test(url.protocol) && !url.pathname.includes('/_imp/')) report('Didn’t load: ' + (url.host === page.host ? '' : url.host) + url.pathname);
  }, true);
  addEventListener('unhandledrejection', e => report(e.reason?.message || e.reason || 'Unhandled rejection'));
})();
