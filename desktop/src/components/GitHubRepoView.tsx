import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { ChevronDown, ChevronRight, Copy, GitCommitHorizontal, GitFork, Maximize2, Minimize2, Star, X } from 'lucide-react';
import {
  fetchGitHubIssues,
  fetchGitHubPrs,
  fetchGitHubIssue,
  fetchGitHubPr,
  fetchGitHubRepo,
  fetchGitHubRepoCommit,
  fetchGitHubRepoGraph,
  forkGitHubRepo,
  setGitHubStar,
} from '../api/client';
import { GitDiffStatBadge, GitDiffViewer } from './GitDiffViewer';
import { GitHubReleaseModal } from './GitHubReleaseModal';
import type {
  GitHubCommitDetail,
  GitHubIssue,
  GitHubPr,
  GitHubRemoteGraph,
  GitHubRepo,
  GitHubStatus,
} from '../api/types';
import { NODE_R, layoutRepoBlock, type CanvasBranch, type CanvasCommit } from './gitCanvasLayout';
import { useExitClose, usePresence } from '../hooks/usePresence';

function formatCommitDate(raw: string): string {
  if (!raw) return '';
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) return raw;
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/**
 * 外部仓库的独立画布 + 侧栏（#4720）。
 *
 * 口径：
 *   · 外部仓库**不克隆**，提交图走 `gh api` 现拉（`fetchGitHubRepoGraph`）；
 *   · 侧栏只放仓库信息 / Star / Issues / PR / Fork，不做个人主页；
 *   · PR 要能看出「同仓分支还是 Fork」和「源、目标」；
 *   · Star / Fork 是写操作，**必须二次确认**；
 *   · 远端历史被 limit 截断时如实标「合并状态未判定」，不当未合并。
 */
export function GitHubRepoView({
  owner,
  name,
  status,
  onClose,
  onForked,
  onNotify,
}: {
  owner: string;
  name: string;
  status: GitHubStatus | null;
  onClose: () => void;
  onForked: () => void;
  onNotify: (msg: string) => void;
}) {
  const [repo, setRepo] = useState<GitHubRepo | null>(null);
  const [graph, setGraph] = useState<GitHubRemoteGraph | null>(null);
  const [prs, setPrs] = useState<GitHubPr[]>([]);
  const [issues, setIssues] = useState<GitHubIssue[]>([]);
  const [tab, setTab] = useState<'info' | 'prs' | 'issues'>('info');
  const [loading, setLoading] = useState(true);
  const [err, setErr] = useState<string | null>(null);
  /** 二次确认：null = 没在确认；star / fork = 等用户点头 */
  const [confirming, setConfirming] = useState<'star' | 'fork' | null>(null);
  /** 正在看详情的条目（定案 #4720：侧栏要能看 PR/Issue 详情，不只是列表） */
  const [detail, setDetail] = useState<{ kind: 'pr' | 'issue'; number: number } | null>(null);
  const [prDetail, setPrDetail] = useState<GitHubPr | null>(null);
  const [issueDetail, setIssueDetail] = useState<GitHubIssue | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [releaseOpen, setReleaseOpen] = useState(false);
  /** 选中的远端提交节点与红绿 Diff 详情 */
  const [selectedSha, setSelectedSha] = useState<string | null>(null);
  const [commitDetail, setCommitDetail] = useState<GitHubCommitDetail | null>(null);
  const [commitLoading, setCommitLoading] = useState(false);
  const [commitErr, setCommitErr] = useState<string | null>(null);
  const [expandedFiles, setExpandedFiles] = useState<Set<string>>(() => new Set());
  const [diffExpanded, setDiffExpanded] = useState(false);
  const diffPresence = usePresence(selectedSha, 175);
  const loadSeqRef = useRef(0);
  const detailSeqRef = useRef(0);
  const commitSeqRef = useRef(0);
  const { closing, requestClose } = useExitClose(onClose, 170);

  const load = useCallback(async () => {
    const seq = ++loadSeqRef.current;
    setLoading(true);
    setErr(null);
    try {
      const r = await fetchGitHubRepo(owner, name);
      if (seq !== loadSeqRef.current) return;
      if (!r.ok || !r.repo) {
        setErr(r.error ?? '读仓库详情失败');
        return;
      }
      setRepo(r.repo);
      const [g, p, i] = await Promise.all([
        fetchGitHubRepoGraph(owner, name, 0),
        fetchGitHubPrs(owner, name, 'open', 30),
        fetchGitHubIssues(owner, name, 'open', 30),
      ]);
      if (seq !== loadSeqRef.current) return;
      setGraph(g.ok && g.graph ? g.graph : null);
      setPrs(p.ok && p.prs ? p.prs : []);
      setIssues(i.ok && i.issues ? i.issues : []);
      if (!g.ok) setErr(g.error ?? '读远端提交图失败');
    } finally {
      if (seq === loadSeqRef.current) setLoading(false);
    }
  }, [owner, name]);

  useEffect(() => {
    detailSeqRef.current += 1;
    commitSeqRef.current += 1;
    setDetail(null);
    setPrDetail(null);
    setIssueDetail(null);
    setDetailError(null);
    setSelectedSha(null);
    setCommitDetail(null);
    setCommitErr(null);
    setExpandedFiles(new Set());
    setConfirming(null);
    setReleaseOpen(false);
    void load();
    return () => {
      loadSeqRef.current += 1;
    };
  }, [load]);

  const openCommitDiff = useCallback(
    async (sha: string) => {
      const seq = ++commitSeqRef.current;
      setSelectedSha(sha);
      setCommitLoading(true);
      setCommitErr(null);
      setCommitDetail(null);
      setExpandedFiles(new Set());
      const r = await fetchGitHubRepoCommit(owner, name, sha);
      if (seq !== commitSeqRef.current) return;
      setCommitLoading(false);
      if (!r.ok || !r.commit) {
        setCommitErr(r.error ?? '读取提交差异失败');
        return;
      }
      setCommitDetail(r.commit);
      // 少量文件默认全展开，多文件默认展开第一个
      const initialOpen = new Set<string>();
      const files = r.commit.files ?? [];
      if (files.length <= 3) {
        for (const f of files) initialOpen.add(f.filename);
      } else if (files[0]) {
        initialOpen.add(files[0].filename);
      }
      setExpandedFiles(initialOpen);
    },
    [owner, name],
  );

  const toggleFileDiff = useCallback((filename: string) => {
    setExpandedFiles((prev) => {
      const next = new Set(prev);
      if (next.has(filename)) next.delete(filename);
      else next.add(filename);
      return next;
    });
  }, []);

  const block = useMemo(() => {
    if (!graph) return null;
    const commits: CanvasCommit[] = graph.commits.map((c) => ({
      sha: c.sha,
      short: c.short,
      parents: c.parents,
      author: c.author,
      authorEmail: c.authorEmail,
      date: c.date,
      subject: c.subject,
    }));
    const branches: CanvasBranch[] = graph.branches.map((b) => ({
      ref: `refs/heads/${b.name}`,
      name: b.name,
      head: b.head,
      remote: false,
    }));
    return layoutRepoBlock({
      path: `${owner}/${name}`,
      name,
      branch: repo?.defaultBranchRef?.name ?? graph.branches[0]?.name ?? 'main',
      commits,
      branches,
      dirty: false,
      dirtyCount: 0,
      // 远端视图本身就是远端，不存在「没查过远端」
      hasRemoteRefs: true,
      index: 0,
      previousRight: 0,
    });
  }, [graph, owner, name, repo]);

  const edges = useMemo(() => {
    if (!block) return [];
    const out: { key: string; x1: number; y1: number; x2: number; y2: number }[] = [];
    for (const c of block.commits) {
      const to = block.pos.get(c.sha);
      if (!to) continue;
      for (const p of c.parents) {
        const from = block.pos.get(p);
        if (!from) continue;
        out.push({ key: `${p}->${c.sha}`, x1: from.x, y1: from.y, x2: to.x, y2: to.y });
      }
    }
    return out;
  }, [block]);

  const canWrite = status?.loggedIn === true && status?.online === true;
  const canRelease = canWrite && !!status?.login && repo?.releaseSupported === true && !repo.isArchived
    && ['WRITE', 'MAINTAIN', 'ADMIN'].includes(repo.viewerPermission ?? '');

  /** 打开 PR / Issue 详情（后端详情接口已接）。 */
  const openDetail = useCallback(
    async (kind: 'pr' | 'issue', number: number) => {
      const seq = ++detailSeqRef.current;
      setDetail({ kind, number });
      setDetailLoading(true);
      setDetailError(null);
      setPrDetail(null);
      setIssueDetail(null);
      // ⚠️ 两个请求返回的是不同的可选字段（pr / issue），三元里要各自收窄，
      //    直接合成一个联合类型再读 r.pr 会报「属性不存在」。
      if (kind === 'pr') {
        const r = await fetchGitHubPr(owner, name, number);
        if (seq !== detailSeqRef.current) return;
        setDetailLoading(false);
        if (!r.ok) {
          setDetailError(r.error ?? '读 PR 详情失败');
          return;
        }
        setPrDetail(r.pr ?? null);
      } else {
        const r = await fetchGitHubIssue(owner, name, number);
        if (seq !== detailSeqRef.current) return;
        setDetailLoading(false);
        if (!r.ok) {
          setDetailError(r.error ?? '读 Issue 详情失败');
          return;
        }
        setIssueDetail(r.issue ?? null);
      }
    },
    [owner, name],
  );

  const doStar = useCallback(async () => {
    if (!repo) return;
    setBusy(true);
    try {
      const r = await setGitHubStar(owner, name, !repo.viewerHasStarred, true);
      if (!r.ok) {
        onNotify(r.error ?? 'Star 失败');
        return;
      }
      onNotify(r.starred ? '已 Star' : '已取消 Star');
      await load();
    } finally {
      setBusy(false);
      setConfirming(null);
    }
  }, [repo, owner, name, onNotify, load]);

  const doFork = useCallback(async () => {
    setBusy(true);
    try {
      const r = await forkGitHubRepo(owner, name, true);
      if (!r.ok) {
        onNotify(r.error ?? 'Fork 失败');
        return;
      }
      onNotify('已 Fork 到本人账号');
      onForked();
    } finally {
      setBusy(false);
      setConfirming(null);
    }
  }, [owner, name, onNotify, onForked]);

  return (
    <div
      className="glass-island-strong modal-pop"
      data-closing={closing || undefined}
      style={{
        position: 'absolute',
        inset: 0,
        zIndex: 'var(--z-modal)',
        display: 'flex',
        flexDirection: 'column',
        borderRadius: 'var(--radius-card)',
        overflow: 'hidden',
      }}
      onPointerDown={(e) => e.stopPropagation()}
    >
      {/* 顶栏 */}
      <div className="git-modal-header" style={{ alignItems: 'center', padding: '10px 14px' }}>
        <div style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>
          {owner}/{name}
        </div>
        {repo?.isPrivate && <span className="git-meta-pill">私有</span>}
        {repo?.isFork && <span className="git-meta-pill">Fork</span>}
        <div style={{ flex: 1 }} />
        <button
          type="button"
          className="ghost-btn"
          disabled={!canWrite || busy}
          title={canWrite ? '' : '未登录或断网时不能 Star'}
          onClick={() => setConfirming('star')}
          style={{ display: 'flex', alignItems: 'center', gap: 5 }}
        >
          <Star size={13} />
          {repo?.viewerHasStarred ? '已 Star' : 'Star'} · {repo?.stargazerCount ?? 0}
        </button>
        <button
          type="button"
          className="ghost-btn"
          disabled={!canWrite || busy}
          title={canWrite ? '' : '未登录或断网时不能 Fork'}
          onClick={() => setConfirming('fork')}
          style={{ display: 'flex', alignItems: 'center', gap: 5 }}
        >
          <GitFork size={13} />
          Fork · {repo?.forkCount ?? 0}
        </button>
        <button type="button" className="icon-btn" onClick={requestClose} aria-label="关闭">
          <X size={14} />
        </button>
      </div>

      {/* 二次确认条（写操作必须先确认） */}
      {releaseOpen && canRelease && status?.login && (
        <GitHubReleaseModal owner={owner} name={name} login={status.login} onClose={() => setReleaseOpen(false)} />
      )}

      {confirming && (
        <div
          className="enter-swap"
          style={{
            display: 'flex',
            alignItems: 'center',
            gap: 10,
            padding: '8px 14px',
            background: 'var(--accent-amber-soft)',
            fontSize: 12,
            color: 'var(--text-primary)',
          }}
        >
          <span title={confirming === 'fork' ? '仅创建远端 Fork，不会自动克隆到本地' : undefined}>
            {confirming === 'star'
              ? repo?.viewerHasStarred
                ? `确认取消 Star ${owner}/${name}？`
                : `确认 Star ${owner}/${name}？`
              : `确认 Fork ${owner}/${name} 到本人账号？`}
          </span>
          <div style={{ flex: 1 }} />
          <button
            type="button"
            className="primary-btn"
            disabled={busy}
            onClick={() => void (confirming === 'star' ? doStar() : doFork())}
          >
            {busy ? '执行中…' : '确认'}
          </button>
          <button type="button" className="ghost-btn" disabled={busy} onClick={() => setConfirming(null)}>
            取消
          </button>
        </div>
      )}

      {err && <div style={{ padding: '8px 14px', fontSize: 12, color: 'var(--accent-red)' }}>{err}</div>}

      <div style={{ flex: 1, display: 'flex', minHeight: 0 }}>
        {/* 独立画布：远端提交图 + 底部可展开红绿 Diff 面板 */}
        <div style={{ flex: 1, display: 'flex', flexDirection: 'column', minWidth: 0, minHeight: 0 }}>
          {(!diffExpanded || !diffPresence.present) && (
          <div
            style={{
              flex: diffPresence.present ? '0 0 34%' : 1,
              overflow: 'auto',
              padding: 14,
              minHeight: diffPresence.present ? 130 : 160,
              maxHeight: diffPresence.present ? 220 : undefined,
            }}
          >
            {loading && <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>正在拉取全量远端提交图…</div>}
            {!loading && block && (
              <>
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 8,
                    flexWrap: 'wrap',
                    marginBottom: 8,
                    fontSize: 11.5,
                    color: 'var(--text-muted)',
                  }}
                >
                  <span className="git-meta-pill" title="点击任意提交节点查看红绿差异对比">
                    {block.commits.length} 笔提交 · {graph?.branches.length ?? 0} 条分支
                  </span>
                </div>
                {/*
                  ⚠️ 2026-12-10 R2 复审：不能只看「总截断」就断定历史齐了 ——
                  分支模型自报的 incompleteBranches 才是「哪些分支真的判不出合并状态」。
                  两者任一成立都要如实标，不能给用户「历史是全的」的错觉。
                */}
                {(graph?.truncated || (block?.incompleteBranches.length ?? 0) > 0) && (
                  <div style={{ fontSize: 11.5, color: 'var(--accent-amber)', marginBottom: 8 }}>
                    {graph?.truncated ? `已达远端单次上限（共 ${block.commits.length} 笔提交，更早历史未拉取）` : ''}
                    {graph?.truncated && (block?.incompleteBranches.length ?? 0) > 0 ? ' · ' : ''}
                    {(block?.incompleteBranches.length ?? 0) > 0
                      ? `${block!.incompleteBranches.length} 条分支的合并状态未判定：${block!.incompleteBranches.join('、')}`
                      : ''}
                  </div>
                )}
                <svg width={block.width} height={block.height + 24} role="img" aria-label={`${owner}/${name} 提交图`}>
                  {edges.map((e) => {
                    const sameRow = Math.abs(e.y1 - e.y2) < 1;
                    if (sameRow) {
                      return (
                        <line
                          key={e.key}
                          x1={e.x1}
                          y1={e.y1}
                          x2={e.x2}
                          y2={e.y2}
                          stroke="var(--git-edge-solid, var(--border-glass))"
                          strokeWidth={1.6}
                        />
                      );
                    }
                    const midX = (e.x1 + e.x2) / 2;
                    return (
                      <path
                        key={e.key}
                        d={`M ${e.x1} ${e.y1} C ${midX} ${e.y1}, ${midX} ${e.y2}, ${e.x2} ${e.y2}`}
                        fill="none"
                        stroke="var(--git-edge-solid, var(--border-glass))"
                        strokeWidth={1.6}
                      />
                    );
                  })}
                  {/* 分支标签 */}
                  {(graph?.branches ?? []).map((b) => {
                    const p = block.pos.get(b.head);
                    if (!p) return null;
                    const isDef = b.name === (repo?.defaultBranchRef?.name ?? 'main');
                    const labelW = Math.max(42, b.name.length * 7 + 16);
                    return (
                      <g key={`branch-${b.name}`} transform={`translate(${p.x - labelW / 2}, ${Math.max(2, p.y - NODE_R - 22)})`}>
                        <rect
                          width={labelW}
                          height={17}
                          rx={8.5}
                          fill={isDef ? 'var(--accent-blue-soft)' : 'var(--surface-subtle)'}
                          stroke={isDef ? 'var(--accent-blue)' : 'var(--border-glass)'}
                          strokeWidth={1}
                        />
                        <text
                          x={labelW / 2}
                          y={11.5}
                          textAnchor="middle"
                          fontSize={10}
                          fontWeight={isDef ? 600 : 500}
                          fill={isDef ? 'var(--accent-blue)' : 'var(--text-secondary)'}
                          className="mono"
                        >
                          {b.name}
                        </text>
                      </g>
                    );
                  })}
                  {block.commits.map((c) => {
                    const p = block.pos.get(c.sha);
                    if (!p) return null;
                    const isSelected = selectedSha === c.sha;
                    return (
                      <g
                        key={c.sha}
                        className="git-commit-node"
                        style={{ cursor: 'pointer' }}
                        onClick={() => void openCommitDiff(c.sha)}
                      >
                        {isSelected && (
                          <circle
                            cx={p.x}
                            cy={p.y}
                            r={NODE_R + 4}
                            fill="none"
                            stroke="var(--accent-blue)"
                            strokeWidth={2}
                          />
                        )}
                        <circle
                          cx={p.x}
                          cy={p.y}
                          r={isSelected ? NODE_R + 1 : NODE_R}
                          fill="var(--accent-blue)"
                          className="git-commit-core"
                        >
                          <title>{`${c.short} · ${c.subject}\n${c.author} · ${c.date}\n点击查看红绿差异对比`}</title>
                        </circle>
                      </g>
                    );
                  })}
                </svg>
              </>
            )}
            {!loading && !block && !err && (
              <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>这个仓库没有可画的提交。</div>
            )}
          </div>
          )}

          {/* 远端提交详情与红绿 Diff 面板 */}
          {diffPresence.present && diffPresence.value && (
            <div
              className="enter-swap"
              data-closing={diffPresence.closing || undefined}
              style={{
                flex: 1,
                minHeight: 240,
                borderTop: diffExpanded ? 'none' : '1px solid var(--hairline)',
                display: 'flex',
                flexDirection: 'column',
                overflow: 'hidden',
                background: 'var(--surface-panel, transparent)',
              }}
            >
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  padding: '9px 14px',
                  borderBottom: '1px solid var(--hairline)',
                  flexShrink: 0,
                }}
              >
                <GitCommitHorizontal size={14} style={{ color: 'var(--accent-blue)', flexShrink: 0 }} />
                <span className="mono" style={{ fontSize: 12, fontWeight: 600, color: 'var(--text-primary)' }}>
                  {commitDetail?.short ?? diffPresence.value.slice(0, 7)}
                </span>
                {commitDetail && (
                  <>
                    <span
                      style={{
                        fontSize: 12.5,
                        fontWeight: 600,
                        color: 'var(--text-primary)',
                        overflow: 'hidden',
                        textOverflow: 'ellipsis',
                        whiteSpace: 'nowrap',
                        flex: 1,
                      }}
                      title={commitDetail.subject}
                    >
                      {commitDetail.subject}
                    </span>
                    <GitDiffStatBadge
                      added={commitDetail.stats.additions}
                      removed={commitDetail.stats.deletions}
                    />
                    <span className="git-meta-pill">{commitDetail.files.length} 个文件</span>
                    <button
                      type="button"
                      className="ghost-btn"
                      style={{ padding: '3px 7px', fontSize: 11, display: 'inline-flex', alignItems: 'center', gap: 4 }}
                      onClick={() => {
                        void navigator.clipboard?.writeText(commitDetail.sha).then(
                          () => onNotify(`已复制完整 SHA：${commitDetail.short}`),
                          () => onNotify('复制失败，请手动选中复制'),
                        );
                      }}
                    >
                      <Copy size={11} />
                      SHA
                    </button>
                  </>
                )}
                {!commitDetail && <div style={{ flex: 1 }} />}
                <button
                  type="button"
                  className="icon-btn"
                  aria-label={diffExpanded ? '还原分栏' : '全屏查看差异'}
                  title={diffExpanded ? '还原分栏' : '全屏查看差异'}
                  onClick={() => setDiffExpanded((v) => !v)}
                >
                  {diffExpanded ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
                </button>
                <button
                  type="button"
                  className="icon-btn"
                  aria-label="关闭差异面板"
                  onClick={() => {
                    commitSeqRef.current += 1;
                    setDiffExpanded(false);
                    setSelectedSha(null);
                    setCommitDetail(null);
                    setCommitErr(null);
                  }}
                >
                  <X size={13} />
                </button>
              </div>

              <div style={{ flex: 1, overflowY: 'auto', padding: '12px 14px 18px', display: 'flex', flexDirection: 'column', gap: 12 }}>
                {commitLoading && <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>正在加载该笔提交的改动差异…</div>}
                {commitErr && <div style={{ fontSize: 12, color: 'var(--accent-red)' }}>{commitErr}</div>}
                {commitDetail && (
                  <>
                    <div className="git-diff-commit-meta">
                      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, fontSize: 11.5 }}>
                        <span
                          style={{ color: 'var(--text-primary)', fontWeight: 500 }}
                          title={commitDetail.authorEmail || undefined}
                        >
                          {commitDetail.author}
                        </span>
                        <span className="mono" style={{ color: 'var(--text-muted)', fontSize: 11 }}>
                          {formatCommitDate(commitDetail.date)}
                        </span>
                      </div>
                      {commitDetail.body && (
                        <div className="git-diff-commit-body">{commitDetail.body}</div>
                      )}
                    </div>

                    {commitDetail.files.length === 0 ? (
                      <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>这笔提交没有可展示的文件改动。</div>
                    ) : (
                      commitDetail.files.map((f) => {
                        const isOpen = expandedFiles.has(f.filename);
                        const statusChar =
                          f.status === 'added'
                            ? 'A'
                            : f.status === 'removed'
                              ? 'D'
                              : f.status === 'renamed'
                                ? 'R'
                                : 'M';
                        const statusColor =
                          statusChar === 'A'
                            ? 'var(--accent-green)'
                            : statusChar === 'D'
                              ? 'var(--accent-red)'
                              : 'var(--accent-amber)';
                        return (
                          <div key={f.filename} className="git-diff-file-card">
                            <button
                              type="button"
                              className="git-diff-file-head"
                              onClick={() => toggleFileDiff(f.filename)}
                            >
                              {isOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                              <span
                                className="mono"
                                style={{
                                  fontSize: 10.5,
                                  fontWeight: 700,
                                  color: statusColor,
                                  width: 14,
                                  textAlign: 'center',
                                  flexShrink: 0,
                                }}
                              >
                                {statusChar}
                              </span>
                              <span
                                className="mono"
                                style={{
                                  fontSize: 12,
                                  flex: 1,
                                  overflow: 'hidden',
                                  textOverflow: 'ellipsis',
                                  whiteSpace: 'nowrap',
                                }}
                                title={f.previousFilename ? `${f.previousFilename} → ${f.filename}` : f.filename}
                              >
                                {f.previousFilename ? `${f.previousFilename} → ${f.filename}` : f.filename}
                              </span>
                              <GitDiffStatBadge added={f.additions} removed={f.deletions} />
                            </button>
                            {isOpen && (
                              <div className="git-diff-expand-body" style={{ borderTop: '1px solid var(--hairline)' }}>
                                {f.patch ? (
                                  <GitDiffViewer patch={f.patch} hideFileHeader embedded maxHeight="none" />
                                ) : (
                                  <div style={{ padding: '10px 12px', fontSize: 11.5, color: 'var(--text-muted)' }}>
                                    二进制文件或改动过大，GitHub API 未返回文本 patch。
                                  </div>
                                )}
                              </div>
                            )}
                          </div>
                        );
                      })
                    )}
                  </>
                )}
              </div>
            </div>
          )}
        </div>

        {/* 侧栏 */}
        <div
          style={{
            width: 340,
            borderLeft: '1px solid var(--hairline)',
            display: 'flex',
            flexDirection: 'column',
            minHeight: 0,
          }}
        >
          <div className="segmented" style={{ margin: 10 }}>
            <button
              type="button"
              className={`segmented-btn${tab === 'info' ? ' active' : ''}`}
              onClick={() => setTab('info')}
            >
              信息
            </button>
            <button
              type="button"
              className={`segmented-btn${tab === 'prs' ? ' active' : ''}`}
              onClick={() => setTab('prs')}
            >
              PR · {prs.length}
            </button>
            <button
              type="button"
              className={`segmented-btn${tab === 'issues' ? ' active' : ''}`}
              onClick={() => setTab('issues')}
            >
              Issues · {issues.length}
            </button>
          </div>

          <div key={tab} className="git-modal-body enter-swap" style={{ padding: '0 12px 12px', gap: 10 }}>
            {tab === 'info' && repo && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 10, fontSize: 12 }}>
                <div className="git-panel-card" style={{ color: 'var(--text-primary)', lineHeight: 1.6 }}>
                  {repo.description || '（没有简介）'}
                </div>
                <div className="git-panel-card git-kv-list">
                  <span className="git-kv-label">默认分支</span>
                  <span className="git-kv-value mono">{repo.defaultBranchRef?.name ?? '—'}</span>
                  <span className="git-kv-label">语言</span>
                  <span className="git-kv-value">{repo.primaryLanguage?.name ?? '—'}</span>
                  <span className="git-kv-label">许可</span>
                  <span className="git-kv-value">{repo.licenseInfo?.name ?? '—'}</span>
                  <span className="git-kv-label">我的权限</span>
                  <span className="git-kv-value mono">{repo.viewerPermission ?? '—'}</span>
                  <span className="git-kv-label">最后推送</span>
                  <span className="git-kv-value mono" style={{ fontSize: 11 }}>{repo.pushedAt ?? '—'}</span>
                  {repo.isFork && repo.parent?.nameWithOwner && (
                    <>
                      <span className="git-kv-label">Fork 自</span>
                      <span className="git-kv-value mono">{repo.parent.nameWithOwner}</span>
                    </>
                  )}
                </div>
                {canRelease && (
                  <button type="button" className="primary-btn" onClick={() => setReleaseOpen(true)}>发布版本</button>
                )}
                <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', wordBreak: 'break-all', padding: '0 2px' }}>
                  {repo.url}
                </div>
              </div>
            )}

            {tab === 'prs' && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                {detail?.kind === 'pr' && (
                  <>
                    <button type="button" className="ghost-btn" onClick={() => setDetail(null)} style={{ alignSelf: 'flex-start' }}>
                      返回列表
                    </button>
                    {detailLoading && <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>读详情…</div>}
                    {detailError && <div style={{ fontSize: 12, color: 'var(--accent-red)' }}>{detailError}</div>}
                    {prDetail && (
                      <div style={{ padding: 10, borderRadius: 'var(--radius-sm)', background: 'var(--surface-subtle)', fontSize: 12, display: 'flex', flexDirection: 'column', gap: 6 }}>
                        <div style={{ color: 'var(--text-primary)', fontWeight: 600 }}>
                          #{prDetail.number} {prDetail.title}
                        </div>
                        <div style={{ color: 'var(--text-muted)', fontSize: 11 }}>
                          {prDetail.state}
                          {prDetail.isDraft ? ' · 草稿' : ''} · {prDetail.author?.login ?? '?'} · 建 {prDetail.createdAt?.slice(0, 10)} · 更 {prDetail.updatedAt?.slice(0, 10)}
                        </div>
                        <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                          {prDetail.isCrossRepository ? '来自 Fork' : '同仓分支'} ·
                          {prDetail.headRepository?.nameWithOwner ?? prDetail.headRepositoryOwner?.login ?? '?'}:{prDetail.headRefName} → {prDetail.baseRefName}
                        </div>
                        {(prDetail.additions !== undefined || prDetail.deletions !== undefined) && (
                          <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                            +{prDetail.additions ?? 0} / -{prDetail.deletions ?? 0} · {prDetail.changedFiles ?? 0} 个文件 · 可合入 {prDetail.mergeable ?? '?'}
                          </div>
                        )}
                        {(prDetail.labels?.length ?? 0) > 0 && (
                          <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                            标签：{prDetail.labels!.map((l) => l.name).join(' / ')}
                          </div>
                        )}
                        {prDetail.body && (
                          <div style={{ fontSize: 11.5, color: 'var(--text-secondary)', whiteSpace: 'pre-wrap', maxHeight: 220, overflowY: 'auto' }}>
                            {prDetail.body}
                          </div>
                        )}
                      </div>
                    )}
                  </>
                )}
                {detail?.kind !== 'pr' && (
                  <>
                    {prs.length === 0 && <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>没有开放的 PR</div>}
                    {prs.map((p) => (
                      <button
                        key={p.number}
                        type="button"
                        className="ghost-btn"
                        style={{ textAlign: 'left', display: 'flex', flexDirection: 'column', gap: 3, padding: 8 }}
                        onClick={() => void openDetail('pr', p.number)}
                      >
                        <div style={{ fontSize: 12, color: 'var(--text-primary)' }}>
                          #{p.number} {p.title}
                        </div>
                        <div style={{ color: 'var(--text-muted)', fontSize: 11 }}>
                          {p.isCrossRepository ? '来自 Fork' : '同仓分支'} · {p.headRepository?.nameWithOwner ?? p.headRepositoryOwner?.login ?? '?'}:{p.headRefName} → {p.baseRefName}
                        </div>
                        <div style={{ color: 'var(--text-muted)', fontSize: 11 }}>
                          {p.state}{p.isDraft ? ' · 草稿' : ''} · {p.author?.login ?? '?'}
                        </div>
                      </button>
                    ))}
                  </>
                )}
              </div>
            )}

            {tab === 'issues' && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                {detail?.kind === 'issue' && (
                  <>
                    <button type="button" className="ghost-btn" onClick={() => setDetail(null)} style={{ alignSelf: 'flex-start' }}>
                      返回列表
                    </button>
                    {detailLoading && <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>读详情…</div>}
                    {detailError && <div style={{ fontSize: 12, color: 'var(--accent-red)' }}>{detailError}</div>}
                    {issueDetail && (
                      <div style={{ padding: 10, borderRadius: 'var(--radius-sm)', background: 'var(--surface-subtle)', fontSize: 12, display: 'flex', flexDirection: 'column', gap: 6 }}>
                        <div style={{ color: 'var(--text-primary)', fontWeight: 600 }}>
                          #{issueDetail.number} {issueDetail.title}
                        </div>
                        <div style={{ color: 'var(--text-muted)', fontSize: 11 }}>
                          {issueDetail.state} · {issueDetail.author?.login ?? '?'} · 建 {issueDetail.createdAt?.slice(0, 10)} · 更 {issueDetail.updatedAt?.slice(0, 10)}
                        </div>
                        {issueDetail.labels.length > 0 && (
                          <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                            标签：{issueDetail.labels.map((l) => l.name).join(' / ')}
                          </div>
                        )}
                        {issueDetail.body && (
                          <div style={{ fontSize: 11.5, color: 'var(--text-secondary)', whiteSpace: 'pre-wrap', maxHeight: 260, overflowY: 'auto' }}>
                            {issueDetail.body}
                          </div>
                        )}
                      </div>
                    )}
                  </>
                )}
                {detail?.kind !== 'issue' && (
                  <>
                    {issues.length === 0 && <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>没有开放的 Issue</div>}
                    {issues.map((i) => (
                      <button
                        key={i.number}
                        type="button"
                        className="ghost-btn"
                        style={{ textAlign: 'left', display: 'flex', flexDirection: 'column', gap: 3, padding: 8 }}
                        onClick={() => void openDetail('issue', i.number)}
                      >
                        <div style={{ fontSize: 12, color: 'var(--text-primary)' }}>
                          #{i.number} {i.title}
                        </div>
                        <div style={{ color: 'var(--text-muted)', fontSize: 11 }}>
                          {i.state} · {i.author?.login ?? '?'}
                          {i.labels.length > 0 ? ` · ${i.labels.map((l) => l.name).join(' / ')}` : ''}
                        </div>
                      </button>
                    ))}
                  </>
                )}
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
