(() => {
  'use strict';
  if (window.imp) return;
  const version = document.currentScript?.dataset.version;
  const page = new URL(location.href);
  const parts = page.pathname.split('/');
  const base = parts[1] === '_game' ? '/_game/' + parts[2] : '/' + parts[1];
  const api = new URL(base + '/_imp/', page);
  const fragment = new URLSearchParams(page.hash.slice(1));
  const grant = fragment.get('imp');

  async function state(op, key, value) {
    if (!grant) throw new Error('Open this site from Discord to use shared state');
    const reply = await fetch(new URL('state', api), {
      method: 'POST',
      credentials: 'omit',
      headers: { authorization: 'Bearer ' + grant, 'content-type': 'application/json' },
      body: JSON.stringify({ op, key, value })
    });
    if (!reply.ok) throw new Error(await reply.text());
    return reply.json();
  }

  window.imp = Object.freeze({
    me: grant ? (grant.split('.')[1] || null) : null,
    get: key => state('get', key),
    set: (key, value) => state('set', key, value),
    list: () => state('list')
  });

  let last = 0;
  function report(error) {
    if (!version || !error || Date.now() - last < 60_000) return;
    last = Date.now();
    let message = String(error);
    if (grant) message = message.replaceAll(grant, '[player link]');
    // Use a simple no-credentials POST from the page's opaque origin. No URL or stack is sent.
    fetch(new URL('error/' + version, api), {
      method: 'POST',
      credentials: 'omit',
      keepalive: true,
      body: JSON.stringify({ message: message.slice(0, 240) })
    }).catch(() => {});
  }
  addEventListener('error', e => report(e.error?.message ?? e.message));
  addEventListener('unhandledrejection', e => report(e.reason?.message || e.reason || 'Unhandled rejection'));
})();
