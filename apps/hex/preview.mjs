import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';

const assets = {
  '/': ['../home/public/index.html', 'text/html; charset=utf-8'],
  '/home.css': ['../home/public/home.css', 'text/css; charset=utf-8'],
  '/home.mjs': ['../home/public/home.mjs', 'text/javascript; charset=utf-8'],
  '/hex/': ['public/index.html', 'text/html; charset=utf-8'],
  '/hex/viewer.css': ['public/viewer.css', 'text/css; charset=utf-8'],
  '/imp-inter-latin.woff2': ['../../packages/ui/imp-inter-latin.woff2', 'font/woff2'],
  '/imp-block-latin.woff2': ['../../packages/ui/imp-block-latin.woff2', 'font/woff2'],
  '/imp-round-latin.woff2': ['../../packages/ui/imp-round-latin.woff2', 'font/woff2'],
  '/imp-book-latin.woff2': ['../../packages/ui/imp-book-latin.woff2', 'font/woff2'],
  '/imp-pixel-latin.woff2': ['../../packages/ui/imp-pixel-latin.woff2', 'font/woff2'],
  '/hex/viewer.mjs': ['public/viewer.mjs', 'text/javascript; charset=utf-8'],
  '/hex/imp-mark.svg': ['public/imp-mark.svg', 'image/svg+xml'],
  '/hex/chart-dark.svg': ['public/chart-dark.svg', 'image/svg+xml'],
  '/hex/chart-light.svg': ['public/chart-light.svg', 'image/svg+xml'],
  '/imp.css': ['../../packages/ui/imp.css', 'text/css; charset=utf-8'],
  '/imp-tokens.json': ['../../packages/ui/tokens.json', 'application/json'],
};
const port = Number(process.env.PORT || 4173);
createServer(async (request, response) => {
  const path = request.url.split('?')[0];
  if (path === '/hex') {
    response.writeHead(308, { location: '/hex/' }).end();
    return;
  }
  const asset = Object.hasOwn(assets, path) ? assets[path] : null;
  if (!asset || !['GET', 'HEAD'].includes(request.method)) {
    response.writeHead(404).end('Not found');
    return;
  }
  try {
    const body = await readFile(new URL(asset[0], import.meta.url));
    response.writeHead(200, {
      'content-type': asset[1], 'cache-control': 'no-store', 'x-robots-tag': 'noindex, nofollow',
      'x-content-type-options': 'nosniff', 'access-control-allow-origin': '*',
    }).end(request.method === 'HEAD' ? undefined : body);
  } catch {
    response.writeHead(500).end('Viewer asset unavailable');
  }
}).listen(port, '127.0.0.1', () => console.log('imp homepage and Hex: http://localhost:' + port + '/'));
