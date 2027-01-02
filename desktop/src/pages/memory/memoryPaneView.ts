import type { PoolMemoryItem, HandoverItem, EventAnchorItem, EpisodicItem } from '../../api/types';
export type PoolViewItem = PoolMemoryItem & { status?: string; pendingSemanticReview?: boolean; workspaceLabel?: string };
export type HandoverViewItem = HandoverItem & { workspaceLabel?: string };
export type EventViewItem = Omit<EventAnchorItem, 'status'> & { status: string; eventSummary?: string; body?: string; workspaceLabel?: string };
export type EpisodeViewItem = EpisodicItem & { workspaceLabel?: string };
export type PaneLoadState = { loading?: boolean; error?: string; retry?: () => void };
export type PoolStatus = 'all' | 'active' | 'archived';
export const recordKey = (r: {id: number | string; displayId?: string}) => r.displayId ?? String(r.id);
export const recordStatus = (status?: string) => status === 'active' ? '有效' : status === 'archived' ? '已归档' : status === 'deleted' ? '已删除' : status === 'forgotten' ? '已遗忘' : status || '状态未标注';
export const knownHeat = (n: number) => Number.isFinite(n) && n >= 0 && n <= 100;
export function partitionPool(items: PoolViewItem[], status: PoolStatus, limit: number) {
  const visible = items.filter(r => status === 'all' || r.status === status);
  const low = visible.filter(r => r.status === 'active' && r.kind !== 'pending' && !r.pendingSemanticReview && knownHeat(r.heat) && r.heat < limit);
  const ids = new Set(low.map(recordKey));
  return { visible, low, high: visible.filter(r => !ids.has(recordKey(r))) };
}
export function authorFilterIds(memberIds: readonly string[], known: readonly string[]): string[] { return [...new Set([...memberIds, ...known])].filter(id => id !== 'all'); }
export function displayAuthor(id: string, fallback?: string) { return id === 'shared' ? '共享' : fallback || id || '未标注作者'; }