/**
 * UC Git 画布统一视觉语法（正交状态系统）。
 *
 * 设计约束（依据《UC Git 画布｜节点专项说明》）：
 *   1. 透明度 / 填充形态只表达「提交与工作状态」（空仓起点 / 未提交 / 搁置 / 新分支虚节点 / 冲突 / 已提交）。
 *   2. 颜色（色相）只表达「本地与远端同步状态」（已同步 / 仅本地 / 仅云端 / 分叉 / 离线本地视图）。
 *   3. 实线与虚线共享完全相同的路径几何（同轨水平直线、跨轨统一路径），仅通过线型与不透明度区分是否落盘。
 *   4. 聚焦单个仓库时，其他仓库的变灰是画布焦点反馈（整块降饱和度），不修改节点自身状态。
 */

export type NodeCommitKind =
  | 'empty-root'
  | 'uncommitted'
  | 'stashed'
  | 'virtual-branch'
  | 'conflict'
  | 'committed';

export type NodeSyncState =
  | 'synced'
  | 'local-only'
  | 'remote-only'
  | 'diverged'
  | 'offline';

export type EdgeStyleKind = 'solid' | 'dashed' | 'preview' | 'conflict';

export interface SyncStateMeta {
  state: NodeSyncState;
  label: string;
  desc: string;
  colorVar: string;
}

export const SYNC_STATE_META: Record<NodeSyncState, SyncStateMeta> = {
  synced: {
    state: 'synced',
    label: '两边都有',
    desc: '本地与远端已同步',
    colorVar: 'var(--git-sync-synced)',
  },
  'local-only': {
    state: 'local-only',
    label: '仅本地',
    desc: '本地已有，尚未推送到远端',
    colorVar: 'var(--git-sync-local)',
  },
  'remote-only': {
    state: 'remote-only',
    label: '仅云端',
    desc: '远端已有，本地尚未拉取',
    colorVar: 'var(--git-sync-remote)',
  },
  diverged: {
    state: 'diverged',
    label: '分支分叉',
    desc: '本地与远端末端不同，各有独有提交',
    colorVar: 'var(--git-sync-diverged)',
  },
  offline: {
    state: 'offline',
    label: '本地视图',
    desc: '未登录或未获取远端，不代表远端没有',
    colorVar: 'var(--git-sync-offline)',
  },
};

export interface NodeKindMeta {
  kind: NodeCommitKind;
  label: string;
  desc: string;
}

export const NODE_KIND_LEGEND: NodeKindMeta[] = [
  { kind: 'committed', label: '已真实提交', desc: '实心不透明，仅由真实提交产生' },
  { kind: 'uncommitted', label: '有改动未提交', desc: '半透半实，点击查看并提交改动' },
  { kind: 'virtual-branch', label: '新分支虚节点', desc: '虚线空心，尚无独立提交占位' },
  { kind: 'empty-root', label: '空仓起点', desc: '半透明占位，暂无提交与改动' },
  { kind: 'stashed', label: '临时搁置', desc: '原位变灰，恢复后还原未提交态' },
  { kind: 'conflict', label: '合并冲突', desc: '双环警示，解决或取消合并后恢复' },
];

export const SYNC_STATE_LEGEND: SyncStateMeta[] = [
  SYNC_STATE_META.synced,
  SYNC_STATE_META['local-only'],
  SYNC_STATE_META['remote-only'],
  SYNC_STATE_META.diverged,
  SYNC_STATE_META.offline,
];

export interface EdgeLegendItem {
  id: string;
  style: EdgeStyleKind;
  active?: boolean;
  label: string;
  desc: string;
}

export const EDGE_LEGEND: EdgeLegendItem[] = [
  { id: 'solid-active', style: 'solid', active: true, label: '当前分支实线', desc: '当前检出分支的已提交主链' },
  { id: 'solid-normal', style: 'solid', active: false, label: '其他 / 已合入实线', desc: '历史分支或已闭环合并连线' },
  { id: 'dashed', style: 'dashed', active: false, label: '工作态虚线', desc: '连向未提交节点或新分支虚节点' },
  { id: 'preview', style: 'preview', active: false, label: '拖拽 / 合并预览', desc: '拖动或双选时的临时方向指示' },
];

/**
 * 将后端提交同步状态 + 仓库远端可见性 + 分叉末端标记，归一化为统一的 NodeSyncState。
 */
export function resolveNodeSyncState(
  state: 'both' | 'local' | 'remote' | undefined,
  hasRemoteRefs: boolean,
  isDivergedTip = false,
): NodeSyncState {
  if (isDivergedTip) return 'diverged';
  if (!hasRemoteRefs || !state) return 'offline';
  if (state === 'both') return 'synced';
  if (state === 'local') return 'local-only';
  return 'remote-only';
}

/** 同步状态 → CSS 语义变量。 */
export function syncStateColor(syncState: NodeSyncState): string {
  return SYNC_STATE_META[syncState].colorVar;
}

/** 同步状态 → 中文标签。 */
export function syncStateLabel(syncState: NodeSyncState): string {
  return SYNC_STATE_META[syncState].label;
}

/** 分支同步状态后缀（用于悬浮提示与分支状态展示）。 */
export function formatBranchSyncSuffix(branch: {
  diverged?: boolean;
  ahead?: number;
  behind?: number;
}): string {
  const ahead = branch.ahead ?? 0;
  const behind = branch.behind ?? 0;
  if (branch.diverged || (ahead > 0 && behind > 0)) return '已分叉';
  if (ahead > 0) return `领先 ${ahead}`;
  if (behind > 0) return `落后 ${behind}`;
  return '';
}
