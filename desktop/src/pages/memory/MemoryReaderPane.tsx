import { ExternalLink, History, Paperclip, RotateCcw, X } from 'lucide-react';
import type { GraphMemoryNode, ItemHistoryEntry } from '../../api/types';
import { formatMaintTime } from './memoryHelpers';
import { type Dispatch, type SetStateAction } from 'react';

interface MemoryReaderPaneProps {
  readerPresence: { present: boolean; value: GraphMemoryNode | null; closing: boolean; };
  setActiveReaderNode: Dispatch<SetStateAction<GraphMemoryNode | null>>;
  readerHistoryOpen: boolean;
  setReaderHistoryOpen: Dispatch<SetStateAction<boolean>>;
  loadReaderItemHistory: (itemId: number) => Promise<void>;
  handleOpenAttachment: (path: string, name: string) => Promise<void>;
  readerHistoryLoading: boolean;
  readerHistoryError: string | null;
  readerHistoryVersions: ItemHistoryEntry[];
  readerHistoryCurrentVer: number | null;
  readerHistoryExpandedId: number | null;
  setReaderHistoryExpandedId: Dispatch<SetStateAction<number | null>>;
  readerRestoringId: number | null;
  handleRestoreReaderHistory: (entry: ItemHistoryEntry, restoreMergedSources: boolean) => Promise<void>;
}

export function MemoryReaderPane({
  readerPresence,
  setActiveReaderNode,
  readerHistoryOpen,
  setReaderHistoryOpen,
  loadReaderItemHistory,
  handleOpenAttachment,
  readerHistoryLoading,
  readerHistoryError,
  readerHistoryVersions,
  readerHistoryCurrentVer,
  readerHistoryExpandedId,
  setReaderHistoryExpandedId,
  readerRestoringId,
  handleRestoreReaderHistory,
}: MemoryReaderPaneProps) {
  if (!readerPresence.value) return null;
  return (
        <div
          className="backdrop-in"
          data-closing={readerPresence.closing || undefined}
          // ⚠️ 2026-12-09 修：补对话框语义 + 遮罩点击只判遮罩本身
          role="dialog"
          aria-modal="true"
          aria-label="记忆正文阅读"
          onClick={(e) => {
            if (e.target === e.currentTarget) setActiveReaderNode(null);
          }}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(6px)',
            zIndex: 'var(--z-modal)',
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
                <h2 style={{ margin: 0, fontSize: 18, fontWeight: 600 }}>{readerPresence.value.title}</h2>
                <div className="mono" style={{ marginTop: 6, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                  {/* ⚠️ 2026-12-09 修：图谱节点后端不返回 date / heat（实测节点键只有
                      id/title/category/status/tier/x/y），原先这里显示的「热度 50%」是
                      client.ts 里硬编码的常数 —— 属于显示假数据，直接不显示。
                      date 同理为空，只有确实有值才渲染。 */}
                  #{readerPresence.value.id} · {readerPresence.value.category}
                  {readerPresence.value.date ? ` · ${readerPresence.value.date}` : ''}
                </div>
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                <button
                  type="button"
                  className="ghost-btn composer-chip"
                  style={{ fontSize: 12, padding: '4px 10px' }}
                  onClick={() => {
                    const next = !readerHistoryOpen;
                    setReaderHistoryOpen(next);
                    if (next && readerPresence.value) {
                      void loadReaderItemHistory(readerPresence.value.id);
                    }
                  }}
                >
                  <History size={13} />
                  {readerHistoryOpen ? '返回正文' : '版本历史'}
                </button>
                <button type="button" className="icon-btn" aria-label="关闭阅读弹窗" onClick={() => setActiveReaderNode(null)}>
                  <X size={16} />
                </button>
              </div>
            </div>

            {/* Conditional Attachment Strip: ONLY rendered when attachments exist; completely omitted when empty */}
            {readerPresence.value.attachments.length > 0 && (
              <div style={{ padding: '0 22px 14px', display: 'flex', flexWrap: 'wrap', gap: 8 }}>
                {readerPresence.value.attachments.map((att) => (
                  <button
                    key={att.name}
                    className="ghost-btn composer-chip"
                    onClick={() => handleOpenAttachment(att.path, att.name)}
                    style={{ borderRadius: 'var(--radius-pill)', padding: '5px 12px', fontSize: 12 }}
                  >
                    <Paperclip size={12} />
                    <span className="mono">{att.name}</span>
                    <ExternalLink size={11} style={{ opacity: 0.6 }} />
                  </button>
                ))}
              </div>
            )}

            <div className="hairline" />

            {readerHistoryOpen ? (
              <div style={{ padding: '16px 22px 22px', overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 10 }}>
                {readerHistoryLoading && (
                  <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>正在读取该条目的库内版本历史…</div>
                )}
                {!readerHistoryLoading && readerHistoryError && (
                  <div style={{ fontSize: 12.5, color: 'var(--accent-red)' }}>{readerHistoryError}</div>
                )}
                {!readerHistoryLoading && !readerHistoryError && readerHistoryVersions.length === 0 && (
                  <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>
                    暂无历史版本（当前 v{readerHistoryCurrentVer ?? 1}）
                  </div>
                )}
                {!readerHistoryLoading &&
                  !readerHistoryError &&
                  readerHistoryVersions.map((ver) => {
                    const expanded = readerHistoryExpandedId === ver.historyId;
                    const isStaticMerge = ver.action === 'static-merge';
                    return (
                      <div
                        key={ver.historyId}
                        style={{
                          padding: 0,
                          borderRadius: 'var(--radius-control)',
                          background: 'var(--surface-subtle)',
                          border: `1px solid ${expanded ? 'var(--border-strong)' : 'var(--hairline)'}`,
                          overflow: 'hidden',
                          transition: 'border-color 0.18s ease',
                        }}
                      >
                        <div style={{ padding: '10px 13px', display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                          <div>
                            <div className="mono" style={{ fontSize: 12, fontWeight: 600 }}>
                              v{ver.version} · {ver.action} · {ver.actor || 'system'}
                            </div>
                            <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>
                              {formatMaintTime(ver.archivedAt)}
                              {ver.reason ? ` · ${ver.reason}` : ''}
                            </div>
                          </div>
                          <div style={{ display: 'flex', gap: 6 }}>
                            <button
                              type="button"
                              className="ghost-btn"
                              style={{ fontSize: 11.5, padding: '4px 9px' }}
                              onClick={() => setReaderHistoryExpandedId(expanded ? null : ver.historyId)}
                            >
                              {expanded ? '收起原文' : '预览原文'}
                            </button>
                            <button
                              type="button"
                              className="ghost-btn"
                              style={{ fontSize: 11.5, padding: '4px 9px' }}
                              disabled={readerRestoringId !== null}
                              onClick={() => void handleRestoreReaderHistory(ver, isStaticMerge)}
                            >
                              <RotateCcw size={11} />
                              {readerRestoringId === ver.historyId
                                ? '恢复中…'
                                : isStaticMerge && ver.relatedIds.length > 0
                                  ? `回滚并恢复 ${ver.relatedIds.length} 条源记忆`
                                  : '恢复此版'}
                            </button>
                          </div>
                        </div>
                        <div className="accordion-grid" data-open={expanded}>
                          <div className="accordion-inner">
                            <div style={{ padding: '0 13px 12px' }}>
                              <pre
                                className="bubble-selectable mono"
                                style={{
                                  margin: 0,
                                  padding: 11,
                                  borderRadius: 'var(--radius-sm)',
                                  background: 'var(--bg-terminal)',
                                  border: '1px solid var(--hairline)',
                                  fontSize: 12,
                                  lineHeight: 1.65,
                                  whiteSpace: 'pre-wrap',
                                  maxHeight: 240,
                                  overflowY: 'auto',
                                }}
                              >
                                {ver.body || '(空正文)'}
                              </pre>
                            </div>
                          </div>
                        </div>
                      </div>
                    );
                  })}
              </div>
            ) : (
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
                {readerPresence.value.markdown}
              </div>
            )}
          </div>
        </div>
      );
}
