import { requestBackend } from '../../api/client';
import type { PoolKind } from '../../api/types';

export function formatHours(h: number): string {
  if (!Number.isFinite(h) || h <= 0) return '0h';
  return `${h.toFixed(1)}h`;
}

export function formatSessionDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '0m';
  const totalMin = Math.floor(ms / 60000);
  const h = Math.floor(totalMin / 60);
  const m = totalMin % 60;
  return h > 0 ? `${h}h ${m}m` : `${m}m`;
}

export const POOL_KIND_LABELS: Record<PoolKind, string> = {
  pitfall: '踩坑',
  work: '进展',
  fact: '事实',
  todo: '待办',
  rule: '规则',
  said: '原话',
};

export const POOL_KINDS: PoolKind[] = ['pitfall', 'work', 'fact', 'todo', 'rule', 'said'];

// 维护任务：字段照 `rust/crates/console-memory/src/tasks.rs` 的 `get_task`（GET /tasks 的
// `tasks[]` 就是这个形状）。state 的取值见 tasks.rs：claimable / in_progress / pending_apply /
// done / failed / cancelled。
export interface MaintTask {
  id: string;
  kind: string;
  state: string;
  total: number;
  createdAt: number;
  finishedAt?: number | null;
  error?: string | null;
}

export const MAINT_KIND_LABELS: Record<string, string> = {
  extract: '原话提炼',
  digest: '竞争档消化',
  dream: '静态层做梦',
};

// 历史版本：形状照 `rust/crates/console-memory/src/buckets.rs:475` 的 `list_versions`
// （current 取 memos 表，history 取 memos_history 表）。
export interface MemoVersion {
  version: number;
  topic: string;
  content: string;
  status: string;
  archivedAt?: number;
  reason?: string | null;
}

export const MAINT_STATE_LABELS: Record<string, string> = {
  claimable: '待领取',
  in_progress: '进行中',
  pending_apply: '待落库',
  done: '已完成',
  failed: '失败',
  cancelled: '已取消',
};

export function formatMaintTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '';
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export async function fetchMaintTasks(): Promise<{ ok: boolean; tasks: MaintTask[]; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; tasks?: MaintTask[]; error?: string }>('memory', '/tasks', {
    timeoutMs: 4000,
  });
  if (!res.ok) return { ok: false, tasks: [], error: res.data?.error ?? res.error ?? `HTTP ${res.status}` };
  const tasks = Array.isArray(res.data?.tasks) ? res.data!.tasks : [];
  return { ok: true, tasks };
}

export async function restoreMemoVersion(
  which: 'user' | 'agent',
  memoId: number,
  version: number,
  owner: string,
): Promise<{ ok: boolean; version?: number; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; version?: number; error?: string }>(
    'memory',
    `/bucket/${which}/restore?agent=${encodeURIComponent(owner)}`,
    { method: 'POST', body: { id: memoId, version }, withInternalToken: true, timeoutMs: 5000 },
  );
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? `HTTP ${res.status}` };
  }
  return { ok: true, version: res.data?.version };
}

export async function fetchMemoVersions(
  which: 'user' | 'agent',
  memoId: number,
  owner: string,
): Promise<{ ok: boolean; currentVersion?: number; history: MemoVersion[]; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    current?: { version?: number };
    history?: MemoVersion[];
    error?: string;
  }>('memory', `/bucket/${which}/versions?agent=${encodeURIComponent(owner)}&id=${memoId}`, {
    withInternalToken: true,
    timeoutMs: 4000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, history: [], error: res.data?.error ?? res.error ?? `HTTP ${res.status}` };
  }
  return {
    ok: true,
    currentVersion: typeof res.data?.current?.version === 'number' ? res.data.current.version : undefined,
    history: Array.isArray(res.data?.history) ? res.data!.history : [],
  };
}
