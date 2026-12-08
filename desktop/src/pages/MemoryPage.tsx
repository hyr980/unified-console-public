import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  Clock,
  ExternalLink,
  History,
  Lock,
  PanelRightClose,
  PanelRightOpen,
  Paperclip,
  Search,
  SlidersHorizontal,
  Sparkles,
  X,
} from 'lucide-react';
import {
  fetchMemoryItemDetail,
  fetchHandoverItems,
  fetchPoolItems,
  openExternalPath,
  saveMemoryLifecycleConfig,
  triggerMemoryMaintTask,
} from '../api/client';
import type {
  GraphMemoryEdge,
  GraphMemoryNode,
  HandoverItem,
  MemoryRuntimeMetrics,
  OfficeMember,
  PermanentMemo,
  PoolKind,
  PoolMemoryItem,
} from '../api/types';
import { VectorGraphCanvas } from '../components/VectorGraphCanvas';

function formatHours(h: number): string {
  if (!Number.isFinite(h) || h <= 0) return '0h';
  if (h >= 100) return `${h.toFixed(1)}h`;
  return `${h.toFixed(1)}h`;
}

function formatSessionDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '0m';
  const totalMin = Math.floor(ms / 60000);
  const h = Math.floor(totalMin / 60);
  const m = totalMin % 60;
  return h > 0 ? `${h}h ${m}m` : `${m}m`;
}

interface MemoryPageProps {
  navCollapsed: boolean;
  initialPermanentMember?: OfficeMember['id'] | null;
  members: OfficeMember[];
  permanentMemos: PermanentMemo[];
  graphNodes: GraphMemoryNode[];
  graphEdges: GraphMemoryEdge[];
  runtimeMetrics: MemoryRuntimeMetrics;
  onUpdateRuntimeMetrics: (next: MemoryRuntimeMetrics) => void;
  onNotify: (msg: string) => void;
}

const POOL_KIND_LABELS: Record<PoolKind, string> = {
  pitfall: '踩坑',
  work: '进展',
  fact: '事实',
  todo: '待办',
  rule: '规则',
  said: '原话',
};

const POOL_KINDS: PoolKind[] = ['pitfall', 'work', 'fact', 'todo', 'rule', 'said'];

export function MemoryPage({
  navCollapsed,
  initialPermanentMember,
  members,
  permanentMemos,
  graphNodes,
  graphEdges,
  runtimeMetrics,
  onUpdateRuntimeMetrics,
  onNotify,
}: MemoryPageProps) {
  const [subView, setSubView] = useState<'graph' | 'pool' | 'handover'>('graph');
  const [poolItems, setPoolItems] = useState<PoolMemoryItem[]>([]);
  const [handoverItems, setHandoverItems] = useState<HandoverItem[]>([]);

  // Refresh only the visible list, not the graph projection. Do not replace
  // previous results on a temporary outage or after leaving the tab.
  useEffect(() => {
    if (subView === 'graph') return;
    let cancelled = false;
    let inFlight = false;
    const refresh = async () => {
      if (cancelled || inFlight || document.hidden) return;
      inFlight = true;
      try {
        if (subView === 'pool') {
          const result = await fetchPoolItems(300);
          if (!cancelled && result.live) setPoolItems(result.items);
        } else {
          const result = await fetchHandoverItems();
          if (!cancelled && result.live) setHandoverItems(result.items);
        }
      } finally {
        inFlight = false;
      }
    };
    const refreshOnReturn = () => { void refresh(); };
    refreshOnReturn();
    window.addEventListener('focus', refreshOnReturn);
    document.addEventListener('visibilitychange', refreshOnReturn);
    return () => {
      cancelled = true;
      window.removeEventListener('focus', refreshOnReturn);
      document.removeEventListener('visibilitychange', refreshOnReturn);
    };
  }, [subView]);
  const [metricsExpanded, setMetricsExpanded] = useState(true);
  const [sinkDraft, setSinkDraft] = useState(runtimeMetrics.sinkPct);
  const [needDraft, setNeedDraft] = useState(runtimeMetrics.refineNoteCount);

  useEffect(() => {
    setSinkDraft(runtimeMetrics.sinkPct);
    setNeedDraft(runtimeMetrics.refineNoteCount);
  }, [runtimeMetrics.sinkPct, runtimeMetrics.refineNoteCount]);

  // Right Permanent-Layer Island
  const [permOpen, setPermOpen] = useState(true);
  const [permSharedMode, setPermSharedMode] = useState(false);
  const [selectedMemberId, setSelectedMemberId] = useState<OfficeMember['id'] | null>(
    initialPermanentMember ?? members[0]?.id ?? null,
  );
  const [historyMemoId, setHistoryMemoId] = useState<number | null>(null);
  const [maintOpen, setMaintOpen] = useState(false);
  const [activeReaderNode, setActiveReaderNode] = useState<GraphMemoryNode | null>(null);

  // Pool filter & sort state
  const [selectedKinds, setSelectedKinds] = useState<PoolKind[]>([]);
  const [sortBy, setSortBy] = useState<'heat' | 'time'>('heat');
  const [poolSearch, setPoolSearch] = useState('');
  const [expandedPoolId, setExpandedPoolId] = useState<number | null>(null);
  const redlineRef = useRef<HTMLDivElement | null>(null);

  // Handover filter state (by Agent member card + workspace, sorted by time desc)
  const [handoverAgent, setHandoverAgent] = useState<'all' | HandoverItem['authorId']>('all');
  const [handoverWs, setHandoverWs] = useState<string>('all');
  const [handoverSearch, setHandoverSearch] = useState('');

  useEffect(() => {
    if (initialPermanentMember) {
      setPermOpen(true);
      setPermSharedMode(false);
      setSelectedMemberId(initialPermanentMember);
    }
  }, [initialPermanentMember]);

  useEffect(() => {
    if (!activeReaderNode) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setActiveReaderNode(null);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [activeReaderNode]);

  const visiblePermanentMemos = useMemo(() => {
    if (permSharedMode) return permanentMemos.filter((m) => m.owner === 'shared');
    if (!selectedMemberId) return [];
    return permanentMemos.filter((m) => m.owner === selectedMemberId);
  }, [permanentMemos, permSharedMode, selectedMemberId]);

  const filteredPool = useMemo(() => {
    const q = poolSearch.trim().toLowerCase();
    const list = poolItems.filter((item) => {
      if (selectedKinds.length > 0 && !selectedKinds.includes(item.kind)) return false;
      if (
        q &&
        !item.text.toLowerCase().includes(q) &&
        !item.workspace.toLowerCase().includes(q) &&
        !item.authorName.toLowerCase().includes(q)
      ) {
        return false;
      }
      return true;
    });
    return [...list].sort((a, b) => (sortBy === 'heat' ? b.heat - a.heat : b.ts - a.ts || b.id - a.id));
  }, [poolItems, selectedKinds, sortBy, poolSearch]);

  const handoverAgentCounts = useMemo(() => {
    const map: Record<string, number> = { all: handoverItems.length };
    for (const h of handoverItems) {
      map[h.authorId] = (map[h.authorId] ?? 0) + 1;
    }
    return map;
  }, [handoverItems]);

  const handoverWorkspaces = useMemo(() => {
    const counts = new Map<string, number>();
    for (const h of handoverItems) {
      if (handoverAgent !== 'all' && h.authorId !== handoverAgent) continue;
      counts.set(h.workspace, (counts.get(h.workspace) ?? 0) + 1);
    }
    return Array.from(counts.entries()).sort((a, b) => b[1] - a[1]);
  }, [handoverItems, handoverAgent]);

  const filteredHandovers = useMemo(() => {
    const q = handoverSearch.trim().toLowerCase();
    return handoverItems
      .filter((h) => {
        if (handoverAgent !== 'all' && h.authorId !== handoverAgent) return false;
        if (handoverWs !== 'all' && h.workspace !== handoverWs) return false;
        if (
          q &&
          !h.title.toLowerCase().includes(q) &&
          !h.summary.toLowerCase().includes(q) &&
          !h.workspace.toLowerCase().includes(q)
        ) {
          return false;
        }
        return true;
      })
      .sort((a, b) => (b.ts !== a.ts ? b.ts - a.ts : b.id - a.id));
  }, [handoverItems, handoverAgent, handoverWs, handoverSearch]);

  async function openHandoverReader(h: HandoverItem) {
    const baseNode: GraphMemoryNode = {
      id: h.id,
      title: h.title,
      category: `交接 · ${h.workspace}`,
      date: h.date,
      heat: 100,
      tier: 'hot',
      x: 0.5,
      y: 0.5,
      cluster: 0,
      markdown: h.summary ? `# ${h.title}\n\n${h.summary}` : `# ${h.title}`,
      attachments: [],
    };
    setActiveReaderNode(baseNode);
    const detail = await fetchMemoryItemDetail(h.id);
    if (detail) {
      setActiveReaderNode((prev) =>
        prev && prev.id === h.id
          ? {
              ...prev,
              markdown: detail.markdown ?? prev.markdown,
              attachments: detail.attachments ?? prev.attachments,
            }
          : prev,
      );
    }
  }

  const sinkPct = runtimeMetrics.sinkPct || 30;
  const highHeatPool = useMemo(() => filteredPool.filter((i) => i.heat >= sinkPct), [filteredPool, sinkPct]);
  const lowHeatPool = useMemo(() => filteredPool.filter((i) => i.heat < sinkPct), [filteredPool, sinkPct]);

  function toggleKind(k: PoolKind) {
    setSelectedKinds((prev) => (prev.includes(k) ? prev.filter((x) => x !== k) : [...prev, k]));
  }

  async function handleOpenAttachment(path: string, name: string) {
    const opened = await openExternalPath(path);
    onNotify(opened ? `已外部打开 ${name}` : `预览模式：将外部打开 ${name}`);
  }

  return (
    <div style={{ position: 'fixed', inset: 0, zIndex: 10, pointerEvents: 'none' }}>
      {/* Top-Center Floating Sub-View Switcher with Smooth Sliding Pill */}
      <div
        className="glass-island enter-top-center"
        style={{
          position: 'fixed',
          top: 48,
          left: '50%',
          transform: 'translateX(-50%)',
          padding: 4,
          borderRadius: 999,
          display: 'inline-flex',
          alignItems: 'center',
          gap: 3,
          zIndex: 35,
          pointerEvents: 'auto',
        }}
      >
        <div style={{ position: 'relative', display: 'inline-flex', alignItems: 'center' }}>
          <div
            style={{
              position: 'absolute',
              top: 0,
              bottom: 0,
              left: subView === 'graph' ? '0%' : subView === 'pool' ? '33.333%' : '66.666%',
              width: '33.333%',
              borderRadius: 999,
              background: 'var(--surface-chip-active)',
              boxShadow: 'inset 0 1px 0 var(--specular-top)',
              transition: 'left 0.26s var(--spring)',
              pointerEvents: 'none',
            }}
          />
          <button
            className="segmented-btn composer-chip"
            style={{ width: 82, position: 'relative', zIndex: 1, color: subView === 'graph' ? 'var(--text-primary)' : 'var(--text-secondary)' }}
            onClick={() => setSubView('graph')}
          >
            向量图谱
          </button>
          <button
            className="segmented-btn composer-chip"
            style={{ width: 82, position: 'relative', zIndex: 1, color: subView === 'pool' ? 'var(--text-primary)' : 'var(--text-secondary)' }}
            onClick={() => setSubView('pool')}
          >
            竞争档
          </button>
          <button
            className="segmented-btn composer-chip"
            style={{ width: 82, position: 'relative', zIndex: 1, color: subView === 'handover' ? 'var(--text-primary)' : 'var(--text-secondary)' }}
            onClick={() => setSubView('handover')}
          >
            交接
          </button>
        </div>

        <button
          className={`icon-btn composer-chip ${maintOpen ? 'active' : ''}`}
          style={{ width: 28, height: 28, borderRadius: 999 }}
          title="消化与做梦维护任务"
          onClick={() => setMaintOpen((v) => !v)}
        >
          <Sparkles size={13} />
        </button>
      </div>

      {/* Compact Maintenance (Digestion & Dreaming) Popover */}
      {maintOpen && (
        <div
          className="glass-island-strong enter-top-center"
          style={{
            position: 'fixed',
            top: 96,
            left: '50%',
            width: 340,
            padding: 14,
            zIndex: 45,
            pointerEvents: 'auto',
            display: 'flex',
            flexDirection: 'column',
            gap: 10,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 12.5, fontWeight: 600 }}>
            <span>记忆维护任务（消化 / 做梦）</span>
            <button className="icon-btn" style={{ width: 22, height: 22 }} onClick={() => setMaintOpen(false)}>
              <X size={13} />
            </button>
          </div>
          <div style={{ display: 'flex', gap: 8 }}>
            <button
              className="ghost-btn"
              style={{ flex: 1, justifyContent: 'center', fontSize: 12 }}
              onClick={async () => {
                const r = await triggerMemoryMaintTask('digest');
                onNotify(r.ok ? '已创建竞争档消化任务' : `创建失败：${r.error || '记忆库离线'}`);
              }}
            >
              触发消化
            </button>
            <button
              className="ghost-btn"
              style={{ flex: 1, justifyContent: 'center', fontSize: 12 }}
              onClick={async () => {
                const r = await triggerMemoryMaintTask('dream');
                onNotify(r.ok ? '已创建静态层做梦任务' : `创建失败：${r.error || '记忆库离线'}`);
              }}
            >
              触发做梦
            </button>
          </div>
          <div className="hairline" />

          {/* Configurable Sink Threshold & Digest Trigger Count */}
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 12 }}>
              <span style={{ color: 'var(--text-secondary)' }}>沉降红线阈值</span>
              <span className="mono" style={{ color: 'var(--accent-red)', fontWeight: 600 }}>{sinkDraft}%</span>
            </div>
            <input
              type="range"
              min={5}
              max={80}
              step={1}
              value={sinkDraft}
              onChange={(e) => setSinkDraft(Number(e.target.value))}
              style={{ width: '100%', accentColor: '#f87171', cursor: 'pointer' }}
            />
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 12, gap: 10 }}>
              <span style={{ color: 'var(--text-secondary)' }}>触发提炼整理条数</span>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <input
                  type="number"
                  min={10}
                  max={500}
                  value={needDraft}
                  onChange={(e) => setNeedDraft(Math.max(10, Math.min(500, Number(e.target.value) || 100)))}
                  className="mono"
                  style={{
                    width: 66,
                    padding: '4px 8px',
                    borderRadius: 8,
                    background: 'rgba(255,255,255,0.06)',
                    border: '1px solid var(--border-glass)',
                    color: 'var(--text-primary)',
                    fontSize: 12,
                    textAlign: 'right',
                  }}
                />
                <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>条</span>
              </div>
            </div>
            <button
              className="primary-btn"
              style={{ marginTop: 2, padding: '6px 12px', fontSize: 12, width: '100%' }}
              onClick={async () => {
                const res = await saveMemoryLifecycleConfig(sinkDraft, needDraft);
                onUpdateRuntimeMetrics({
                  ...runtimeMetrics,
                  sinkPct: res.sinkPct,
                  refineNoteCount: res.refineNoteCount,
                });
                onNotify(
                  res.persistedToBackend
                    ? `已保存：沉降红线 ${res.sinkPct}% · 触发整理 ${res.refineNoteCount} 条`
                    : `已本地生效：红线 ${res.sinkPct}% · 触发 ${res.refineNoteCount} 条（切 Rust 后端后持久同步）`,
                );
              }}
            >
              保存沉降与整理配置
            </button>
          </div>
          <div className="hairline" />
          {[
            { kind: '做梦回看', state: '待领取 · 2 条静态层候选', time: '今天 14:20' },
            { kind: '竞争档消化', state: '已完成 · 合并 6 条', time: '昨天 22:10' },
          ].map((j, i) => (
            <div
              key={i}
              style={{
                padding: '8px 10px',
                borderRadius: 12,
                background: 'rgba(255,255,255,0.035)',
                border: '1px solid var(--hairline)',
                display: 'flex',
                flexDirection: 'column',
                gap: 4,
              }}
            >
              <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 12 }}>
                <span>{j.kind}</span>
                <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                  <Clock size={10} />
                  {j.time}
                </span>
              </div>
              <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>{j.state}</div>
            </div>
          ))}
        </div>
      )}

      {/* Sub-View 1: 60fps Physics Force-Directed Obsidian Starfield Graph */}
      {subView === 'graph' && (
        <VectorGraphCanvas
          nodes={graphNodes}
          edges={graphEdges}
          onOpenNode={async (node) => {
            setActiveReaderNode(node);
            const detail = await fetchMemoryItemDetail(node.id);
            if (detail) {
              setActiveReaderNode((prev) =>
                prev && prev.id === node.id
                  ? {
                      ...prev,
                      markdown: detail.markdown ?? prev.markdown,
                      attachments: detail.attachments ?? prev.attachments,
                    }
                  : prev,
              );
            }
          }}
        />
      )}

      {/* Sub-View 2: Competition Pool — 760px Single-Column Stream with Multi-Select Tags & <30% Red Alert */}
      {subView === 'pool' && (
        <main
          style={{
            position: 'fixed',
            top: 104,
            bottom: 16,
            left: navCollapsed ? 96 : 244,
            right: permOpen ? 320 : 24,
            display: 'flex',
            justifyContent: 'center',
            pointerEvents: 'none',
            transition: 'left 0.26s var(--spring), right 0.26s var(--spring)',
          }}
        >
          <div
            style={{
              width: 'min(760px, 100%)',
              height: '100%',
              display: 'flex',
              flexDirection: 'column',
              gap: 14,
              pointerEvents: 'auto',
            }}
          >
            {/* Floating Filter & Sort Control Bar */}
            <div
              className="glass-island enter-top"
              style={{
                padding: '10px 14px',
                borderRadius: 18,
                display: 'flex',
                flexWrap: 'wrap',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 10,
              }}
            >
              <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                {POOL_KINDS.map((k) => {
                  const active = selectedKinds.includes(k);
                  return (
                    <button
                      key={k}
                      className="composer-chip"
                      onClick={() => toggleKind(k)}
                      style={{
                        padding: '4px 10px',
                        borderRadius: 999,
                        fontSize: 12,
                        background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                        border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                        color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                      }}
                    >
                      {POOL_KIND_LABELS[k]}
                    </button>
                  );
                })}
              </div>

              <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 6,
                    padding: '4px 10px',
                    borderRadius: 999,
                    background: 'rgba(255,255,255,0.04)',
                    border: '1px solid var(--border-glass)',
                  }}
                >
                  <Search size={12} color="var(--text-muted)" />
                  <input
                    value={poolSearch}
                    onChange={(e) => setPoolSearch(e.target.value)}
                    placeholder="筛选…"
                    style={{ width: 92, background: 'transparent', border: 'none', fontSize: 12 }}
                  />
                </div>

                <button
                  className="composer-chip mono"
                  onClick={() => {
                    setSortBy('heat');
                    window.setTimeout(() => {
                      redlineRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' });
                    }, 40);
                  }}
                  title={`点击定位到热度 < ${sinkPct}% 红线警示区`}
                  style={{
                    padding: '4px 9px',
                    borderRadius: 999,
                    fontSize: 11.5,
                    background: lowHeatPool.length > 0 ? 'var(--accent-red-bg)' : 'var(--surface-subtle)',
                    border: lowHeatPool.length > 0 ? '1px solid var(--accent-red-border)' : '1px solid var(--border-glass)',
                    color: lowHeatPool.length > 0 ? 'var(--text-danger-soft)' : 'var(--text-muted)',
                  }}
                >
                  &lt;{sinkPct}% · {lowHeatPool.length} 条
                </button>

                <div className="segmented">
                  <button
                    className={`segmented-btn composer-chip ${sortBy === 'time' ? 'active' : ''}`}
                    onClick={() => setSortBy('time')}
                  >
                    按时间
                  </button>
                  <button
                    className={`segmented-btn composer-chip ${sortBy === 'heat' ? 'active' : ''}`}
                    onClick={() => setSortBy('heat')}
                  >
                    按热度
                  </button>
                </div>
              </div>
            </div>

            {/* Single-Column Pool Stream */}
            <div
              className="enter-bottom"
              style={{
                flex: 1,
                overflowY: 'auto',
                display: 'flex',
                flexDirection: 'column',
                gap: 10,
                paddingRight: 4,
                animationDelay: '0.05s',
              }}
            >
              {(sortBy === 'heat' ? highHeatPool : filteredPool).map((item) => {
                const expanded = expandedPoolId === item.id;
                return (
                  <article
                    key={item.id}
                    className="glass-island pool-card"
                    onClick={() => setExpandedPoolId(expanded ? null : item.id)}
                    style={{
                      padding: '13px 16px',
                      borderRadius: 18,
                      cursor: 'pointer',
                    }}
                  >
                    <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 8 }}>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 12, color: 'var(--text-secondary)' }}>
                        <span style={{ color: 'var(--text-primary)', fontWeight: 500 }}>{item.authorName}</span>
                        <span>·</span>
                        <span>{item.time}</span>
                        <span
                          style={{
                            padding: '1px 7px',
                            borderRadius: 999,
                            background: 'rgba(255,255,255,0.06)',
                            fontSize: 11,
                          }}
                        >
                          {POOL_KIND_LABELS[item.kind]}
                        </span>
                      </div>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                        <div style={{ width: 44, height: 3, borderRadius: 2, background: 'rgba(255,255,255,0.08)', overflow: 'hidden' }}>
                          <div style={{ width: `${item.heat}%`, height: '100%', background: 'var(--accent-blue)', transition: 'width 0.35s var(--spring)' }} />
                        </div>
                        <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                          {item.heat}%
                        </span>
                      </div>
                    </div>
                    <div
                      className="bubble-selectable"
                      style={{
                        fontSize: 13.5,
                        lineHeight: 1.65,
                        color: 'var(--text-primary)',
                        display: expanded ? 'block' : '-webkit-box',
                        WebkitLineClamp: expanded ? undefined : 3,
                        WebkitBoxOrient: 'vertical',
                        overflow: 'hidden',
                      }}
                    >
                      {item.text}
                    </div>
                  </article>
                );
              })}

              {/* Heat < 30% Divider & Restrained Crimson Warning Cards (when sorted by heat) */}
              {sortBy === 'heat' && lowHeatPool.length > 0 && (
                <>
                  <div ref={redlineRef} style={{ display: 'flex', alignItems: 'center', gap: 12, padding: '6px 4px' }}>
                    <div style={{ flex: 1, height: 1, background: 'rgba(248, 113, 113, 0.34)' }} />
                    <span className="mono" style={{ fontSize: 11, color: 'var(--accent-red)' }}>
                      热度 &lt; {sinkPct}% · {lowHeatPool.length} 条
                    </span>
                    <div style={{ flex: 1, height: 1, background: 'rgba(248, 113, 113, 0.34)' }} />
                  </div>

                  {lowHeatPool.map((item) => {
                    const expanded = expandedPoolId === item.id;
                    return (
                      <article
                        key={item.id}
                        className="pool-card low-heat"
                        onClick={() => setExpandedPoolId(expanded ? null : item.id)}
                        style={{
                          padding: '13px 16px',
                          borderRadius: 18,
                          cursor: 'pointer',
                          background: 'var(--accent-red-bg)',
                          backdropFilter: 'var(--blur-glass)',
                          border: '1px solid var(--accent-red-border)',
                          borderLeft: '2.5px solid var(--accent-red)',
                          boxShadow: 'var(--shadow-bubble)',
                        }}
                      >
                        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 8 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 12, color: 'var(--text-danger-meta)' }}>
                            <span style={{ color: 'var(--text-danger-strong)', fontWeight: 500 }}>{item.authorName}</span>
                            <span>·</span>
                            <span>{item.time}</span>
                            <span
                              style={{
                                padding: '1px 7px',
                                borderRadius: 999,
                                background: 'var(--accent-red-bg)',
                                color: 'var(--text-danger-soft)',
                                fontSize: 11,
                              }}
                            >
                              {POOL_KIND_LABELS[item.kind]}
                            </span>
                          </div>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                            <div style={{ width: 44, height: 3, borderRadius: 2, background: 'rgba(248,113,113,0.18)', overflow: 'hidden' }}>
                              <div style={{ width: `${item.heat}%`, height: '100%', background: 'var(--accent-red)' }} />
                            </div>
                            <span className="mono" style={{ fontSize: 11.5, color: 'var(--accent-red)', fontWeight: 600 }}>
                              {item.heat}%
                            </span>
                          </div>
                        </div>
                        <div
                          className="bubble-selectable"
                          style={{
                            fontSize: 13.5,
                            lineHeight: 1.65,
                            color: 'var(--text-danger-body)',
                            display: expanded ? 'block' : '-webkit-box',
                            WebkitLineClamp: expanded ? undefined : 3,
                            WebkitBoxOrient: 'vertical',
                            overflow: 'hidden',
                          }}
                        >
                          {item.text}
                        </div>
                      </article>
                    );
                  })}
                </>
              )}
            </div>
          </div>
        </main>
      )}

      {/* Sub-View 3: Handover Archive — Filter by Agent Member Cards + Workspace, Sorted by Time Desc */}
      {subView === 'handover' && (
        <main
          style={{
            position: 'fixed',
            top: 104,
            bottom: 16,
            left: navCollapsed ? 96 : 244,
            right: permOpen ? 320 : 24,
            display: 'flex',
            justifyContent: 'center',
            pointerEvents: 'none',
            transition: 'left 0.26s var(--spring), right 0.26s var(--spring)',
          }}
        >
          <div
            style={{
              width: 'min(760px, 100%)',
              height: '100%',
              display: 'flex',
              flexDirection: 'column',
              gap: 14,
              pointerEvents: 'auto',
            }}
          >
            {/* Agent Member Cards + Workspace Filter Island */}
            <div
              className="glass-island enter-top"
              style={{
                padding: '12px 14px',
                borderRadius: 18,
                display: 'flex',
                flexDirection: 'column',
                gap: 10,
              }}
            >
              {/* Row 1: Agent Member Cards */}
              <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                {(
                  [
                    { id: 'all' as const, name: '全部成员', short: '全', avatarUrl: undefined },
                    ...members.map((m) => ({
                      id: m.id as HandoverItem['authorId'],
                      name: m.name,
                      short: m.short,
                      avatarUrl: m.avatarUrl,
                    })),
                    { id: 'other' as const, name: '未署名', short: '?', avatarUrl: undefined },
                  ]
                ).map((card) => {
                  const count = handoverAgentCounts[card.id] ?? 0;
                  if (card.id === 'other' && count === 0) return null;
                  const active = handoverAgent === card.id;
                  return (
                    <button
                      key={card.id}
                      className="composer-chip"
                      onClick={() => {
                        setHandoverAgent(card.id);
                        setHandoverWs('all');
                      }}
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: 8,
                        padding: '6px 11px 6px 7px',
                        borderRadius: 14,
                        background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                        border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                        color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                      }}
                    >
                      <span
                        style={{
                          width: 22,
                          height: 22,
                          borderRadius: '50%',
                          overflow: 'hidden',
                          background: 'var(--surface-avatar)',
                          border: '1px solid var(--border-glass)',
                          display: 'grid',
                          placeItems: 'center',
                          fontSize: 11,
                          color: 'var(--text-primary)',
                        }}
                      >
                        {card.avatarUrl ? (
                          <img src={card.avatarUrl} alt={card.name} style={{ width: '100%', height: '100%', objectFit: 'cover' }} />
                        ) : (
                          card.short
                        )}
                      </span>
                      <span style={{ fontSize: 12.5, fontWeight: active ? 500 : 400 }}>{card.name}</span>
                      <span className="mono" style={{ fontSize: 11, color: active ? 'var(--accent-blue)' : 'var(--text-muted)' }}>
                        {count}
                      </span>
                    </button>
                  );
                })}
              </div>

              <div className="hairline" />

              {/* Row 2: Workspace Filter Pills + Search */}
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, flexWrap: 'wrap' }}>
                <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                  <button
                    className="composer-chip"
                    onClick={() => setHandoverWs('all')}
                    style={{
                      padding: '3px 10px',
                      borderRadius: 999,
                      fontSize: 11.5,
                      background: handoverWs === 'all' ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                      border: handoverWs === 'all' ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                      color: handoverWs === 'all' ? 'var(--text-primary)' : 'var(--text-secondary)',
                    }}
                  >
                    全部工作区
                  </button>
                  {handoverWorkspaces.map(([ws, count]) => {
                    const active = handoverWs === ws;
                    return (
                      <button
                        key={ws}
                        className="composer-chip"
                        onClick={() => setHandoverWs(active ? 'all' : ws)}
                        style={{
                          padding: '3px 10px',
                          borderRadius: 999,
                          fontSize: 11.5,
                          background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                          border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                          color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                        }}
                      >
                        {ws} ({count})
                      </button>
                    );
                  })}
                </div>

                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 6,
                    padding: '4px 10px',
                    borderRadius: 999,
                    background: 'rgba(255,255,255,0.04)',
                    border: '1px solid var(--border-glass)',
                  }}
                >
                  <Search size={12} color="var(--text-muted)" />
                  <input
                    value={handoverSearch}
                    onChange={(e) => setHandoverSearch(e.target.value)}
                    placeholder="搜索交接…"
                    style={{ width: 108, background: 'transparent', border: 'none', fontSize: 12 }}
                  />
                </div>
              </div>
            </div>

            {/* Chronological Handover Stream (Newest First) */}
            <div
              className="enter-bottom"
              style={{
                flex: 1,
                overflowY: 'auto',
                display: 'flex',
                flexDirection: 'column',
                gap: 10,
                paddingRight: 4,
              }}
            >
              {filteredHandovers.length === 0 ? (
                <div className="glass-island" style={{ padding: 28, textAlign: 'center', color: 'var(--text-muted)', fontSize: 13 }}>
                  当前筛选条件下暂无交接记录
                </div>
              ) : (
                filteredHandovers.map((h) => {
                  const memberMatch = members.find((m) => m.id === h.authorId);
                  return (
                    <article
                      key={h.id}
                      className="glass-island glass-card-hover"
                      onClick={() => void openHandoverReader(h)}
                      style={{
                        padding: '14px 18px',
                        borderRadius: 18,
                        cursor: 'pointer',
                        display: 'flex',
                        flexDirection: 'column',
                        gap: 8,
                      }}
                    >
                      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
                        <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                          <span
                            style={{
                              width: 22,
                              height: 22,
                              borderRadius: '50%',
                              overflow: 'hidden',
                              flexShrink: 0,
                              background: 'var(--surface-avatar)',
                              border: '1px solid var(--border-glass)',
                              display: 'grid',
                              placeItems: 'center',
                              fontSize: 10.5,
                              color: 'var(--text-primary)',
                            }}
                          >
                            {memberMatch?.avatarUrl ? (
                              <img src={memberMatch.avatarUrl} alt={h.authorName} style={{ width: '100%', height: '100%', objectFit: 'cover' }} />
                            ) : (
                              memberMatch?.short ?? h.authorName.slice(0, 1)
                            )}
                          </span>
                          <span style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                            {memberMatch?.name ?? h.authorName}
                          </span>
                          <span
                            style={{
                              padding: '1px 8px',
                              borderRadius: 999,
                              background: 'rgba(159,202,255,0.1)',
                              border: '1px solid rgba(159,202,255,0.2)',
                              color: 'var(--accent-blue)',
                              fontSize: 11,
                            }}
                          >
                            {h.workspace}
                          </span>
                        </div>
                        <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)', flexShrink: 0 }}>
                          {h.date} · #{h.id}
                        </div>
                      </div>

                      <div style={{ fontSize: 14, fontWeight: 600, color: 'var(--text-primary)', lineHeight: 1.45 }}>
                        {h.title}
                      </div>

                      {h.summary && (
                        <div
                          className="bubble-selectable"
                          style={{
                            fontSize: 13,
                            lineHeight: 1.6,
                            color: 'var(--text-secondary)',
                            display: '-webkit-box',
                            WebkitLineClamp: 2,
                            WebkitBoxOrient: 'vertical',
                            overflow: 'hidden',
                          }}
                        >
                          {h.summary}
                        </div>
                      )}
                    </article>
                  );
                })
              )}
            </div>
          </div>
        </main>
      )}

      {/* Right Collapsible Permanent-Layer Island with Smooth Accordion Drawers */}
      {!permOpen ? (
        <button
          className="glass-island enter-right composer-chip"
          onClick={() => setPermOpen(true)}
          style={{
            position: 'fixed',
            top: 48,
            right: 16,
            padding: '9px 13px',
            borderRadius: 999,
            display: 'inline-flex',
            alignItems: 'center',
            gap: 8,
            pointerEvents: 'auto',
            zIndex: 30,
          }}
        >
          <PanelRightOpen size={15} />
          <span style={{ fontSize: 12.5 }}>永久层</span>
        </button>
      ) : (
        <aside
          className="glass-island enter-right"
          style={{
            position: 'fixed',
            top: 48,
            right: 16,
            width: 288,
            maxHeight: 'calc(100vh - 64px)',
            overflowY: 'auto',
            padding: 14,
            display: 'flex',
            flexDirection: 'column',
            gap: 12,
            pointerEvents: 'auto',
            zIndex: 30,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
            <span style={{ fontWeight: 600, fontSize: 13 }}>永久层</span>
            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              <button
                className="composer-chip"
                onClick={() => setPermSharedMode((v) => !v)}
                style={{
                  padding: '3px 10px',
                  borderRadius: 999,
                  fontSize: 11.5,
                  background: permSharedMode ? 'var(--btn-solid-bg)' : 'var(--surface-chip)',
                  color: permSharedMode ? 'var(--btn-solid-fg)' : 'var(--text-primary)',
                  fontWeight: permSharedMode ? 600 : 400,
                  border: '1px solid var(--border-glass)',
                }}
              >
                共有
              </button>
              <button className="icon-btn" title="收起永久层" onClick={() => setPermOpen(false)}>
                <PanelRightClose size={14} />
              </button>
            </div>
          </div>

          <div className="accordion-grid" data-open={!permSharedMode}>
            <div className="accordion-inner">
              <div style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
                {members.map((m) => {
                  const selected = selectedMemberId === m.id;
                  return (
                    <button
                      key={m.id}
                      className="composer-chip"
                      onClick={() => setSelectedMemberId(selected ? null : m.id)}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        padding: '7px 10px',
                        borderRadius: 12,
                        background: selected ? 'var(--bg-active)' : 'transparent',
                        color: selected ? 'var(--text-primary)' : 'var(--text-secondary)',
                      }}
                    >
                      <span style={{ display: 'flex', alignItems: 'center', gap: 9 }}>
                        <span
                          style={{
                            width: 22,
                            height: 22,
                            borderRadius: '50%',
                            background: 'rgba(255,255,255,0.09)',
                            display: 'grid',
                            placeItems: 'center',
                            fontSize: 11,
                            color: 'var(--text-primary)',
                          }}
                        >
                          {m.short}
                        </span>
                        <span style={{ fontSize: 13 }}>{m.name}</span>
                      </span>
                      <span className={`status-dot ${m.online ? 'online' : ''}`} />
                    </button>
                  );
                })}
              </div>
            </div>
          </div>

          <div className="accordion-grid" data-open={visiblePermanentMemos.length > 0}>
            <div className="accordion-inner">
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                {!permSharedMode && <div className="hairline" style={{ marginBottom: 2 }} />}
                {visiblePermanentMemos.map((memo) => {
                  const histOpen = historyMemoId === memo.id;
                  const isLocked = Boolean(memo.locked);
                  return (
                    <div
                      key={memo.id}
                      className="enter-pop"
                      style={{
                        padding: '9px 10px',
                        borderRadius: 12,
                        background: isLocked ? 'var(--locked-bg)' : 'var(--surface-subtle)',
                        border: isLocked ? '1px solid var(--locked-border)' : '1px solid var(--hairline)',
                      }}
                    >
                      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 6, marginBottom: 4 }}>
                        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 5, fontSize: 11.5, color: 'var(--accent-blue)', fontWeight: isLocked ? 600 : 500 }}>
                          {isLocked && <Lock size={11} />}
                          {memo.topic}
                        </span>
                        {isLocked ? (
                          <span
                            className="mono"
                            title={memo.source ? `Git 正本：${memo.source}（只读锁定，不计入注入预算）` : '系统内置只读'}
                            style={{
                              fontSize: 10,
                              padding: '1px 6px',
                              borderRadius: 999,
                              background: 'rgba(91,157,249,0.12)',
                              color: 'var(--accent-blue)',
                              whiteSpace: 'nowrap',
                            }}
                          >
                            {memo.countsAgainstBudget === false ? '只读 · 不占预算' : '只读锁定'}
                          </span>
                        ) : (
                          <button
                            className={`icon-btn ${histOpen ? 'active' : ''}`}
                            style={{ width: 20, height: 20 }}
                            title="查看历史版本并恢复"
                            onClick={() => setHistoryMemoId((cur) => (cur === memo.id ? null : memo.id))}
                          >
                            <History size={11} />
                          </button>
                        )}
                      </div>
                      <div
                        className="bubble-selectable"
                        style={{
                          fontSize: 12,
                          lineHeight: 1.55,
                          color: 'var(--text-primary)',
                          whiteSpace: isLocked ? 'pre-wrap' : undefined,
                          maxHeight: isLocked && !histOpen ? 120 : undefined,
                          overflow: isLocked && !histOpen ? 'hidden' : undefined,
                        }}
                      >
                        {memo.content}
                      </div>
                      {isLocked && (
                        <div style={{ marginTop: 6, display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 10.5, color: 'var(--text-tertiary)' }}>
                          <span className="mono">{memo.source || 'prompts/opening.md'}</span>
                          <button
                            className="ghost-btn"
                            style={{ padding: '1px 7px', fontSize: 10.5 }}
                            onClick={() => setHistoryMemoId((cur) => (cur === memo.id ? null : memo.id))}
                          >
                            {histOpen ? '收起' : '展开全文'}
                          </button>
                        </div>
                      )}
                      {!isLocked && (
                        <div className="accordion-grid" data-open={histOpen}>
                          <div className="accordion-inner">
                            <div
                              style={{
                                marginTop: 8,
                                paddingTop: 7,
                                borderTop: '1px solid var(--hairline)',
                                display: 'flex',
                                flexDirection: 'column',
                                gap: 5,
                              }}
                            >
                              {['v2 · 上次修订', 'v1 · 初始版本'].map((ver) => (
                                <div key={ver} style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 11, color: 'var(--text-secondary)' }}>
                                  <span className="mono">{ver}</span>
                                  <button
                                    className="ghost-btn"
                                    style={{ padding: '2px 8px', fontSize: 11 }}
                                    onClick={() => {
                                      onNotify(`已将「${memo.topic}」恢复到 ${ver}`);
                                      setHistoryMemoId(null);
                                    }}
                                  >
                                    恢复
                                  </button>
                                </div>
                              ))}
                            </div>
                          </div>
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          </div>
        </aside>
      )}

      {/* Centered Large Frosted Markdown Reader Modal (Double-Click Graph Node) */}
      {activeReaderNode && (
        <div
          className="backdrop-in"
          onClick={() => setActiveReaderNode(null)}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(6px)',
            zIndex: 70,
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
            padding: 24,
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            onClick={(e) => e.stopPropagation()}
            style={{
              width: 'min(700px, 92vw)',
              maxHeight: '82vh',
              display: 'flex',
              flexDirection: 'column',
              overflow: 'hidden',
            }}
          >
            <div style={{ padding: '18px 22px 14px', display: 'flex', alignItems: 'flex-start', justifyContent: 'space-between', gap: 16 }}>
              <div>
                <h2 style={{ margin: 0, fontSize: 18, fontWeight: 600 }}>{activeReaderNode.title}</h2>
                <div className="mono" style={{ marginTop: 6, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                  #{activeReaderNode.id} · {activeReaderNode.category} · {activeReaderNode.date} · 热度 {activeReaderNode.heat}%
                </div>
              </div>
              <button className="icon-btn" onClick={() => setActiveReaderNode(null)}>
                <X size={16} />
              </button>
            </div>

            {/* Conditional Attachment Strip: ONLY rendered when attachments exist; completely omitted when empty */}
            {activeReaderNode.attachments.length > 0 && (
              <div style={{ padding: '0 22px 14px', display: 'flex', flexWrap: 'wrap', gap: 8 }}>
                {activeReaderNode.attachments.map((att) => (
                  <button
                    key={att.name}
                    className="ghost-btn composer-chip"
                    onClick={() => handleOpenAttachment(att.path, att.name)}
                    style={{ borderRadius: 999, padding: '5px 12px', fontSize: 12 }}
                  >
                    <Paperclip size={12} />
                    <span className="mono">{att.name}</span>
                    <ExternalLink size={11} style={{ opacity: 0.6 }} />
                  </button>
                ))}
              </div>
            )}

            <div className="hairline" />

            <div
              className="bubble-selectable"
              style={{
                padding: '18px 22px 24px',
                overflowY: 'auto',
                whiteSpace: 'pre-wrap',
                lineHeight: 1.75,
                fontSize: 14,
                color: 'var(--text-primary)',
              }}
            >
              {activeReaderNode.markdown}
            </div>
          </div>
        </div>
      )}

      {/* Bottom-Left Compact Runtime & Digestion Telemetry Dashboard Island */}
      <div
        className="glass-island enter-left"
        style={{
          position: 'fixed',
          left: navCollapsed ? 96 : 244,
          bottom: 20,
          width: metricsExpanded ? 268 : 'auto',
          padding: metricsExpanded ? '11px 13px' : '7px 12px',
          borderRadius: metricsExpanded ? 18 : 999,
          zIndex: 24,
          pointerEvents: 'auto',
          display: 'flex',
          flexDirection: 'column',
          gap: 9,
          transition: 'left 0.26s var(--spring), width 0.24s var(--spring)',
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
          <button
            onClick={() => setMetricsExpanded((v) => !v)}
            style={{
              display: 'inline-flex',
              alignItems: 'center',
              gap: 6,
              fontSize: 12,
              fontWeight: 600,
              color: 'var(--text-primary)',
              background: 'transparent',
            }}
            title={metricsExpanded ? '收起运行仪表盘' : '展开运行仪表盘'}
          >
            <Activity size={13} color="var(--accent-green)" />
            <span>运行里程</span>
            {!metricsExpanded && (
              <span className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)', fontWeight: 400 }}>
                {formatHours(runtimeMetrics.totalHours)}
              </span>
            )}
          </button>
          {metricsExpanded && (
            <button
              className="icon-btn"
              style={{ width: 22, height: 22 }}
              title="调整沉降红线与提炼整理阈值"
              onClick={() => setMaintOpen((v) => !v)}
            >
              <SlidersHorizontal size={12} />
            </button>
          )}
        </div>

        <div className="accordion-grid" data-open={metricsExpanded}>
          <div className="accordion-inner">
            <div style={{ display: 'flex', flexDirection: 'column', gap: 9 }}>
              <div
                className="mono"
                style={{
                  display: 'grid',
                  gridTemplateColumns: 'repeat(3, 1fr)',
                  gap: 6,
                }}
              >
                {[
                  { label: '总运行', val: formatHours(runtimeMetrics.totalHours) },
                  { label: '本次开启', val: formatSessionDuration(runtimeMetrics.sessionMs) },
                  { label: '有效运行', val: formatHours(runtimeMetrics.effectiveHours) },
                ].map((m) => (
                  <div
                    key={m.label}
                    style={{
                      padding: '6px 7px',
                      borderRadius: 10,
                      background: 'rgba(255,255,255,0.035)',
                      border: '1px solid var(--hairline)',
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 3,
                    }}
                  >
                    <span style={{ fontSize: 10, color: 'var(--text-muted)' }}>{m.label}</span>
                    <span style={{ fontSize: 12, fontWeight: 600, color: 'var(--text-primary)' }}>{m.val}</span>
                  </div>
                ))}
              </div>

              <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11, color: 'var(--text-secondary)' }}>
                  <span>沉降红线 &lt;{sinkPct}% · 缓冲进度</span>
                  <span
                    className="mono"
                    style={{
                      color:
                        runtimeMetrics.bufferTotal >= runtimeMetrics.refineNoteCount
                          ? 'var(--accent-red)'
                          : 'var(--text-primary)',
                    }}
                  >
                    {runtimeMetrics.bufferTotal}/{runtimeMetrics.refineNoteCount}
                  </span>
                </div>
                <div style={{ height: 3, borderRadius: 3, background: 'rgba(255,255,255,0.08)', overflow: 'hidden' }}>
                  <div
                    style={{
                      width: `${Math.min(100, Math.round((runtimeMetrics.bufferTotal / Math.max(1, runtimeMetrics.refineNoteCount)) * 100))}%`,
                      height: '100%',
                      background:
                        runtimeMetrics.bufferTotal >= runtimeMetrics.refineNoteCount
                          ? 'var(--accent-red)'
                          : 'var(--accent-blue)',
                      transition: 'width 0.35s var(--spring)',
                    }}
                  />
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
