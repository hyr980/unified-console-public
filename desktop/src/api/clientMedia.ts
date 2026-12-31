import { getTauriInvoke, requestBackend } from './clientTransport';
import { mediaUnsupported, isUnsupported, type MediaConfigResponse, type MediaResult } from './clientMediaTypes';

/** 确保媒体服务（console-media）已拉起。supervisor 默认不启动 media，经内部接口按需启用；幂等。 */
export async function ensureMediaService(): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; enabled?: boolean; error?: string }>('control', '/media/service', {
    method: 'POST',
    body: { service: 'media', enabled: true },
    withInternalToken: true,
    timeoutMs: 20000,
  });
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

export async function fetchMediaConfig(): Promise<MediaConfigResponse | null> {
  const res = await requestBackend<MediaConfigResponse>('media', '/api/config', { timeoutMs: 6000 });
  if (!res.ok || !res.data) return null;
  return res.data;
}

export async function saveMediaConfig(patch: { platforms: Record<string, Record<string, unknown>> }): Promise<MediaConfigResponse> {
  const res = await requestBackend<MediaConfigResponse>('media', '/api/config', { method: 'POST', body: patch, withInternalToken: true, timeoutMs: 15000 });
  return res.data ?? { ok: false, version: 0, platforms: {} as never, error: res.error ?? '保存失败' };
}

/** 在实例当前页面内只读探测登录账号（由用户点「确认当前账号」前触发；不经成员权限）。 */
export async function probeMediaAccount(platform: 'bili' | 'douyin'): Promise<{ ok: boolean; accountId?: string; name?: string; code?: string; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; accountId?: string; name?: string; code?: string; missing_reason?: string; error?: string }>('media', '/api/instance/probe_account', { method: 'POST', body: { platform }, withInternalToken: true, timeoutMs: 20000 });
  return { ok: res.ok && res.data?.ok === true, accountId: res.data?.accountId, name: res.data?.name, code: res.data?.code, error: res.data?.missing_reason ?? res.data?.error ?? res.error ?? undefined };
}

export interface MediaConfirmAccountResult {
  ok: boolean;
  platform?: string;
  accountId?: string | null;
  changed?: boolean;
  previousAccount?: string | null;
  account?: string | null;
  invalidated?: OwnerBindInvalidation;
  code?: string;
  error?: string;
}

export async function mediaInstanceAction(
  platform: 'bili' | 'douyin',
  action: 'start' | 'stop' | 'takeover' | 'give_back' | 'confirm_account',
): Promise<MediaResult<{ ok: boolean; error?: string; code?: string } & MediaConfirmAccountResult>> {
  const res = await requestBackend<{ ok?: boolean; error?: string; missing_reason?: string; code?: string } & Partial<MediaConfirmAccountResult>>(
    'media',
    `/api/instance/${action}`,
    { method: 'POST', body: { platform }, withInternalToken: true, timeoutMs: 15000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'instance-action-not-wired');
  return {
    ...res.data,
    ok: res.ok && res.data?.ok !== false,
    error: res.data?.missing_reason ?? res.data?.error ?? res.error ?? undefined,
    code: res.data?.code,
    changed: res.data?.changed ?? false,
    accountId: res.data?.accountId ?? res.data?.account ?? null,
  };
}

export async function decideMediaApproval(id: string, allow: boolean): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; error?: string }>('media', '/api/approval/decide', { method: 'POST', body: { id, allow }, withInternalToken: true, timeoutMs: 8000 });
  return { ok: res.ok && res.data?.ok !== false, error: res.data?.error ?? res.error ?? undefined };
}

/** 本人稳定身份核验（只用平台可靠资料，不凭昵称或正文，无法核验按外部）。 */
export async function fetchOwnerLabel(): Promise<MediaResult<{ ok: boolean; label: string }>> {
  const res = await requestBackend<{ ok?: boolean; label?: string }>('media', '/api/owner/label', { timeoutMs: 6000 });
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'owner-label-not-wired');
  return { ok: res.ok && res.data?.ok === true, label: res.data?.label ?? '用户' };
}

export async function verifyOwnerAccount(
  platform: 'bili' | 'douyin',
  accountId: string,
): Promise<MediaResult<{ ok: boolean; verified: boolean; source: 'platform-profile' | 'none'; accountId: string; label?: string; reason?: string }>> {
  const res = await requestBackend<{ ok?: boolean; verified?: boolean; source?: 'platform-profile' | 'none'; accountId?: string; label?: string; reason?: string }>(
    'media', '/api/owner/verify', { method: 'POST', body: { platform, accountId }, withInternalToken: true, timeoutMs: 20000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'owner-verify-not-wired');
  return {
    ok: res.ok && res.data?.ok === true,
    verified: res.ok && res.data?.ok === true && res.data.verified === true && res.data.accountId === accountId,
    source: res.data?.source ?? 'none',
    accountId: res.data?.accountId ?? "",
    label: res.data?.label,
    reason: res.data?.reason,
  };
}

export interface OwnerBindInvalidation {
  creationApprovals?: number;
  pendingTasks: number;
  approvals: number;
  sessions: number;
}
export async function bindOwnerAccounts(
  platform: 'bili' | 'douyin',
  ownerUids: string[],
): Promise<MediaResult<{ ok: boolean; ownerUids: string[]; previousOwnerUids: string[]; invalidated: OwnerBindInvalidation }>> {
  const res = await requestBackend<{ ok?: boolean; ownerUids?: string[]; previousOwnerUids?: string[]; invalidated?: OwnerBindInvalidation }>(
    'media', '/api/owner/bind', { method: 'POST', body: { platform, ownerUids }, withInternalToken: true, timeoutMs: 15000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'owner-bind-not-wired');
  return {
    ok: res.ok && res.data?.ok === true,
    ownerUids: res.data?.ownerUids ?? [],
    previousOwnerUids: res.data?.previousOwnerUids ?? [],
    invalidated: res.data?.invalidated ?? { pendingTasks: 0, approvals: 0, sessions: 0 },
  };
}

// ── P2/P3/P4（仅引擎/登记表：合成事件与合成素材；真实站点适配器未接入）──────────────────

export interface P2WhitelistEntry {
  notify?: boolean;
  relay?: boolean;
  reply?: boolean;
  /** 每段时间最多几条 / 统计时长(秒) / 连续轮数 / 冷却(秒) */
  perWindowMax?: number | null;
  windowSec?: number | null;
  maxRounds?: number | null;
  cooldownSec?: number | null;
}

export interface P2GroupConfig {
  enabled: boolean;
  wake: boolean;
  reply: boolean;
  /** 同一发言人有效交互滑动续期（分钟），期间免重复 @；旁人不续期 */
  holdMinutes: number;
}

export interface P2CommentRules {
  /** 可选过滤（空 = 不过滤，不再必填） */
  works: string[];
  triggers: string[];
  maxPerHour: number;
  cooldownSec: number;
  /** 每日来评唤醒上限（0 = 不唤醒） */
  maxPerDay: number;
  /** 同一评论者 1 小时内最多触发轮数（0 = 不限） */
  perAuthorMaxRounds: number;
}

export interface P2PlatformConfig {
  watch: { dm: boolean; comments: boolean; mentions: boolean };
  whitelist: Record<string, P2WhitelistEntry>;
  blacklist: string[];
  commentRules: P2CommentRules;
  replyLimits: { perContactMax: number; windowSec: number; cooldownSec: number };
  backupDuty: string | null;
  /** 可被点名转交的 UC 成员 id（成员身份域，与外部发件人白名单无关） */
  relayTargets: string[];
  mergeWindowMs: number;
  /** 群独立配置（群 ID → 配置；默认不存在 = 不监听该群） */
  groups: Record<string, P2GroupConfig>;
}

export interface P2TaskRecord {
  source?: string;
  id: string;
  platform: string;
  account: string;
  /** dm / comment / group */
  kind: string;
  conversationId: string;
  workId?: string | null;
  senderId: string;
  references: string[];
  target?: string | null;
  assignee?: string | null;
  state: string;
  notice?: string | null;
  wakeCount: number;
  wakeDelivery?: string | null;
  replyAttempts: number;
  sentMessageId?: string | null;
  relay: boolean;
  owner: boolean;
  createdMs: number;
  updatedMs: number;
  reasonCode?: string | null;
  _ucOrigin?: Record<string, unknown>;
}

export interface P2View {
  ok: boolean;
  phase?: string;
  source?: string;
  platforms?: Record<'bili' | 'douyin', P2PlatformConfig>;
  duties?: Record<'bili' | 'douyin', { duty: { member: string | null; configured?: string; reason?: string | null }; backupDuty: string | null }>;
  tasks?: P2TaskRecord[];
}

export async function fetchP2Config(): Promise<P2View | null> {
  const res = await requestBackend<P2View>('media', '/api/p2/config', { timeoutMs: 6000 });
  return res.ok && res.data?.ok ? res.data : null;
}

export async function saveP2Config(platform: 'bili' | 'douyin', patch: Record<string, unknown>): Promise<{ ok: boolean; error?: string; unsupported?: boolean }> {
  const res = await requestBackend<{ ok?: boolean; error?: string; code?: string }>('media', '/api/p2/config', { method: 'POST', body: { platform, patch }, withInternalToken: true, timeoutMs: 8000 });
  if (isUnsupported(res)) return { ok: false, unsupported: true, error: res.error ?? '接口未接通' };
  return { ok: res.ok && res.data?.ok === true, error: res.data?.error ?? res.data?.code ?? res.error ?? undefined };
}

/** 处理队列：如实展示状态、去重/合并/防自回/手机已回/结果未知的原因码与来源标记。 */
export type InboundStatus = {
  mode: 'disabled' | 'synthetic' | 'real';
  pollIntervalMs?: number | null;
  pendingSynthetic?: number;
  poller?: {running:boolean; rounds:number; lastError?:unknown};
};
export async function fetchInboundStatus(): Promise<InboundStatus | null> {
  const res = await requestBackend<InboundStatus & {ok: boolean}>('media', '/api/inbound/status', { timeoutMs: 5000, withInternalToken:true });
  const d = res.data;
  return res.ok && d?.ok && ['disabled','synthetic','real'].includes(d.mode) ? d : null;
}

export type MediaAsrInstallState = {
  running: boolean;
  phase: 'idle' | 'checking' | 'installing_env' | 'downloading_model' | 'extracting_model' | 'verifying' | 'ready' | 'error' | string;
  message: string;
  error?: string | null;
  startedAt?: string | null;
  finishedAt?: string | null;
};

export type MediaAsrStatus = {
  ok: boolean;
  ready: boolean;
  source: 'managed' | 'env' | 'none';
  managedInstalled: boolean;
  hasPython: boolean;
  hasModel: boolean;
  importsVerified?: boolean | null;
  pythonPath?: string | null;
  modelDir?: string | null;
  managedDir: string;
  diskBytes: number;
  hostTools: { uv: boolean; python: boolean };
  install: MediaAsrInstallState;
};

export async function fetchMediaAsrStatus(verify = false): Promise<MediaAsrStatus | null> {
  const q = verify ? '?verify=1' : '';
  let res = await requestBackend<MediaAsrStatus>('media', `/api/asr/status${q}`, { timeoutMs: verify ? 12000 : 6000, withInternalToken: true });
  if (!res.ok) {
    await ensureMediaService();
    res = await requestBackend<MediaAsrStatus>('media', `/api/asr/status${q}`, { timeoutMs: verify ? 12000 : 6000, withInternalToken: true });
  }
  return res.ok && res.data?.ok ? res.data : null;
}

export async function installMediaAsr(modelUrl?: string): Promise<{ ok: boolean; started?: boolean; error?: string; install?: MediaAsrInstallState }> {
  await ensureMediaService();
  const res = await requestBackend<{ ok: boolean; started?: boolean; error?: string; install?: MediaAsrInstallState }>(
    'media',
    '/api/asr/install',
    { method: 'POST', body: modelUrl ? { modelUrl } : {}, timeoutMs: 10000, withInternalToken: true },
  );
  if (!res.ok || !res.data?.ok) {
    return { ok: false, error: res.data?.error || res.error || '无法启动安装' };
  }
  return res.data;
}

export async function uninstallMediaAsr(): Promise<{ ok: boolean; removed?: boolean; error?: string }> {
  await ensureMediaService();
  const res = await requestBackend<{ ok: boolean; removed?: boolean; error?: string }>(
    'media',
    '/api/asr/uninstall',
    { method: 'POST', body: {}, timeoutMs: 15000, withInternalToken: true },
  );
  if (!res.ok || !res.data?.ok) {
    return { ok: false, error: res.data?.error || res.error || '卸载失败' };
  }
  return res.data;
}
export async function pollMediaInbox(platform: 'bili' | 'douyin') {
  type Poll = InboundStatus & {ok: boolean; collected?: { records: number; events: number; rejected: number }; missing_reason?: string; error?: string };
  const res = await requestBackend<Poll>('media','/api/inbound/poll',{
    method:'POST', body:{ platform }, timeoutMs:25000, withInternalToken:true,
  });
  if (!res.ok || !res.data?.ok || !res.data.collected)
    throw Error(res.data?.missing_reason || res.data?.error || res.error || '未能检查消息');
  return res.data.collected;
}
export async function reconcileMediaReceipt(platform: 'bili'|'douyin', taskId:string, messageId:string) {
  const r = await requestBackend<{ok:boolean;task?:P2TaskRecord;missing_reason?:string}>('media','/api/inbound/receipts',{
    method:'POST',body:{platform,taskId,kind:'delivered',messageId},withInternalToken:true,timeoutMs:6000,
  });
  if(!r.ok || !r.data?.ok || r.data.task?.id!==taskId || r.data.task.sentMessageId!==messageId || r.data.task.state!=='replied')
    throw Error(r.data?.missing_reason || r.error || '没有匹配的送达证据，请先检查当前页面');
}

export async function readCreationReview(id:string, platform:'bili'|'douyin', workId?:string) {
  type Review = {ok:boolean; advanced?:boolean; task?:CreationTask; missing_reason?:string; error?:string};
  const res = await requestBackend<Review>('media', '/api/creation/tasks/' + encodeURIComponent(id) + '/review-readback', {
    method:'POST', body:{platform,workId}, timeoutMs:25000, withInternalToken:true,
  });
  if (!res.ok || !res.data?.ok || !res.data.task || res.data.task.id !== id || res.data.task.platform !== platform)
    throw Error(res.data?.missing_reason || res.data?.error || res.error || '没有可核实的审核记录');
  return res.data;
}

export async function fetchP2Tasks(opts: { platform?: 'bili' | 'douyin'; status?: string; limit?: number } = {}): Promise<MediaResult<{ ok: boolean; tasks: P2TaskRecord[]; source?: string }>> {
  const q = new URLSearchParams();
  if (opts.platform) q.set('platform', opts.platform);
  if (opts.status) q.set('status', opts.status);
  if (opts.limit) q.set('limit', String(opts.limit));
  const query = q.toString();
  const res = await requestBackend<{ ok?: boolean; tasks?: P2TaskRecord[]; source?: string }>('media', `/api/p2/tasks${query ? '?' + query : ''}`, { timeoutMs: 6000, withInternalToken:true });
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'p2-tasks-not-wired');
  return { ok: res.ok && res.data?.ok === true && Array.isArray(res.data.tasks), tasks: res.data?.tasks ?? [], source: res.data?.source };
}

// ── 创作与投稿任务（UC 批准 / 平台上传预审 / 正式提交 / 审核中 / 通过或退回；提交不等于发布）──

export type CreationStage = 'planned' | 'uc-approved' | 'upload-precheck' | 'submitted' | 'reviewing' | 'approved' | 'returned' | 'rejected';
export interface CreationTask {
  id: string;
  platform: string;
  title: string;
  type: string;
  member?: string | null;
  stage: CreationStage;
  createdAt?: number;
  updatedAt?: number;
  submittedAt?: number | null;
  publishedAt?: number | null;
  platformUrl?: string | null;
  returnReason?: string | null;
  approvalId?: string | null;
  resultCode?: string | null;
  note?: string | null;
}

export async function fetchCreationTasks(platform: 'bili' | 'douyin'): Promise<MediaResult<{ ok: boolean; items: CreationTask[] }>> {
  const res = await requestBackend<{ ok?: boolean; items?: CreationTask[] }>('media', `/api/creation/tasks?platform=${platform}`, { timeoutMs: 8000 });
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-tasks-not-wired');
  return { ok: res.ok && res.data?.ok === true, items: res.data?.items ?? [] };
}

export async function createCreationTask(body: { platform: 'bili' | 'douyin'; title: string; type: string; member?: string }): Promise<MediaResult<{ ok: boolean; task: CreationTask }>> {
  const res = await requestBackend<{ ok?: boolean; task?: CreationTask }>('media', '/api/creation/tasks', { method: 'POST', body, withInternalToken: true, timeoutMs: 10000 });
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-create-not-wired');
  return { ok: res.ok && res.data?.ok === true && !!res.data.task, task: res.data?.task as CreationTask, error: res.error ?? undefined } as MediaResult<{ ok: boolean; task: CreationTask }> & { error?: string };
}

export async function decideCreationTask(id: string, platform: 'bili' | 'douyin', approve: boolean): Promise<MediaResult<{ ok: boolean; task: CreationTask }>> {
  const res = await requestBackend<{ ok?: boolean; task?: CreationTask }>('media', `/api/creation/tasks/${encodeURIComponent(id)}/approve`, {
    method: 'POST', body: { taskId: id, platform, approve }, withInternalToken: true, timeoutMs: 10000,
  });
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-approve-not-wired');
  return { ok: res.ok && res.data?.ok === true, task: res.data?.task as CreationTask, error: res.error ?? undefined } as MediaResult<{ ok: boolean; task: CreationTask }> & { error?: string };
}

export async function submitCreationTask(id: string, platform: 'bili' | 'douyin'): Promise<MediaResult<{ ok: boolean; task?: CreationTask; stage?: CreationStage; resultCode?: string; error?: string }>> {
  const res = await requestBackend<{ ok?: boolean; task?: CreationTask; stage?: CreationStage; resultCode?: string; error?: string }>(
    'media', `/api/creation/tasks/${encodeURIComponent(id)}/submit`, { method: 'POST', body: { taskId: id, platform }, withInternalToken: true, timeoutMs: 15000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-submit-not-wired');
  return { ok: res.ok && res.data?.ok === true, ...res.data };
}

export interface CreationSyncResult {
  ok: boolean;
  task?: CreationTask;
  synced?: boolean;
  code?: string;
  missing_reason?: string;
}
export async function syncCreationTask(id: string, platform: 'bili' | 'douyin'): Promise<MediaResult<CreationSyncResult>> {
  const res = await requestBackend<CreationSyncResult>(
    'media', `/api/creation/tasks/${encodeURIComponent(id)}/sync`, { method: 'POST', body: { taskId: id, platform }, withInternalToken: true, timeoutMs: 15000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-sync-not-wired');
  return { ok: res.ok && res.data?.ok === true, ...res.data };
}

export async function simulateCreationStage(id: string, platform: 'bili' | 'douyin', stage: CreationStage, note?: string): Promise<MediaResult<{ ok: boolean; task?: CreationTask; error?: string }>> {
  // 后端 /api/creation/tasks/:id/stage 只接受 upload-precheck..rejected；planned 回退走后端允许的阶段推进表外时不调用，避免误报成功。
  const res = await requestBackend<{ ok?: boolean; task?: CreationTask; error?: string }>(
    'media', `/api/creation/tasks/${encodeURIComponent(id)}/stage`, { method: 'POST', body: { taskId: id, platform, stage, note }, withInternalToken: true, timeoutMs: 10000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-stage-not-wired');
  return { ok: res.ok && res.data?.ok === true, task: res.data?.task, error: res.data?.error ?? res.error ?? undefined };
}

export async function deleteCreationTask(id: string, platform: 'bili' | 'douyin'): Promise<MediaResult<{ ok: boolean }>> {
  const res = await requestBackend<{ ok?: boolean }>(
    'media', `/api/creation/tasks/${encodeURIComponent(id)}?platform=${platform}`, { method: 'DELETE', withInternalToken: true, timeoutMs: 10000 },
  );
  if (isUnsupported(res)) return mediaUnsupported(res.error ?? '接口未接通', 'creation-delete-not-wired');
  return { ok: res.ok && res.data?.ok === true };
}

export interface P3MaterialT {
  platform: 'bili' | 'douyin'; contentId: string; title?: string; restricted?: boolean;
  subtitles?: Array<{ from: number; to: number; text: string }> | null;
  frames?: Array<{ at: number; label: string }>;
  transcript?: Array<{ from: number; to: number; text: string }> | null;
}

/** 仅演示/联验：登记一份合成素材到 console-media 内存（真实站点素材适配器未接入）。 */
export async function putP3Material(m: P3MaterialT): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; error?: string }>('media', '/api/p3/material', { method: 'POST', body: m, withInternalToken: true, timeoutMs: 6000 });
  return { ok: res.ok && res.data?.ok === true, error: res.data?.error ?? res.error ?? undefined };
}

export async function p3Call(path: 'recognize' | 'subtitles' | 'frame' | 'transcript', body: Record<string, unknown>): Promise<Record<string, unknown>> {
  const res = await requestBackend<Record<string, unknown>>('media', '/api/p3/' + path, { method: 'POST', body, timeoutMs: 8000 });
  return res.data ?? { ok: false, code: 'backend-unreachable', error: res.error ?? '媒体服务不可达' };
}

/** 管理页只读试用：以选定成员身份经 media_call 走一次已实测的只读查询（仍受成员权限/账号确认/实例在线约束）。 */
export async function fetchMediaFrame(member: string, id: string, platform: 'bili'|'douyin') {
  const r = await requestBackend<{ok:boolean;member:string;target:string;mimeType:string;dataBase64:string}>('media','/api/screenshot/fetch',{
    method:'POST',body:{id},headers:{'x-console-member':member},withInternalToken:true,timeoutMs:6000,
  });
  const d = r.data;
  if (!r.ok || !d?.ok || d.member !== member || d.target !== platform+':video' || d.mimeType !== 'image/png' || !d.dataBase64) throw Error('当前帧不可用');
  return 'data:image/png;base64,'+d.dataBase64;
}

export async function mediaReadonlyTrial(memberId: string, platform: 'bili' | 'douyin', op: string, args: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
  const res = await requestBackend<Record<string, unknown>>('media', '/api/media_call', {
    method: 'POST', body: { platform, op, args }, headers: { 'x-console-member': memberId }, withInternalToken: true, timeoutMs: 30000,
  });
  const data = res.data ?? { ok: false, code: 'backend-unreachable', missing_reason: res.error ?? '媒体服务不可达' };
  // 外部工具结果逐条保留 _ucOrigin（来源、防注入提醒与拒绝敏感请求提示），本人直发免提示；前端如实展示，不改写。
  return data;
}

export interface P4Item { platform: string; id: string; permissionPoint: string; policy: string; scope: string; failureCode: string; verification: string; verifiedOnRealSite: boolean; available: boolean; unavailableReasons: string[]; note?: string; syntheticReady?: boolean; }

export async function fetchP4Catalog(platform: 'bili' | 'douyin'): Promise<P4Item[] | null> {
  // 管理页只持内部凭条、没有成员身份：只读取元数据（policy=deny / available=false）；实际调用仍须认证成员。
  const res = await requestBackend<{ ok?: boolean; items?: P4Item[]; metaOnly?: boolean }>('media', '/api/p4/catalog', { method: 'POST', body: { platform }, withInternalToken: true, timeoutMs: 6000 });
  return res.ok && res.data?.ok ? (res.data.items ?? []) : null;
}

export async function fetchMediaAudit(limit = 80): Promise<Array<Record<string, unknown>>> {
  const res = await requestBackend<{ ok?: boolean; items?: Array<Record<string, unknown>> }>('media', `/api/audit?limit=${limit}`, { timeoutMs: 6000, withInternalToken: true });
  return res.ok && res.data?.ok ? (res.data.items ?? []) : [];
}

/** 桌面端媒体实例状态（Tauri 侧，不经过 console-media） */
export async function invokeMediaStatus(): Promise<Record<string, unknown> | null> {
  const invoke = getTauriInvoke();
  if (!invoke) return null;
  try { return await invoke<Record<string, unknown>>('media_status'); } catch { return null; }
}

export async function invokeMediaEnsure(platform: 'bili' | 'douyin'): Promise<{ ok: boolean; error?: string }> {
  const invoke = getTauriInvoke();
  if (!invoke) return { ok: false, error: '桌面端不可用' };
  try { await invoke('media_ensure', { platform }); return { ok: true }; } catch (e) { return { ok: false, error: String(e) }; }
}

export async function invokeMediaDestroy(platform: 'bili' | 'douyin'): Promise<void> {
  const invoke = getTauriInvoke();
  if (invoke) { try { await invoke('media_destroy', { platform }); } catch { /* ignore */ } }
}

export async function invokeMediaSetBounds(
  platform: 'bili' | 'douyin',
  visible: boolean,
  x: number,
  y: number,
  width: number,
  height: number,
  overlays: Array<{ x: number; y: number; width: number; height: number; radius?: number }> = [],
): Promise<void> {
  const invoke = getTauriInvoke();
  if (invoke) {
    try {
      await invoke('media_set_bounds', { platform, visible, x, y, width, height, overlays });
    } catch {
      /* ignore */
    }
  }
}

export async function invokeMediaMute(platform: 'bili' | 'douyin', muted: boolean): Promise<{ ok: boolean; error?: string }> {
  const invoke = getTauriInvoke();
  if (!invoke) return { ok: false, error: '桌面端不可用' };
  try { await invoke('media_set_muted', { platform, muted }); return { ok: true }; } catch (e) { return { ok: false, error: String(e) }; }
}

/** 导航媒体实例到允许的平台页面（仅两平台首页/本人页；用于账号确认前打开正确的页面）。 */
export async function invokeMediaNavigate(platform: 'bili' | 'douyin', url: string): Promise<{ ok: boolean; error?: string }> {
  const invoke = getTauriInvoke();
  if (!invoke) return { ok: false, error: '桌面端不可用' };
  try { await invoke('media_navigate', { platform, url }); return { ok: true }; } catch (e) { return { ok: false, error: String(e) }; }
}

/** 通知桌面端刷新注册到 console-media 的信息（通道地址/令牌只走 Tauri 内部，不暴露给页面）。 */
export async function registerMediaBridge(): Promise<void> {
  const invoke = getTauriInvoke();
  if (invoke) { try { await invoke('media_register_bridge'); } catch { /* ignore */ } }
}
