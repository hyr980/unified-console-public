import { useEffect, useMemo, useRef, useState } from 'react';
import {
  AlertTriangle,
  Crosshair,
  FolderGit2,
  GitBranch,
  Globe,
  Lock,
  PanelLeftClose,
  RefreshCw,
  Search,
  Tag,
  X,
} from 'lucide-react';
import { usePresence } from '../hooks/usePresence';
import type { CrossRepoSearchHit, RepoNavItem } from './gitNavigationModel';

interface GitRepoNavProps {
  open: boolean;
  narrow: boolean;
  items: RepoNavItem[];
  activeRepo: string | null;
  lockedRepo: string | null;
  retryingRepos: Set<string>;
  searchQuery: string;
  searchHits: CrossRepoSearchHit[];
  onSearchChange: (q: string) => void;
  onClose: () => void;
  onLocateRepo: (path: string) => void;
  onLocateCommit: (repoPath: string, sha: string) => void;
  onOpenUncommitted: (path: string) => void;
  renderPush: (path: string, branch: string) => React.ReactNode;
  onRetryRepo: (path: string) => void;
}

function statusBadge(item: RepoNavItem): { text: string; tone: 'red' | 'amber' | 'muted' | 'green' } {
  if (item.statusKind === 'conflict') return { text: '冲突中', tone: 'red' };
  if (item.statusKind === 'error') {
    return { text: item.graphError ? '读取失败' : '状态失败', tone: 'red' };
  }
  if (item.statusKind === 'status-unknown') return { text: '状态未知', tone: 'muted' };
  if (item.statusKind === 'dirty') return { text: `${item.dirtyCount} 处改动`, tone: 'amber' };
  if (item.statusKind === 'no-upstream') return { text: '无上游', tone: 'muted' };
  return { text: '无改动', tone: 'green' };
}

function itemMetricSig(item: RepoNavItem): string {
  return `${item.statusKind}|${item.branch}|${item.dirtyCount}|${item.stagedCount}|${item.unstagedCount}|${item.untrackedCount}|${item.ahead}|${item.behind}`;
}

export function GitRepoNav({
  open,
  narrow,
  items,
  activeRepo,
  lockedRepo,
  retryingRepos,
  searchQuery,
  searchHits,
  onSearchChange,
  onClose,
  onLocateRepo,
  onLocateCommit,
  onOpenUncommitted,
  renderPush,
  onRetryRepo,
}: GitRepoNavProps) {
  const [focusedHitIdx, setFocusedHitIdx] = useState(0);
  const { present, closing } = usePresence(open, 200);
  const searching = searchQuery.trim().length > 0;
  const localItems = useMemo(() => items.filter((item) => !item.isRemote), [items]);
  const remoteItems = useMemo(() => items.filter((item) => item.isRemote), [items]);

  // 后台刷新增量提亮：按仓库路径稳定复用，只让变化的数字/状态短暂提亮，不整列重播、不抖动
  const prevMetricsRef = useRef<Map<string, string>>(new Map());
  const [pulsingPaths, setPulsingPaths] = useState<Set<string>>(() => new Set());

  useEffect(() => {
    const prev = prevMetricsRef.current;
    const changed: string[] = [];
    const nextMap = new Map<string, string>();
    for (const item of items) {
      const sig = itemMetricSig(item);
      nextMap.set(item.path, sig);
      const oldSig = prev.get(item.path);
      if (oldSig !== undefined && oldSig !== sig) {
        changed.push(item.path);
      }
    }
    prevMetricsRef.current = nextMap;
    if (changed.length === 0) return;
    setPulsingPaths((cur) => {
      const next = new Set(cur);
      for (const p of changed) next.add(p);
      return next;
    });
    const timer = window.setTimeout(() => {
      setPulsingPaths((cur) => {
        const next = new Set(cur);
        for (const p of changed) next.delete(p);
        return next;
      });
    }, 560);
    return () => window.clearTimeout(timer);
  }, [items]);

  if (!present) return null;

  const content = (
    <aside
      data-git-nav-rail
      data-closing={closing || undefined}
      aria-label="仓库导航"
      className={narrow ? 'glass-island-strong git-repo-nav git-repo-nav-drawer' : 'glass-island git-repo-nav'}
      onMouseDown={(e) => e.stopPropagation()}
    >
      <div className="git-repo-nav-head">
        <div style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
          <FolderGit2 size={14} strokeWidth={1.8} aria-hidden />
          <span style={{ fontSize: 12.5, fontWeight: 600 }}>仓库导航</span>
          <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
            {items.length}
          </span>
        </div>
        <button
          type="button"
          className="ghost-btn"
          style={{ padding: '3px 6px' }}
          title="收起仓库导航"
          aria-label="收起仓库导航"
          onClick={onClose}
        >
          {narrow ? <X size={13} aria-hidden /> : <PanelLeftClose size={13} aria-hidden />}
        </button>
      </div>

      {/* 跨库搜索（仅定位，不自动锁定写权限） */}
      <div className="git-repo-nav-search">
        <Search size={13} strokeWidth={1.8} style={{ color: 'var(--text-muted)', flexShrink: 0 }} aria-hidden />
        <input
          value={searchQuery}
          onChange={(e) => {
            onSearchChange(e.target.value);
            setFocusedHitIdx(0);
          }}
          onKeyDown={(e) => {
            if (e.key === 'Escape' && searchQuery) {
              e.stopPropagation();
              onSearchChange('');
              return;
            }
            if (e.key === 'ArrowDown' && searchHits.length > 0) {
              e.preventDefault();
              setFocusedHitIdx((i) => Math.min(searchHits.length - 1, i + 1));
            } else if (e.key === 'ArrowUp' && searchHits.length > 0) {
              e.preventDefault();
              setFocusedHitIdx((i) => Math.max(0, i - 1));
            } else if (e.key === 'Enter' && searchHits.length > 0) {
              const hit = searchHits[Math.min(focusedHitIdx, searchHits.length - 1)];
              if (hit) {
                if (hit.sha) onLocateCommit(hit.repoPath, hit.sha);
                else onLocateRepo(hit.repoPath);
                if (narrow) onClose();
              }
            }
          }}
          placeholder="搜库名 / 分支 / 标签 / 提交 / 作者 / SHA"
          aria-label="跨库搜索"
        />
        {searchQuery && (
          <button
            type="button"
            className="ghost-btn"
            style={{ padding: 2 }}
            aria-label="清空搜索"
            onClick={() => onSearchChange('')}
          >
            <X size={12} aria-hidden />
          </button>
        )}
      </div>

      <div className="git-repo-nav-list">
        {searching ? (
          searchHits.length === 0 ? (
            <div className="git-repo-nav-empty">没有匹配结果（支持库名、分支、标签、提交说明、作者、SHA）</div>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
              <div className="git-repo-nav-section-title">搜索结果（点选仅定位，共 {searchHits.length} 条）</div>
              {searchHits.map((hit, idx) => (
                <button
                  key={hit.id}
                  type="button"
                  className="git-repo-search-hit"
                  data-focused={idx === focusedHitIdx || undefined}
                  onClick={() => {
                    if (hit.sha) onLocateCommit(hit.repoPath, hit.sha);
                    else onLocateRepo(hit.repoPath);
                    if (narrow) onClose();
                  }}
                >
                  <div className="git-repo-search-hit-top">
                    {hit.kind === 'branch' && <GitBranch size={12} aria-hidden />}
                    {hit.kind === 'tag' && <Tag size={12} aria-hidden />}
                    {hit.kind === 'repo' && (hit.isRemote ? <Globe size={12} aria-hidden /> : <FolderGit2 size={12} aria-hidden />)}
                    {hit.kind === 'commit' && <Crosshair size={12} aria-hidden />}
                    <span className="git-repo-search-hit-title">{hit.title}</span>
                  </div>
                  <div className="git-repo-search-hit-sub mono">{hit.subtitle}</div>
                </button>
              ))}
            </div>
          )
        ) : (
          <>
            {localItems.length === 0 && remoteItems.length === 0 && (
              <div className="git-repo-nav-empty">暂无已登记仓库</div>
            )}
            {localItems.length > 0 && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                <div className="git-repo-nav-section-title">本地仓库 ({localItems.length})</div>
                {localItems.map((item) => {
                  const badge = statusBadge(item);
                  const isActive = activeRepo === item.path;
                  const isLocked = lockedRepo === item.path;
                  const isReadonlyByLock = Boolean(lockedRepo && lockedRepo !== item.path);
                  const isPulsing = pulsingPaths.has(item.path);
                  const retrying = retryingRepos.has(item.path);
                  const errText = item.graphError ?? item.statusError;
                  return (
                    <div
                      key={item.path}
                      className="git-repo-nav-card"
                      data-active={isActive || undefined}
                      data-locked={isLocked || undefined}
                      data-readonly={isReadonlyByLock || undefined}
                      data-error={item.statusKind === 'error' || undefined}
                    >
                      <button
                        type="button"
                        className="git-repo-nav-card-main"
                        disabled={!item.hasGraph}
                        aria-current={isActive ? 'true' : undefined}
                        title={item.hasGraph ? `定位到 ${item.name} 的当前分支末端` : (errText ?? '读取失败')}
                        onClick={() => {
                          if (!item.hasGraph) return;
                          onLocateRepo(item.path);
                          if (narrow) onClose();
                        }}
                      >
                        <div className="git-repo-nav-card-top">
                          <span className="git-repo-nav-name">{item.name}</span>
                          {isLocked ? (
                            <span className="git-nav-chip git-nav-chip-lock" data-tone="blue" title="已锁定写权限">
                              <Lock size={10} aria-hidden /> 已锁定
                            </span>
                          ) : isReadonlyByLock ? (
                            <span className="git-nav-chip" data-tone="muted" title="已锁定其他仓库，本仓库当前仅只读">
                              只读
                            </span>
                          ) : null}
                        </div>
                        <div className="git-repo-nav-meta">
                          <span className="mono git-repo-nav-branch" title={item.branch || '未识别分支'}>
                            <GitBranch size={11} aria-hidden /> {item.branch || '—'}
                          </span>
                          <span
                            className={`git-nav-chip${isPulsing ? ' git-stat-pulse' : ''}`}
                            data-tone={badge.tone}
                          >
                            {badge.text}
                          </span>
                          {item.upstream && (item.ahead > 0 || item.behind > 0) && (
                            <span
                              className={`mono git-nav-chip${isPulsing ? ' git-stat-pulse' : ''}`}
                              data-tone="muted"
                              title={`相对 ${item.upstream}`}
                            >
                              {item.ahead > 0 ? `↑${item.ahead}` : ''}
                              {item.behind > 0 ? `↓${item.behind}` : ''}
                            </span>
                          )}
                        </div>
                      </button>

                      {errText && (
                        <div className="git-repo-nav-err">
                          <span title={errText}>
                            <AlertTriangle size={11} aria-hidden /> {errText}
                          </span>
                          <button
                            type="button"
                            className="ghost-btn"
                            style={{ padding: '1px 6px', fontSize: 10.5, flexShrink: 0 }}
                            disabled={retrying}
                            onClick={() => onRetryRepo(item.path)}
                          >
                            <RefreshCw size={10} className={retrying ? 'uc-spin' : undefined} aria-hidden />
                            {retrying ? '重试中' : '重试'}
                          </button>
                        </div>
                      )}

                      {!errText && item.branch && !item.hasConflict && (item.ahead > 0 ||
                        (!item.upstream && Number.isFinite(item.latestCommitAt))) && (
                        <div className="git-repo-nav-foot" style={{flexWrap:"wrap"}}>
                          <span className="git-nav-chip" data-tone="blue">
                            {item.upstream ? `${item.ahead} 笔待推送` : '未设置上游'}
                          </span>
                          {renderPush(item.path, item.branch)}
                        </div>
                      )}
                      {!errText && item.dirtyCount > 0 && (
                        <div className="git-repo-nav-foot">
                          <span
                            className={`mono${isPulsing ? ' git-stat-pulse-text' : ''}`}
                            style={{ fontSize: 10.5, color: 'var(--text-muted)' }}
                          >
                            {item.stagedCount > 0 ? `暂存 ${item.stagedCount}` : ''}
                            {item.stagedCount > 0 && (item.unstagedCount > 0 || item.untrackedCount > 0) ? ' · ' : ''}
                            {item.unstagedCount + item.untrackedCount > 0
                              ? `未暂存 ${item.unstagedCount + item.untrackedCount}`
                              : ''}
                          </span>
                          <button
                            type="button"
                            className="ghost-btn"
                            style={{ padding: '1px 7px', fontSize: 10.5 }}
                            title={isReadonlyByLock ? '已锁定其他仓库，点击仅只读查看改动' : '查看并提交未提交改动'}
                            onClick={() => {
                              onOpenUncommitted(item.path);
                              if (narrow) onClose();
                            }}
                          >
                            {isReadonlyByLock ? '只读查看' : '查看改动'}
                          </button>
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}

            {remoteItems.length > 0 && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: 10 }}>
                <div className="git-repo-nav-section-title">GitHub 远端 ({remoteItems.length})</div>
                {remoteItems.map((item) => (
                  <div key={item.path} className="git-repo-nav-card" data-active={activeRepo === item.path || undefined}>
                    <button
                      type="button"
                      className="git-repo-nav-card-main"
                      onClick={() => {
                        onLocateRepo(item.path);
                        if (narrow) onClose();
                      }}
                    >
                      <div className="git-repo-nav-card-top">
                        <span className="git-repo-nav-name">
                          <Globe size={11} style={{ marginRight: 4, verticalAlign: '-1px' }} aria-hidden />
                          {item.name}
                        </span>
                      </div>
                      <div className="git-repo-nav-meta">
                        <span className="mono git-repo-nav-branch">{item.branch || 'main'}</span>
                        <span className="git-nav-chip" data-tone="muted">只读远端</span>
                      </div>
                    </button>
                  </div>
                ))}
              </div>
            )}
          </>
        )}
      </div>
    </aside>
  );

  if (narrow) {
    return (
      <div className="git-repo-nav-backdrop" data-closing={closing || undefined} onMouseDown={onClose}>
        {content}
      </div>
    );
  }
  return content;
}
