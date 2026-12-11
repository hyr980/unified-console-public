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
interface GitHubLoginModalProps {
  open: boolean;
  status: GitHubStatus | null;
  onClose: () => void;
  onLoggedIn: (login: string) => void;
}

export function GitHubLoginModal({ open, ...props }: GitHubLoginModalProps) {
  // Each opening mounts fresh animation and login state, without changing Hook order.
  return open ? <GitHubLoginDialog {...props} /> : null;
}

function GitHubLoginDialog({
  status,
  onClose,
  onLoggedIn,
}: Omit<GitHubLoginModalProps, 'open'>) {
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
  //
  // ⚠️ 2026-12-11 复审（L1）：依赖不能是整个 `session` 对象 —— 每次轮询 `setSession`
  //    都会产生新引用，effect 跟着每 2 秒拆一次、重建一次定时器（白白抖动）。
  //    只盯 `state`；回调放 ref，避免把它也拖进依赖。
  const sessionState = session?.state ?? 'none';
  const onLoggedInRef = useRef(onLoggedIn);
  useEffect(() => {
    onLoggedInRef.current = onLoggedIn;
  }, [onLoggedIn]);

  useEffect(() => {
    if (sessionState !== 'pending') {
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
          onLoggedInRef.current(r.session.login ?? '');
        }
      })();
    }, 2000);
    return stopPoll;
  }, [sessionState, stopPoll]);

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

  const ghMissing = status !== null && !status.ghInstalled;
  const offline = status !== null && status.ghInstalled && !status.online;
  const { closing, requestClose } = useExitClose(close, 170);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        requestClose();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [requestClose]);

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

        {ghMissing && (
          <div style={{ fontSize: 12, color: 'var(--accent-amber)' }} title={status?.reason ?? ''}>
            未检测到 gh CLI
          </div>
        )}

        {offline && (
          <div style={{ fontSize: 12, color: 'var(--accent-amber)' }} title="登录状态保存在本机，但浏览器授权页需要联网打开">
            当前离线，打开授权页需要联网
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
              <span>在浏览器输入一次性授权码</span>
            </div>
            <div className="mono git-device-code" title="已自动复制到剪贴板">
              {session.code || '…'}
            </div>
            <div style={{ fontSize: 11, color: 'var(--text-muted)' }} title="一次性码已自动复制到剪贴板">
              <span className="mono">{session.url || 'https://github.com/login/device'}</span> · 已复制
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
                取消
              </button>
            </div>
          </div>
        )}

        {session?.state === 'failed' && (
          <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div style={{ fontSize: 12, color: 'var(--accent-red)' }}>登录未完成：{session.message ?? '未知原因'}</div>
            <button type="button" className="ghost-btn" onClick={() => void start()}>
              重试
            </button>
          </div>
        )}

        {session?.state === 'cancelled' && (
          <div className="enter-swap" style={{ fontSize: 12, color: 'var(--text-muted)' }}>已取消登录</div>
        )}

        {(!session || session.state === 'cancelled' || session.state === 'none') && (
          <div className="enter-swap" style={{ display: 'flex', gap: 8 }}>
            <button
              type="button"
              className="primary-btn"
              style={{ flex: 1 }}
              disabled={starting || ghMissing}
              title="通过 GitHub CLI 设备码登录，本地仓库不受影响"
              onClick={() => void start()}
            >
              {starting ? '正在发起…' : '登录 GitHub'}
            </button>
            <button type="button" className="ghost-btn" onClick={requestClose}>
              暂不登录
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
