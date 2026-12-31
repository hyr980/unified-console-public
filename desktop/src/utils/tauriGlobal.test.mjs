import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  getTauriEventListen,
  getTauriInvoke,
  isTauriDesktop,
} from './tauriGlobal.ts';

test('browser / server previews have no native invocation or event listener', (t) => {
  assert.equal(isTauriDesktop(), false);
  assert.equal(getTauriInvoke(), null);
  assert.equal(getTauriEventListen(), null);
  globalThis.window = {};
  t.after(() => { delete globalThis.window; });
  assert.equal(isTauriDesktop(), false);
  assert.equal(getTauriInvoke(), null);
  assert.equal(getTauriEventListen(), null);
});

test('official APIs reach mock IPC and events without window.__TAURI__', async (t) => {
  const calls = [];
  let callback;
  globalThis.window = globalThis;
  globalThis.isTauri = true;
  globalThis.__TAURI_INTERNALS__ = {
    invoke: async (cmd, args) => {
      calls.push([cmd, args]);
      return cmd === 'plugin:event|listen' ? 99 : 'ok';
    },
    transformCallback: (cb) => {
      callback = cb;
      return 7;
    },
  };
  globalThis.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener: (event, eventId) => calls.push(['unregistered', { event, eventId }]),
  };
  t.after(() => {
    delete globalThis.__TAURI_EVENT_PLUGIN_INTERNALS__;
    delete globalThis.__TAURI_INTERNALS__;
    delete globalThis.isTauri;
    delete globalThis.window;
  });

  assert.equal(globalThis.window.__TAURI__, undefined);
  assert.equal(isTauriDesktop(), true);
  const invoke = getTauriInvoke();
  assert.equal(await invoke('win_show'), 'ok');
  await invoke('win_set_tray_theme', { theme: 'dark' });
  await invoke('win_hide_tray_menu');
  await invoke('backend_request', { service: 'office', path: '/api/v2/events/ticket' });
  let payload;
  const unlisten = await getTauriEventListen()('uc-browser-state', (event) => { payload = event.payload; });
  callback({ payload: { url: 'https://example.invalid' } });
  assert.deepEqual(payload, { url: 'https://example.invalid' });
  await unlisten();
  assert.deepEqual(calls.map(([cmd]) => cmd), [
    'win_show', 'win_set_tray_theme', 'win_hide_tray_menu', 'backend_request',
    'plugin:event|listen', 'unregistered', 'plugin:event|unlisten',
  ]);
  assert.equal(calls[4][1].handler, 7);
  assert.equal(calls[6][1].eventId, 99);
});

test('CSP restricts desktop connects while preserving dynamic numeric loopback and Vite HMR', () => {
  const cfg = JSON.parse(readFileSync(new URL('../../src-tauri/tauri.conf.json', import.meta.url), 'utf8'));
  assert.equal(cfg.app.withGlobalTauri, false);
  const connect = (policy) => policy.split(';').map((part) => part.trim())
    .find((part) => part.startsWith('connect-src ')).split(/\s+/).slice(1);
  const prod = connect(cfg.app.security.csp);
  const dev = connect(cfg.app.security.devCsp);
  assert.ok(prod.includes('http://127.0.0.1:*'), 'Office configured port must not be hardcoded');
  assert.ok(prod.includes('ipc:') && prod.includes('http://ipc.localhost'));
  for (const host of ['https://api.github.com', 'https://github.com', 'https://release-assets.githubusercontent.com']) {
    assert.ok(prod.includes(host), 'official release metadata / checksum redirect must stay reachable');
  }
  assert.ok(!prod.includes('http://localhost:*') && !prod.some((src) => src.startsWith('ws')));
  assert.ok(!prod.includes('*') && !prod.includes('https:') && !prod.includes('http:'));
  assert.ok(dev.includes('ws://127.0.0.1:1420') && dev.includes('ws://localhost:1420'));
  assert.ok(!dev.includes('ws://127.0.0.1:*') && !dev.includes('ws://localhost:*'));
  const main = JSON.parse(readFileSync(new URL('../../src-tauri/capabilities/default.json', import.meta.url), 'utf8'));
  const tray = JSON.parse(readFileSync(new URL('../../src-tauri/capabilities/tray-menu.json', import.meta.url), 'utf8'));
  assert.deepEqual(main.windows, ['main']);
  assert.ok(main.permissions.includes('core:default') && main.permissions.includes('dialog:allow-open'));
  assert.deepEqual(tray.windows, ['tray-menu']);
  assert.deepEqual(tray.permissions, []);
});
