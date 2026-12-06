'use strict';

/**
 * 办公室主动唤醒 Dot：Gmail 持久发信队列与 OAuth(gmail.send) 发信模块
 *
 * 约定（对齐共享记忆 #4327）：
 *   1. 默认关闭（enabled=false），异常可随时关掉开关，不阻塞办公室收消息。
 *   2. 仅结构化 @dot 或 @all（@全体）才按实际序号 seq 幂等入持久队列；
 *      普通回执（task.ack / task.status done）、自发回声、B 站与记忆收尾不接此路。
 *   3. 主题固定 `[Dot Office Wake] #<实际序号>`，不带消息原文；凭据不进代码与日志。
 *   4. 失败按退避重试，进程重启后自动从持久化队列续发。
 */

const fs = require('fs');
const path = require('path');
const http = require('http');
const https = require('https');
const tls = require('tls');
const { execFileSync } = require('child_process');

const ALL_RECIPIENT = '@all';
const DOT_ID = 'dot';
const DEFAULT_RETRY_DELAYS_MS = [5000, 15000, 60000, 300000];
const MAX_SENT_HISTORY = 500;

function isConfirmOnlyMsg(msg) {
  const t = String((msg && msg.type) || '');
  if (t === 'task.ack') return true;
  if (t === 'task.status' && msg && msg.data && msg.data.state === 'done') return true;
  return false;
}

function isExcludedSourceOrType(msg) {
  if (!msg || typeof msg !== 'object') return true;
  const src = String(msg.source || '').toLowerCase();
  const type = String(msg.type || '').toLowerCase();
  const id = String(msg.id || '').toLowerCase();
  const kind = String((msg.data && msg.data.kind) || '').toLowerCase();

  if (src === 'bili' || src === 'memory' || src === 'maintenance') return true;
  if (type.startsWith('bili.') || type.startsWith('memory.') || type.startsWith('maint.')) return true;
  if (id.startsWith('bili-') || id.startsWith('maint-') || id.startsWith('dream-')) return true;
  if (kind === 'bili' || kind === 'memory' || kind === 'maintenance') return true;
  return false;
}

/**
 * 判断一条已入账消息是否应触发 Dot 的 Gmail 唤醒，并返回唤醒类型（direct / all）。
 * 只认结构化 `msg.to`（包含 `dot` 或 `@all`），不解析文本正文。
 * @param {object} msg
 * @returns {{wake:boolean, kind?:'direct'|'all', reason?:string}}
 */
function classifyDotWake(msg) {
  if (!msg || typeof msg !== 'object') return { wake: false, reason: 'invalid-msg' };
  const seq = Number(msg.seq);
  if (!Number.isInteger(seq) || seq <= 0) return { wake: false, reason: 'missing-seq' };
  if (isConfirmOnlyMsg(msg)) return { wake: false, reason: 'confirm-only' };
  if (msg.source === DOT_ID) return { wake: false, reason: 'echo' };
  if (isExcludedSourceOrType(msg)) return { wake: false, reason: 'excluded-source-or-type' };

  const to = Array.isArray(msg.to) ? msg.to : [];
  const hasDirect = to.includes(DOT_ID);
  const hasAll = to.includes(ALL_RECIPIENT);
  if (!hasDirect && !hasAll) return { wake: false, reason: 'not-addressed-to-dot' };

  return { wake: true, kind: hasAll && !hasDirect ? 'all' : 'direct' };
}

function readJsonSafe(filePath, fallback) {
  try {
    if (!fs.existsSync(filePath)) return fallback;
    const raw = fs.readFileSync(filePath, 'utf8');
    if (!raw.trim()) return fallback;
    return JSON.parse(raw);
  } catch (_) {
    return fallback;
  }
}

function writeJsonAtomic(filePath, data) {
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  const tmp = `${filePath}.tmp-${process.pid}-${Date.now()}`;
  fs.writeFileSync(tmp, JSON.stringify(data, null, 2), 'utf8');
  fs.renameSync(tmp, filePath);
}

function toBase64Url(input) {
  const buf = Buffer.isBuffer(input) ? input : Buffer.from(String(input), 'utf8');
  return buf.toString('base64').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '');
}

function createDotWake(options = {}) {
  const dataDir = options.dataDir;
  if (!dataDir) throw new Error('createDotWake requires dataDir');

  const log = options.log || null;
  const customFetch = typeof options.fetch === 'function' ? options.fetch : null;
  const retryDelaysMs = Array.isArray(options.retryDelaysMs) && options.retryDelaysMs.length > 0
    ? options.retryDelaysMs
    : DEFAULT_RETRY_DELAYS_MS;

  const configPath = options.configPath || process.env.OFFICE_DOT_WAKE_CONFIG || path.join(dataDir, 'dot-wake-config.json');
  const queuePath = options.queuePath || path.join(dataDir, 'dot-wake-queue.json');

  let queue = [];
  let timer = null;
  let processing = false;
  let stopped = false;
  let cachedToken = { accessToken: '', expiresAt: 0 };
  let lastError = '';
  let cachedSysProxy = { checkedAt: 0, url: '' };

  function detectWindowsProxy() {
    if (process.platform !== 'win32') return '';
    if (Date.now() - cachedSysProxy.checkedAt < 60000) return cachedSysProxy.url;
    let detected = '';
    try {
      const out = execFileSync('reg', [
        'query',
        'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings',
      ], { encoding: 'utf8', timeout: 2000, windowsHide: true });
      const enMatch = out.match(/ProxyEnable\s+REG_DWORD\s+0x([0-9a-fA-F]+)/i);
      const srvMatch = out.match(/ProxyServer\s+REG_SZ\s+([^\r\n]+)/i);
      if (enMatch && parseInt(enMatch[1], 16) === 1 && srvMatch) {
        let raw = srvMatch[1].trim();
        if (raw.includes('=')) {
          const httpsPart = raw.split(';').find((s) => s.trim().toLowerCase().startsWith('https='));
          const httpPart = raw.split(';').find((s) => s.trim().toLowerCase().startsWith('http='));
          const pick = httpsPart || httpPart || '';
          raw = pick.split('=')[1] || '';
        }
        raw = raw.trim();
        if (raw) detected = /^https?:\/\//i.test(raw) ? raw : `http://${raw}`;
      }
    } catch (_) { /* 读不到系统代理就直连 */ }
    cachedSysProxy = { checkedAt: Date.now(), url: detected };
    return detected;
  }

  function resolveProxyUrl(cfg) {
    return String(
      (cfg && cfg.proxy) ||
      process.env.HTTPS_PROXY ||
      process.env.https_proxy ||
      process.env.HTTP_PROXY ||
      process.env.http_proxy ||
      detectWindowsProxy() ||
      ''
    ).trim();
  }

  async function requestJsonViaProxy(targetUrl, reqOpts, proxyUrl) {
    const target = new URL(targetUrl);
    const proxy = new URL(proxyUrl);
    const targetPort = Number(target.port) || 443;
    const proxyPort = Number(proxy.port) || (proxy.protocol === 'https:' ? 443 : 80);

    const tunnelSocket = await new Promise((resolve, reject) => {
      const req = http.request({
        host: proxy.hostname,
        port: proxyPort,
        method: 'CONNECT',
        path: `${target.hostname}:${targetPort}`,
        timeout: 10000,
      });
      req.on('connect', (res, socket) => {
        if (res.statusCode >= 200 && res.statusCode < 300) {
          resolve(socket);
        } else {
          socket.destroy();
          reject(new Error(`proxy-connect-http-${res.statusCode}`));
        }
      });
      req.on('timeout', () => { req.destroy(new Error('proxy-connect-timeout')); });
      req.on('error', reject);
      req.end();
    });

    const tlsSocket = tls.connect({ socket: tunnelSocket, servername: target.hostname });
    return await new Promise((resolve, reject) => {
      const req = https.request({
        hostname: target.hostname,
        port: targetPort,
        path: `${target.pathname}${target.search}`,
        method: reqOpts.method || 'GET',
        headers: reqOpts.headers || {},
        createConnection: () => tlsSocket,
        timeout: 10000,
      }, (res) => {
        const chunks = [];
        res.on('data', (c) => chunks.push(c));
        res.on('end', () => {
          const text = Buffer.concat(chunks).toString('utf8');
          let json = null;
          try { json = JSON.parse(text); } catch (_) { json = null; }
          const status = res.statusCode || 0;
          resolve({ ok: status >= 200 && status < 300, status, json });
        });
      });
      req.on('timeout', () => { req.destroy(new Error('https-proxy-timeout')); });
      req.on('error', reject);
      if (reqOpts.body) req.write(reqOpts.body);
      req.end();
    });
  }

  async function postJsonOrForm(targetUrl, reqOpts, cfg) {
    if (customFetch) {
      const r = await customFetch(targetUrl, {
        ...reqOpts,
        signal: typeof AbortSignal.timeout === 'function' ? AbortSignal.timeout(10000) : undefined,
      });
      const json = await r.json().catch(() => null);
      return { ok: r.ok, status: r.status, json };
    }
    const proxyUrl = resolveProxyUrl(cfg);
    if (proxyUrl) {
      return await requestJsonViaProxy(targetUrl, reqOpts, proxyUrl);
    }
    const r = await globalThis.fetch(targetUrl, {
      ...reqOpts,
      signal: typeof AbortSignal.timeout === 'function' ? AbortSignal.timeout(10000) : undefined,
    });
    const json = await r.json().catch(() => null);
    return { ok: r.ok, status: r.status, json };
  }

  function logSafe(why, extra) {
    if (!log || typeof log.logEvent !== 'function') return;
    try {
      log.logEvent({ type: 'state', who: DOT_ID, why, extra: extra || {} });
    } catch (_) { /* 日志失败不阻塞主流程 */ }
  }

  function loadConfig() {
    const fileCfg = readJsonSafe(configPath, {});
    const envEnabled = process.env.OFFICE_DOT_WAKE_ENABLED;
    const enabled = options.enabled != null
      ? Boolean(options.enabled)
      : envEnabled != null
        ? (envEnabled === '1' || envEnabled === 'true')
        : Boolean(fileCfg && fileCfg.enabled === true);

    const oauth = (fileCfg && fileCfg.oauth) || {};
    return {
      enabled,
      proxy: options.proxy || fileCfg.proxy || '',
      from: options.from || process.env.DOT_WAKE_GMAIL_FROM || fileCfg.from || '',
      to: options.to || process.env.DOT_WAKE_GMAIL_TO || fileCfg.to || '',
      clientId: options.clientId || process.env.DOT_WAKE_GMAIL_CLIENT_ID || oauth.clientId || '',
      clientSecret: options.clientSecret || process.env.DOT_WAKE_GMAIL_CLIENT_SECRET || oauth.clientSecret || '',
      refreshToken: options.refreshToken || process.env.DOT_WAKE_GMAIL_REFRESH_TOKEN || oauth.refreshToken || '',
    };
  }

  function loadQueue() {
    const data = readJsonSafe(queuePath, { items: [] });
    queue = Array.isArray(data && data.items) ? data.items : [];
  }

  function saveQueue() {
    // 只裁剪超出上限的已发送历史，pending 项永远完整保留
    const pending = queue.filter((it) => it.status !== 'sent');
    const sent = queue.filter((it) => it.status === 'sent').slice(-MAX_SENT_HISTORY);
    queue = [...sent, ...pending].sort((a, b) => a.seq - b.seq);
    writeJsonAtomic(queuePath, { version: 1, items: queue });
  }

  async function getAccessToken(cfg) {
    if (cachedToken.accessToken && Date.now() < cachedToken.expiresAt - 60000) {
      return cachedToken.accessToken;
    }
    if (!cfg.clientId || !cfg.clientSecret || !cfg.refreshToken) {
      throw new Error('missing-oauth-credentials');
    }
    const body = new URLSearchParams({
      client_id: cfg.clientId,
      client_secret: cfg.clientSecret,
      refresh_token: cfg.refreshToken,
      grant_type: 'refresh_token',
    });
    const res = await postJsonOrForm('https://oauth2.googleapis.com/token', {
      method: 'POST',
      headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
      body: body.toString(),
    }, cfg);
    const json = res.json;
    if (!res.ok || !json || !json.access_token) {
      const errCode = (json && (json.error_description || json.error)) || `HTTP ${res.status}`;
      throw new Error(`oauth-token-failed: ${String(errCode).slice(0, 120)}`);
    }
    const expiresInMs = Math.max(60, Number(json.expires_in) || 3600) * 1000;
    cachedToken = { accessToken: json.access_token, expiresAt: Date.now() + expiresInMs };
    return cachedToken.accessToken;
  }

  async function defaultSendMail(item, cfg) {
    if (!cfg.to) throw new Error('missing-recipient-address');
    const accessToken = await getAccessToken(cfg);
    const subject = `[Dot Office Wake] #${item.seq}`;
    const lines = [
      ...(cfg.from ? [`From: ${cfg.from}`] : []),
      `To: ${cfg.to}`,
      `Subject: ${subject}`,
      'MIME-Version: 1.0',
      'Content-Type: text/plain; charset=utf-8',
      '',
      `Dot office wake signal #${item.seq} (${item.kind}). Read details from unified console office.`,
    ];
    const raw = toBase64Url(lines.join('\r\n'));

    const res = await postJsonOrForm('https://gmail.googleapis.com/gmail/v1/users/me/messages/send', {
      method: 'POST',
      headers: {
        Authorization: `Bearer ${accessToken}`,
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({ raw }),
    }, cfg);
    const json = res.json;
    if (!res.ok) {
      // 401 时清掉缓存 token 以便下次重试刷新
      if (res.status === 401) cachedToken = { accessToken: '', expiresAt: 0 };
      const msg = (json && json.error && json.error.message) || `HTTP ${res.status}`;
      throw new Error(`gmail-send-failed: ${String(msg).slice(0, 120)}`);
    }
    return { messageId: (json && json.id) || '' };
  }

  const sendImpl = typeof options.sender === 'function' ? options.sender : defaultSendMail;

  function scheduleNextRun() {
    if (stopped) return;
    if (timer) { clearTimeout(timer); timer = null; }
    const cfg = loadConfig();
    if (!cfg.enabled) return;

    const pending = queue.filter((it) => it.status === 'pending');
    if (pending.length === 0) return;

    const now = Date.now();
    const earliest = pending.reduce((min, it) => Math.min(min, it.nextRetryAt || 0), Infinity);
    const waitMs = Math.max(0, earliest - now);
    timer = setTimeout(() => {
      timer = null;
      void processQueue();
    }, waitMs);
    if (typeof timer.unref === 'function') timer.unref();
  }

  async function processQueue() {
    if (stopped || processing) return;
    const cfg = loadConfig();
    if (!cfg.enabled) return;

    processing = true;
    try {
      while (!stopped) {
        const curCfg = loadConfig();
        if (!curCfg.enabled) break;
        const now = Date.now();
        const item = queue.find((it) => it.status === 'pending' && (it.nextRetryAt || 0) <= now);
        if (!item) break;

        try {
          const res = await sendImpl({
            seq: item.seq,
            kind: item.kind,
            subject: `[Dot Office Wake] #${item.seq}`,
          }, curCfg);
          item.status = 'sent';
          item.sentAt = new Date().toISOString();
          item.lastError = '';
          if (res && res.messageId) item.gmailMessageId = String(res.messageId);
          lastError = '';
          saveQueue();
          logSafe(`Dot Gmail 唤醒已发送 #${item.seq}`, { event: 'dot-wake-sent', seq: item.seq, kind: item.kind });
        } catch (e) {
          const errText = String((e && e.message) || e).slice(0, 160);
          item.attempts = (item.attempts || 0) + 1;
          const delay = retryDelaysMs[Math.min(item.attempts - 1, retryDelaysMs.length - 1)];
          item.nextRetryAt = Date.now() + delay;
          item.lastError = errText;
          lastError = errText;
          saveQueue();
          logSafe(`Dot Gmail 唤醒发送失败 #${item.seq}（第 ${item.attempts} 次，${delay}ms 后重试）：${errText}`, {
            event: 'dot-wake-retry', seq: item.seq, attempts: item.attempts, delayMs: delay,
          });
        }
      }
    } finally {
      processing = false;
      scheduleNextRun();
    }
  }

  /**
   * 同步入队入口：供 bridge.deliver() 调用，绝不阻塞收消息主流程。
   * @param {object} msg
   * @returns {{queued:boolean, duplicate?:boolean, seq?:number, kind?:string, reason?:string}}
   */
  function enqueue(msg) {
    if (stopped) return { queued: false, reason: 'stopped' };
    const cfg = loadConfig();
    if (!cfg.enabled) return { queued: false, reason: 'disabled' };

    const check = classifyDotWake(msg);
    if (!check.wake) return { queued: false, reason: check.reason };

    const seq = Number(msg.seq);
    const existing = queue.find((it) => it.seq === seq);
    if (existing) {
      return { queued: false, duplicate: true, seq, kind: existing.kind, reason: 'duplicate-seq' };
    }

    const entry = {
      seq,
      msgId: String(msg.id || ''),
      source: String(msg.source || ''),
      kind: check.kind,
      status: 'pending',
      attempts: 0,
      nextRetryAt: 0,
      lastError: '',
      createdAt: new Date().toISOString(),
    };
    queue.push(entry);
    saveQueue();
    logSafe(`Dot Gmail 唤醒已入队 #${seq} (${check.kind})`, { event: 'dot-wake-queued', seq, kind: check.kind });

    setImmediate(() => { void processQueue(); });
    return { queued: true, seq, kind: check.kind };
  }

  function getStatus() {
    const cfg = loadConfig();
    const pendingCount = queue.filter((it) => it.status === 'pending').length;
    const sentCount = queue.filter((it) => it.status === 'sent').length;
    return {
      enabled: cfg.enabled,
      configured: Boolean(cfg.clientId && cfg.clientSecret && cfg.refreshToken && cfg.to),
      pendingCount,
      sentCount,
      lastError,
    };
  }

  function stop() {
    stopped = true;
    if (timer) { clearTimeout(timer); timer = null; }
  }

  // 启动时加载持久化队列，若开关开启且有待发项则自动续发
  loadQueue();
  if (loadConfig().enabled && queue.some((it) => it.status === 'pending')) {
    setImmediate(() => { void processQueue(); });
  }

  return {
    enqueue,
    processQueue,
    getStatus,
    stop,
  };
}

module.exports = {
  classifyDotWake,
  createDotWake,
};
