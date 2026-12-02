import { readFile, unlink } from 'node:fs/promises';
import { renameSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { pathToFileURL } from 'node:url';

const [root, selected, stop, mode] = process.argv.slice(2);
const outcome = join(dirname(stop), 'vite.result');
const closed = join(dirname(stop), 'vite.closed');
const publish = (path, value) => {
  writeFileSync(path + '.new', value);
  renameSync(path + '.new', path);
};
const { createServer } = await import(pathToFileURL(join(root, 'node_modules/vite/dist/node/index.js')));
const tabs = new Set();
let lastClose = 0;
const tabLifetime = {
  name: 'cnl-interface-tab-lifetime',
  configureServer(server) {
    server.middlewares.use('/__cnl_interface_tab', (request, response) => {
      const url = new URL(request.url, 'http://127.0.0.1:' + selected);
      const id = url.searchParams.get('id');
      const event = url.searchParams.get('event');
      if (request.method !== 'POST' || request.headers.origin !== url.origin
          || !/^[a-f0-9-]{36}$/.test(id ?? '') || !['open', 'close'].includes(event)) {
        response.statusCode = 400;
      } else {
        if (event === 'open') tabs.add(id);
        if (event === 'close' && tabs.delete(id)) lastClose = Date.now();
        response.statusCode = 204;
      }
      response.end();
    });
  },
  transformIndexHtml() {
    return [{
      tag: 'script',
      injectTo: 'head-prepend',
      children: `
        let cnlTab;
        const cnlReportTab = (event) => navigator.sendBeacon('/__cnl_interface_tab?id=' + cnlTab + '&event=' + event);
        const cnlRegisterTab = () => { cnlTab = crypto.randomUUID(); cnlReportTab('open'); };
        cnlRegisterTab();
        addEventListener('pageshow', (event) => { if (event.persisted) cnlRegisterTab(); });
        addEventListener('pagehide', () => cnlReportTab('close'));
      `,
    }];
  },
};
const server = await createServer({
  root,
  plugins: [tabLifetime],
  server: { host: '127.0.0.1', port: Number(selected), strictPort: true },
});
const hasClients = () => tabs.size > 0 || server.ws.clients.size > 0;
let stopRequested = false;
try {
  await server.listen();
  console.log('CIRNET_VITE_READY=http://127.0.0.1:' + selected);
  for (;;) {
    try {
      const guarded = JSON.parse(await readFile(stop, 'utf8'));
      await unlink(stop);
      if (guarded && (hasClients() || Date.now() - lastClose < 5000)) {
        publish(outcome, 'busy\n');
      } else {
        stopRequested = true;
        break;
      }
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
    if (mode === 'desktop' && lastClose && !hasClients() && Date.now() - lastClose >= 5000) {
      lastClose = 0;
      publish(closed, '');
    }
    await new Promise(resolve => setTimeout(resolve, 200));
  }
} finally {
  // The dev server owns no lab data. Bound local Vite cleanup independently of
  // the native launcher's safety-critical Remote and Hardware shutdown.
  const deadline = setTimeout(() => {
    publish(outcome, 'timed out\n');
    process.exit(1);
  }, 10000);
  try {
    await server.close();
    publish(outcome, 'clean\n');
    if (stopRequested) process.exit(0);
  } catch (error) {
    publish(outcome, 'failed\n');
    console.error(error);
    process.exit(1);
  } finally {
    clearTimeout(deadline);
  }
}
