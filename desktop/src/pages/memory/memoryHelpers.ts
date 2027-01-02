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
  unknown:'未分类',pending:'待复核',pitfall: '踩坑',
  work: '进展',
  fact: '事实',
  todo: '待办',
  rule: '规则',
  said: '原话',
};

export const POOL_KINDS: PoolKind[] = ['unknown','pending','pitfall', 'work', 'fact', 'todo', 'rule', 'said'];

export function formatMaintTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '';
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}
