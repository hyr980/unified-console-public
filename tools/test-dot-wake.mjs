import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { classifyDotWake, createDotWake } = require('../backend/office/dot-wake.js');
const { createBridge } = require('../backend/office/bridge.js');
const dataLayer = require('../backend/office/data-layer.js');
const envelopeModule = require('../backend/office/envelope.js');
const membersModule = require('../backend/office/members.js');
const statusModule = require('../backend/office/status.js');
const dirsModule = require('../backend/office/dirs.js');
const logModule = require('../backend/office/log.js');

const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'dot-wake-test-'));

function waitFor(pred, timeoutMs = 3000) {
  const start = Date.now();
  return new Promise((resolve, reject) => {
    const tick = () => {
      if (pred()) return resolve();
      if (Date.now() - start > timeoutMs) return reject(new Error('waitFor timeout'));
      setTimeout(tick, 15);
    };
    tick();
  });
}

async function testClassifyFilters() {
  assert.deepEqual(
    classifyDotWake({ seq: 10, source: 'boss', type: 'chat.message', to: ['dot'] }),
    { wake: true, kind: 'direct' },
  );
  assert.deepEqual(
    classifyDotWake({ seq: 11, source: 'boss', type: 'chat.message', to: ['@all'] }),
    { wake: true, kind: 'all' },
  );
  // 排除项
  assert.equal(classifyDotWake({ seq: 12, source: 'boss', type: 'task.ack', to: ['dot'] }).wake, false);
  assert.equal(classifyDotWake({ seq: 13, source: 'system', type: 'task.status', to: ['dot'], data: { state: 'done' } }).wake, false);
  assert.equal(classifyDotWake({ seq: 14, source: 'dot', type: 'chat.message', to: ['dot'] }).wake, false);
  assert.equal(classifyDotWake({ seq: 15, source: 'bili', type: 'chat.message', to: ['dot'] }).wake, false);
  assert.equal(classifyDotWake({ seq: 16, source: 'system', id: 'maint-1', type: 'chat.message', to: ['dot'] }).wake, false);
  assert.equal(classifyDotWake({ seq: 17, source: 'system', type: 'chat.message', to: ['dot'], data: { kind: 'memory' } }).wake, false);
  assert.equal(classifyDotWake({ seq: 18, source: 'boss', type: 'chat.message', to: ['codex'], data: { text: '@Dot 看看' } }).wake, false);
}

async function testDefaultDisabled() {
  const dir = path.join(tmpRoot, 'disabled');
  fs.mkdirSync(dir, { recursive: true });
  const sent = [];
  const dw = createDotWake({
    dataDir: dir,
    sender: async (item) => { sent.push(item); return { messageId: 'm1' }; },
  });
  assert.equal(dw.getStatus().enabled, false);
  const res = dw.enqueue({ seq: 101, source: 'boss', type: 'chat.message', to: ['dot'] });
  assert.equal(res.queued, false);
  assert.equal(res.reason, 'disabled');
  assert.equal(sent.length, 0);
  dw.stop();
}

async function testRetryAndRestartResume() {
  const dir = path.join(tmpRoot, 'retry');
  fs.mkdirSync(dir, { recursive: true });

  let attempts = 0;
  const sent = [];
  const dw1 = createDotWake({
    dataDir: dir,
    enabled: true,
    retryDelaysMs: [20, 20],
    sender: async (item) => {
      attempts += 1;
      if (attempts <= 2) throw new Error('simulated-network-error');
      sent.push(item);
      return { messageId: `ok-${item.seq}` };
    },
  });

  const q1 = dw1.enqueue({ seq: 201, id: 'm-201', source: 'boss', type: 'chat.message', to: ['dot'] });
  assert.equal(q1.queued, true);
  // 幂等去重
  const dup = dw1.enqueue({ seq: 201, id: 'm-201', source: 'boss', type: 'chat.message', to: ['dot'] });
  assert.equal(dup.queued, false);
  assert.equal(dup.duplicate, true);

  await waitFor(() => sent.length === 1);
  assert.equal(attempts, 3);
  assert.equal(sent[0].subject, '[Dot Office Wake] #201');
  dw1.stop();

  // 模拟崩溃前一条 pending 已落盘，重启新实例自动续发
  const queueFile = path.join(dir, 'dot-wake-queue.json');
  const raw = JSON.parse(fs.readFileSync(queueFile, 'utf8'));
  raw.items.push({
    seq: 202,
    msgId: 'm-202',
    source: 'boss',
    kind: 'all',
    status: 'pending',
    attempts: 0,
    nextRetryAt: 0,
    lastError: '',
    createdAt: new Date().toISOString(),
  });
  fs.writeFileSync(queueFile, JSON.stringify(raw, null, 2), 'utf8');

  const resumed = [];
  const dw2 = createDotWake({
    dataDir: dir,
    enabled: true,
    sender: async (item) => { resumed.push(item); return { messageId: `ok-${item.seq}` }; },
  });
  await waitFor(() => resumed.length === 1);
  assert.equal(resumed[0].seq, 202);
  assert.equal(resumed[0].subject, '[Dot Office Wake] #202');
  dw2.stop();
}

async function testOAuthAndGmailRequestShape() {
  const dir = path.join(tmpRoot, 'oauth');
  fs.mkdirSync(dir, { recursive: true });
  const calls = [];
  const mockFetch = async (url, init) => {
    calls.push({ url, init });
    if (String(url).includes('oauth2.googleapis.com/token')) {
      return new Response(JSON.stringify({ access_token: 'tok-abc', expires_in: 3600 }), { status: 200 });
    }
    return new Response(JSON.stringify({ id: 'gmail-msg-1' }), { status: 200 });
  };

  const dw = createDotWake({
    dataDir: dir,
    enabled: true,
    from: 'sender@example.com',
    to: 'dot@example.com',
    clientId: 'cid',
    clientSecret: 'csec',
    refreshToken: 'rtok',
    fetch: mockFetch,
  });

  dw.enqueue({ seq: 305, id: 'm-305', source: 'boss', type: 'chat.message', to: ['dot'], data: { text: 'SECRET_BODY_DO_NOT_LEAK' } });
  await waitFor(() => calls.length === 2);

  assert.equal(calls[0].url, 'https://oauth2.googleapis.com/token');
  assert.equal(calls[1].url, 'https://gmail.googleapis.com/gmail/v1/users/me/messages/send');
  assert.equal(calls[1].init.headers.Authorization, 'Bearer tok-abc');

  const body = JSON.parse(calls[1].init.body);
  const decoded = Buffer.from(body.raw.replace(/-/g, '+').replace(/_/g, '/'), 'base64').toString('utf8');
  assert.ok(decoded.includes('Subject: [Dot Office Wake] #305'));
  assert.ok(decoded.includes('To: dot@example.com'));
  assert.ok(!decoded.includes('SECRET_BODY_DO_NOT_LEAK'), 'email must not contain message body');
  dw.stop();
}

async function testBridgeIntegration() {
  // 通过 createBridge 验证真实 deliver 链：直达 dot 与 boss @all 广播、以及回执过滤
  const dir = path.join(tmpRoot, 'bridge');
  fs.mkdirSync(dir, { recursive: true });
  const sent = [];

  const origDataDir = dataLayer.DATA_DIR;
  // 使用隔离的临时 members / bridge state
  const origListAll = membersModule.listAll;
  membersModule.listAll = () => [{ id: 'dot', name: 'Dot' }, { id: 'codex', name: 'Codex' }];

  const bridge = createBridge({
    stateFile: path.join(dir, 'bridge-state.json'),
    dotWakeDataDir: dir,
    dotWake: {
      enabled: true,
      sender: async (item) => { sent.push(item); return { messageId: `b-${item.seq}` }; },
    },
  });

  try {
    await bridge.deliver({ seq: 401, id: 'b-401', source: 'boss', type: 'chat.message', to: ['dot'], data: { text: 'hi dot' } });
    await bridge.deliver({ seq: 402, id: 'b-402', source: 'boss', type: 'chat.message', to: ['@all'], data: { text: 'all hands' } });
    await bridge.deliver({ seq: 403, id: 'b-403', source: 'boss', type: 'task.ack', to: ['dot'], data: { task: 't-1' } });
    await bridge.deliver({ seq: 404, id: 'b-404', source: 'dot', type: 'chat.message', to: ['dot'], data: { text: 'self' } });

    await waitFor(() => sent.length === 2);
    assert.deepEqual(sent.map((x) => x.seq), [401, 402]);
    assert.equal(sent[0].subject, '[Dot Office Wake] #401');
    assert.equal(sent[1].subject, '[Dot Office Wake] #402');
    assert.equal(bridge.getState().dotWake.enabled, true);
    assert.equal(bridge.getState().dotWake.sentCount, 2);
  } finally {
    membersModule.listAll = origListAll;
    bridge.stop();
    void origDataDir;
  }
}

async function testDuplicateRedeliveryReusesSeq() {
  // 真实经过 envelope.receive + bridge.receiveAndDeliver 隔离测试：
  // 首次投递失败（无门牌号 → silent，且此时 dotWake 未开启），随后开启 dotWake 并重发同一信封（入参不带 seq）：
  // 必须复用原 seq、不重复记账，且补投触发 Dot 邮件唤醒。
  const dir = path.join(tmpRoot, 'redeliver-seq');
  fs.mkdirSync(dir, { recursive: true });
  const board = [];
  const tasks = [];
  const membersStore = new Map();
  const isoDl = {
    DATA_DIR: dir,
    readMessages: () => [...board],
    appendMessage: (m) => {
      const rec = { ...m, seq: board.length + 1 };
      board.push(rec);
      return { seq: rec.seq };
    },
    listTasks: () => [...tasks],
    getTask: (id) => tasks.find((t) => t.id === id) || null,
    readMembers: () => Object.fromEntries(membersStore),
    writeMembers: (obj) => {
      membersStore.clear();
      for (const [k, v] of Object.entries(obj || {})) membersStore.set(k, v);
    },
  };
  const isoEnv = envelopeModule.createEnvelope(isoDl);
  const isoMembers = membersModule.createMembers(isoDl, { envelope: isoEnv });
  isoMembers.ensureMember('boss');
  isoMembers.ensureMember('dot');

  let dotWakeEnabled = false;
  const sent = [];
  const bridge = createBridge({
    dl: isoDl,
    envelope: isoEnv,
    members: isoMembers,
    stateFile: path.join(dir, 'bridge-state.json'),
    dotWakeDataDir: dir,
    dotWake: {
      sender: async (item) => { sent.push(item); return { messageId: `r-${item.seq}` }; },
    },
  });

  // 覆写 config 文件动态切换开关
  const cfgPath = path.join(dir, 'dot-wake-config.json');
  fs.writeFileSync(cfgPath, JSON.stringify({ enabled: false }), 'utf8');

  try {
    const msg = {
      id: 'msg-redeliver-1',
      source: 'boss',
      specversion: '1.0',
      type: 'chat.message',
      to: ['dot'],
      data: { text: 'wake dot retry test' },
    };

    // 1) 首次发送：入账拿到 seq=1，dot 没门牌号走 silent，dotWake 关闭未发信
    const r1 = await bridge.receiveAndDeliver(msg);
    assert.equal(r1.ok, true);
    assert.equal(r1.duplicate, false);
    assert.equal(r1.seq, 1);
    assert.equal(r1.silent.length, 1);
    assert.equal(sent.length, 0);
    assert.equal(isoDl.readMessages().length, 1);

    // 2) 开启 dotWake 后重发完全同一条消息（入参不带 seq）
    dotWakeEnabled = true;
    fs.writeFileSync(cfgPath, JSON.stringify({ enabled: dotWakeEnabled }), 'utf8');
    const r2 = await bridge.receiveAndDeliver(msg);
    assert.equal(r2.ok, true);
    assert.equal(r2.duplicate, true);
    assert.equal(r2.seq, 1, 'duplicate redelivery must return original seq');
    assert.equal(isoDl.readMessages().length, 1, 'duplicate must not append new ledger row');

    await waitFor(() => sent.length === 1);
    assert.equal(sent[0].seq, 1);
    assert.equal(sent[0].subject, '[Dot Office Wake] #1');
  } finally {
    bridge.stop();
  }
}

await testClassifyFilters();
await testDefaultDisabled();
await testRetryAndRestartResume();
await testOAuthAndGmailRequestShape();
await testBridgeIntegration();
await testDuplicateRedeliveryReusesSeq();

fs.rmSync(tmpRoot, { recursive: true, force: true });
console.log('ALL DOT WAKE TESTS PASSED (6 suites)');
