import { useCallback, useEffect, useMemo, useState, type MouseEvent } from 'react';
import { Copy, FolderOpen, Link2, MessageSquareText, RefreshCw } from 'lucide-react';
import { fetchAgentWorkspaces } from '../api/client';
import type { AgentWorkspaceGroup, OfficeMember } from '../api/types';
import { ContextRing } from '../components/ContextRing';
import type { ContextRingSample } from '../components/contextRingState';
import { copyText } from '../utils/clipboard';
import {
  classifyMemberById,
  type MemberClassificationEvidence,
} from '../utils/memberClassification';
import {
  buildDailyHeatmapMatrix,
  formatTotalTokens,
  todayIsoShanghai,
  type AgentUsageSummary,
} from './usageHeatmap';
import './usagePage.css';

export interface UsagePageProps {
  /** Whether the left main navigation island is collapsed. */
  navCollapsed?: boolean;
  /** All office members; remote members are filtered out automatically. */
  members: readonly OfficeMember[];
  /** Unified member classification evidence map computed once in `App.tsx`. */
  memberEvidence:
    | Map<string, MemberClassificationEvidence>
    | Record<string, MemberClassificationEvidence>
    | null;
  /** Per-agent offline native usage summaries keyed by lowercase `agentId` or as array. */
  usageByAgent:
    | readonly AgentUsageSummary[]
    | Record<string, AgentUsageSummary>
    | Map<string, AgentUsageSummary>
    | null;
  /** Live context snapshots keyed by sessionId (shared with OfficePage). */
  contextSnapshots?: Record<string, ContextRingSample>;
  /** True when latest context polling failed (freezes existing rings grey). */
  contextReadFailed?: boolean;
  /** Optional manual refresh hook. */
  onRefreshUsage?: () => Promise<void> | void;
  /** Optional toast callback (e.g. after copying sessionId). */
  onNotify?: (msg: string) => void;
  /** Optional symmetric exit animation flag (`data-closing="true"`). */
  closing?: boolean;
  /** Optional fixed end date (`YYYY-MM-DD`, Asia/Shanghai) for heatmap alignment. */
  endDateIso?: string;
}

type SpanOption = 13 | 26 | 52;

const SPAN_OPTIONS: Array<{ weeks: SpanOption; label: string }> = [
  { weeks: 13, label: '近 90 天' },
  { weeks: 26, label: '近半年' },
  { weeks: 52, label: '近一年' },
];

interface HoveredCellTip {
  date: string;
  tokens: number;
  x: number;
  y: number;
  below: boolean;
}

interface ResolvedSessionMeta {
  workspaceName: string;
  workspacePath: string;
  sessionTitle: string;
  sessionId: string;
}

interface MemberHostView {
  loaded: boolean;
  source?: string;
  boundMatch: ResolvedSessionMeta | null;
  latestActive: ResolvedSessionMeta | null;
}

function lookupUsage(
  usageByAgent: UsagePageProps['usageByAgent'],
  agentId: string,
): AgentUsageSummary | null {
  if (!usageByAgent) return null;
  const lower = agentId.trim().toLowerCase();
  if (usageByAgent instanceof Map) {
    if (usageByAgent.has(agentId)) return usageByAgent.get(agentId) ?? null;
    if (usageByAgent.has(lower)) return usageByAgent.get(lower) ?? null;
    for (const [k, v] of usageByAgent) {
      if (k.trim().toLowerCase() === lower) return v;
    }
    return null;
  }
  if (Array.isArray(usageByAgent)) {
    return (
      usageByAgent.find((item) => item.agentId.trim().toLowerCase() === lower) ??
      null
    );
  }
  const record = usageByAgent as Record<string, AgentUsageSummary>;
  if (Object.prototype.hasOwnProperty.call(record, agentId)) {
    return record[agentId] ?? null;
  }
  for (const key of Object.keys(record)) {
    if (key.trim().toLowerCase() === lower) {
      return record[key] ?? null;
    }
  }
  return null;
}

function formatCompactTokens(n: number | null | undefined): string {
  if (typeof n !== 'number' || !Number.isFinite(n) || n < 0) return '0';
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(n >= 10_000_000 ? 1 : 2)}M`;
  if (n >= 1_000) return `${Math.round(n / 1_000)}K`;
  return String(Math.round(n));
}

function shortSessionId(sid: string): string {
  const s = sid.trim();
  if (!s) return '';
  if (s.length <= 16) return s;
  return `${s.slice(0, 8)}…${s.slice(-4)}`;
}

function resolveHostWorkspaces(
  workspaces: readonly AgentWorkspaceGroup[],
  boundSessionId: string,
): { boundMatch: ResolvedSessionMeta | null; latestActive: ResolvedSessionMeta | null } {
  let boundMatch: ResolvedSessionMeta | null = null;
  let latestActive: ResolvedSessionMeta | null = null;
  let latestTs = -1;

  for (const ws of workspaces) {
    const wsName = (ws.name || ws.path || '').trim() || '未命名工作区';
    const wsPath = (ws.path || '').trim();
    for (const s of ws.sessions || []) {
      const sid = (s.sessionId || '').trim();
      if (!sid) continue;
      const title = (s.title || '').trim() || shortSessionId(sid);
      const ts = Number(s.updatedAt || s.createdAt || ws.updatedAt || 0);
      if (boundSessionId && sid === boundSessionId) {
        boundMatch = { workspaceName: wsName, workspacePath: wsPath, sessionTitle: title, sessionId: sid };
      }
      if (ts >= latestTs) {
        latestTs = ts;
        latestActive = { workspaceName: wsName, workspacePath: wsPath, sessionTitle: title, sessionId: sid };
      }
    }
  }
  return { boundMatch, latestActive };
}

/**
 * Usage Overview page (`activePage === 'usage'`).
 *
 * Zero hardcoded member/host names: dynamically lists all local members with:
 * - Cumulative total tokens & adaptive daily heatmap matrix
 * - Live context-window ring + bound session ID + host frontend active workspace/session
 *   (reusing the exact same `fetchAgentWorkspaces` contract as Office member binding).
 */
export function UsagePage({
  navCollapsed = false,
  members,
  memberEvidence,
  usageByAgent,
  contextSnapshots,
  contextReadFailed = false,
  onRefreshUsage,
  onNotify,
  closing = false,
  endDateIso,
}: UsagePageProps) {
  const [spanWeeks, setSpanWeeks] = useState<SpanOption>(52);
  const [hoveredTip, setHoveredTip] = useState<HoveredCellTip | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [hostViews, setHostViews] = useState<Record<string, MemberHostView>>({});

  const localMembers = useMemo(
    () => members.filter((m) => classifyMemberById(m.id, memberEvidence) === 'local'),
    [members, memberEvidence],
  );

  const memberKeySig = useMemo(
    () => localMembers.map((m) => `${m.id}:${m.sessionId}`).join('|'),
    [localMembers],
  );

  const refreshHostWorkspaces = useCallback(async () => {
    if (localMembers.length === 0) return;
    const results = await Promise.all(
      localMembers.map(async (member) => {
        try {
          const res = await fetchAgentWorkspaces(member.id);
          if (!res.ok) {
            return [member.id, { loaded: true, boundMatch: null, latestActive: null }] as const;
          }
          const resolved = resolveHostWorkspaces(res.workspaces, member.sessionId);
          return [
            member.id,
            { loaded: true, source: res.source, ...resolved },
          ] as const;
        } catch {
          return [member.id, { loaded: true, boundMatch: null, latestActive: null }] as const;
        }
      }),
    );
    setHostViews((prev) => {
      const next = { ...prev };
      for (const [id, view] of results) next[id] = view;
      return next;
    });
  }, [localMembers]);

  useEffect(() => {
    void refreshHostWorkspaces();
  }, [memberKeySig, refreshHostWorkspaces]);

  const handleManualRefresh = useCallback(async () => {
    if (refreshing) return;
    setRefreshing(true);
    try {
      await Promise.all([
        Promise.resolve(onRefreshUsage?.()),
        refreshHostWorkspaces(),
      ]);
    } finally {
      setRefreshing(false);
    }
  }, [onRefreshUsage, refreshHostWorkspaces, refreshing]);

  const grandTotalTokens = useMemo(() => {
    let sum = 0;
    for (const m of localMembers) {
      const u = lookupUsage(usageByAgent, m.id);
      if (u && Number.isFinite(u.totalTokens) && u.totalTokens > 0) {
        sum += u.totalTokens;
      }
    }
    return sum;
  }, [localMembers, usageByAgent]);

  const handleCellEnter = useCallback(
    (e: MouseEvent<HTMLSpanElement>, date: string, tokens: number) => {
      const rect = e.currentTarget.getBoundingClientRect();
      const vw = typeof window !== 'undefined' ? window.innerWidth : 1200;
      const rawX = rect.left + rect.width / 2;
      const x = Math.max(108, Math.min(vw - 108, rawX));
      const below = rect.top < 84;
      const y = below ? rect.bottom + 8 : rect.top - 8;
      setHoveredTip({ date, tokens, x, y, below });
    },
    [],
  );

  const handleCellLeave = useCallback(() => {
    setHoveredTip(null);
  }, []);

  const handleCopySession = useCallback(
    async (sid: string) => {
      if (!sid) return;
      try {
        await copyText(sid);
        onNotify?.(`已复制会话号 ${shortSessionId(sid)}`);
      } catch {
        onNotify?.('复制失败');
      }
    },
    [onNotify],
  );

  return (
    <section
      className="usage-page"
      data-closing={closing ? 'true' : 'false'}
      aria-label="用量"
      onScroll={handleCellLeave}
      style={{
        position: 'fixed',
        top: 48,
        right: 16,
        bottom: 16,
        left: navCollapsed ? 92 : 240,
        zIndex: 'var(--z-page)',
        transition: 'left 0.26s var(--spring)',
      }}
    >
      {/* Top summary bar */}
      <header className="usage-topbar enter-top">
        <div className="usage-topbar-left">
          <h2 className="usage-topbar-title">用量总览</h2>
          <span className="usage-topbar-badge">{localMembers.length} 位本地成员</span>
          <span className="usage-topbar-divider" aria-hidden="true" />
          <div className="usage-topbar-grand">
            <span className="usage-topbar-grand-label">合计</span>
            <span className="usage-topbar-grand-value">{formatTotalTokens(grandTotalTokens)}</span>
            <span className="usage-topbar-grand-unit">tokens</span>
          </div>
        </div>

        <div className="usage-topbar-right">
          <div className="usage-span-switch" role="tablist" aria-label="统计时间范围">
            {SPAN_OPTIONS.map((opt) => (
              <button
                key={opt.weeks}
                type="button"
                role="tab"
                aria-selected={spanWeeks === opt.weeks}
                className={spanWeeks === opt.weeks ? 'usage-span-btn active' : 'usage-span-btn'}
                onClick={() => {
                  setHoveredTip(null);
                  setSpanWeeks(opt.weeks);
                }}
              >
                {opt.label}
              </button>
            ))}
          </div>
          <button
            type="button"
            className="icon-btn usage-refresh-btn"
            title="刷新用量与宿主会话"
            aria-label="刷新用量与宿主会话"
            disabled={refreshing}
            onClick={() => void handleManualRefresh()}
          >
            <RefreshCw size={14} className={refreshing ? 'usage-spin' : undefined} />
          </button>
        </div>
      </header>

      {localMembers.length === 0 ? (
        <div className="usage-empty enter-pop">暂无本地成员</div>
      ) : (
        <div className="usage-card-list">
          {localMembers.map((member, idx) => {
            const boundSid = (member.sessionId || '').trim();
            const ctxSample =
              boundSid && contextSnapshots
                ? contextSnapshots[boundSid] ?? null
                : null;
            return (
              <UsageMemberCard
                key={member.id}
                index={idx}
                member={member}
                usage={lookupUsage(usageByAgent, member.id)}
                contextSample={ctxSample}
                contextReadFailed={contextReadFailed}
                hostView={hostViews[member.id] ?? null}
                spanWeeks={spanWeeks}
                endDateIso={endDateIso}
                onCopySession={handleCopySession}
                onCellEnter={handleCellEnter}
                onCellLeave={handleCellLeave}
              />
            );
          })}
        </div>
      )}

      {hoveredTip && (
        <div
          className="usage-cell-tooltip"
          data-placement={hoveredTip.below ? 'bottom' : 'top'}
          role="tooltip"
          style={{
            left: hoveredTip.x,
            top: hoveredTip.y,
          }}
        >
          <span className="usage-cell-tooltip-tokens">
            {formatTotalTokens(hoveredTip.tokens)} tokens
          </span>
          <span className="usage-cell-tooltip-date">{hoveredTip.date}</span>
        </div>
      )}
    </section>
  );
}

interface UsageMemberCardProps {
  index: number;
  member: OfficeMember;
  usage: AgentUsageSummary | null;
  contextSample: ContextRingSample | null;
  contextReadFailed: boolean;
  hostView: MemberHostView | null;
  spanWeeks: SpanOption;
  endDateIso?: string;
  onCopySession: (sid: string) => void;
  onCellEnter: (e: MouseEvent<HTMLSpanElement>, date: string, tokens: number) => void;
  onCellLeave: () => void;
}

function UsageMemberCard({
  index,
  member,
  usage,
  contextSample,
  contextReadFailed,
  hostView,
  spanWeeks,
  endDateIso,
  onCopySession,
  onCellEnter,
  onCellLeave,
}: UsageMemberCardProps) {
  const totalTokens = usage?.totalTokens ?? 0;
  const activeDays = useMemo(
    () => (usage?.perDay ?? []).filter((d) => Number(d.tokens) > 0).length,
    [usage?.perDay],
  );
  const todayIso = endDateIso ?? todayIsoShanghai();
  const todayTokens = useMemo(() => {
    const entry = (usage?.perDay ?? []).find((d) => d.date === todayIso);
    return entry && entry.tokens > 0 ? entry.tokens : 0;
  }, [usage?.perDay, todayIso]);

  const matrix = useMemo(
    () => buildDailyHeatmapMatrix(usage?.perDay, { weeks: spanWeeks, endDateIso }),
    [usage?.perDay, spanWeeks, endDateIso],
  );

  const monthLabels = useMemo(() => {
    const labels: Array<{ colIndex: number; text: string }> = [];
    let lastMonth = '';
    let lastShownCol = -4;
    matrix.weeks.forEach((col, colIdx) => {
      const firstActive = col.find((c) => !c.isPad) ?? col[0];
      if (!firstActive) return;
      const ym = firstActive.date.slice(0, 7);
      if (ym !== lastMonth) {
        lastMonth = ym;
        const monthNum = Number(ym.slice(5, 7));
        if (colIdx - lastShownCol >= 2 && Number.isFinite(monthNum)) {
          labels.push({ colIndex: colIdx, text: `${monthNum}月` });
          lastShownCol = colIdx;
        }
      }
    });
    return labels;
  }, [matrix.weeks]);

  const boundSid = (member.sessionId || '').trim();
  const boundMeta = hostView?.boundMatch ?? null;
  const latestMeta = hostView?.latestActive ?? null;
  const latestDiffersFromBound = Boolean(
    latestMeta && (!boundSid || latestMeta.sessionId !== boundSid),
  );

  // Fallback workspace display when L2 workspace API is unavailable for a custom host
  const fallbackWs =
    member.workspace && !member.workspace.startsWith('已绑定 ') && member.workspace !== '未绑定'
      ? member.workspace
      : '';

  const hasContextDetail = Boolean(
    contextSample &&
      typeof contextSample.used === 'number' &&
      typeof contextSample.window === 'number' &&
      contextSample.window > 0,
  );

  return (
    <article
      className="usage-card enter-bottom"
      style={{ animationDelay: `${Math.min(index, 5) * 45}ms` }}
      aria-label={member.name}
    >
      {/* Row 1: Identity + Cumulative Total */}
      <header className="usage-card-header">
        <div className="usage-member-ident">
          <span className="usage-member-avatar" aria-hidden="true">
            {member.avatarUrl ? (
              <img src={member.avatarUrl} alt="" />
            ) : (
              member.short
            )}
          </span>
          <div className="usage-member-name-wrap">
            <span className="usage-member-name">{member.name}</span>
            <span className="usage-member-id">{member.id}</span>
          </div>
          <span
            className={member.online ? 'status-dot online' : 'status-dot'}
            title={member.online ? '在线' : '离线'}
            aria-label={member.online ? '在线' : '离线'}
          />
        </div>

        <div className="usage-total-block">
          <div className="usage-total">
            <span className="usage-total-value">{formatTotalTokens(totalTokens)}</span>
            <span className="usage-total-unit">tokens</span>
          </div>
          <div className="usage-total-sub">
            {usage ? (
              <>
                {todayTokens > 0 && (
                  <span className="usage-sub-chip today">今日 +{formatCompactTokens(todayTokens)}</span>
                )}
                <span className="usage-sub-chip">活跃 {activeDays} 天</span>
              </>
            ) : (
              <span className="usage-sub-chip muted">暂未收到用量上报</span>
            )}
          </div>
        </div>
      </header>

      {/* Row 2: Live Context Meter + Bound Session ID + Host Active Workspace / Session */}
      <div className="usage-meta-strip">
        <div className="usage-meta-pill usage-meta-context" title="当前绑定会话上下文占用">
          {contextSample ? (
            <>
              <ContextRing
                memberKind="local"
                sessionKey={member.sessionId}
                sample={contextSample}
                readFailed={contextReadFailed}
                memberOffline={!member.online}
              />
              {hasContextDetail && (
                <span className="usage-ctx-detail">
                  {formatCompactTokens(contextSample.used)} / {formatCompactTokens(contextSample.window)}
                </span>
              )}
            </>
          ) : (
            <span className="usage-meta-muted">上下文暂未上报</span>
          )}
        </div>

        <button
          type="button"
          className="usage-meta-pill usage-meta-session"
          disabled={!boundSid}
          title={boundSid ? `点击复制绑定会话号：${boundSid}` : '当前未绑定办公室会话'}
          onClick={() => boundSid && onCopySession(boundSid)}
        >
          <Link2 size={12} className="usage-meta-icon" />
          <span className="usage-meta-label">绑定</span>
          <span className="usage-meta-mono">{boundSid ? shortSessionId(boundSid) : '未绑定'}</span>
          {boundSid && <Copy size={11} className="usage-meta-copy" />}
        </button>

        {boundMeta ? (
          <div
            className="usage-meta-pill usage-meta-host"
            title={`工作区：${boundMeta.workspacePath || boundMeta.workspaceName}\n会话：${boundMeta.sessionTitle} (${boundMeta.sessionId})`}
          >
            <FolderOpen size={12} className="usage-meta-icon" />
            <span className="usage-meta-ws">{boundMeta.workspaceName}</span>
            <span className="usage-meta-sep" aria-hidden="true">/</span>
            <MessageSquareText size={12} className="usage-meta-icon" />
            <span className="usage-meta-title">{boundMeta.sessionTitle}</span>
          </div>
        ) : fallbackWs ? (
          <div className="usage-meta-pill usage-meta-host" title={fallbackWs}>
            <FolderOpen size={12} className="usage-meta-icon" />
            <span className="usage-meta-ws">{fallbackWs}</span>
          </div>
        ) : null}

        {latestDiffersFromBound && latestMeta && (
          <div
            className="usage-meta-pill usage-meta-host latest"
            title={`宿主前端最新活跃会话\n工作区：${latestMeta.workspacePath || latestMeta.workspaceName}\n会话：${latestMeta.sessionTitle} (${latestMeta.sessionId})`}
          >
            <span className="usage-meta-label">宿主当前</span>
            <span className="usage-meta-ws">{latestMeta.workspaceName}</span>
            <span className="usage-meta-sep" aria-hidden="true">/</span>
            <span className="usage-meta-title">{latestMeta.sessionTitle}</span>
          </div>
        )}
      </div>

      {/* Row 3: Adaptive full-width daily heatmap */}
      <div
        className="usage-heatmap-box"
        style={{
          maxWidth: spanWeeks === 13 ? 380 : spanWeeks === 26 ? 680 : '100%',
        }}
      >
        <div
          className="usage-month-row"
          style={{
            gridTemplateColumns: `22px repeat(${matrix.weeks.length}, minmax(0, 1fr))`,
          }}
          aria-hidden="true"
        >
          <span />
          {matrix.weeks.map((_, idx) => {
            const hit = monthLabels.find((m) => m.colIndex === idx);
            return (
              <span key={idx} className="usage-month-cell">
                {hit ? hit.text : ''}
              </span>
            );
          })}
        </div>

        <div className="usage-heatmap-body">
          <div className="usage-weekday-col" aria-hidden="true">
            <span>一</span>
            <span />
            <span>三</span>
            <span />
            <span>五</span>
            <span />
            <span />
          </div>

          <div className="usage-heatmap-scroll" onScroll={onCellLeave}>
            <div
              className="usage-heatmap-grid"
              role="grid"
              aria-label={`${member.name} 每日用量`}
              style={{
                gridTemplateColumns: `repeat(${matrix.weeks.length}, minmax(10px, 1fr))`,
              }}
              onMouseLeave={onCellLeave}
            >
              {matrix.weeks.map((week, wIdx) => (
                <div key={wIdx} className="usage-heatmap-col" role="row">
                  {week.map((cell) => (
                    <span
                      key={cell.date}
                      className="usage-cell"
                      role="gridcell"
                      data-level={cell.level}
                      data-pad={cell.isPad ? 'true' : 'false'}
                      onMouseEnter={
                        cell.isPad
                          ? undefined
                          : (e) => onCellEnter(e, cell.date, cell.tokens)
                      }
                      aria-label={
                        cell.isPad
                          ? undefined
                          : `${cell.date} ${formatTotalTokens(cell.tokens)} tokens`
                      }
                    />
                  ))}
                </div>
              ))}
            </div>
          </div>
        </div>

        <footer className="usage-card-footer">
          <span className="usage-range-text">
            {matrix.startDate} — {matrix.endDate}
          </span>
          <div className="usage-legend" aria-hidden="true">
            <span>少</span>
            <span className="usage-legend-cell" data-level="0" />
            <span className="usage-legend-cell" data-level="1" />
            <span className="usage-legend-cell" data-level="2" />
            <span className="usage-legend-cell" data-level="3" />
            <span className="usage-legend-cell" data-level="4" />
            <span>多</span>
          </div>
        </footer>
      </div>
    </article>
  );
}
