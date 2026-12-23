import { useEffect, useState } from 'react';
import { Check, Copy, Eraser, FolderOpen, ShieldAlert, ShieldCheck, X } from 'lucide-react';
import { openExternalPath } from '../../api/client';
import type { FirewallStatus, GardenBindingInfo } from '../../api/garden';
import type { OfficeMember } from '../../api/types';
import { usePresence } from '../../hooks/usePresence';
import { copyText } from '../../utils/clipboard';

interface WorkspaceModalProps {
  open: boolean;
  workspacePath: string;
  members: OfficeMember[];
  gardenBindings: GardenBindingInfo[];
  onClose: () => void;
  onNotify: (msg: string) => void;
}

export function GardenWorkspaceModal({
  open,
  workspacePath,
  members,
  gardenBindings,
  onClose,
  onNotify,
}: WorkspaceModalProps) {
  const [copied, setCopied] = useState(false);
  const presence = usePresence(open, 175);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  if (!presence.present) return null;

  const boundSet = new Set(gardenBindings.map((b) => b.agentId));

  return (
    <div
      className="modal-scrim backdrop-in vg-modal-backdrop"
      data-closing={presence.closing || undefined}
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        className="glass-island-strong modal-pop vg-modal-card"
        data-closing={presence.closing || undefined}
        role="dialog"
        aria-modal="true"
        aria-label="花园专用工作区"
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span style={{ fontSize: 14, fontWeight: 600 }}>花园工作区</span>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="关闭">
            <X size={15} />
          </button>
        </div>

        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            gap: 8,
            padding: '8px 10px',
            borderRadius: 'var(--radius-control)',
            background: 'var(--surface-input)',
            border: '1px solid var(--border-glass)',
          }}
        >
          <span
            className="mono"
            style={{
              flex: 1,
              minWidth: 0,
              fontSize: 12,
              overflow: 'hidden',
              textOverflow: 'ellipsis',
              whiteSpace: 'nowrap',
            }}
            title={workspacePath}
          >
            {workspacePath || '未获取工作区路径'}
          </span>
          <button
            type="button"
            className="ghost-btn"
            style={{ padding: '4px 10px', fontSize: 12, flexShrink: 0 }}
            onClick={async () => {
              if (!workspacePath) return;
              try {
                await copyText(workspacePath);
                setCopied(true);
                onNotify('已复制花园工作区路径');
                window.setTimeout(() => setCopied(false), 1800);
              } catch {
                onNotify('复制失败');
              }
            }}
          >
            {copied ? <Check size={13} /> : <Copy size={13} />}
            <span>{copied ? '已复制' : '复制'}</span>
          </button>
          {workspacePath && (
            <button
              type="button"
              className="icon-btn"
              title="打开目录"
              onClick={() => void openExternalPath(workspacePath)}
            >
              <FolderOpen size={14} />
            </button>
          )}
        </div>

        <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(150px, 1fr))', gap: 8 }}>
          {members.map((m) => {
            const bound = boundSet.has(m.id);
            return (
              <div
                key={m.id}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  padding: '8px 10px',
                  borderRadius: 'var(--radius-control)',
                  background: 'var(--surface-subtle)',
                  border: '1px solid var(--border-glass)',
                }}
              >
                <span className="sidebar-member-name">
                  <span className="sidebar-member-avatar">
                    {m.avatarUrl ? <img src={m.avatarUrl} alt="" /> : m.short}
                  </span>
                  <span>{m.name}</span>
                </span>
                <span
                  className={bound ? 'status-dot online' : 'status-dot'}
                  title={bound ? '花园会话已就绪' : '未绑定花园会话'}
                />
              </div>
            );
          })}
          {members.length === 0 && (
            <div style={{ fontSize: 12, color: 'var(--text-muted)', gridColumn: '1 / -1', padding: '8px 2px' }}>
              暂无已登记成员
            </div>
          )}
        </div>

        <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
          <button type="button" className="primary-btn" onClick={onClose}>
            进入沙盘
          </button>
        </div>
      </div>
    </div>
  );
}

interface BoardModalProps {
  open: boolean;
  summary: string;
  svg: string;
  image?: { data: string; mimeType: string } | null;
  onSaveBoard: (svg: string, summary?: string) => Promise<void>;
  onClose: () => void;
}

export function GardenBoardModal({ open, summary, svg, image, onSaveBoard, onClose }: BoardModalProps) {
  const [note, setNote] = useState('');
  const [busy, setBusy] = useState(false);
  const presence = usePresence(open, 175);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  if (!presence.present) return null;

  const trimmedSvg = svg.trim();
  const safeSvgDataUrl = trimmedSvg.startsWith('<svg')
    ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(trimmedSvg)}`
    : null;
  const safeImageDataUrl =
    !safeSvgDataUrl && image?.data && image?.mimeType?.startsWith('image/')
      ? `data:${image.mimeType};base64,${image.data}`
      : null;
  const previewUrl = safeSvgDataUrl ?? safeImageDataUrl;

  async function handleStampText() {
    const t = note.trim();
    if (!t || busy) return;
    setBusy(true);
    try {
      const esc = t
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;');
      const nextSvg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"><rect width="640" height="360" rx="18" fill="#11161d"/><text x="320" y="190" fill="#e5e7eb" font-size="28" font-family="sans-serif" text-anchor="middle">${esc}</text></svg>`;
      await onSaveBoard(nextSvg, t);
      setNote('');
    } finally {
      setBusy(false);
    }
  }

  async function handleClear() {
    if (busy) return;
    setBusy(true);
    try {
      await onSaveBoard('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360"></svg>', '已清空画板');
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      className="modal-scrim backdrop-in vg-modal-backdrop"
      data-closing={presence.closing || undefined}
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        className="glass-island-strong modal-pop vg-modal-card"
        data-closing={presence.closing || undefined}
        style={{ width: 'min(680px, 92vw)' }}
        role="dialog"
        aria-modal="true"
        aria-label="共享画板"
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span style={{ fontSize: 14, fontWeight: 600 }}>共享画板</span>
          <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
            <button type="button" className="ghost-btn" style={{ padding: '4px 10px', fontSize: 12 }} disabled={busy} onClick={handleClear}>
              <Eraser size={13} />
              <span>清空</span>
            </button>
            <button type="button" className="icon-btn" onClick={onClose} aria-label="关闭">
              <X size={15} />
            </button>
          </div>
        </div>

        <div
          style={{
            minHeight: 280,
            maxHeight: 420,
            borderRadius: 'var(--radius-control)',
            background: 'var(--surface-input)',
            border: '1px solid var(--border-glass)',
            display: 'grid',
            placeItems: 'center',
            overflow: 'hidden',
            padding: 12,
          }}
        >
          {previewUrl ? (
            <img
              src={previewUrl}
              alt={summary || '共享画板'}
              style={{ maxWidth: '100%', maxHeight: 380, objectFit: 'contain' }}
            />
          ) : (
            <span style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>
              {summary || '画板为空'}
            </span>
          )}
        </div>

        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <input
            className="vg-composer-input"
            value={note}
            onChange={(e) => setNote(e.target.value)}
            placeholder="写一句贴上画板…"
            onKeyDown={(e) => {
              if (e.key === 'Enter') void handleStampText();
            }}
          />
          <button type="button" className="primary-btn" disabled={busy || !note.trim()} onClick={() => void handleStampText()}>
            写入
          </button>
        </div>
      </div>
    </div>
  );
}

interface FirewallModalProps {
  open: boolean;
  firewall?: FirewallStatus;
  onClose: () => void;
  onNotify: (msg: string) => void;
}

export function GardenFirewallModal({ open, firewall, onClose, onNotify }: FirewallModalProps) {
  const [copied, setCopied] = useState(false);
  const presence = usePresence(open, 175);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  if (!presence.present) return null;

  const program = firewall?.program || 'console-garden.exe';
  const cmd = `netsh advfirewall firewall add rule name="UC VR Garden" dir=in action=allow program="${program}" profile=private enable=yes`;

  return (
    <div
      className="modal-scrim backdrop-in vg-modal-backdrop"
      data-closing={presence.closing || undefined}
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div
        className="glass-island-strong modal-pop vg-modal-card"
        data-closing={presence.closing || undefined}
        role="dialog"
        aria-modal="true"
        aria-label="Windows 防火墙"
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontSize: 14, fontWeight: 600 }}>
            {firewall?.allowed ? (
              <ShieldCheck size={16} color="var(--accent-green)" />
            ) : (
              <ShieldAlert size={16} color="var(--accent-amber)" />
            )}
            <span>{firewall?.allowed ? '防火墙已放行' : '防火墙放行命令'}</span>
          </span>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="关闭">
            <X size={15} />
          </button>
        </div>

        <pre
          className="mono bubble-selectable"
          style={{
            margin: 0,
            padding: 12,
            borderRadius: 'var(--radius-control)',
            background: 'var(--surface-input)',
            border: '1px solid var(--border-glass)',
            fontSize: 11.5,
            lineHeight: 1.55,
            whiteSpace: 'pre-wrap',
            wordBreak: 'break-all',
          }}
        >
          {cmd}
        </pre>

        <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
          <button
            type="button"
            className="primary-btn"
            onClick={async () => {
              try {
                await copyText(cmd);
                setCopied(true);
                onNotify('已复制放行命令');
                window.setTimeout(() => setCopied(false), 1800);
              } catch {
                onNotify('复制失败');
              }
            }}
          >
            {copied ? <Check size={13} /> : <Copy size={13} />}
            <span>{copied ? '已复制' : '复制命令'}</span>
          </button>
        </div>
      </div>
    </div>
  );
}
