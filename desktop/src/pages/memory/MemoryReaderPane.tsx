import { MemoryMarkdown } from '../../components/MemoryMarkdown';
import { ExternalLink, History, Paperclip, Pencil, X } from 'lucide-react';
import type { GraphMemoryNode } from '../../api/types';
import { useEffect, useState, type Dispatch, type SetStateAction } from 'react';

interface MemoryReaderPaneProps {
  readerPresence: { present: boolean; value: GraphMemoryNode | null; closing: boolean };
  setActiveReaderNode: Dispatch<SetStateAction<GraphMemoryNode | null>>;
  readerHistoryOpen: boolean;
  setReaderHistoryOpen: Dispatch<SetStateAction<boolean>>;
  handleOpenAttachment: (path: string, name: string) => Promise<void>;
  history?: React.ReactNode;
  editor?: React.ReactNode;
}

export function MemoryReaderPane({
  readerPresence,
  setActiveReaderNode,
  readerHistoryOpen,
  setReaderHistoryOpen,
  history,
  editor,
  handleOpenAttachment,
}: MemoryReaderPaneProps) {
  const [raw, setRaw] = useState(false);
  const [editing, setEditing] = useState(false);
  const record = readerPresence.value;
  const recordId = record?.displayId ?? record?.id;
  useEffect(() => { setRaw(false); setEditing(false); }, [recordId]);
  if (!record) return null;
  const editorVisible = editing && !!editor;
  const historyVisible = readerHistoryOpen && !!history && !editorVisible;
  const bodyVisible = !historyVisible && !editorVisible;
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
        <div
          style={{
            padding: '18px 22px 14px',
            display: 'flex',
            alignItems: 'flex-start',
            justifyContent: 'space-between',
            gap: 16,
          }}
        >
          <div style={{ minWidth: 0, overflowWrap: "anywhere" }}>
            <h2 style={{ margin: 0, fontSize: 18, fontWeight: 600 }}> {record.title}</h2>
            <div className="mono" style={{ marginTop: 6, fontSize: 11.5, color: 'var(--text-secondary)' }}>
              {/* ⚠️ 2026-12-09 修：图谱节点后端不返回 date / heat（实测节点键只有
                      id/title/category/status/tier/x/y），原先这里显示的「热度 50%」是
                      client.ts 里硬编码的常数 —— 属于显示假数据，直接不显示。
                      date 同理为空，只有确实有值才渲染。 */}
              {record.displayId ?? record.id} · {record.category}
              {record.date ? ` · ${record.date}` : ''}
            </div>
          </div>
          <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0, flexWrap: 'wrap', justifyContent: 'flex-end' }}>
            {bodyVisible && <button type="button" className="ghost-btn composer-chip" aria-pressed={raw}
              style={{fontSize:12,padding:'4px 10px'}} onClick={() => setRaw(v => !v)}>{raw ? '阅读' : '原文'}</button>}
            {history && <button type="button" className="ghost-btn composer-chip" style={{fontSize:12,padding:'4px 10px'}}
              aria-pressed={historyVisible} onClick={() => { setEditing(false); setReaderHistoryOpen(!historyVisible); }}>
              <History size={13}/>{historyVisible ? '返回正文' : '版本历史'}
            </button>}
            {editor && <button type="button" className="ghost-btn composer-chip" style={{fontSize:12,padding:'4px 10px'}}
              aria-pressed={editorVisible} onClick={() => { setReaderHistoryOpen(false); setEditing(!editorVisible); }}>
              <Pencil size={13}/>{editorVisible ? '返回正文' : '编辑'}
            </button>}
            <button
              type="button"
              className="icon-btn"
              aria-label="关闭阅读弹窗"
              onClick={() => setActiveReaderNode(null)}
            >
              <X size={16} />
            </button>
          </div>
        </div>

        {/* Conditional Attachment Strip: ONLY rendered when attachments exist; completely omitted when empty */}
        {record.attachments.length > 0 && (
          <div style={{ padding: '0 22px 14px', display: 'flex', flexWrap: 'wrap', gap: 8 }}>
            {record.attachments.map((att) => (
              <button
                key={`${att.path}:${att.name}`}
                title={att.name}
                className="ghost-btn composer-chip"
                onClick={() => void handleOpenAttachment(att.path, att.name)}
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

        {editorVisible ? editor : historyVisible ? history : (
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
            {record.markdown === '' ? <div style={{ color:'var(--text-muted)',fontSize:12 }}>正文为空或不可读取</div> : raw ?
              <pre style={{margin:0,font:'inherit',whiteSpace:'pre-wrap',overflowWrap:'anywhere'}}>{record.markdown}</pre> :
              <MemoryMarkdown text={record.markdown} />}
          </div>
        )}
      </div>
    </div>
  );
}
