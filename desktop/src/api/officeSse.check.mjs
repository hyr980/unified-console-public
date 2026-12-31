// Synthetic loopback acceptance of the real API facade and official IPC path.
// Run: node desktop/src/api/officeSse.check.mjs
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';

const bundle = await build({
  entryPoints: [fileURLToPath(new URL('./client.ts', import.meta.url))],
  write: false, bundle: true, platform: 'node', format: 'esm', logLevel: 'silent',
});
const api = await import(`data:text/javascript;base64,${Buffer.from(bundle.outputFiles[0].contents).toString('base64')}`);

for (const name of ['requestBackend', 'fetchMediaConfig', 'fetchGitRepos', 'fetchOfficeV2Workspaces',
  'fetchOfficeV2EventsTicket', 'subscribeOfficeV2Events', 'connectOfficeV2Events']) {
  assert.equal(typeof api[name], 'function', `client facade must retain ${name}`);
}
assert.equal(api.getOfficeV2EventsUrl(12345, 'legacy-secret'),
  'http://127.0.0.1:12345/api/v2/events');
assert.equal(api.getOfficeV2EventsUrl(), '/proxy/office/api/v2/events');

const decoded = [];
const parser = api.createOfficeSseDecoder(event => decoded.push(event));
parser.push(': comment\r\nevent: room_updated\r');
parser.push('\ndata: {"type":"room_updated",\r\ndata: "name":"test"}\r');
parser.push('\n\r');
parser.push('\nevent: lagged\rdata: {"type":"lagged","skipped":3}\r\r');
parser.finish();
assert.deepEqual(decoded.map(event => event.type), ['room_updated', 'lagged']);
assert.equal(decoded[0].name, 'test');

const sessions = new Set();
const seen = [];
const server = createServer((req, res) => {
  sessions.add(res);
  res.on('close', () => sessions.delete(res));
  const ticket = req.headers['x-sse-ticket'];
  seen.push({ url: req.url, ticket });
  assert.equal(req.url, '/api/v2/events');
  assert.ok(typeof ticket === 'string' && ticket.startsWith('synthetic-'));
  // First ticket is deliberately stale/consumed: verify reconnect fetches new one.
  if (seen.length === 1) {
    res.writeHead(401).end('synthetic expired ticket');
    return;
  }
  res.writeHead(200, { 'Content-Type': 'text/event-stream' });
  const data = Buffer.from('event: room_updated\r\ndata: {"type":"room_updated",\r\ndata: "name":"合成事件","room_id":"fixture"}\r\n\r\n', 'utf8');
  const splitUtf8 = data.indexOf(Buffer.from('合', 'utf8')) + 1;
  // Split CRLF, event fields, multi-line data and UTF-8 codepoint.
  const cr = data.indexOf(13) + 1;
  res.write(data.subarray(0, cr));
  setTimeout(() => {
    if (res.destroyed) return;
    res.write(data.subarray(cr, splitUtf8));
    setTimeout(() => {
      if (res.destroyed) return;
      res.write(data.subarray(splitUtf8));
      // EOF after the second connection should lead to another fresh ticket.
      if (seen.length === 2) res.end();
    }, 5);
  }, 5);
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const port = server.address().port;
const ipcCalls = [];
let issued = 0;
let configReads = 0;
globalThis.isTauri = true;
globalThis.window = {
  __TAURI_INTERNALS__: {
    invoke: async (cmd, args) => {
      ipcCalls.push({ cmd, args });
      if (cmd === 'get_instance_config') {
        configReads++;
        return { officePort: port };
      }
      assert.equal(cmd, 'backend_request');
      assert.equal(args.service, 'office');
      assert.equal(args.path, '/api/v2/events/ticket');
      assert.equal(args.method, 'POST');
      assert.equal(args.withInternalToken, true);
      return { ok: true, status: 200, data: { ok: true, ticket: `synthetic-${++issued}` } };
    },
  },
};

const events = [], connections = [];
let close;
try {
  close = api.connectOfficeV2Events(event => events.push(event), open => connections.push(open),
    { reconnectMs: 10 });
  const waitUntil = async (test, label) => {
    const deadline = Date.now() + 3000;
    while (!test()) {
      if (Date.now() > deadline) throw new Error(label);
      await new Promise(resolve => setTimeout(resolve, 5));
    }
  };
  await waitUntil(() => seen.length >= 3 && events.length >= 2, 'reconnect did not complete');
  assert.deepEqual(seen.map(item => item.ticket), ['synthetic-1', 'synthetic-2', 'synthetic-3']);
  assert.ok(seen.every(item => !item.url.includes('synthetic-')));
  assert.ok(events.every(ev => ev.name === '合成事件'));
  assert.ok(connections.includes(false) && connections.includes(true));
  assert.equal(configReads, 3, 'actual Tauri port is resolved again on each attempt');
  assert.equal(ipcCalls.filter(c => c.cmd === 'backend_request').length, 3);
  close();
  close = undefined;
  const attempts = seen.length;
  await new Promise(resolve => setTimeout(resolve, 80));
  assert.equal(seen.length, attempts, 'disposal must cancel stream and reconnect timer');
  console.log('officeSse real Fetch/header, parser boundaries, expiry/EOF reconnect, dynamic IPC port, disposal: PASS');
} finally {
  close?.();
  for (const res of sessions) res.destroy();
  server.closeAllConnections?.();
  await new Promise(resolve => server.close(resolve));
  delete globalThis.window;
  delete globalThis.isTauri;
}
