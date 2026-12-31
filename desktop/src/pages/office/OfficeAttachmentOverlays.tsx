import { Copy, ExternalLink, FileText, X } from 'lucide-react';
import { openExternalPath } from '../../api/client';
import { copyText } from '../../utils/clipboard';

type Presence<T> = { present: boolean; value: T | null; closing: boolean };
export function OfficeAttachmentOverlays({
  lightboxPresence, mdReaderPresence, closeLightbox, closeMdReader, onNotify,
}: {
  lightboxPresence: Presence<{ src: string; path: string; name: string }>;
  mdReaderPresence: Presence<{ title: string; subtitle: string; content: string; filePath?: string }>;
  closeLightbox: () => void;
  closeMdReader: () => void;
  onNotify: (msg: string) => void;
}) {
  return (<>
      {/* Lightbox Image Modal */}
      {lightboxPresence.present && lightboxPresence.value && (
        <div
          className="backdrop-in"
          data-closing={lightboxPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          onClick={closeLightbox}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 'var(--z-modal)',
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(10px)',
            display: 'grid',
            placeItems: 'center',
            padding: 28,
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong modal-spring"
            onClick={(e) => e.stopPropagation()}
            style={{ maxWidth: '88vw', maxHeight: '86vh', padding: 14, display: 'flex', flexDirection: 'column', gap: 10 }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
              <span className="mono" style={{ fontSize: 12, color: 'var(--text-secondary)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {lightboxPresence.value.name}
              </span>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <button
                  type="button"
                  className="ghost-btn"
                  style={{ fontSize: 11.5, padding: '4px 9px' }}
                  onClick={() => void openExternalPath(lightboxPresence.value!.path)}
                >
                  <ExternalLink size={12} />
                  打开
                </button>
                <button type="button" className="icon-btn" onClick={closeLightbox}>
                  <X size={15} />
                </button>
              </div>
            </div>
            <img
              src={lightboxPresence.value.src}
              alt={lightboxPresence.value.name}
              style={{ maxWidth: '82vw', maxHeight: '74vh', borderRadius: 'var(--radius-control)', objectFit: 'contain' }}
            />
          </div>
        </div>
      )}

      {/* Markdown Reader Modal */}
      {mdReaderPresence.present && mdReaderPresence.value && (
        <div
          className="backdrop-in"
          data-closing={mdReaderPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          onClick={closeMdReader}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 'var(--z-modal)',
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(10px)',
            display: 'grid',
            placeItems: 'center',
            padding: 28,
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong modal-spring"
            onClick={(e) => e.stopPropagation()}
            style={{ width: 'min(720px, 90vw)', maxHeight: '82vh', padding: 20, display: 'flex', flexDirection: 'column', gap: 12 }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
              <div style={{ minWidth: 0 }}>
                <div style={{ fontSize: 14.5, fontWeight: 600, display: 'flex', alignItems: 'center', gap: 6 }}>
                  <FileText size={14} color="var(--accent-blue)" />
                  <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {mdReaderPresence.value.title}
                  </span>
                </div>
                <div className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)', marginTop: 2 }}>
                  {mdReaderPresence.value.subtitle}
                </div>
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <button
                  type="button"
                  className="ghost-btn"
                  style={{ fontSize: 11.5, padding: '4px 9px' }}
                  onClick={async () => {
                    try {
                      await copyText(mdReaderPresence.value!.content);
                      onNotify('已复制');
                    } catch {
                      onNotify('复制失败');
                    }
                  }}
                >
                  <Copy size={15} />
                  复制
                </button>
                {mdReaderPresence.value.filePath && (
                  <button
                    type="button"
                    className="ghost-btn"
                    style={{ fontSize: 11.5, padding: '4px 9px' }}
                    onClick={() => void openExternalPath(mdReaderPresence.value!.filePath!)}
                  >
                    <ExternalLink size={12} />
                    打开
                  </button>
                )}
                <button type="button" className="icon-btn" onClick={closeMdReader}>
                  <X size={15} />
                </button>
              </div>
            </div>
            <div className="hairline" />
            <div
              className="bubble-selectable"
              style={{ flex: 1, overflowY: 'auto', whiteSpace: 'pre-wrap', fontSize: 13.5, lineHeight: 1.7 }}
            >
              {mdReaderPresence.value.content}
            </div>
          </div>
        </div>
      )}

  </>);
}
