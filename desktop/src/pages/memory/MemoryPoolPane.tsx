import { Search, X } from 'lucide-react';
import type { PoolKind } from '../../api/types';
import { POOL_KIND_LABELS, POOL_KINDS } from './memoryHelpers';
import { useState, type Dispatch, type SetStateAction, type RefObject } from 'react';
import { knownHeat, partitionPool, recordKey, recordStatus, type PoolViewItem, type PoolStatus, type PaneLoadState } from './memoryPaneView';

interface MemoryPoolPaneProps extends PaneLoadState {
  navCollapsed: boolean;
  permOpen: boolean;
  availableKinds:Set<PoolKind>; selectedKinds: PoolKind[];
  toggleKind: (k: PoolKind) => void;
  poolSearch: string;
  setPoolSearch: Dispatch<SetStateAction<string>>;
  setSortBy: Dispatch<SetStateAction<"time" | "heat">>;
  redlineRef: RefObject<HTMLDivElement | null>;
  sinkPct: number;
  lowHeatPool?: PoolViewItem[];
  sortBy: "time" | "heat";
  filteredPool: PoolViewItem[];
  setSelectedKinds: Dispatch<SetStateAction<PoolKind[]>>;
  highHeatPool?: PoolViewItem[];
  expandedPoolId: string | null;
  setExpandedPoolId: Dispatch<SetStateAction<string | null>>;
}

export function MemoryPoolPane({
  navCollapsed,
  permOpen,
  availableKinds, selectedKinds,
  toggleKind,
  poolSearch,
  setPoolSearch,
  setSortBy,
  redlineRef,
  sinkPct,
  sortBy,
  filteredPool,
  setSelectedKinds,
  expandedPoolId,
  setExpandedPoolId,
  loading, error, retry,
}: MemoryPoolPaneProps) {
  const [status, setStatus] = useState<PoolStatus>("all");
  const {visible, low: lowHeatPool, high: highHeatPool} = partitionPool(filteredPool,status,sinkPct);
  return (
        <main
          className="enter-swap"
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
            {/* Floating Filter & Sort Control Bar (unified compact 2-row card like HandoverPane) */}
            <div
              className="glass-island enter-top"
              style={{
                padding: '10px 14px',
                borderRadius: 'var(--radius-card)',
                display: 'flex',
                flexDirection: 'column',
                gap: 8,
              }}
            >
              <div
                style={{
                  display: 'flex',
                  flexWrap: 'wrap',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 10,
                }}
              >
                <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                  <div className="segmented" aria-label="短期记忆状态">
                    {([['all','全部'],['active','有效'],['archived','已归档']] as const).map(([k,label]) => <button key={k} type="button" className={'segmented-btn composer-chip'+(status===k?' active':'')} aria-pressed={status===k} onClick={()=>setStatus(k)}>{label}</button>)}
                  </div>
                  {POOL_KINDS.filter(k=>selectedKinds.includes(k)||availableKinds.has(k)).map((k) => {
                    const active = selectedKinds.includes(k);
                    return (
                      <button
                        key={k}
                        className="composer-chip"
                        onClick={() => toggleKind(k)}
                        style={{
                          padding: '4px 10px',
                          borderRadius: 'var(--radius-pill)',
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

                <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                  <div
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      gap: 6,
                      padding: '4px 10px',
                      borderRadius: 'var(--radius-pill)',
                      background: 'var(--surface-input)',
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
                    {poolSearch && (
                      <button
                        type="button"
                        className="icon-btn"
                        aria-label="清空筛选"
                        onClick={() => setPoolSearch('')}
                        style={{ width: 18, height: 18, padding: 0 }}
                      >
                        <X size={11} />
                      </button>
                    )}
                  </div>

                  <button
                    className="composer-chip mono"
                    disabled={lowHeatPool.length === 0}
                    onClick={() => {
                      setSortBy('heat');
                      window.setTimeout(() => {
                        redlineRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' });
                      }, 40);
                    }}
                    title={`仅供查看，点击定位到热度 < ${sinkPct}% 红线警示区`}
                    style={{
                      padding: '4px 9px',
                      borderRadius: 'var(--radius-pill)',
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
                  <small className="mono" style={{ color: 'var(--text-muted)', fontSize: 11.5, whiteSpace: 'nowrap' }}>
                    {loading ? '读取中…' : error ? '读取失败' : visible.length + ' 条'}
                  </small>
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
              {(loading || error || visible.length === 0) && (
                <div
                  className="glass-island fade-in"
                  style={{
                    padding: 28,
                    textAlign: 'center',
                    color: 'var(--text-muted)',
                    fontSize: 13,
                    display: 'flex',
                    flexDirection: 'column',
                    alignItems: 'center',
                    gap: 10,
                  }}
                >
                  <span role={error?"alert":"status"}>{error || (loading ? "正在读取短期记忆…" : "当前筛选条件下暂无短期记忆")}</span>
                  {error && retry && <button type="button" className="ghost-btn" onClick={retry}>重新读取</button>}
                  {!loading && !error && (selectedKinds.length > 0 || poolSearch.trim() || status !== "all") && (
                    <button
                      type="button"
                      className="ghost-btn"
                      style={{ fontSize: 12, padding: '4px 12px' }}
                      onClick={() => {
                        setSelectedKinds([]);
                        setPoolSearch(''); setStatus('all');
                      }}
                    >
                      重置筛选
                    </button>
                  )}
                </div>
              )}
              {!loading && !error && (sortBy === 'heat' ? highHeatPool : visible).map((item) => {
                const expanded = expandedPoolId === recordKey(item);
                return (
                  <article
                    key={recordKey(item)}
                    className="glass-island pool-card"
                    // ⚠️ 2026-12-09 修：原先是裸 article onClick —— 键盘完全无法展开/收起长文本。
                    role="button"
                    tabIndex={0}
                    aria-expanded={expanded}
                    onClick={() => {
                      // 拖选文字时不触发展开（APG disclosure-card 的做法）
                      if ((window.getSelection()?.toString() ?? '').length > 0) return;
                      setExpandedPoolId(expanded ? null : recordKey(item));
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        setExpandedPoolId(expanded ? null : recordKey(item));
                      }
                    }}
                    style={{
                      padding: '13px 16px',
                      borderRadius: 'var(--radius-card)',
                      cursor: 'pointer',
                    }}
                  >
                    <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap', marginBottom: 8 }}>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap', minWidth: 0, fontSize: 12, color: 'var(--text-secondary)' }}>
                        <span style={{ color: 'var(--text-primary)', fontWeight: 500 }}>{item.authorName}</span>
                        <span>·</span>
                        <span title={item.displayId}>{item.time}</span><span title={item.workspace}>{item.workspaceLabel || item.workspace}</span>{item.status && <small>{recordStatus(item.status)}</small>}
                        <span
                          style={{
                            padding: '1px 7px',
                            borderRadius: 'var(--radius-pill)',
                            background: 'var(--surface-chip)',
                            fontSize: 11,
                          }}
                        >
                          {POOL_KIND_LABELS[item.kind]}
                        </span>
                      </div>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                        <div style={{ width: 44, height: 3, borderRadius: 2, background: 'var(--surface-track)', overflow: 'hidden' }}>
                          <div style={{ width: knownHeat(item.heat) ? item.heat+"%" : "0%", height: '100%', background: 'var(--accent-blue)', transition: 'width 0.35s var(--spring)' }} />
                        </div>
                        <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                          {knownHeat(item.heat) ? item.heat+"%" : "热度未知"}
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
              {!loading && !error && sortBy === 'heat' && lowHeatPool.length > 0 && (
                <>
                  <div ref={redlineRef} style={{ display: 'flex', alignItems: 'center', gap: 12, padding: '6px 4px' }}>
                    <div style={{ flex: 1, height: 1, background: 'rgba(248, 113, 113, 0.34)' }} />
                    <span className="mono" style={{ fontSize: 11, color: 'var(--accent-red)' }}>
                      热度 &lt; {sinkPct}% · {lowHeatPool.length} 条
                    </span>
                    <div style={{ flex: 1, height: 1, background: 'rgba(248, 113, 113, 0.34)' }} />
                  </div>

                  {lowHeatPool.map((item) => {
                    const expanded = expandedPoolId === recordKey(item);
                    return (
                      <article
                        key={recordKey(item)}
                        className="pool-card low-heat"
                        // ⚠️ 2026-12-09 修：补键盘可达（同上）
                        role="button"
                        tabIndex={0}
                        aria-expanded={expanded}
                        onClick={() => {
                          if ((window.getSelection()?.toString() ?? '').length > 0) return;
                          setExpandedPoolId(expanded ? null : recordKey(item));
                        }}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            setExpandedPoolId(expanded ? null : recordKey(item));
                          }
                        }}
                        style={{
                          padding: '13px 16px',
                          borderRadius: 'var(--radius-card)',
                          cursor: 'pointer',
                          background: 'var(--accent-red-bg)',
                          backdropFilter: 'var(--blur-glass)',
                          border: '1px solid var(--accent-red-border)',
                          borderLeft: '2.5px solid var(--accent-red)',
                          boxShadow: 'var(--shadow-bubble)',
                        }}
                      >
                        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap', marginBottom: 8 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap', minWidth: 0, fontSize: 12, color: 'var(--text-danger-meta)' }}>
                            <span style={{ color: 'var(--text-danger-strong)', fontWeight: 500 }}>{item.authorName}</span>
                            <span>·</span>
                            <span title={item.displayId}>{item.time}</span><span title={item.workspace}>{item.workspaceLabel || item.workspace}</span>{item.status && <small>{recordStatus(item.status)}</small>}
                            <span
                              style={{
                                padding: '1px 7px',
                                borderRadius: 'var(--radius-pill)',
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
                              <div style={{ width: knownHeat(item.heat) ? item.heat+"%" : "0%", height: '100%', background: 'var(--accent-red)' }} />
                            </div>
                            <span className="mono" style={{ fontSize: 11.5, color: 'var(--accent-red)', fontWeight: 600 }}>
                              {knownHeat(item.heat) ? item.heat+"%" : "热度未知"}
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
      );
}
