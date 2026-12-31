import { Search, X } from 'lucide-react';
import type { EpisodicItem, EventAnchorItem, OfficeMember } from '../../api/types';
import { formatMaintTime } from './memoryHelpers';
import { type Dispatch, type SetStateAction } from 'react';

interface MemoryEpisodicPaneProps {
  navCollapsed: boolean;
  permOpen: boolean;
  episodicMode: "events" | "items";
  setEpisodicMode: Dispatch<SetStateAction<"events" | "items">>;
  eventStatusFilter: "all" | "active" | "dormant";
  setEventStatusFilter: Dispatch<SetStateAction<"all" | "active" | "dormant">>;
  members: OfficeMember[];
  episodicOwnerFilter: string;
  setEpisodicOwnerFilter: Dispatch<SetStateAction<string>>;
  episodicVisFilter: "all" | "shared_read" | "private_only";
  setEpisodicVisFilter: Dispatch<SetStateAction<"all" | "shared_read" | "private_only">>;
  episodicSearch: string;
  setEpisodicSearch: Dispatch<SetStateAction<string>>;
  filteredEventAnchors: EventAnchorItem[];
  expandedEventId: string | null;
  setExpandedEventId: Dispatch<SetStateAction<string | null>>;
  filteredEpisodicItems: EpisodicItem[];
  expandedEpisodicId: number | null;
  setExpandedEpisodicId: Dispatch<SetStateAction<number | null>>;
}

export function MemoryEpisodicPane({
  navCollapsed,
  permOpen,
  episodicMode,
  setEpisodicMode,
  eventStatusFilter,
  setEventStatusFilter,
  members,
  episodicOwnerFilter,
  setEpisodicOwnerFilter,
  episodicVisFilter,
  setEpisodicVisFilter,
  episodicSearch,
  setEpisodicSearch,
  filteredEventAnchors,
  expandedEventId,
  setExpandedEventId,
  filteredEpisodicItems,
  expandedEpisodicId,
  setExpandedEpisodicId,
}: MemoryEpisodicPaneProps) {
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
            {/* Compact Filter Bar */}
            <div
              className="glass-island enter-top"
              style={{
                padding: '10px 14px',
                borderRadius: 'var(--radius-card)',
                display: 'flex',
                flexWrap: 'wrap',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 10,
              }}
            >
              <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                <div className="segmented" style={{ position: 'relative' }}>
                  <div
                    aria-hidden
                    style={{
                      position: 'absolute',
                      top: 3,
                      bottom: 3,
                      left: episodicMode === 'events' ? 3 : 'calc(50% + 1px)',
                      width: 'calc(50% - 4px)',
                      borderRadius: 'var(--radius-pill)',
                      background: 'var(--surface-chip-active)',
                      boxShadow: 'inset 0 1px 0 var(--specular-top)',
                      transition: 'left 0.24s var(--spring)',
                      pointerEvents: 'none',
                    }}
                  />
                  <button
                    type="button"
                    className="segmented-btn composer-chip"
                    style={{
                      minWidth: 74,
                      position: 'relative',
                      zIndex: 'var(--z-content)',
                      background: 'transparent',
                      color: episodicMode === 'events' ? 'var(--text-primary)' : 'var(--text-secondary)',
                    }}
                    onClick={() => setEpisodicMode('events')}
                  >
                    事件锚点
                  </button>
                  <button
                    type="button"
                    className="segmented-btn composer-chip"
                    style={{
                      minWidth: 74,
                      position: 'relative',
                      zIndex: 'var(--z-content)',
                      background: 'transparent',
                      color: episodicMode === 'items' ? 'var(--text-primary)' : 'var(--text-secondary)',
                    }}
                    onClick={() => setEpisodicMode('items')}
                  >
                    情景条目
                  </button>
                </div>

                <div key={episodicMode} className="enter-swap" style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                  {episodicMode === 'events'
                    ? (
                        [
                          { id: 'all', label: '全部' },
                          { id: 'active', label: '活跃' },
                          { id: 'dormant', label: '休眠' },
                        ] as const
                      ).map((chip) => {
                        const active = eventStatusFilter === chip.id;
                        return (
                          <button
                            key={chip.id}
                            type="button"
                            className="composer-chip"
                            onClick={() => setEventStatusFilter(chip.id)}
                            style={{
                              padding: '4px 10px',
                              borderRadius: 'var(--radius-pill)',
                              fontSize: 12,
                              background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                              border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                              color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                            }}
                          >
                            {chip.label}
                          </button>
                        );
                      })
                    : (
                        <>
                          {(
                            [
                              { id: 'all', label: '全部成员' },
                              ...members.map((m) => ({ id: m.id, label: m.name })),
                            ] as Array<{ id: string; label: string }>
                          ).map((chip) => {
                            const active = episodicOwnerFilter === chip.id;
                            return (
                              <button
                                key={`owner-${chip.id}`}
                                type="button"
                                className="composer-chip"
                                onClick={() => setEpisodicOwnerFilter(chip.id)}
                                style={{
                                  padding: '4px 10px',
                                  borderRadius: 'var(--radius-pill)',
                                  fontSize: 12,
                                  background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                                  border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                                  color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                                }}
                              >
                                {chip.label}
                              </button>
                            );
                          })}
                          <span style={{ width: 1, height: 14, background: 'var(--hairline)', margin: '0 2px' }} />
                          {(
                            [
                              { id: 'all', label: '全部' },
                              { id: 'shared_read', label: '共享' },
                              { id: 'private_only', label: '私密' },
                            ] as const
                          ).map((chip) => {
                            const active = episodicVisFilter === chip.id;
                            return (
                              <button
                                key={chip.id}
                                type="button"
                                className="composer-chip"
                                onClick={() => setEpisodicVisFilter(chip.id)}
                                style={{
                                  padding: '4px 10px',
                                  borderRadius: 'var(--radius-pill)',
                                  fontSize: 12,
                                  background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                                  border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                                  color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                                }}
                              >
                                {chip.label}
                              </button>
                            );
                          })}
                        </>
                      )}
                </div>
              </div>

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
                  className="office-composer-input"
                  value={episodicSearch}
                  onChange={(e) => setEpisodicSearch(e.target.value)}
                  placeholder="筛选…"
                  style={{ width: 96, background: 'transparent', border: 'none', fontSize: 12 }}
                />
                {episodicSearch && (
                  <button
                    type="button"
                    className="icon-btn"
                    aria-label="清空筛选"
                    onClick={() => setEpisodicSearch('')}
                    style={{ width: 18, height: 18, padding: 0 }}
                  >
                    <X size={11} />
                  </button>
                )}
              </div>
            </div>

            {/* Single-Column Episodic / Event Stream */}
            <div
              className="enter-bottom"
              style={{
                flex: 1,
                overflowY: 'auto',
                paddingRight: 4,
              }}
            >
              <div
                key={episodicMode}
                className="enter-swap"
                style={{
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 10,
                }}
              >
              {episodicMode === 'events' ? (
                filteredEventAnchors.length === 0 ? (
                  <div className="glass-island fade-in" style={{ padding: 28, textAlign: 'center', color: 'var(--text-muted)', fontSize: 13 }}>
                    暂无事件锚点
                  </div>
                ) : (
                  filteredEventAnchors.map((ev) => {
                    const expanded = expandedEventId === ev.id;
                    const heat = Math.round(Math.min(100, Math.max(0, ev.heatPct)));
                    return (
                      <article
                        key={ev.id}
                        className="glass-island pool-card"
                        role="button"
                        tabIndex={0}
                        aria-expanded={expanded}
                        onClick={() => {
                          if ((window.getSelection()?.toString() ?? '').length > 0) return;
                          setExpandedEventId(expanded ? null : ev.id);
                        }}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            setExpandedEventId(expanded ? null : ev.id);
                          }
                        }}
                        style={{
                          padding: '13px 16px',
                          borderRadius: 'var(--radius-card)',
                          cursor: 'pointer',
                        }}
                      >
                        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
                            <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0, flexWrap: 'wrap' }}>
                              <span style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>
                                {ev.title}
                              </span>
                              <span
                                style={{
                                  padding: '1px 7px',
                                  borderRadius: 'var(--radius-pill)',
                                  background: 'var(--surface-chip)',
                                  fontSize: 11,
                                  color: 'var(--text-secondary)',
                                }}
                              >
                                {ev.scope === 'shared' ? '共享' : '个人'}
                              </span>
                              <span
                                style={{
                                  padding: '1px 7px',
                                  borderRadius: 'var(--radius-pill)',
                                  background: ev.status === 'active' ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                                  border: '1px solid var(--hairline)',
                                  fontSize: 11,
                                  color: ev.status === 'active' ? 'var(--text-primary)' : 'var(--text-muted)',
                                }}
                              >
                                {ev.status === 'active' ? '活跃' : '休眠'}
                              </span>
                            </div>
                            <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexShrink: 0 }}>
                              <div style={{ width: 44, height: 3, borderRadius: 'var(--radius-pill)', background: 'var(--surface-track)', overflow: 'hidden' }}>
                                <div
                                  style={{
                                    width: `${heat}%`,
                                    height: '100%',
                                    background: ev.status === 'active' ? 'var(--accent-blue)' : 'var(--text-muted)',
                                    transition: 'width 0.35s var(--spring)',
                                  }}
                                />
                              </div>
                              <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-secondary)', fontVariantNumeric: 'tabular-nums' }}>
                                {heat}%
                              </span>
                            </div>
                          </div>

                          {ev.cues.length > 0 && (
                            <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                              {ev.cues.slice(0, 3).map((cue) => (
                                <span
                                  key={cue}
                                  style={{
                                    padding: '1px 8px',
                                    borderRadius: 'var(--radius-pill)',
                                    background: 'var(--surface-subtle)',
                                    border: '1px solid var(--hairline)',
                                    fontSize: 11,
                                    color: 'var(--text-secondary)',
                                  }}
                                >
                                  {cue}
                                </span>
                              ))}
                              {ev.cues.length > 3 && (
                                <span
                                  className="mono"
                                  style={{
                                    fontSize: 11,
                                    color: 'var(--text-muted)',
                                    opacity: expanded ? 0 : 1,
                                    transition: 'opacity 0.2s ease',
                                  }}
                                >
                                  +{ev.cues.length - 3}
                                </span>
                              )}
                            </div>
                          )}
                        </div>

                        <div className="accordion-grid" data-open={expanded}>
                          <div className="accordion-inner">
                            <div
                              style={{
                                marginTop: 8,
                                paddingTop: 8,
                                borderTop: '1px solid var(--hairline)',
                                display: 'flex',
                                flexDirection: 'column',
                                gap: 6,
                              }}
                            >
                              {ev.cues.length > 3 && (
                                <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                                  {ev.cues.slice(3).map((cue) => (
                                    <span
                                      key={cue}
                                      style={{
                                        padding: '1px 8px',
                                        borderRadius: 'var(--radius-pill)',
                                        background: 'var(--surface-subtle)',
                                        border: '1px solid var(--hairline)',
                                        fontSize: 11,
                                        color: 'var(--text-secondary)',
                                      }}
                                    >
                                      {cue}
                                    </span>
                                  ))}
                                </div>
                              )}
                              <div
                                className="mono bubble-selectable"
                                style={{
                                  display: 'flex',
                                  flexWrap: 'wrap',
                                  gap: '4px 12px',
                                  fontSize: 11,
                                  color: 'var(--text-muted)',
                                }}
                              >
                                <span>{ev.id}</span>
                                {ev.workspaceKey && <span>{ev.workspaceKey}</span>}
                                {ev.ownerAgentId && <span>{ev.ownerAgentId}</span>}
                                {ev.parentEventId && <span>parent:{ev.parentEventId}</span>}
                                <span>{formatMaintTime(ev.lastActiveAt)}</span>
                              </div>
                            </div>
                          </div>
                        </div>
                      </article>
                    );
                  })
                )
              ) : filteredEpisodicItems.length === 0 ? (
                <div className="glass-island fade-in" style={{ padding: 28, textAlign: 'center', color: 'var(--text-muted)', fontSize: 13 }}>
                  暂无情景条目
                </div>
              ) : (
                filteredEpisodicItems.map((it) => {
                  const expanded = expandedEpisodicId === it.id;
                  const memberMatch = members.find((m) => m.id === it.ownerAgentId);
                  return (
                    <article
                      key={it.id}
                      className="glass-island pool-card"
                      role="button"
                      tabIndex={0}
                      aria-expanded={expanded}
                      onClick={() => {
                        if ((window.getSelection()?.toString() ?? '').length > 0) return;
                        setExpandedEpisodicId(expanded ? null : it.id);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          setExpandedEpisodicId(expanded ? null : it.id);
                        }
                      }}
                      style={{
                        padding: '13px 16px',
                        borderRadius: 'var(--radius-card)',
                        cursor: 'pointer',
                      }}
                    >
                      <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0, flexWrap: 'wrap' }}>
                            <span style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                              {memberMatch?.name ?? it.ownerAgentId}
                            </span>
                            <span
                              style={{
                                padding: '1px 7px',
                                borderRadius: 'var(--radius-pill)',
                                background: 'var(--surface-chip)',
                                fontSize: 11,
                                color: 'var(--text-secondary)',
                              }}
                            >
                              {it.visibility === 'private_only' ? '私密' : '共享'}
                            </span>
                            {it.emotionSource !== 'none' && (
                              <span
                                style={{
                                  padding: '1px 7px',
                                  borderRadius: 'var(--radius-pill)',
                                  background: 'var(--surface-subtle)',
                                  border: '1px solid var(--hairline)',
                                  fontSize: 11,
                                  color: 'var(--text-secondary)',
                                }}
                              >
                                {it.emotionSource === 'recorded' ? '记录情绪' : '推断情绪'}
                              </span>
                            )}
                          </div>
                          <div className="mono" style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 11, color: 'var(--text-muted)', flexShrink: 0 }}>
                            <span>{it.sourceTxRefs.length} 引用</span>
                            <span>{formatMaintTime(it.updatedAt || it.createdAt)}</span>
                          </div>
                        </div>

                        <div style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)', lineHeight: 1.45 }}>
                          {it.title}
                        </div>

                        <div
                          className="bubble-selectable"
                          style={{
                            fontSize: 13,
                            lineHeight: 1.6,
                            color: 'var(--text-secondary)',
                            display: expanded ? 'block' : '-webkit-box',
                            WebkitLineClamp: expanded ? undefined : 2,
                            WebkitBoxOrient: 'vertical',
                            overflow: 'hidden',
                            whiteSpace: expanded ? 'pre-wrap' : undefined,
                          }}
                        >
                          {it.body}
                        </div>
                      </div>

                      {it.cues.length > 0 && (
                        <div className="accordion-grid" data-open={expanded}>
                          <div className="accordion-inner">
                            <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap', marginTop: 8, paddingTop: 6, borderTop: '1px solid var(--hairline)' }}>
                              {it.cues.map((cue) => (
                                <span
                                  key={cue}
                                  style={{
                                    padding: '1px 8px',
                                    borderRadius: 'var(--radius-pill)',
                                    background: 'var(--surface-subtle)',
                                    border: '1px solid var(--hairline)',
                                    fontSize: 11,
                                    color: 'var(--text-secondary)',
                                  }}
                                >
                                  {cue}
                                </span>
                              ))}
                            </div>
                          </div>
                        </div>
                      )}
                    </article>
                  );
                })
              )}
              </div>
            </div>
          </div>
        </main>
      );
}
