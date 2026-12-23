import { useState } from 'react';
import { ArrowUpCircle, Download, ExternalLink, RefreshCw, X } from 'lucide-react';
import { usePresence } from '../hooks/usePresence';
import { openExternalUrl } from '../api/client';
import {
  downloadAndInstallUpdate,
  formatBytes,
  isTauriRuntime,
  type AppUpdateInfo,
} from '../utils/updater';

interface UpdateModalProps {
  open: boolean;
  updateInfo: AppUpdateInfo | null;
  checking: boolean;
  onClose: () => void;
  onRecheck: () => Promise<void>;
  onIgnoreVersion: (version: string) => void;
}

export function UpdateModal({
  open,
  updateInfo,
  checking,
  onClose,
  onRecheck,
  onIgnoreVersion,
}: UpdateModalProps) {
  const presence = usePresence(open ? (updateInfo ?? 'empty') : null, 180);
  const [installing, setInstalling] = useState(false);
  const [statusText, setStatusText] = useState('');
  const [errorText, setErrorText] = useState('');

  if (!presence.present) return null;
  const info = updateInfo;
  const canDirectInstall = Boolean(info?.asset && isTauriRuntime());

  async function handleDirectInstall() {
    if (!info?.asset || installing) return;
    setInstalling(true);
    setErrorText('');
    setStatusText(`正在下载 ${info.asset.name}${info.asset.size ? `（${formatBytes(info.asset.size)}）` : ''}…`);
    try {
      await downloadAndInstallUpdate(info.asset);
      setStatusText('下载完成，正在关闭后台服务并拉起安装程序…');
    } catch (err) {
      setErrorText(err instanceof Error ? err.message : String(err));
      setStatusText('');
      setInstalling(false);
    }
  }

  return (
    <div
      className="update-modal-backdrop"
      data-closing={presence.closing || undefined}
      onClick={(e) => {
        if (e.target === e.currentTarget && !installing) onClose();
      }}
    >
      <div
        className="glass-island-strong update-modal-card"
        data-closing={presence.closing || undefined}
        role="dialog"
        aria-modal="true"
        aria-label="发现新版本"
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 9 }}>
            <span
              style={{
                width: 30,
                height: 30,
                borderRadius: '50%',
                display: 'grid',
                placeItems: 'center',
                background: 'rgba(250, 204, 21, 0.18)',
                color: '#eab308',
                flexShrink: 0,
              }}
            >
              <ArrowUpCircle size={18} />
            </span>
            <div>
              <div style={{ fontSize: 15, fontWeight: 600, color: 'var(--text-primary)' }}>
                {info?.hasUpdate ? `发现新版本 v${info.latestVersion}` : '版本更新'}
              </div>
              <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                当前 v{info?.currentVersion || '0.1.7'}
                {info?.hasUpdate ? ` → 最新 v${info.latestVersion}` : '（已是最新）'}
              </div>
            </div>
          </div>

          <button
            type="button"
            className="icon-btn"
            aria-label="关闭更新弹窗"
            disabled={installing}
            onClick={onClose}
          >
            <X size={15} />
          </button>
        </div>

        <div className="update-notes-box">
          {info?.notes ? info.notes : '本次更新未附带详细说明，点击下方可前往 GitHub Release 查看完整记录。'}
        </div>

        {statusText && (
          <div style={{ fontSize: 12, color: 'var(--accent-blue)' }}>{statusText}</div>
        )}
        {errorText && (
          <div style={{ fontSize: 12, color: 'var(--accent-red, #f87171)' }}>
            {errorText}（可改点右侧「去 GitHub 下载」）
          </div>
        )}

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
            <button
              type="button"
              className="ghost-btn"
              disabled={checking || installing}
              style={{ padding: '6px 10px', fontSize: 12, display: 'inline-flex', alignItems: 'center', gap: 5 }}
              onClick={() => void onRecheck()}
            >
              <RefreshCw size={12.5} />
              <span>{checking ? '检查中…' : '重新检查'}</span>
            </button>
            {info?.hasUpdate && (
              <button
                type="button"
                className="ghost-btn"
                disabled={installing}
                style={{ padding: '6px 10px', fontSize: 12 }}
                onClick={() => {
                  onIgnoreVersion(info.latestVersion);
                  onClose();
                }}
              >
                忽略此版本
              </button>
            )}
          </div>

          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <button
              type="button"
              className="ghost-btn"
              disabled={installing}
              style={{ padding: '7px 12px', fontSize: 12.5, display: 'inline-flex', alignItems: 'center', gap: 5 }}
              onClick={() => {
                if (info?.releaseUrl) void openExternalUrl(info.releaseUrl);
              }}
            >
              <ExternalLink size={13} />
              <span>去 GitHub 下载</span>
            </button>

            {info?.hasUpdate && canDirectInstall && (
              <button
                type="button"
                className="update-primary-btn"
                disabled={installing}
                onClick={() => void handleDirectInstall()}
              >
                <Download size={13.5} />
                <span>{installing ? '正在下载…' : '直接下载并安装'}</span>
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
