import type { ProxyResponse } from '../api/client';
import type { OfficeV2MemberResponse } from '../api/types';

export interface VerifiedLocalSessionCandidate {
  agentId: string;
  sessionId: string;
  workspacePath: string;
  source: string;
}

export interface OfficeBindRecoveryDeps {
  roomId: string;
  agentId: string;
  expectedOldSession: string;
  candidate: VerifiedLocalSessionCandidate;
  isStillActiveRoom: () => boolean;
  bindMember: (payload: {
    kind: 'local';
    wake_mode: 'auto';
    expected_old_session: string;
    new_session_id: string;
  }) => Promise<ProxyResponse<OfficeV2MemberResponse>>;
  registerSession: (payload: {
    agentId: string;
    sessionId: string;
    workspace: string;
  }) => Promise<ProxyResponse<{ ok?: boolean; error?: string; message?: string }>>;
}

export type OfficeBindRecoveryResult =
  | { ok: true; recovered: boolean }
  | { ok: false; aborted?: boolean; code?: string; message: string };

const VERIFIED_LOCAL_SOURCES = new Set([
  'antigravity',
  'codex',
  'fish',
  'dsh',
  'deepseek-host',
  'host-scan',
  'local-host',
]);

export function extractOfficeErrorCode(res: ProxyResponse<OfficeV2MemberResponse>): string | undefined {
  const data = res.data as unknown as Record<string, unknown> | null;
  if (typeof data?.code === 'string' && data.code.trim()) return data.code.trim();
  return undefined;
}

export function extractOfficeErrorMessage(res: ProxyResponse<OfficeV2MemberResponse>): string {
  const data = res.data as unknown as Record<string, unknown> | null;
  const msg =
    (typeof data?.message === 'string' && data.message.trim()) ||
    (typeof data?.error === 'string' && data.error.trim()) ||
    (typeof res.error === 'string' && res.error.trim()) ||
    '';
  if (msg) return msg;
  return res.status ? `HTTP ${res.status}` : '绑定失败，已保留原设置';
}

export function isUnregisteredSessionError(res: ProxyResponse<OfficeV2MemberResponse>): boolean {
  const code = extractOfficeErrorCode(res);
  if (code === 'OFFICE_SESSION_UNREGISTERED') return true;
  if (res.status === 404 && extractOfficeErrorMessage(res).includes('not registered')) return true;
  return false;
}

/**
 * 仅对可核验归属的本地真实会话允许自动补登记：
 * - 必须有非空 agentId、sessionId、真实本地工作区路径；
 * - 必须来自本地宿主会话扫描源（非空且非 remote）。
 */
export function canAutoRegisterLocalCandidate(candidate: VerifiedLocalSessionCandidate): boolean {
  const aid = candidate.agentId.trim();
  const sid = candidate.sessionId.trim();
  const ws = candidate.workspacePath.trim();
  const src = candidate.source.trim().toLowerCase();
  if (!aid || !sid || !ws) return false;
  if (sid.startsWith('remote:') || src.includes('remote')) return false;
  if (!src) return false;
  // 允许具体宿主名或包含已知本地宿主标识的来源
  if (VERIFIED_LOCAL_SOURCES.has(src)) return true;
  return (
    src.includes('antigravity') ||
    src.includes('codex') ||
    src.includes('fish') ||
    src.includes('dsh') ||
    src.includes('host') ||
    src.includes('local') ||
    src.includes('sqlite') ||
    src.includes('db')
  );
}

/**
 * Office v2 本地会话绑定：
 * 1. 先按原 expectedOldSession 调原子绑定；
 * 2. 若返回 OFFICE_SESSION_UNREGISTERED：
 *    - 仅当候选会话可核验本地归属与工作区时，向控制面补登记；
 *    - 登记前后均检查房间未切换（防切房覆盖）；
 *    - 沿用原 expectedOldSession 重试一次（防并发抢绑），绝不绕过归属或工作区校验；
 * 3. 若无法核验，给出明确提示。
 */
export async function bindLocalOfficeSessionWithRecovery(
  deps: OfficeBindRecoveryDeps,
): Promise<OfficeBindRecoveryResult> {
  const payload = {
    kind: 'local' as const,
    wake_mode: 'auto' as const,
    expected_old_session: deps.expectedOldSession,
    new_session_id: deps.candidate.sessionId,
  };

  const first = await deps.bindMember(payload);
  if (!deps.isStillActiveRoom()) {
    return { ok: false, aborted: true, message: '房间已切换，已取消本次绑定' };
  }
  if (first.ok && first.data?.ok) {
    return { ok: true, recovered: false };
  }

  if (!isUnregisteredSessionError(first)) {
    return {
      ok: false,
      code: extractOfficeErrorCode(first),
      message: extractOfficeErrorMessage(first),
    };
  }

  if (!canAutoRegisterLocalCandidate(deps.candidate)) {
    return {
      ok: false,
      code: 'OFFICE_SESSION_UNREGISTERED',
      message: '该会话尚未在控制面登记，且无法核验其本地宿主归属或工作区路径；请先在该宿主会话中发一次消息或调用一次 UC 工具后再绑定',
    };
  }

  const reg = await deps.registerSession({
    agentId: deps.agentId,
    sessionId: deps.candidate.sessionId,
    workspace: deps.candidate.workspacePath.trim(),
  });
  if (!deps.isStillActiveRoom()) {
    return { ok: false, aborted: true, message: '房间已切换，已中止补登记后的重试' };
  }
  if (!reg.ok || reg.data?.ok === false) {
    const regMsg = reg.data?.message || reg.data?.error || reg.error || `HTTP ${reg.status}`;
    return {
      ok: false,
      code: 'OFFICE_SESSION_REGISTER_FAILED',
      message: `控制面补登记本地会话失败：${regMsg}`,
    };
  }

  // 严格沿用原 expected_old_session 重试一次，防并发覆盖
  const retry = await deps.bindMember(payload);
  if (!deps.isStillActiveRoom()) {
    return { ok: false, aborted: true, message: '房间已切换，已忽略过期绑定响应' };
  }
  if (retry.ok && retry.data?.ok) {
    return { ok: true, recovered: true };
  }
  return {
    ok: false,
    code: extractOfficeErrorCode(retry),
    message: extractOfficeErrorMessage(retry),
  };
}
