import { useEffect } from 'react';
import { usePresence } from '../../hooks/usePresence';
import { branchStateSuffix, formatFullTime, nodeStateLabel } from '../gitCanvasLayout';
import { EDGE_LEGEND, NODE_KIND_LEGEND, SYNC_STATE_LEGEND, resolveNodeSyncState, syncStateColor } from '../gitVisualSystem';
import type { GitAttributionBySha } from '../../api/types';
import { type CanvasCommitVM, type CanvasBranchVM } from './gitCanvasHelpers';

// ── 悬浮署名提示（画布外层用）──────────────────────────────────────────────

/**
 * 节点悬浮提示。
 *
 * 老大定案：**悬浮只看署名** —— `提交：猫猫 · 推送：大肥鱼`；
 * 没有推送记录就只显示 `提交：猫猫`。时间标全（年月日时分秒 + 时区）。
 * 归因缺失（外面直接跑的 git）显示「操作者未知」，不靠 GitHub 署名硬猜。
 */
export function AttributionTooltip({
  commit,
  attribution,
  resolveActorName,
  branches,
  hasRemoteRefs = false,
  incompleteBranches,
  x,
  y,
}: {
  commit: CanvasCommitVM | null;
  attribution?: GitAttributionBySha;
  /** 名字解析（成员卡当前称呼 → 名字快照）。不传就一律用快照 */
  resolveActorName?: (agentId: string | null | undefined, snapshot: string) => string;
  /** 指向这笔提交的本地分支（2026-12-09 补：分叉/领先/落后在这里给） */
  branches?: CanvasBranchVM[];
  hasRemoteRefs?: boolean;
  /** 历史不足、合并状态判不出来的分支名（dot #1288）。给了就在分支名后标出来 */
  incompleteBranches?: string[];
  /** 屏幕坐标（跟鼠标走，不固定在角落） */
  x?: number;
  y?: number;
}) {
  if (!commit) return null;
  const known = attribution?.known ?? false;
  const committed = attribution?.committed ?? null;
  const pushed = attribution?.pushed ?? null;
  const isDiverged = (branches ?? []).some((b) => b.diverged || ((b.ahead ?? 0) > 0 && (b.behind ?? 0) > 0));
  const syncState = resolveNodeSyncState(commit.state, hasRemoteRefs, isDiverged);
  const syncColor = syncStateColor(syncState);
  const syncText = nodeStateLabel(commit.state, hasRemoteRefs, isDiverged);
  // ⚠️ 形状要点（2026-12-10 对齐）：`committedBy` 是**名字字符串**（兼容字段），
  //    结构化署名在 `committed` / `pushed`。原来这里读 `committedBy.agentName`
  //    永远是 undefined —— 署名一直不显示。
  const pick = (actor: typeof committed, fallback?: string): string => {
    const snapshot = actor?.agentName || fallback || '';
    if (!snapshot) return '';
    return resolveActorName ? resolveActorName(actor?.agentId ?? null, snapshot) : snapshot;
  };
  // 没记录时不拿兼容字段兜底（见 GitPanels 同款说明）：完全没记录时由 known 分支说一次
  const committedBy = committed ? pick(committed, attribution?.committedBy) : '';
  const pushedBy = pushed ? pick(pushed, attribution?.pushedBy) : '';

  return (
    <div
      className="glass-island-strong fade-in"
      style={{
        position: 'fixed',
        left: Math.max(8, Math.min((x ?? 0) + 14, window.innerWidth - 292)),
        top: (y ?? 0) > window.innerHeight - 150 ? undefined : (y ?? 0) + 14,
        bottom: (y ?? 0) > window.innerHeight - 150 ? window.innerHeight - (y ?? 0) + 10 : undefined,
        padding: '6px 10px',
        borderRadius: 'var(--radius-control)',
        fontSize: 11.5,
        pointerEvents: 'none',
        maxWidth: 280,
        zIndex: 'var(--z-popover)',
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
        <div style={{ fontWeight: 600, color: 'var(--text-primary)', minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
          {commit.subject || commit.short}
        </div>
        <span
          className="mono"
          style={{
            flexShrink: 0,
            display: 'inline-flex',
            alignItems: 'center',
            gap: 4,
            fontSize: 10.5,
            color: syncColor,
          }}
        >
          <span style={{ width: 6, height: 6, borderRadius: '50%', background: syncColor, display: 'inline-block' }} />
          {syncText}
        </span>
      </div>
      <div className="mono" style={{ color: 'var(--text-secondary)', marginTop: 3 }}>
        {commit.author || '未知作者'} · {commit.short} · {formatFullTime(commit.date)}
      </div>
      {known && (committedBy || pushedBy) && (
        <div style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>
          UC 署名：{[committedBy && `提交 ${committedBy}`, pushedBy && `推送 ${pushedBy}`].filter(Boolean).join(' · ')}
        </div>
      )}
      {pushed?.at && (
        <div className="mono" style={{ color: 'var(--text-secondary)', marginTop: 1 }}>
          推送 {formatFullTime(pushed.at)}
        </div>
      )}
      {/* 分支名 + 第四态：两边各有对方没有的新提交才叫「已分叉」，只是多走几步是领先/落后 */}
      {branches && branches.length > 0 && (
        <div className="mono" style={{ color: 'var(--text-secondary)', marginTop: 3 }}>
          {branches.map((b, i) => {
            const suffix = branchStateSuffix(b);
            // 历史不足 ⇒ 合并状态判不出来（dot #1288），不能当未合并，标出来。
            // ⚠️ head 不在提交集里的分支（比 limit 还新）悬浮不到任何节点，
            //    那种只在块头的「合并状态未判定」标记里给名字。
            const unknown = incompleteBranches?.includes(b.name) ?? false;
            return (
              <span key={b.ref}>
                {i > 0 && ' · '}
                <span style={{ color: suffix === '已分叉' || unknown ? 'var(--accent-amber)' : 'var(--accent-blue)' }}>
                  {b.name}
                </span>
                {suffix && `（${suffix}）`}
                {unknown && '（合并状态未判定）'}
              </span>
            );
          })}
        </div>
      )}
    </div>
  );
}

// ── 可开关图例侧栏 ─────────────────────────────────────────────────────────

export function GitLegendPresence({ open, docked, onClose }: { open: boolean; docked: boolean; onClose: () => void }) {
  const { present, closing } = usePresence(open, 145);
  if (!present) return null;
  return <GitLegendPanel docked={docked} closing={closing} onClose={onClose} />;
}

function GitLegendPanel({ docked, closing, onClose }: { docked: boolean; closing?: boolean; onClose: () => void }) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onClose]);

  return (
    <aside
      id="git-canvas-legend"
      className="glass-island-strong git-legend-panel uc-menu-pop"
      data-docked={docked}
      data-closing={closing || undefined}
      aria-label="画布节点与连线图例"
      onMouseDown={(e) => e.stopPropagation()}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
    >
      <div className="git-legend-header">
        <span style={{ fontSize: 12.5, fontWeight: 600, color: 'var(--text-primary)' }}>画布图例</span>
        <button
          type="button"
          className="ghost-btn"
          style={{ padding: '2px 7px', fontSize: 11 }}
          onClick={onClose}
        >
          收起
        </button>
      </div>

      <div className="hairline" style={{ flexShrink: 0 }} />

      <div className="git-legend-body">
        <div className="git-legend-section">
          <div className="git-legend-title">节点形态（提交与工作状态）</div>
          <div className="git-legend-row">
            <svg className="git-legend-swatch" viewBox="0 0 28 16" aria-hidden="true">
              <circle cx={7} cy={8} r={6} className="git-tip-halo" stroke="var(--accent-blue)" />
              <circle cx={21} cy={8} r={6} className="git-tip-halo" stroke="var(--accent-amber)" />
            </svg>
            <span>蓝圈为当前提交，金圈表示带标签</span>
          </div>
          {NODE_KIND_LEGEND.map((item) => (
            <div key={item.kind} className="git-legend-row">
              <svg className="git-legend-swatch" viewBox="0 0 28 16" aria-hidden="true">
                {item.kind === 'committed' && (
                  <circle cx={14} cy={8} r={5.2} className="git-commit-core" fill="var(--git-sync-synced)" />
                )}
                {item.kind === 'uncommitted' && (
                  <>
                    <circle
                      cx={14}
                      cy={8}
                      r={5.4}
                      className="git-node-uncommitted-outer"
                      style={{ fill: 'var(--git-sync-local)', stroke: 'var(--git-sync-local)' }}
                    />
                    <circle cx={14} cy={8} r={2.2} className="git-node-uncommitted-inner" style={{ fill: 'var(--git-sync-local)' }} />
                  </>
                )}
                {item.kind === 'virtual-branch' && (
                  <circle
                    cx={14}
                    cy={8}
                    r={5.2}
                    className="git-node-virtual"
                    style={{ fill: 'var(--git-sync-local)', stroke: 'var(--git-sync-local)' }}
                  />
                )}
                {item.kind === 'empty-root' && (
                  <circle cx={14} cy={8} r={5.2} className="git-node-empty-root" />
                )}
                {item.kind === 'stashed' && (
                  <circle cx={14} cy={8} r={5.2} className="git-node-stashed" />
                )}
                {item.kind === 'conflict' && (
                  <>
                    <circle cx={14} cy={8} r={7.2} className="git-node-conflict-ring" />
                    <circle cx={14} cy={8} r={4.4} fill="var(--git-sync-diverged)" fillOpacity={0.75} />
                  </>
                )}
              </svg>
              <div style={{ minWidth: 0 }}>
                <div className="git-legend-label">{item.label}</div>
                <div className="git-legend-desc">{item.desc}</div>
              </div>
            </div>
          ))}
        </div>

        <div className="hairline" />

        <div className="git-legend-section">
          <div className="git-legend-title">节点颜色（本地 / 远端同步）</div>
          {SYNC_STATE_LEGEND.map((item) => (
            <div key={item.state} className="git-legend-row">
              <svg className="git-legend-swatch" viewBox="0 0 28 16" aria-hidden="true">
                {item.state === 'diverged' && (
                  <circle cx={14} cy={8} r={7.2} className="git-node-diverged-ring" />
                )}
                <circle cx={14} cy={8} r={5} fill={item.colorVar} />
              </svg>
              <div style={{ minWidth: 0 }}>
                <div className="git-legend-label">{item.label}</div>
                <div className="git-legend-desc">{item.desc}</div>
              </div>
            </div>
          ))}
        </div>

        <div className="hairline" />

        <div className="git-legend-section">
          <div className="git-legend-title">连线样式（同几何、实虚分态）</div>
          {EDGE_LEGEND.map((item) => (
            <div key={item.id} className="git-legend-row">
              <svg className="git-legend-swatch" viewBox="0 0 28 16" aria-hidden="true">
                <path
                  d="M 2 11 C 10 11, 16 5, 26 5"
                  className="git-commit-edge"
                  data-edge-style={item.style}
                  data-active={item.active ? 'true' : 'false'}
                  style={item.style === 'preview' ? { stroke: 'var(--git-sync-local)' } : undefined}
                />
              </svg>
              <div style={{ minWidth: 0 }}>
                <div className="git-legend-label">{item.label}</div>
                <div className="git-legend-desc">{item.desc}</div>
              </div>
            </div>
          ))}
        </div>
      </div>
    </aside>
  );
}
