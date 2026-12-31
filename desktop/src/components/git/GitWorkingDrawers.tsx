import { useEffect, useRef, useState } from 'react';
import { Check } from 'lucide-react';
import { abortGitMerge, commitGit, discardGitChanges, fetchGitDiff, fetchGitFile, fetchGitStatus, finishGitMerge, resolveGitMerge, stashGitPush } from '../../api/client';
import type { GitStatus } from '../../api/types';
import { applyConflictChoices, splitConflictText, unchosenHunks, type ConflictSegment } from '../conflictText';
import { GitDiffViewer } from '../GitDiffViewer';
import { gitErrorText } from './gitPanelUtils';
import { type PanelActor, NoIdentityNotice, GitModal, SectionLabel, Card } from './GitPanelShared';

export function UncommittedDrawer({
  repo,
  repoName,
  actor,
  identityPending,
  initialAction = 'commit',
  lockedByOtherRepo = null,
  onUnlockOther,
  onSwitchLockToThis,
  renderPush,
  onClose,
  onCommitted,
  onNotify,
}: {
  repo: string;
  repoName?: string;
  actor?: PanelActor;
  /** 身份还在认（别急着报「没有成员卡」） */
  identityPending?: boolean;
  /** 右键未提交节点直接选「丢弃改动」时高亮提示 */
  initialAction?: 'commit' | 'discard';
  /** 当前锁定了另一个仓库时禁止对本仓库执行任何写操作 */
  lockedByOtherRepo?: { path: string; name: string } | null;
  onUnlockOther?: () => void;
  onSwitchLockToThis?: () => void;
  renderPush: (branch: string, disabled: boolean, refresh: () => void) => React.ReactNode;
  onClose: () => void;
  onCommitted: () => void;
  onNotify: (msg: string) => void;
}) {
  const [status, setStatus] = useState<GitStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  // ⚠️ 初始是空集合 —— 不默认全勾
  const [checked, setChecked] = useState<Set<string>>(new Set());
  // working = 按工作区文件提交；staged = 仅按索引提交已暂存内容（预览与提交严格一致）
  const [commitMode, setCommitMode] = useState<'working' | 'staged'>('working');
  const [message, setMessage] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [discarding, setDiscarding] = useState(false);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const [stashing, setStashing] = useState(false);
  const [openFile, setOpenFile] = useState<string | null>(null);
  const [fileDiff, setFileDiff] = useState<{
    path: string;
    patch: string;
    truncated: boolean;
    stagedOnly: boolean;
    error?: string;
  } | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [staleHint, setStaleHint] = useState<string | null>(null);
  const diffSeqRef = useRef(0);
  const writeBlockedByLock = Boolean(lockedByOtherRepo && lockedByOtherRepo.path !== repo);
  const inProgressOp = status?.inProgress || '';
  const writeBlockedByOp = inProgressOp.length > 0;

  const reloadStatus = async () => {
    setStaleHint(null);
    const res = await fetchGitStatus(repo);
    if (!res.ok || !res.status) {
      setError(res.error ?? '读状态失败');
      return;
    }
    setError(null);
    setStatus(res.status);
  };

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    void (async () => {
      const res = await fetchGitStatus(repo);
      if (cancelled) return;
      setLoading(false);
      if (!res.ok || !res.status) {
        setError(res.error ?? '读状态失败');
        return;
      }
      setStatus(res.status);
    })();
    return () => {
      cancelled = true;
    };
  }, [repo]);

  // 明确区分已暂存、未暂存、未跟踪，同时保留去重后的全量路径列表
  const stagedSet = new Set((status?.staged ?? []).map((e) => e.path));
  const unstagedSet = new Set((status?.unstaged ?? []).map((e) => e.path));
  const fileGroups = (() => {
    if (!status) return { staged: [], unstaged: [], untracked: [], allPaths: [] as string[] };
    const staged = status.staged.map((e) => {
      const opTag = e.status === 'R' ? '重命名' : e.status === 'C' ? '复制' : null;
      const baseBadge = unstagedSet.has(e.path) ? '已暂存 + 未暂存' : '已暂存';
      return {
        path: e.path,
        oldPath: e.oldPath,
        status: e.status,
        badge: opTag ? `${opTag} · ${baseBadge}` : baseBadge,
        both: unstagedSet.has(e.path),
      };
    });
    const unstaged = status.unstaged
      .filter((e) => !stagedSet.has(e.path))
      .map((e) => ({
        path: e.path,
        oldPath: e.oldPath,
        status: e.status,
        badge: '未暂存',
        both: false,
      }));
    const untracked = status.untracked.map((e) => ({
      path: e.path,
      oldPath: e.oldPath,
      status: '?',
      badge: '未跟踪',
      both: false,
    }));
    const allPaths = [...new Set([...staged.map((x) => x.path), ...unstaged.map((x) => x.path), ...untracked.map((x) => x.path)])];
    return { staged, unstaged, untracked, allPaths };
  })();
  const allFiles = fileGroups.allPaths;

  const toggle = (path: string) => {
    setChecked((prev) => {
      const next = new Set(prev);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  };

  const openFileDiff = async (path: string, forceMode?: 'working' | 'staged') => {
    const useStaged = (forceMode ?? commitMode) === 'staged';
    if (!forceMode && openFile === path && fileDiff?.stagedOnly === useStaged && !fileDiff?.error) {
      diffSeqRef.current += 1;
      setOpenFile(null);
      setFileDiff(null);
      setDiffLoading(false);
      return;
    }
    const seq = ++diffSeqRef.current;
    setOpenFile(path);
    setFileDiff(null);
    setDiffLoading(true);
    const res = await fetchGitDiff(repo, path, 256 * 1024, useStaged);
    if (seq !== diffSeqRef.current) return;
    setDiffLoading(false);
    if (!res.ok || !res.diff) {
      // diff 读取失败必须明确暴露错误，绝不能伪装成“没有文本差异”
      setFileDiff({
        path,
        patch: '',
        truncated: false,
        stagedOnly: useStaged,
        error: res.error ?? '读取差异失败',
      });
      return;
    }
    setFileDiff({ path, patch: res.diff.patch || '（没有文本差异）', truncated: res.diff.truncated, stagedOnly: useStaged });
  };

  const switchCommitMode = (nextMode: 'working' | 'staged') => {
    setCommitMode(nextMode);
    if (nextMode === 'staged') {
      setChecked((prev) => {
        const next = new Set<string>();
        for (const p of prev) if (stagedSet.has(p)) next.add(p);
        if (next.size === 0) {
          for (const e of fileGroups.staged) next.add(e.path);
        }
        return next;
      });
    }
    if (openFile) {
      if (nextMode === 'staged' && !stagedSet.has(openFile)) {
        setOpenFile(null);
        setFileDiff(null);
      } else {
        void openFileDiff(openFile, nextMode);
      }
    }
  };

  const busy = submitting || discarding || stashing;
  const canSubmit = !writeBlockedByLock && !writeBlockedByOp && !!actor && checked.size > 0 && message.trim().length > 0 && !busy;

  const submit = async () => {
    if (!canSubmit || !actor) return;
    setSubmitting(true);
    setStaleHint(null);
    const stagedOnly = commitMode === 'staged';
    const snapshot =
      stagedOnly && status
        ? {
            branch: status.branch,
            head: status.head ?? '',
            entries: status.staged
              .filter((e) => checked.has(e.path))
              .map((e) => ({
                path: e.path,
                status: e.status ?? '',
                oldPath: e.oldPath ?? null,
                mode: e.mode ?? '',
                blob: e.blob ?? '',
              })),
          }
        : undefined;
    const res = await commitGit(repo, [...checked], message.trim(), actor.id, actor.name, stagedOnly, snapshot);
    setSubmitting(false);
    if (!res.ok) {
      if ((res.code as string) === 'stale-snapshot') {
        setStaleHint(res.error ?? '暂存区或分支状态已变化，请刷新列表并重新确认后再提交');
      }
      onNotify(`提交失败：${res.error ?? '未知错误'}`);
      return;
    }
    onNotify(
      stagedOnly
        ? `已按索引提交已暂存内容 ${res.result?.short ?? ''}（工作区后续修改已保留，未推送）`
        : `已提交 ${res.result?.short ?? ''}（未推送）`,
    );
    setChecked(new Set());
    setMessage('');
    onCommitted();
    await reloadStatus();
  };

  const runDiscard = async () => {
    if (writeBlockedByLock || checked.size === 0 || busy) return;
    setDiscarding(true);
    const res = await discardGitChanges(repo, [...checked]);
    setDiscarding(false);
    if (!res.ok) {
      onNotify(`丢弃失败：${res.error ?? '未知错误'}`);
      return;
    }
    const count = res.result?.discarded.length ?? checked.size;
    setChecked(new Set());
    setConfirmDiscard(false);
    setOpenFile(null);
    setFileDiff(null);
    onCommitted();
    if (res.result?.remainingDirty) {
      onNotify(`已丢弃 ${count} 个文件的改动，其余未提交改动已保留`);
      await reloadStatus();
    } else {
      onNotify(`已丢弃全部选中改动（${count} 个文件），工作区已清空`);
      onClose();
    }
  };

  const runStash = async () => {
    if (writeBlockedByLock || busy || allFiles.length === 0) return;
    setStashing(true);
    const res = await stashGitPush(repo);
    setStashing(false);
    if (!res.ok) {
      onNotify(`临时搁置失败：${res.error ?? '未知错误'}`);
      return;
    }
    onNotify('已临时搁置工作区改动，原位节点已变灰，点此可随时恢复');
    onCommitted();
    onClose();
  };

  const targetSubtitle = status?.branch
    ? `${repoName ?? repo} · 目标分支 ${status.branch}`
    : (repoName ?? repo);

  const renderFileCard = (
    f: { path: string; oldPath: string | null; badge: string; both: boolean },
    selectable = true,
  ) => (
    <div key={f.path} className="git-diff-file-card" style={!selectable ? { opacity: 0.55 } : undefined}>
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          padding: '6px 10px',
        }}
      >
        <button
          type="button"
          role="checkbox"
          disabled={!selectable}
          aria-checked={selectable && checked.has(f.path)}
          aria-label={`勾选 ${f.path}`}
          onClick={() => selectable && toggle(f.path)}
          style={{
            width: 16,
            height: 16,
            flexShrink: 0,
            borderRadius: 5,
            padding: 0,
            display: 'grid',
            placeItems: 'center',
            cursor: selectable ? 'pointer' : 'not-allowed',
            border: selectable && checked.has(f.path)
              ? '1px solid var(--accent-blue)'
              : '1px solid var(--border-strong)',
            background: selectable && checked.has(f.path)
              ? 'var(--accent-blue-soft)'
              : 'var(--surface-input)',
            color: 'var(--accent-blue)',
          }}
        >
          {selectable && checked.has(f.path) && <Check size={11} strokeWidth={2.6} aria-hidden />}
        </button>
        <button
          type="button"
          className="ghost-btn"
          aria-expanded={openFile === f.path}
          onClick={() => void openFileDiff(f.path, selectable ? commitMode : 'working')}
          style={{
            flex: 1,
            minWidth: 0,
            justifyContent: 'flex-start',
            textAlign: 'left',
            padding: '2px 4px',
            fontSize: 12,
            fontFamily: 'var(--font-mono, monospace)',
          }}
        >
          <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
            {openFile === f.path ? '▾' : '▸'} {f.oldPath ? `${f.oldPath} → ${f.path}` : f.path}
          </span>
        </button>
        <span
          style={{
            fontSize: 10.5,
            color: f.both ? 'var(--accent-amber)' : 'var(--text-muted)',
            flexShrink: 0,
          }}
        >
          {f.badge}
        </span>
      </div>
      {openFile === f.path && (
        <div className="git-diff-expand" style={{ borderTop: '1px solid var(--hairline)' }}>
          {fileDiff && !fileDiff.error && (
            <div className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)', padding: '4px 10px 0' }}>
              {fileDiff.stagedOnly ? '预览范围：仅已暂存内容（与按索引提交完全一致）' : '预览范围：工作区全部改动（相对 HEAD）'}
            </div>
          )}
          {diffLoading ? (
            <div style={{ padding: '8px 12px', fontSize: 11.5, color: 'var(--text-muted)' }} className="mono">
              正在读差异…
            </div>
          ) : fileDiff?.error ? (
            <div
              role="alert"
              style={{
                padding: '8px 12px',
                fontSize: 11.5,
                color: 'var(--accent-red)',
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 8,
              }}
            >
              <span>读取差异失败：{fileDiff.error}</span>
              <button
                type="button"
                className="ghost-btn"
                style={{ fontSize: 11, padding: '2px 8px', flexShrink: 0 }}
                onClick={() => void openFileDiff(f.path, selectable ? commitMode : 'working')}
              >
                重试
              </button>
            </div>
          ) : (
            <GitDiffViewer patch={fileDiff?.patch ?? ''} hideFileHeader embedded maxHeight={340} />
          )}
          {fileDiff?.truncated && (
            <div className="mono" style={{ fontSize: 10.5, color: 'var(--accent-amber)', padding: '4px 10px 6px' }}>
              差异较长，仅显示前段
            </div>
          )}
        </div>
      )}
    </div>
  );

  return (
    <GitModal title={initialAction === 'discard' ? '丢弃未提交改动' : '未提交改动'} badge={writeBlockedByLock ? '只读查看' : '未提交'} badgeTone="amber" subtitle={targetSubtitle} onClose={onClose} width={640}>
      {writeBlockedByOp && (
        <Card>
          <div style={{ fontSize: 12.5, color: 'var(--accent-red)', lineHeight: 1.5 }}>
            当前仓库正在进行 <strong>{inProgressOp}</strong> 流程，已阻止普通部分提交。请先使用专用的冲突/合并解决流程完成或取消后再提交。
          </div>
        </Card>
      )}
      {staleHint && (
        <Card>
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
            <div style={{ fontSize: 12, color: 'var(--accent-amber)', lineHeight: 1.45 }}>
              {staleHint}
            </div>
            <button
              type="button"
              className="primary-btn"
              style={{ fontSize: 11.5, padding: '4px 10px', flexShrink: 0 }}
              onClick={() => {
                setChecked(new Set());
                setOpenFile(null);
                setFileDiff(null);
                void reloadStatus();
              }}
            >
              刷新重选
            </button>
          </div>
        </Card>
      )}
      {writeBlockedByLock && lockedByOtherRepo && (
        <Card>
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div style={{ fontSize: 12.5, color: 'var(--accent-amber)', lineHeight: 1.5 }}>
              当前已锁定仓库 <strong>{lockedByOtherRepo.name}</strong>，不能对 <strong>{repoName ?? repo}</strong> 执行提交、丢弃、搁置或同步。请先退出选择，或显式切换到此仓库。
            </div>
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
              {onUnlockOther && (
                <button type="button" className="ghost-btn" style={{ fontSize: 11.5 }} onClick={onUnlockOther}>
                  退出当前锁定
                </button>
              )}
              {onSwitchLockToThis && (
                <button type="button" className="primary-btn" style={{ fontSize: 11.5 }} onClick={onSwitchLockToThis}>
                  切换到「{repoName ?? repo}」
                </button>
              )}
            </div>
          </div>
        </Card>
      )}
      {!actor && <NoIdentityNotice pending={identityPending} />}
      {loading && <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>正在读工作区…</div>}
      {error && <div style={{ fontSize: 12.5, color: 'var(--accent-red)' }}>{error}</div>}
      {status && !loading && (
        <>
          <div>
            {fileGroups.staged.length > 0 && (
              <div style={{ display: 'flex', alignItems: 'center', gap: 6, marginBottom: 8, flexWrap: 'wrap' }}>
                <button
                  type="button"
                  className={`segmented-btn ${commitMode === 'working' ? 'active' : ''}`}
                  aria-pressed={commitMode === 'working'}
                  onClick={() => switchCommitMode('working')}
                >
                  按工作区文件提交
                </button>
                <button
                  type="button"
                  className={`segmented-btn ${commitMode === 'staged' ? 'active' : ''}`}
                  aria-pressed={commitMode === 'staged'}
                  onClick={() => switchCommitMode('staged')}
                >
                  仅提交已暂存内容（按索引）
                </button>
              </div>
            )}
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, marginBottom: 6, flexWrap: 'wrap' }}>
              <div
                style={{ fontSize: 11.5, color: 'var(--text-muted)' }}
                title={
                  commitMode === 'staged'
                    ? '按索引仅提交已暂存内容，同一文件的后续工作区修改会保留在工作区，未勾选文件的原暂存不受影响'
                    : '仅提交已勾选路径的当前工作区内容，未勾选文件不会被带入本次提交'
                }
              >
                {commitMode === 'staged'
                  ? `已选 ${checked.size} / ${fileGroups.staged.length}（按索引仅提交已暂存内容，工作区后续修改保留）`
                  : `已选 ${checked.size} / ${allFiles.length}（按工作区内容提交勾选文件，不误带其他文件）`}
              </div>
              <div style={{ display: 'flex', gap: 6, flexShrink: 0 }}>
                {fileGroups.staged.length > 0 && commitMode !== 'staged' && (
                  <button
                    type="button"
                    className="ghost-btn"
                    style={{ fontSize: 11, padding: '2px 8px' }}
                    onClick={() => switchCommitMode('staged')}
                  >
                    仅提交已暂存 ({fileGroups.staged.length})
                  </button>
                )}
                {commitMode === 'working' && allFiles.length > 1 && (
                  <button
                    type="button"
                    className="ghost-btn"
                    style={{ fontSize: 11, padding: '2px 8px' }}
                    onClick={() => {
                      if (checked.size === allFiles.length) setChecked(new Set());
                      else setChecked(new Set(allFiles));
                    }}
                  >
                    {checked.size === allFiles.length ? '取消全选' : '全选'}
                  </button>
                )}
              </div>
            </div>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {allFiles.length === 0 && (
                <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>工作区是干净的</div>
              )}
              {fileGroups.staged.length > 0 && (
                <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                  <SectionLabel>已暂存 ({fileGroups.staged.length})</SectionLabel>
                  {fileGroups.staged.map((f) => renderFileCard(f, true))}
                </div>
              )}
              {fileGroups.unstaged.length > 0 && (
                <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                  <SectionLabel>
                    未暂存 ({fileGroups.unstaged.length}){commitMode === 'staged' ? ' · 当前为仅提交已暂存模式，不可勾选' : ''}
                  </SectionLabel>
                  {fileGroups.unstaged.map((f) => renderFileCard(f, commitMode === 'working'))}
                </div>
              )}
              {fileGroups.untracked.length > 0 && (
                <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                  <SectionLabel>
                    未跟踪 ({fileGroups.untracked.length}){commitMode === 'staged' ? ' · 当前为仅提交已暂存模式，不可勾选' : ''}
                  </SectionLabel>
                  {fileGroups.untracked.map((f) => renderFileCard(f, commitMode === 'working'))}
                </div>
              )}
            </div>
          </div>

          <div>
            <SectionLabel>提交说明</SectionLabel>
            <textarea
              value={message}
              onChange={(e) => setMessage(e.target.value)}
              onKeyDown={(e) => {
                if ((e.ctrlKey || e.metaKey) && e.key === 'Enter' && canSubmit) {
                  e.preventDefault();
                  void submit();
                }
              }}
              placeholder="一句话写清这次改了什么（Ctrl+Enter 快速提交）"
              rows={3}
              style={{
                width: '100%',
                padding: 10,
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-input)',
                border: '1px solid var(--border-glass)',
                color: 'var(--text-primary)',
                fontSize: 12.5,
                resize: 'vertical',
              }}
            />
          </div>

          {confirmDiscard && checked.size > 0 && (
            <div className="enter-swap">
              <Card>
                <div
                  style={{ fontSize: 12.5, color: 'var(--text-primary)', lineHeight: 1.5 }}
                  title="未跟踪文件将被直接删除，已提交历史不受影响"
                >
                  确认丢弃 <strong>{checked.size}</strong> 个文件的改动？（不可撤销）
                </div>
                <div style={{ display: 'flex', gap: 8, marginTop: 10 }}>
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={discarding}
                    onClick={() => setConfirmDiscard(false)}
                    style={{ flex: 1 }}
                  >
                    取消
                  </button>
                  <button
                    type="button"
                    className="primary-btn"
                    disabled={discarding}
                    aria-busy={discarding}
                    onClick={() => void runDiscard()}
                    style={{
                      flex: 1,
                      background: 'var(--accent-red)',
                      borderColor: 'var(--accent-red)',
                    }}
                  >
                    {discarding ? '丢弃中…' : `确认丢弃 (${checked.size})`}
                  </button>
                </div>
              </Card>
            </div>
          )}

          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            <button
              type="button"
              className="ghost-btn"
              disabled={writeBlockedByLock || busy || allFiles.length === 0}
              aria-busy={stashing}
              onClick={() => void runStash()}
              title="将当前未提交改动临时收起，节点原位变灰，可随时恢复"
            >
              {stashing ? '搁置中…' : '临时搁置'}
            </button>
            <button
              type="button"
              className="ghost-btn"
              disabled={writeBlockedByLock || busy || checked.size === 0 || commitMode === 'staged'}
              onClick={() => setConfirmDiscard(true)}
              title={
                commitMode === 'staged'
                  ? '丢弃改动会还原整个工作区文件，请切回「按工作区文件提交」模式操作'
                  : '丢弃已勾选文件的未提交改动，已提交历史不受影响'
              }
              style={!writeBlockedByLock && checked.size > 0 && commitMode === 'working' ? { color: 'var(--accent-red)', borderColor: 'var(--accent-red)' } : undefined}
            >
              丢弃{checked.size > 0 ? ` (${checked.size})` : ''}
            </button>
            {renderPush(status.branch, writeBlockedByLock || busy || writeBlockedByOp, () => void reloadStatus())}
            <button
              type="button"
              className="primary-btn"
              disabled={!canSubmit}
              aria-busy={submitting}
              onClick={() => void submit()}
              title={
                commitMode === 'staged'
                  ? `按索引仅向 ${repoName ?? repo}（${status.branch || '当前分支'}）提交已暂存内容（${checked.size} 个文件），工作区后续修改保留`
                  : `向 ${repoName ?? repo}（${status.branch || '当前分支'}）提交已勾选的 ${checked.size} 个文件，不自动推送`
              }
              style={{ flex: 1 }}
            >
              {submitting
                ? '提交中…'
                : commitMode === 'staged'
                  ? `提交已暂存到 ${status.branch || '当前分支'}${checked.size > 0 ? ` (${checked.size})` : ''}`
                  : `提交到 ${status.branch || '当前分支'}${checked.size > 0 ? ` (${checked.size})` : ''}`}
            </button>
          </div>
        </>
      )}
    </GitModal>
  );
}

// ── 冲突面板 ───────────────────────────────────────────────────────────────


/**
 * 合并冲突面板。
 *
 * 老大定案（重点，别做成整份二选一）：
 *   - 冲突时先不建新节点，正方框圈住两个分支末端
 *   - 点框里空白弹冲突说明：哪两个分支、哪些文件、两边分别改了什么
 *   - **逐处选 A、选 B 或自己改**，不默认整份文件全选一边
 *   - 都解决了再点「完成合并」，这时才长出实心节点；也可「取消合并」回到拖拽前
 */
export function ConflictDrawer({
  repo,
  source,
  target,
  conflicted,
  actor,
  onClose,
  onResolved,
  onNotify,
}: {
  repo: string;
  source: string;
  target: string;
  conflicted: string[];
  /** 完成合并要带成员身份（跟提交一个口径）；没有就不给点 */
  actor?: PanelActor;
  onClose: () => void;
  onResolved: () => void;
  onNotify: (msg: string) => void;
}) {
  const [fileIdx, setFileIdx] = useState(0);
  /**
   * 冲突文件的**整份文本**切出来的段（普通文本 + 冲突段）。
   *
   * ⚠️ 2026-12-10 复审抓到的真问题：原来只看 diff 解析冲突块、只把冲突块拼起来交回去，
   *    未冲突行（文件头、中间无关代码）**全丢了**。现在按整份文本切段，
   *    普通文本原样保留，只替换冲突标记段。
   */
  const [segments, setSegments] = useState<ConflictSegment[]>([]);
  /** 文件被截断 / 是二进制 ⇒ 不能拿这份内容写回，禁止「自己改」整份提交 */
  const [unwriteable, setUnwriteable] = useState<string | null>(null);
  const [choices, setChoices] = useState<Record<number, 'ours' | 'theirs' | 'manual'>>({});
  const [manualText, setManualText] = useState<Record<number, string>>({});
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  // ⚠️ 2026-12-09 补：逐文件 resolve 只是把文件暂存，仓库还停在 MERGING。
  // 全解完要再走一次「完成合并」才会真的产生合并提交（才长出那颗汇合节点）。
  // 恢复进来的会话可能「文件已全解、只差点完成合并」—— 不能要求先解文件
  const [allFilesDone, setAllFilesDone] = useState(conflicted.length === 0);

  const currentFile = conflicted[fileIdx] ?? null;

  // 读当前冲突文件的**全文**，按冲突标记切段
  useEffect(() => {
    if (!currentFile) return;
    let cancelled = false;
    setLoading(true);
    setError(null);
    setUnwriteable(null);
    setChoices({});
    setManualText({});
    void (async () => {
      const res = await fetchGitFile(repo, currentFile);
      if (cancelled) return;
      setLoading(false);
      if (!res.ok || !res.file) {
        setError(res.error ?? '读冲突文件失败');
        return;
      }
      if (res.file.binary) {
        setError('这个文件是二进制，没法逐处选；请用「整份选这边」或自己改文件后从命令行 add。');
        return;
      }
      if (res.file.truncated) {
        // 截断的内容写回去会丢内容 —— 明说，不让用户踩
        setUnwriteable('文件太大，只读了前一部分，不能整份写回。请用命令行处理这个文件。');
        setSegments([]);
        return;
      }
      const split = splitConflictText(res.file.content);
      setSegments(split.segments);
    })();
    return () => {
      cancelled = true;
    };
  }, [repo, currentFile]);

  /** 渲染用的冲突段（复制一份带 index/ours/theirs，保持原 UI 形状） */
  const hunks = segments.filter((s): s is Extract<ConflictSegment, { kind: 'hunk' }> => s.kind === 'hunk');
  const allChosen = hunks.length > 0 && unchosenHunks(segments, choices).length === 0;

  /**
   * 面板是不是以「完成合并 / 取消合并」收尾的。
   *
   * ⚠️ 2026-12-10 R2 复审：关闭面板**不能静默留下合并中状态** ——
   * 仓库还停在 MERGING，用户以为没事了。
   */
  const finishedRef = useRef(false);

  /** 关闭面板：没走「完成/取消」就如实说清仓库还在合并中、怎么回来。 */
  const closeWithNotice = () => {
    if (!finishedRef.current) {
      onNotify(
        '已关闭冲突面板。仓库仍停在合并中 —— 刷新页面会重新打开这个面板，也可以在里面点「取消合并」回到合并前。',
      );
    }
    onClose();
  };

  const resolveFile = async () => {
    if (!currentFile || !allChosen) return;
    // ⚠️ 拼的是**整份文件**：普通文本段原样保留，只把冲突段替换成选中的内容。
    const content = applyConflictChoices(segments, choices, manualText);
    setWorking(true);
    const res = await resolveGitMerge(repo, currentFile, 'manual', content);
    setWorking(false);
    if (!res.ok) {
      onNotify(`解决 ${currentFile} 失败：${res.error ?? '未知错误'}`);
      return;
    }
    onNotify(`已解决 ${currentFile}`);
    // ⚠️ 2026-12-10 R2 复审：按**后端返回的剩余文件**推进，不按本地序号 +1 ——
    //    用户乱序点开文件（或某个文件在别处解过）时会漏文件，
    //    最后点「完成合并」后端还会因为「还剩冲突」而失败，用户以为按钮坏了。
    const remaining = res.result?.remaining ?? [];
    if (remaining.length === 0) {
      // 这里只是「所有文件都暂存好了」，合并还没完成 —— 下面按钮变成「完成合并」
      setAllFilesDone(true);
    } else {
      const nextIdx = conflicted.findIndex((f) => f === remaining[0]);
      setFileIdx(nextIdx >= 0 ? nextIdx : 0);
      if (nextIdx < 0) {
        onNotify(`还剩 ${remaining.length} 个文件没解，其中 ${remaining[0]} 不在原来那份列表里`);
      }
    }
  };

  /** 真正完成合并：`git commit --no-edit`，这时才长出汇合节点。 */
  const finish = async () => {
    if (!actor || working) return;
    setWorking(true);
    const res = await finishGitMerge(repo, actor.id, actor.name);
    setWorking(false);
    if (!res.ok) {
      onNotify(`完成合并失败：${gitErrorText(res.code, res.error)}`);
      return;
    }
    finishedRef.current = true;
    onNotify(`合并完成${res.result?.short ? `（${res.result.short}）` : ''}，未推送`);
    onResolved();
    onClose();
  };

  const abort = async () => {
    setWorking(true);
    const res = await abortGitMerge(repo);
    setWorking(false);
    if (!res.ok) {
      onNotify(`取消合并失败：${res.error ?? '未知错误'}`);
      return;
    }
    if (res.result?.aborted === false) {
      onNotify(res.result.warning || '合并未取消，请检查仓库状态');
      return;
    }
    finishedRef.current = true;
    onNotify(res.result?.warning || '已取消合并');
    onResolved();
    onClose();
  };

  return (
    <GitModal
      title="合并冲突"
      badge="冲突"
      badgeTone="amber"
      subtitle={`${source} → ${target}`}
      onClose={closeWithNotice}
      // ⚠️ 2026-12-10 R3 复审：不许 Esc / 遮罩 / X 隐式关掉 —— 那会把仓库静默留在合并中。
      // 只能走面板里的明确动作：「完成合并」「取消合并」「稍后处理（保持合并状态）」。
      dismissable={false}
    >
      {!actor && <NoIdentityNotice />}

      {/* 文件切换 */}
      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
        {conflicted.map((f, i) => (
          <button
            key={f}
            type="button"
            className={i === fileIdx ? 'primary-btn' : 'ghost-btn'}
            onClick={() => setFileIdx(i)}
            style={{ fontSize: 11.5, padding: '4px 10px', fontFamily: 'var(--font-mono, monospace)' }}
          >
            {f}
          </button>
        ))}
      </div>

      {loading && <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>正在读冲突内容…</div>}
      {error && <div style={{ fontSize: 12.5, color: 'var(--accent-red)' }}>{error}</div>}
      {unwriteable && <div style={{ fontSize: 12.5, color: 'var(--accent-amber)' }}>{unwriteable}</div>}

      {!loading && !error && hunks.length === 0 && (
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
          这个文件里没找到冲突标记（可能已经解决，或后端给的是另一种格式）
        </div>
      )}

      {hunks.map((h) => (
        <div key={h.index} style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <SectionLabel>冲突处 {h.index + 1}</SectionLabel>
          <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 8 }}>
            <button
              type="button"
              className={choices[h.index] === 'ours' ? 'primary-btn' : 'ghost-btn'}
              onClick={() => setChoices((p) => ({ ...p, [h.index]: 'ours' }))}
              style={{ flexDirection: 'column', alignItems: 'flex-start', padding: 8, height: 'auto' }}
            >
              <span style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>留 {target}（这边的）</span>
              <pre className="mono" style={{ margin: 0, fontSize: 10.5, whiteSpace: 'pre-wrap', textAlign: 'left' }}>
                {h.ours || '（空）'}
              </pre>
            </button>
            <button
              type="button"
              className={choices[h.index] === 'theirs' ? 'primary-btn' : 'ghost-btn'}
              onClick={() => setChoices((p) => ({ ...p, [h.index]: 'theirs' }))}
              style={{ flexDirection: 'column', alignItems: 'flex-start', padding: 8, height: 'auto' }}
            >
              <span style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>留 {source}（带进来的）</span>
              <pre className="mono" style={{ margin: 0, fontSize: 10.5, whiteSpace: 'pre-wrap', textAlign: 'left' }}>
                {h.theirs || '（空）'}
              </pre>
            </button>
          </div>
          <button
            type="button"
            className={choices[h.index] === 'manual' ? 'primary-btn' : 'ghost-btn'}
            onClick={() => setChoices((p) => ({ ...p, [h.index]: 'manual' }))}
            style={{ alignSelf: 'flex-start', fontSize: 11.5 }}
          >
            自己改
          </button>
          {choices[h.index] === 'manual' && (
            <textarea
              value={manualText[h.index] ?? ''}
              onChange={(e) => setManualText((p) => ({ ...p, [h.index]: e.target.value }))}
              placeholder="这里填这一处最终要的内容"
              rows={4}
              style={{
                width: '100%',
                padding: 8,
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-input)',
                border: '1px solid var(--border-glass)',
                color: 'var(--text-primary)',
                fontSize: 11.5,
                fontFamily: 'var(--font-mono, monospace)',
                resize: 'vertical',
              }}
            />
          )}
        </div>
      ))}

      {allFilesDone && (
        <Card>
          <div style={{ fontSize: 12, color: 'var(--accent-blue)', fontWeight: 600, marginBottom: 4 }}>
            冲突文件都解完了
          </div>
          <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
            现在只是暂存好了，仓库还停在合并中。点「完成合并」才会真的生成合并提交、画布上才长出那颗汇合节点。
          </div>
        </Card>
      )}

      <div style={{ display: 'flex', gap: 8, marginTop: 'auto' }}>
        <button type="button" className="ghost-btn" disabled={working} onClick={() => void abort()} style={{ flex: 1 }}>
          取消合并
        </button>
        {/* 明确动作：允许先离开面板，但仓库仍保持合并中（不是隐式关闭） */}
        <button type="button" className="ghost-btn" disabled={working} onClick={closeWithNotice} style={{ flex: 1 }}>
          稍后处理
        </button>
        {allFilesDone ? (
          <button
            type="button"
            className="primary-btn"
            disabled={!actor || working}
            aria-busy={working}
            onClick={() => void finish()}
            style={{ flex: 2 }}
          >
            {working ? '完成中…' : '完成合并（不推送）'}
          </button>
        ) : (
          <button
            type="button"
            className="primary-btn"
            disabled={!allChosen || working}
            aria-busy={working}
            onClick={() => void resolveFile()}
            style={{ flex: 2 }}
          >
            {working
              ? '处理中…'
              : fileIdx + 1 < conflicted.length
                ? `解决这个，下一个（${fileIdx + 1}/${conflicted.length}）`
                : '这个文件解决完'}
          </button>
        )}
      </div>
    </GitModal>
  );
}
