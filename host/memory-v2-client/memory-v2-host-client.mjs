import { readFileSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { createHash } from "node:crypto";
import { configuredMachineEvidence } from "./machine-evidence.mjs";
// SPDX-License-Identifier: GPL-3.0-only
/**
 * DSH host adapter for Memory 2.0.
 * Formal path uses isolated v2 routes only. Legacy /inject, /recall/unified,
 * /recall/unified/confirm and /transcript/ingest are not called.
 */

export const RESERVED_PORTS = new Set([1420, 8787, 19391, 19392, 19393, 19394, 19395, 19396, 19398, 19399, 29391]);
const DISPLAY_ID_RE = /^(TX|PM|ST|LT|EP|EV|TP|HO|VR|CM|WS)-[0-9]{12}-[0-9]{3,}$/;

export function isStringDisplayId(value) {
  return typeof value === 'string' && DISPLAY_ID_RE.test(value.trim());
}

export function resolveIsolatedBaseUrl(baseUrl = process.env.UC_MEMORY_V2_BASE_URL) {
  if (typeof baseUrl !== 'string' || !baseUrl.trim()) {
    throw new Error('UC_MEMORY_V2_BASE_URL is required; legacy memory routes are not the formal path');
  }
  const url = new URL(baseUrl);
  if (url.username || url.password || url.pathname !== '/' || url.search || url.hash) throw new Error('bare loopback origin required');
  if (url.protocol !== 'http:') throw new Error('only http loopback is allowed');
  if (!['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname)) {
    throw new Error('refusing non-loopback memory service host');
  }
  const port = Number(url.port || 80);
  if (RESERVED_PORTS.has(port)) throw new Error('refusing reserved daily-use or development port ' + port);
  return url.origin;
}

function readPrivate(path, max) {
  if (typeof path !== 'string' || !isAbsolute(path)) throw new Error('private credential path must be absolute');
  const bytes=readFileSync(path);
  if(bytes.length>max) throw new Error('private credential exceeds size limit');
  return bytes.toString('utf8');
}
let trustedHostRoot = '';
export function configureDshMemoryContext(dataRoot, member) {
  if(member!=='fish' || typeof dataRoot!=='string' || !isAbsolute(dataRoot))return false;
  trustedHostRoot=dataRoot;return true;
}
function credentials() {
  const env=process.env;
  if(env.UC_MEMORY_V2_MEMBER && env.UC_MEMORY_V2_MEMBER!=='fish') throw new Error('DSH memory member mismatch');
  let token=env.UC_MEMORY_V2_TOKEN?.trim(), file=env.UC_MEMORY_V2_TOKEN_FILE;
  if(token && file) throw new Error('conflicting memory credentials');
  let workspace=env.UC_MEMORY_V2_WORKSPACE, base=env.UC_MEMORY_V2_BASE_URL;
  if(!token && !file){
    const root=trustedHostRoot||env.CONSOLE_DATA_ROOT;
    if(!root) throw new Error('DSH data root missing');
    const config=JSON.parse(readPrivate(join(root,'control','memory-v2-local-host-credentials.json'),65536));
    const row=config.hosts?.fish;
    if(config.schemaVersion!==1 || !row || row.UC_MEMORY_V2_MEMBER!=='fish') throw new Error('DSH memory credential missing or mismatched');
    file=row.UC_MEMORY_V2_TOKEN_FILE; workspace=row.UC_MEMORY_V2_WORKSPACE; base=row.UC_MEMORY_V2_BASE_URL;
  }
  if(file)token=readPrivate(file,4096).trim();
  if(!token||!/^[a-zA-Z0-9_.~-]+$/.test(token))throw new Error('invalid DSH memory credential');
  return {token,workspace,base,member:env.UC_MEMORY_V2_MEMBER||'fish'};
}
async function send(method, path, body, fetchImpl, timeoutMs, workspace) {
  const auth=credentials();
  const base = resolveIsolatedBaseUrl(auth.base);
  const envWorkspace=process.env.CONSOLE_WORKSPACE;
  const selected=body?.expectedCwd || workspace || (envWorkspace&&isAbsolute(envWorkspace)?envWorkspace:null) || auth.workspace;
  const scopeHeaders=selected?{'x-uc-workspace-b64':Buffer.from(String(selected),'utf8').toString('base64url')}:{};
  const impl = fetchImpl || fetch;
  const res = await impl(base + path, {
    method,
    redirect: 'error',
    headers: { 'content-type': 'application/json', authorization:'Bearer '+auth.token, 'x-uc-member':auth.member, ...scopeHeaders },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(timeoutMs),
  });
  let data = null;
  let errorText = null;
  try {
    if (typeof res.text === 'function') {
      const raw = await res.text();
      if (raw) {
        try { data = JSON.parse(raw); }
        catch { errorText = raw.replace(/\s+/g, ' ').trim().slice(0, 256) || res.statusText || null; }
      }
    } else {
      data = await res.json();
    }
  } catch {
    data = null;
    errorText = res.statusText || 'non-json response';
  }
  return errorText ? { status: res.status, data, errorText } : { status: res.status, data };
}

export async function openingResidentV2(fetchImpl, workspace) {
  const r = await send('GET', '/v2/recall-api/resident', undefined, fetchImpl, 8000,workspace);
  const data = r.data || {};
  if (r.status !== 200 || data.ok !== true) return { ok: false, text: '', status: r.status };
  const text = [data.systemOpening, data.sharedText, data.personalText]
    .filter((s) => typeof s === 'string' && s.trim())
    .map((s) => s.trim())
    .join('\n\n');
  return { ok: true, text, status: r.status, truncated: data.truncated === true };
}

export async function passiveRecallV2({ text, sessionId, host = 'dsh', turnId, workspace }, fetchImpl) {
  const query = String(text || '').trim();
  if (!query) return { ok: false, formattedInjection: '', items: [], itemKeys: [] };
  const body = { query, limit: 8, maxChars: 1000 };
  if (sessionId) body.sessionId = String(sessionId);
  const r = await send('POST', '/v2/recall-api/full', body, fetchImpl, 1500,workspace);
  const data = r.data || {};
  if (r.status !== 200 || data.ok !== true) return { ok: false, formattedInjection: '', items: [], itemKeys: [], status: r.status };
  const items = [];
  let droppedLegacyIds = 0;
  for (const it of Array.isArray(data.items) ? data.items : []) {
    const key = typeof it?.key === 'string' ? it.key : typeof it?.id === 'string' ? it.id : '';
    if (!isStringDisplayId(key)) { droppedLegacyIds++; continue; }
    items.push({
      key,
      id: key,
      versionId: isStringDisplayId(it?.versionId) && String(it.versionId).startsWith('VR-') ? it.versionId : null,
    });
  }
  return {
    ok: true,
    formattedInjection: typeof data.formatted === 'string' ? data.formatted.trim() : '',
    items,
    itemKeys: items.map((it) => it.key),
    droppedLegacyIds,
    host,
    turnId: turnId || null,
  };
}

export async function recordInjectedV2({ host = 'dsh', sessionId, turnId, items, workspace }, fetchImpl) {
  if (!sessionId || !turnId) {
    return { ok: false, skipped: 'record-requires-session-turn' };
  }
  const clean = [];
  for (const it of Array.isArray(items) ? items : []) {
    const id = typeof it === 'string' ? it : it?.id ?? it?.key;
    if (!isStringDisplayId(id) || id.startsWith('TX-') || !isStringDisplayId(it?.versionId) || !it.versionId.startsWith('VR-')) continue;
    clean.push({id,versionId:it.versionId});
  }
  if (!clean.length) return {ok:false,skipped:'no versioned recall items'};
  const r = await send('POST', '/v2/recall-api/record', { host, sessionId, turnId, items: clean }, fetchImpl, 1500,workspace);
  return { ok: r.status === 200 && r.data?.ok === true, status: r.status, data: r.data };
}

export const SNAPSHOT_RAW_MAX=16*1024*1024;
const SNAPSHOT_ENVELOPE_MAX=24*1024*1024;
export async function captureSnapshotV2(input, fetchImpl) {
  const host = input.host;
  if (!['codex', 'antigravity', 'dsh'].includes(host)) return { ok: false, error: 'bad host' };
  if (!input.sessionId || !input.sourceId) return { ok: false, error: 'sessionId and sourceId required' };
  if (/[\\/]/.test(input.sourceId)) return { ok: false, error: 'sourceId must not be a path' };
  const body = {
    host,
    sessionId: String(input.sessionId),
    sourceId: String(input.sourceId),
    encoding: input.encoding,
  };
  try { credentials(); } catch { return {ok:false,error:'capture requires configured bearer authentication'}; }
  const provided = Number(input.snapshotText !== undefined) + Number(input.snapshotBytes !== undefined);
  if (provided !== 1 || !['jsonl','zstd'].includes(input.encoding) || (input.encoding==='zstd' && host==='antigravity')) {
    return {ok:false,error:'encoding requires exactly one appropriate snapshot payload'};
  }
  let raw;
  if (input.snapshotText !== undefined) {
    if (input.encoding !== 'jsonl' || typeof input.snapshotText !== 'string') return {ok:false,error:'invalid snapshot text'};
    if (Buffer.byteLength(input.snapshotText,'utf8') > SNAPSHOT_RAW_MAX) return {ok:false,error:'snapshot exceeds raw capture cap'};
    raw=Buffer.from(input.snapshotText,'utf8');
    if(raw.toString('utf8')!==input.snapshotText) return {ok:false,error:'text has unpaired surrogate'};
  } else {
    const bytes=input.snapshotBytes;
    if (!(bytes instanceof Uint8Array) && !Array.isArray(bytes)) return {ok:false,error:'invalid snapshot bytes'};
    if (bytes.length > SNAPSHOT_RAW_MAX) return {ok:false,error:'snapshot exceeds raw capture cap'};
    if (Array.isArray(bytes) && bytes.some(v=>!Number.isInteger(v)||v<0||v>255)) return {ok:false,error:'invalid snapshot byte'};
    raw=Buffer.isBuffer(bytes) ? bytes : Buffer.from(bytes);
  }
  // Text only for small exact UTF8; large/compressed native bytes stay exact base64.
  const text=input.encoding==='jsonl' && raw.length<=256*1024 ? raw.toString('utf8') : null;
  if (text!==null && Buffer.from(text,'utf8').equals(raw)) body.snapshotText=text;
  else body.snapshotBase64=raw.toString('base64');
  if (input.expectedCwd) body.expectedCwd = String(input.expectedCwd);
  let configured;
  try { configured=configuredMachineEvidence(input,raw) }
  catch { return {ok:false,error:'machine evidence verification blocked'} }
  if (configured.length && input.machineEvidence!==undefined)return {ok:false,error:'ambiguous configured and explicit machine evidence'};
  if(configured.length)body.machineEvidence=configured;
  if (input.machineEvidence !== undefined) {
    if (!Array.isArray(input.machineEvidence) || input.machineEvidence.length>4096 || input.machineEvidence.some(e =>
      !Number.isSafeInteger(e?.line) || e.line < 1 || !/^[0-9a-f]{64}$/.test(e.recordSha256 || '') ||
      typeof e.envelope !== 'string' || !e.envelope.trim() || Buffer.byteLength(e.envelope, 'utf8') > 16384 ||
      typeof e.evidenceRef !== 'string' || !e.evidenceRef.trim() || Buffer.byteLength(e.evidenceRef, 'utf8') > 256)) {
      return {ok:false,error:'machineEvidence requires explicit original record proof'};
    }
    body.machineEvidence = input.machineEvidence.map(({line,recordSha256,envelope,evidenceRef})=>({line,recordSha256,envelope,evidenceRef}));
  }
  if(Buffer.byteLength(JSON.stringify(body),'utf8')>SNAPSHOT_ENVELOPE_MAX)return {ok:false,error:'snapshot exceeds capture envelope cap'};
  const digest=createHash('sha256').update(raw).digest('hex');
  let r;
  try { r=await send('POST','/v2/capture/host-snapshot',body,fetchImpl,15000); }
  catch {return {ok:false,error:'capture transport failed'};}
  const d=r.data;
  const exactFull=input.encoding==='jsonl' ? d?.compressed===false && d?.committedDecodedOffset===raw.length :
      d?.compressed===true && d?.completeCompressedOffset===raw.length && d?.incompleteCompressedBytes===0
      && Number.isSafeInteger(d?.committedDecodedOffset) && d.committedDecodedOffset===d.decodedBytes;
  const ok=r.status===200&&d?.ok===true&&d.host===host&&d.sourceId===body.sourceId&&d.sessionId===body.sessionId
      &&d.snapshotSha256===digest&&d.sourceBytes===raw.length&&d.incompleteLineBytes===0
      &&d.scan!==null&&typeof d.scan==='object'&&d.skippedReason===null
      &&Object.hasOwn(d,'formalCommittedCursor')&&Object.hasOwn(d,'formalPendingCursor')&&d.formalCommittedCursor===d.formalPendingCursor&&exactFull;
  return {ok,status:r.status,data:d,...(!ok?{error:'capture rejected or not fully committed'}:{})};
}

export async function captureStatusV2({ host, sessionId, sourceId }, fetchImpl) {
  const r = await send('POST', '/v2/capture/host-status', { host, sessionId, sourceId }, fetchImpl, 8000);
  return {
    ok: r.status === 200 && r.data?.ok === true,
    status: r.status,
    data: r.data,
    archiveDeleteLifecycle: 'gap',
  };
}
// Explicit ordinary host handover operations; no general route passthrough.
export async function nativeHandoverOperationV2(name, args, workspace, fetchImpl) {
  if (!['handover_auto_get','handover_auto_begin','handover_auto_dispatch','handover_auto_confirm','handover_auto_fail','handover_session_get'].includes(name))
    return {ok:false,httpStatus:400};
  try {
    const r=await send('POST','/v2/maintenance/'+name,args,fetchImpl,15000,workspace);
    const d=r.data?.result || r.data || {};
    return {...d,ok:r.status===200 && d.ok!==false,httpStatus:r.status};
  } catch { return {ok:false,httpStatus:0}; }
}
