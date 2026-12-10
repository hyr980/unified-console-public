import { useCallback, useEffect, useRef, useState } from 'react';
import { ExternalLink, X } from 'lucide-react';
import { useExitClose } from '../hooks/usePresence';
import {
  cancelGitHubLogin,
  fetchGitHubLoginStatus,
  openExternalUrl,
  startGitHubLogin,
} from '../api/client';
import type { GitHubLoginSession, GitHubStatus } from '../api/types';

/**
 * GitHub 登录引导（#4698：首次使用 Git 板块须先登录）。
 *
 * 走的是 `gh auth login --web` 的设备码流程：后端起 gh 进程，把一次性码和授权 URL
 * 读出来；用户去浏览器输码，这边轮询结果。
 *
 * ⚠️ 三条口径：
 *   · **不登录也能用本地 Git**（#4690）：「暂不登录」只是关掉引导，远端层隐藏，本地照常。
 *   · **断网不退出账号**（#4690）：登录状态读本机 gh 配置，断网照样读得到。
 *   · 已知副作用：gh 会把一次性码**复制到用户剪贴板**（`--clipboard=false` 实测会让登录直接失败）。
 */
export function GitHubLoginModal({
  open,
  status,
  onClose,
  onLoggedIn,
}: {
  open: boolean;
  status: GitHubStatus | null;
  onClose: () => void;
  onLoggedIn: (login: string) => void;
}) {
  const [session, setSession] = useState<GitHubLoginSession | null>(null);
  const [starting, setStarting] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const timerRef = useRef<number | null>(null);

  const stopPoll = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearInterval(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  const start = useCallback(async () => {
    setStarting(true);
    setErr(null);
    try {
      const r = await startGitHubLogin();
      if (!r.ok || !r.session) {
        setErr(r.error ?? '发起登录失败');
        return;
      }
      setSession(r.session);
    } finally {
      setStarting(false);
    }
  }, []);

  // 轮询登录结果：pending 时每 2 秒问一次
  useEffect(() => {
    if (!open || !session || session.state !== 'pending') {
      stopPoll();
      return;
    }
    timerRef.current = window.setInterval(() => {
      void (async () => {
        const r = await fetchGitHubLoginStatus();
        if (!r.ok || !r.session) return;
        setSession(r.session);
        if (r.session.state === 'done') {
          stopPoll();
          onLoggedIn(r.session.login ?? '');
        }
      })();
    }, 2000);
    return stopPoll;
  }, [open, session, stopPoll, onLoggedIn]);

  useEffect(() => {
    if (!open) {
      stopPoll();
      setSession(null);
      setErr(null);
    }
  }, [open, stopPoll]);

  /**
   * 关闭引导：**还在等授权就顺手取消**。
   *
   * ⚠️ 2026-12-10 R2 复审：原来关闭只是把弹窗藏起来，gh 进程继续挂着等授权，
   * 会话一直是 pending —— 后端状态被长期占着，用户也看不到「到底还登不登」。
   */
  const close = useCallback(() => {
    if (session?.state === 'pending') {
      void cancelGitHubLogin();
    }
    onClose();
  }, [session, onClose]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        close();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, close]);

  if (!open) return null;

  const ghMissing = status !== null && !status.ghInstalled;
  const offline = status !== null && status.ghInstalled && !status.online;
  const { closing, requestClose } = useExitClose(close, 170);

  return (
    <div
      className="backdrop-in"
      data-closing={closing || undefined}
      style={{
        position: 'fixed',
        inset: 0,
        zIndex: 'var(--z-modal)',
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        background: 'var(--backdrop-scrim)',
        backdropFilter: 'blur(4px)',
      }}
      onPointerDown={(e) => e.stopPropagation()}
      onClick={(e) => {
        if (e.target === e.currentTarget) requestClose();
      }}
    >
      <div
        className="glass-island-strong modal-pop"
        data-closing={closing || undefined}
        role="dialog"
        aria-modal="true"
        aria-label="登录 GitHub"
        style={{ width: 420, padding: 18, borderRadius: 'var(--radius-card)', display: 'flex', flexDirection: 'column', gap: 12 }}
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <div style={{ fontSize: 14, fontWeight: 600, color: 'var(--text-primary)' }}>登录 GitHub</div>
          <button type="button" className="icon-btn" onClick={requestClose} aria-label="关闭">
            <X size={14} />
          </button>
        </div>

        <div style={{ fontSize: 12, color: 'var(--text-muted)', lineHeight: 1.6 }}>
          远端仓库、PR、Issue、Fork 这些要登录 GitHub 才开放；本地仓库不用登录也能用。
        </div>

        {ghMissing && (
          <div style={{ fontSize: 12, color: 'var(--accent-amber)', lineHeight: 1.6 }}>
            这台机器上没找到 gh（内置二进制没装，PATH 里也没有）。{status?.reason ?? ''}
          </div>
        )}

        {offline && (
          <div style={{ fontSize: 12, color: 'var(--accent-amber)', lineHeight: 1.6 }}>
            现在连不上 GitHub。先登录也行（登录状态存在本机），但授权页要联网才打得开。
          </div>
        )}

        {err && <div style={{ fontSize: 12, color: 'var(--accent-red)' }}>{err}</div>}

        {session?.state === 'pending' && (
          <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 7, fontSize: 12, color: 'var(--text-muted)' }}>
              <span
                style={{
                  width: 7,
                  height: 7,
                  borderRadius: '50%',
                  background: 'var(--accent-blue)',
                  animation: 'ucLivePulse 1.8s ease-in-out infinite',
                }}
              />
              <span>等待浏览器完成授权，输入以下一次性码：</span>
            </div>
            <div className="mono git-device-code">
              {session.code || '…'}
            </div>
            <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
              授权页：<span className="mono">{session.url || 'https://github.com/login/device'}</span>
              （gh 顺手把码复制到剪贴板了）
            </div>
            <div style={{ display: 'flex', gap: 8 }}>
              <button
                type="button"
                className="primary-btn"
                style={{ flex: 1, display: 'flex', alignItems: 'center', justifyContent: 'center', gap: 6 }}
                onClick={() => void openExternalUrl(session.url || 'https://github.com/login/device')}
              >
                <ExternalLink size={13} />
                打开授权页
              </button>
              <button
                type="button"
                className="ghost-btn"
                onClick={() => {
                  void (async () => {
                    const r = await cancelGitHubLogin();
                    if (r.session) setSession(r.session);
                  })();
                }}
              >
                取消登录
              </button>
            </div>
          </div>
        )}

        {session?.state === 'failed' && (
          <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div style={{ fontSize: 12, color: 'var(--accent-red)' }}>登录没完成：{session.message ?? '未知原因'}</div>
            <button type="button" className="ghost-btn" onClick={() => void start()}>
              重试
            </button>
          </div>
        )}

        {session?.state === 'cancelled' && (
          <div className="enter-swap" style={{ fontSize: 12, color: 'var(--text-muted)' }}>已取消。随时可以再点「登录 GitHub」。</div>
        )}

        {(!session || session.state === 'cancelled' || session.state === 'none') && (
          <div className="enter-swap" style={{ display: 'flex', gap: 8 }}>
            <button
              type="button"
              className="primary-btn"
              style={{ flex: 1 }}
              disabled={starting || ghMissing}
              onClick={() => void start()}
            >
              {starting ? '正在发起…' : '登录 GitHub'}
            </button>
            <button type="button" className="ghost-btn" onClick={close}>
              暂不登录
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
