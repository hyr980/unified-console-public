import { useCallback, useEffect, useRef, useState } from 'react';
import { Search, X } from 'lucide-react';
import { usePresence } from '../hooks/usePresence';
import { fetchGitHubRepos, searchGitHubRepos } from '../api/client';
import type { GitHubRepo, GitHubSearchRepo, GitHubStatus } from '../api/types';

/**
 * GitHub 仓库搜索 + 本人远端仓库列表（#4720「GitHub 风格仓库搜索」）。
 *
 * 远端层只在**已登录且联网**时可用（#4690）：未登录或断网就整块隐藏，
 * 不删仓库、不退出账号 —— 本地画布照常。
 */
export function GitHubSearchPanel({
  open,
  status,
  onClose,
  onOpen,
  onNotify,
}: {
  open: boolean;
  status: GitHubStatus | null;
  onClose: () => void;
  onOpen: (owner: string, name: string) => void;
  onNotify: (msg: string) => void;
}) {
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<GitHubSearchRepo[]>([]);
  const [mine, setMine] = useState<GitHubRepo[]>([]);
  const [searching, setSearching] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const searchSeqRef = useRef(0);
  const mineSeqRef = useRef(0);

  const remoteAvailable = status?.loggedIn === true && status?.online === true;

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  const loadMine = useCallback(async () => {
    const seq = ++mineSeqRef.current;
    if (!remoteAvailable) {
      setMine([]);
      return;
    }
    const r = await fetchGitHubRepos(50);
    if (seq !== mineSeqRef.current) return;
    if (!r.ok || !r.repos) {
      setErr(r.error ?? '读远端仓库失败');
      return;
    }
    setErr(null);
    setMine(r.repos);
  }, [remoteAvailable]);

  useEffect(() => {
    if (open) void loadMine();
    else mineSeqRef.current += 1;
    return () => {
      mineSeqRef.current += 1;
    };
  }, [open, loadMine]);

  const runSearch = useCallback(async () => {
    const q = query.trim();
    if (!q) return;
    const seq = ++searchSeqRef.current;
    setSearching(true);
    setErr(null);
    try {
      const r = await searchGitHubRepos(q, 20);
      if (seq !== searchSeqRef.current) return;
      if (!r.ok || !r.results) {
        setErr(r.error ?? '搜索失败');
        setResults([]);
        return;
      }
      setResults(r.results);
    } finally {
      if (seq === searchSeqRef.current) setSearching(false);
    }
  }, [query]);

  const { present, closing } = usePresence(open, 145);
  if (!present) return null;

  return (
    <div
      className="glass-island-strong uc-menu-pop"
      data-closing={closing || undefined}
      style={{
        position: 'absolute',
        top: 56,
        right: 16,
        width: 420,
        maxHeight: 'calc(100% - 80px)',
        zIndex: 'var(--z-menu)',
        borderRadius: 'var(--radius-card)',
        display: 'flex',
        flexDirection: 'column',
        overflow: 'hidden',
      }}
      onPointerDown={(e) => e.stopPropagation()}
    >
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          padding: '10px 12px',
          borderBottom: '1px solid var(--hairline)',
        }}
      >
        <Search size={14} />
        <div style={{ position: 'relative', flex: 1, minWidth: 0, display: 'flex', alignItems: 'center' }}>
          <input
            autoFocus
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="搜 GitHub 仓库（例：cli/cli、rust tauri）"
            onKeyDown={(e) => {
              if (e.key === 'Enter') void runSearch();
            }}
            style={{
              width: '100%',
              padding: query ? '6px 28px 6px 10px' : '6px 10px',
              borderRadius: 'var(--radius-sm)',
              background: 'var(--surface-input)',
              border: '1px solid var(--border-glass)',
              fontSize: 12.5,
            }}
          />
          {query && (
            <button
              type="button"
              className="icon-btn"
              aria-label="清空搜索"
              onClick={() => {
                setQuery('');
                setResults([]);
                setErr(null);
              }}
              style={{ position: 'absolute', right: 3, width: 22, height: 22, padding: 0 }}
            >
              <X size={12} />
            </button>
          )}
        </div>
        <button type="button" className="primary-btn" disabled={searching} onClick={() => void runSearch()}>
          {searching ? '搜索中…' : '搜索'}
        </button>
        <button type="button" className="icon-btn" onClick={onClose} aria-label="关闭">
          <X size={14} />
        </button>
      </div>

      {!remoteAvailable && (
        <div
          className="fade-in"
          style={{ padding: '10px 12px', fontSize: 12, color: 'var(--accent-amber)' }}
          title="本地仓库不受影响，联网并登录 GitHub 后即可浏览远端仓库"
        >
          {status && !status.ghInstalled
            ? '未安装 gh CLI'
            : !status?.loggedIn
              ? '未登录 GitHub（可在左下角登录）'
              : '当前离线，暂无法读取远端'}
        </div>
      )}

      {err && <div className="fade-in" style={{ padding: '8px 12px', fontSize: 12, color: 'var(--accent-red)' }}>{err}</div>}

      <div className="git-modal-body" style={{ padding: 12, gap: 12 }}>
        {results.length > 0 && (
          <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
            <div className="git-section-label" style={{ marginBottom: 0 }}>搜索结果 · {results.length}</div>
            {results.map((r) => (
              <button
                key={r.fullName}
                type="button"
                className="git-remote-card"
                onClick={() => {
                  const [owner, name] = r.fullName.split('/');
                  if (owner && name) onOpen(owner, name);
                  else onNotify(`认不出仓库名：${r.fullName}`);
                }}
              >
                <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                  <span style={{ fontSize: 12.5, fontWeight: 600, color: 'var(--text-primary)' }}>{r.fullName}</span>
                  {r.isPrivate && <span className="git-meta-pill">私有</span>}
                  {r.isFork && <span className="git-meta-pill">Fork</span>}
                </div>
                <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                  <span>★ {r.stargazersCount}</span>
                  <span>{r.language ?? '—'}</span>
                  {r.updatedAt && <span>{r.updatedAt.slice(0, 10)}</span>}
                </div>
                {r.description && (
                  <div style={{ fontSize: 11.5, color: 'var(--text-secondary)', lineHeight: 1.5 }}>{r.description}</div>
                )}
              </button>
            ))}
          </div>
        )}

        {remoteAvailable && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
            <div className="git-section-label" style={{ marginBottom: 0 }}>我的远端仓库 · {mine.length}</div>
            {mine.length === 0 && <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>（没有读到仓库）</div>}
            {mine.map((r) => (
              <button
                key={r.nameWithOwner}
                type="button"
                className="git-remote-card"
                onClick={() => onOpen(r.owner.login, r.name)}
              >
                <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                  <span style={{ fontSize: 12.5, fontWeight: 600, color: 'var(--text-primary)' }}>{r.nameWithOwner}</span>
                  {r.isPrivate && <span className="git-meta-pill">私有</span>}
                  {r.isFork && <span className="git-meta-pill">Fork</span>}
                </div>
                <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                  <span>★ {r.stargazerCount}</span>
                  <span>{r.primaryLanguage?.name ?? '—'}</span>
                  <span>权限 {r.viewerPermission ?? '—'}</span>
                </div>
              </button>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
