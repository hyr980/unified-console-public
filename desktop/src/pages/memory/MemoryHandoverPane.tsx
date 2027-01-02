import { Search, X } from 'lucide-react';
import type { HandoverItem, OfficeMember } from '../../api/types';
import { type Dispatch, type SetStateAction } from 'react';
import { authorFilterIds, displayAuthor, recordKey, type HandoverViewItem, type PaneLoadState } from './memoryPaneView';

interface MemoryHandoverPaneProps extends PaneLoadState {
  navCollapsed: boolean;
  permOpen: boolean;
  members: OfficeMember[];
  handoverAgentCounts: Record<string, number>;
  handoverAgent: string;
  setHandoverAgent: Dispatch<SetStateAction<string>>;
  setHandoverWs: Dispatch<SetStateAction<string>>;
  handoverWs: string;
  handoverWorkspaces: [string, number][];
  handoverSearch: string;
  setHandoverSearch: Dispatch<SetStateAction<string>>;
  filteredHandovers: HandoverViewItem[];
  workspaceLabels?: Record<string,string>;
  openHandoverReader: (h: HandoverItem) => Promise<void>;
}

export function MemoryHandoverPane({
  navCollapsed,
  permOpen,
  members,
  handoverAgentCounts,
  handoverAgent,
  setHandoverAgent,
  setHandoverWs,
  handoverWs,
  handoverWorkspaces,
  handoverSearch,
  setHandoverSearch,
  filteredHandovers,
  openHandoverReader, workspaceLabels = {}, loading, error, retry,
}: MemoryHandoverPaneProps) {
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
            {/* Agent Member Cards + Workspace Filter Island */}
            <div
              className="glass-island enter-top"
              style={{
                padding: '12px 14px',
                borderRadius: 'var(--radius-card)',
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
                    ...authorFilterIds(members.map(m=>m.id),Object.keys(handoverAgentCounts)).map(id=>{
                      const m=members.find(x=>x.id===id);
                      return {id,name:displayAuthor(id,m?.name),short:m?.short??displayAuthor(id).slice(0,1),avatarUrl:m?.avatarUrl};
                    }),
                  ]
                ).map((card) => {
                  const count = handoverAgentCounts[card.id] ?? 0;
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
                        borderRadius: 'var(--radius-control)',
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
                        {loading || error ? "—" : count}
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
                      borderRadius: 'var(--radius-pill)',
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
                          borderRadius: 'var(--radius-pill)',
                          fontSize: 11.5,
                          background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                          border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                          color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                        }}
                      >
                        {workspaceLabels[ws] || ws} ({count})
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
                    borderRadius: 'var(--radius-pill)',
                    background: 'var(--surface-input)',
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
                  {handoverSearch && (
                    <button
                      type="button"
                      className="icon-btn"
                      aria-label="清空搜索"
                      onClick={() => setHandoverSearch('')}
                      style={{ width: 18, height: 18, padding: 0 }}
                    >
                      <X size={11} />
                    </button>
                  )}
                </div>
              </div>
            </div>

            <small style={{color:"var(--text-muted)",padding:"0 6px"}}>此页仅显示已登记的工作区交接；未完成映射的历史归档不计入。</small>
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
              {loading || error || filteredHandovers.length === 0 ? (
                <div className="glass-island fade-in" style={{ padding: 28, textAlign: 'center', color: 'var(--text-muted)', fontSize: 13 }}>
                  <span role={error?"alert":"status"}>{error || (loading?"正在读取交接记录…":"当前筛选条件下暂无已登记交接")}</span>{error && retry && <button className="ghost-btn" type="button" onClick={retry}>重新读取</button>}
                </div>
              ) : (
                filteredHandovers.map((h) => {
                  const memberMatch = members.find((m) => m.id === h.authorId);
                  return (
                    <article
                      key={recordKey(h)}
                      className="glass-island glass-card-hover"
                      // ⚠️ 2026-12-09 修：原先是裸 article onClick —— 交接条目全靠鼠标点开，
                      // 键盘用户一条都读不了。补 role/tabIndex/Enter+Space。
                      role="button"
                      tabIndex={0}
                      onClick={() => {
                        if ((window.getSelection()?.toString() ?? '').length > 0) return;
                        void openHandoverReader(h);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          void openHandoverReader(h);
                        }
                      }}
                      style={{
                        padding: '14px 18px',
                        borderRadius: 'var(--radius-card)',
                        cursor: 'pointer',
                        display: 'flex',
                        flexDirection: 'column',
                        gap: 8,
                      }}
                    >
                      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, flexWrap:'wrap' }}>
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
                              borderRadius: 'var(--radius-pill)',
                              background: 'rgba(159,202,255,0.1)',
                              border: '1px solid rgba(159,202,255,0.2)',
                              color: 'var(--accent-blue)',
                              fontSize: 11,
                              overflowWrap:'anywhere',
                              minWidth:0,
                            }}
                          >
                            {h.workspaceLabel || workspaceLabels[h.workspace] || h.workspace}
                          </span>
                        </div>
                        <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)', flexShrink: 0 }}>
                          {h.date} · {recordKey(h)}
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
      );
}
