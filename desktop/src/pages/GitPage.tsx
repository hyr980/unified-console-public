import { useCallback, useEffect, useMemo, useState } from 'react';
import { FolderGit2, FolderSearch, GitBranch, RefreshCw, X } from 'lucide-react';
import {
  addGitRepo,
  fetchGitGraph,
  fetchGitRepos,
  fetchGitShow,
  fetchGitStatus,
  fetchGitVersion,
  scanGitRepos,
} from '../api/client';
import type { GitCommit, GitGraph, GitRepo, GitScanResult, GitShow, GitStatus } from '../api/types';
import { GitGraphCanvas } from '../components/GitGraphCanvas';

interface GitPageProps {
  navCollapsed: boolean;
  onNotify: (msg: string) => void;
}

/**
 * Git 板块（2026-12-09，第一版只读）。
 *
 * 两级层级（设计说明第 3.3 节）：
 *   1. **仓库块层级（默认）**：每仓库一块，只画最近 N 个提交 + 分支轨道
 *   2. **单仓库展开**：点进某块才画完整提交图
 *
 * ⚠️ 第一版没有任何写操作：不提交、不推送、不切分支。
 * ⚠️ Git 板块默认不启动（CONSOLE_ENABLE_GIT=1 才启），连不上是正常状态不是故障。
 */
export function GitPage({ navCollapsed, onNotify }: GitPageProps) {
  const [live, setLive] = useState<boolean | null>(null);
  const [version, setVersion] = useState<string | null>(null);
  const [repos, setRepos] = useState<GitRepo[]>([]);
  const [loading, setLoading] = useState(false);

  // 单仓库展开
  const [openRepo, setOpenRepo] = useState<string | null>(null);
  const [graph, setGraph] = useState<GitGraph | null>(null);
  const [status, setStatus] = useState<GitStatus | null>(null);
  const [graphLoading, setGraphLoading] = useState(false);

  // 双击看 diff
  const [show, setShow] = useState<GitShow | null>(null);
  const [showLoading, setShowLoading] = useState(false);

  // 添加 / 扫描
  const [addPath, setAddPath] = useState('');
  const [scanRoot, setScanRoot] = useState('');
  const [scanResult, setScanResult] = useState<GitScanResult | null>(null);
  const [scanning, setScanning] = useState(false);

  const leftOffset = navCollapsed ? 96 : 244;

  const loadRepos = useCallback(async () => {
    setLoading(true);
    try {
      const res = await fetchGitRepos();
      setLive(res.live);
      setRepos(res.repos);
      if (res.live) {
        const v = await fetchGitVersion();
        setVersion(v.version ?? null);
      }
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadRepos();
  }, [loadRepos]);

  const loadGraph = useCallback(async (repo: string) => {
    setGraphLoading(true);
    try {
      const [g, s] = await Promise.all([fetchGitGraph(repo, 200), fetchGitStatus(repo)]);
      setGraph(g.ok ? (g.graph ?? null) : null);
      setStatus(s.ok ? (s.status ?? null) : null);
      if (!g.ok) onNotify(`读提交图失败：${g.error || '未知错误'}`);
    } finally {
      setGraphLoading(false);
    }
  }, [onNotify]);

  const openRepoGraph = useCallback(
    (repo: string) => {
      setOpenRepo(repo);
      setShow(null);
      void loadGraph(repo);
    },
    [loadGraph],
  );

  async function handleAdd() {
    const p = addPath.trim();
    if (!p) return;
    const res = await addGitRepo(p);
    if (!res.ok) {
      onNotify(`添加失败：${res.error || '未知错误'}`);
      return;
    }
    onNotify(`已添加仓库：${res.path}`);
    setAddPath('');
    await loadRepos();
  }

  async function handleScan() {
    const root = scanRoot.trim();
    if (!root) {
      onNotify('要填扫描起点 —— 全盘扫描是显式操作，默认不扫');
      return;
    }
    setScanning(true);
    try {
      const res = await scanGitRepos(root, 500);
      if (!res.ok || !res.result) {
        onNotify(`扫描失败：${res.error || '未知错误'}`);
        return;
      }
      setScanResult(res.result);
      onNotify(
        `扫到 ${res.result.count} 个仓库${res.result.truncated ? '（达到上限，没扫完）' : ''}`,
      );
    } finally {
      setScanning(false);
    }
  }

  async function handleOpenShow(sha: string) {
    if (!openRepo) return;
    setShowLoading(true);
    try {
      const res = await fetchGitShow(openRepo, sha);
      if (!res.ok || !res.show) {
        onNotify(`读改动失败：${res.error || '未知错误'}`);
        return;
      }
      setShow(res.show);
    } finally {
      setShowLoading(false);
    }
  }

  // 扫描结果里已登记的路径要标出来，别让用户重复添加
  const registeredSet = useMemo(
    () => new Set(repos.map((r) => r.path.toLowerCase())),
    [repos],
  );

  // 未提交改动的虚化节点（交接第 4 条：工作区有未提交改动时画一个虚化节点，悬停标「未提交」）
  const dirtyCount = status ? status.staged.length + status.unstaged.length + status.untracked.length : 0;

  return (
    <div
      style={{
        position: 'fixed',
        top: 48,
        bottom: 16,
        left: leftOffset,
        right: 16,
        overflowY: 'auto',
        padding: '0 6px 84px',
        zIndex: 'var(--z-page)',
        transition: 'left 0.26s var(--spring)',
      }}
    >
      <div style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
        {/* 顶部状态条 */}
        <section className="glass-island enter-top" style={{ padding: '14px 18px', display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 10, minWidth: 0 }}>
            <FolderGit2 size={18} strokeWidth={1.8} />
            <span style={{ fontSize: 14, fontWeight: 600 }}>Git 仓库</span>
            {live === false && (
              <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                后端没启动 · 设 CONSOLE_ENABLE_GIT=1 后重启控制面
              </span>
            )}
            {live && version && (
              <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                git {version}
              </span>
            )}
          </div>
          <button
            type="button"
            className="ghost-btn"
            disabled={loading}
            aria-busy={loading}
            onClick={() => void loadRepos()}
          >
            <RefreshCw size={14} strokeWidth={1.8} className={loading ? 'uc-spin' : undefined} aria-hidden />
            {loading ? '刷新中…' : '刷新'}
          </button>
        </section>

        {/* 添加与扫描 */}
        {live && (
          <section className="glass-island enter-bottom" style={{ padding: '14px 18px', display: 'flex', flexDirection: 'column', gap: 12, animationDelay: '0.04s' }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
              <input
                className="mono"
                value={addPath}
                onChange={(e) => setAddPath(e.target.value)}
                placeholder="手动添加：仓库目录的绝对路径"
                onKeyDown={(e) => {
                  if (e.key === 'Enter') void handleAdd();
                }}
                style={{
                  flex: 1,
                  padding: '6px 10px',
                  borderRadius: 'var(--radius-sm)',
                  background: 'var(--surface-input)',
                  border: '1px solid var(--border-glass)',
                  fontSize: 12.5,
                }}
              />
              <button type="button" className="primary-btn" onClick={() => void handleAdd()}>
                添加
              </button>
            </div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
              <input
                className="mono"
                value={scanRoot}
                onChange={(e) => setScanRoot(e.target.value)}
                placeholder="扫描起点（必填，不填不扫 —— 全盘扫描是显式操作）"
                onKeyDown={(e) => {
                  if (e.key === 'Enter') void handleScan();
                }}
                style={{
                  flex: 1,
                  padding: '6px 10px',
                  borderRadius: 'var(--radius-sm)',
                  background: 'var(--surface-input)',
                  border: '1px solid var(--border-glass)',
                  fontSize: 12.5,
                }}
              />
              <button
                type="button"
                className="ghost-btn"
                disabled={scanning}
                aria-busy={scanning}
                onClick={() => void handleScan()}
              >
                <FolderSearch size={14} strokeWidth={1.8} aria-hidden />
                {scanning ? '扫描中…' : '扫描'}
              </button>
            </div>
            {scanResult && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                  扫到 {scanResult.count} 个仓库
                  {scanResult.truncated && '（达到上限，没扫完）'}
                </div>
                {scanResult.repos.length === 0 ? (
                  <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>这个目录下没找到 git 仓库</div>
                ) : (
                  <div style={{ display: 'flex', flexDirection: 'column', gap: 4, maxHeight: 220, overflowY: 'auto' }}>
                    {scanResult.repos.map((r) => {
                      const already = registeredSet.has(r.path.toLowerCase());
                      return (
                        <div
                          key={r.path}
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: 8,
                            padding: '6px 10px',
                            borderRadius: 'var(--radius-sm)',
                            background: 'var(--surface-subtle)',
                            border: '1px solid var(--hairline)',
                            fontSize: 12,
                          }}
                        >
                          <span className="mono" style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', minWidth: 0 }} title={r.path}>
                            {r.path}
                          </span>
                          {already ? (
                            <span style={{ fontSize: 11, color: 'var(--text-muted)', flexShrink: 0 }}>已登记</span>
                          ) : (
                            <button
                              type="button"
                              className="ghost-btn"
                              style={{ flexShrink: 0 }}
                              onClick={async () => {
                                const res = await addGitRepo(r.path);
                                if (res.ok) {
                                  onNotify(`已添加：${res.path}`);
                                  await loadRepos();
                                } else {
                                  onNotify(`添加失败：${res.error || '未知错误'}`);
                                }
                              }}
                            >
                              添加
                            </button>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            )}
          </section>
        )}

        {/* 仓库块层级 */}
        {live && repos.length === 0 && !loading && (
          <section className="glass-island" style={{ padding: 28, textAlign: 'center', color: 'var(--text-muted)', fontSize: 13 }}>
            还没登记任何仓库 —— 上面手动添加，或填个目录扫描
          </section>
        )}

        {live &&
          repos.map((repo) => (
            <section
              key={repo.path}
              className="glass-island glass-card-hover"
              role="button"
              tabIndex={0}
              aria-label={`打开 ${repo.name} 的提交图`}
              onClick={() => {
                // 拖选文字时不触发打开（跟其他卡片一致的 APG disclosure 做法）
                if ((window.getSelection()?.toString() ?? '').length > 0) return;
                openRepoGraph(repo.path);
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') {
                  e.preventDefault();
                  openRepoGraph(repo.path);
                }
              }}
              style={{ padding: '14px 18px', cursor: 'pointer', display: 'flex', flexDirection: 'column', gap: 8 }}
            >
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
                <span style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                  <GitBranch size={14} strokeWidth={1.8} style={{ flexShrink: 0 }} />
                  <span style={{ fontSize: 13.5, fontWeight: 600 }}>{repo.name}</span>
                  {!repo.isRepo && (
                    <span style={{ fontSize: 11, color: 'var(--accent-amber)' }}>不是 git 仓库</span>
                  )}
                </span>
                <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', flexShrink: 0 }}>
                  点开看提交图
                </span>
              </div>
              <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-secondary)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={repo.path}>
                {repo.path}
              </div>
              {repo.originNormalized && (
                <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={repo.origin ?? ''}>
                  origin：{repo.originNormalized}
                </div>
              )}
            </section>
          ))}
      </div>

      {/* 单仓库展开：提交图画布 */}
      {openRepo && (
        <div
          onClick={() => setOpenRepo(null)}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(6px)',
            zIndex: 'var(--z-modal)',
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong"
            role="dialog"
            aria-modal="true"
            aria-label="提交图"
            onClick={(e) => e.stopPropagation()}
            style={{
              width: 'min(1180px, 92vw)',
              height: 'min(760px, 86vh)',
              padding: 18,
              display: 'flex',
              flexDirection: 'column',
              gap: 12,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
              <span style={{ display: 'flex', flexDirection: 'column', gap: 2, minWidth: 0 }}>
                <span style={{ fontSize: 14, fontWeight: 600 }}>{openRepo.split(/[\\/]/).pop()}</span>
                <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {openRepo}
                </span>
              </span>
              <button
                type="button"
                className="icon-btn hit-40"
                aria-label="关闭提交图"
                onClick={() => setOpenRepo(null)}
              >
                <X size={14} strokeWidth={1.8} />
              </button>
            </div>

            {status && (
              <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-secondary)', display: 'flex', gap: 12, flexWrap: 'wrap' }}>
                <span>分支 {status.branch || '（未知）'}</span>
                {status.upstream && <span>上游 {status.upstream}</span>}
                {(status.ahead > 0 || status.behind > 0) && (
                  <span>
                    领先 {status.ahead} · 落后 {status.behind}
                  </span>
                )}
                {dirtyCount > 0 && <span style={{ color: 'var(--accent-amber)' }}>未提交改动 {dirtyCount} 项</span>}
              </div>
            )}

            <div style={{ flex: 1, minHeight: 0, position: 'relative' }}>
              {graphLoading ? (
                <div style={{ position: 'absolute', inset: 0, display: 'grid', placeItems: 'center', color: 'var(--text-muted)', fontSize: 12.5 }}>
                  正在读提交图…
                </div>
              ) : graph ? (
                <GitGraphCanvas
                  commits={graph.commits}
                  branches={graph.branches}
                  dirty={dirtyCount > 0}
                  onOpenCommit={(sha) => void handleOpenShow(sha)}
                />
              ) : (
                <div style={{ position: 'absolute', inset: 0, display: 'grid', placeItems: 'center', color: 'var(--text-muted)', fontSize: 12.5 }}>
                  读不到提交图
                </div>
              )}
            </div>

            {showLoading && (
              <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>正在读改动…</div>
            )}
          </div>
        </div>
      )}

      {/* 双击看 diff */}
      {show && (
        <div
          onClick={() => setShow(null)}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(4px)',
            zIndex: 'var(--z-modal-nested)',
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong"
            role="dialog"
            aria-modal="true"
            aria-label="提交改动"
            onClick={(e) => e.stopPropagation()}
            style={{ width: 'min(980px, 90vw)', maxHeight: '84vh', padding: 18, display: 'flex', flexDirection: 'column', gap: 10 }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
              <span style={{ display: 'flex', flexDirection: 'column', gap: 2, minWidth: 0 }}>
                <span style={{ fontSize: 13.5, fontWeight: 600 }}>{show.subject}</span>
                <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                  {show.short} · {show.author} · {show.date}
                </span>
              </span>
              <button type="button" className="icon-btn hit-40" aria-label="关闭改动" onClick={() => setShow(null)}>
                <X size={14} strokeWidth={1.8} />
              </button>
            </div>
            {show.truncated && (
              <div className="mono" style={{ fontSize: 11, color: 'var(--accent-amber)' }}>
                ⚠️ 改动有 {show.totalBytes} 字节，这里只显示前 {show.patch.length} 字节（已截断）
              </div>
            )}
            <pre
              className="mono"
              style={{
                flex: 1,
                minHeight: 0,
                overflow: 'auto',
                margin: 0,
                padding: 12,
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-input)',
                border: '1px solid var(--hairline)',
                fontSize: 11.5,
                lineHeight: 1.55,
                whiteSpace: 'pre',
              }}
            >
              {show.patch || '（这次提交没有文本改动）'}
            </pre>
          </div>
        </div>
      )}
    </div>
  );
}

/** 提交节点悬停提示用（导出给画布复用）。 */
export type { GitCommit };
