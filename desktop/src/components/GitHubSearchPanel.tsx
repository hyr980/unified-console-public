import { useCallback, useEffect, useRef, useState } from 'react';
import { Search, X } from 'lucide-react';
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
    if (!remoteAvailable) {
      setMine([]);
      return;
    }
    const r = await fetchGitHubRepos(50);
    if (!r.ok || !r.repos) {
      setErr(r.error ?? '读远端仓库失败');
      return;
    }
    setErr(null);
    setMine(r.repos);
  }, [remoteAvailable]);

  useEffect(() => {
    if (open) void loadMine();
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

  if (!open) return null;

  return (
    <div
      className="glass-island-strong uc-menu-pop"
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
        <div style={{ padding: '10px 12px', fontSize: 12, color: 'var(--accent-amber)', lineHeight: 1.6 }}>
          {status && !status.ghInstalled
            ? '这台机器没找到 gh，远端功能不可用。本地仓库照常。'
            : !status?.loggedIn
              ? '还没登录 GitHub，远端层隐藏。本地仓库照常。'
              : '现在连不上 GitHub，远端层隐藏（不删仓库、不退出账号）。本地仓库照常。'}
        </div>
      )}

      {err && <div style={{ padding: '8px 12px', fontSize: 12, color: 'var(--accent-red)' }}>{err}</div>}

      <div style={{ flex: 1, overflowY: 'auto', padding: 12, display: 'flex', flexDirection: 'column', gap: 10 }}>
        {results.length > 0 && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>搜索结果 · {results.length}</div>
            {results.map((r) => (
              <button
                key={r.fullName}
                type="button"
                className="ghost-btn"
                style={{ textAlign: 'left', display: 'flex', flexDirection: 'column', gap: 3, padding: 8 }}
                onClick={() => {
                  const [owner, name] = r.fullName.split('/');
                  if (owner && name) onOpen(owner, name);
                  else onNotify(`认不出仓库名：${r.fullName}`);
                }}
              >
                <div style={{ fontSize: 12.5, color: 'var(--text-primary)' }}>
                  {r.fullName}
                  {r.isPrivate ? ' · 私有' : ''}
                  {r.isFork ? ' · Fork' : ''}
                </div>
                <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                  ★ {r.stargazersCount} · {r.language ?? '—'} · {r.updatedAt?.slice(0, 10) ?? ''}
                </div>
                {r.description && (
                  <div style={{ fontSize: 11, color: 'var(--text-muted)', lineHeight: 1.5 }}>{r.description}</div>
                )}
              </button>
            ))}
          </div>
        )}

        {remoteAvailable && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>我的远端仓库 · {mine.length}</div>
            {mine.length === 0 && <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>（没有读到仓库）</div>}
            {mine.map((r) => (
              <button
                key={r.nameWithOwner}
                type="button"
                className="ghost-btn"
                style={{ textAlign: 'left', display: 'flex', flexDirection: 'column', gap: 3, padding: 8 }}
                onClick={() => onOpen(r.owner.login, r.name)}
              >
                <div style={{ fontSize: 12.5, color: 'var(--text-primary)' }}>
                  {r.nameWithOwner}
                  {r.isPrivate ? ' · 私有' : ''}
                  {r.isFork ? ' · Fork' : ''}
                </div>
                <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                  ★ {r.stargazerCount} · {r.primaryLanguage?.name ?? '—'} · 权限 {r.viewerPermission ?? '—'}
                </div>
              </button>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
