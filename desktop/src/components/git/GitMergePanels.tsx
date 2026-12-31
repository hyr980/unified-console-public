import { useEffect, useState } from 'react';
import { fetchGitDiffBetween, fetchGitStatus, cherryPickCommit, mergeGitIntoCommit, previewGitMerge } from '../../api/client';
import { GitDiffStatBadge, GitDiffViewer } from '../GitDiffViewer';
import { mergeOutcomeText } from '../mergeOutcome';
import { useExitClose } from '../../hooks/usePresence';
import { splitPatchByFile, gitErrorText } from './gitPanelUtils';
import { type PanelActor, NoIdentityNotice, mergeIntoSelectedTarget, GitModal, Card } from './GitPanelShared';

// ── 合并确认 ───────────────────────────────────────────────────────────────

/**
 * 合并确认弹窗（拖拽松手后）。
 *
 * 老大定案：松手后先显示「将 A 合入 B」并列出带进去的提交和文件，确认才执行，不自动推送。
 * 落到谁身上谁就是接收方 —— A 拖到 B 就是把 A 合进 B、更新 B、A 不动。
 */
export function MergeConfirmModal({
  repo,
  source,
  target,
  targetSha,
  fromSha,
  actor,
  onClose,
  onMerged,
  onConflict,
  onNotify,
}: {
  repo: string;
  source: string;
  target: string;
  targetSha: string;
  fromSha: string;
  actor?: PanelActor;
  onClose: () => void;
  onMerged: () => void;
  onConflict: (conflicted: string[]) => void;
  onNotify: (msg: string) => void;
}) {
  const [preview, setPreview] = useState<{ commits: number; files: string[]; ff: boolean; upToDate: boolean } | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  // ⚠️ 2026-12-09 补：后端 merge 要求「当前就在 target 分支上」（不替你切）。
  // 所以这里先读当前分支，不在 target 就先 checkout（dirty-worktree 会挡住，不替用户丢改动）。
  const [currentBranch, setCurrentBranch] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      const res = await fetchGitStatus(repo);
      if (cancelled) return;
      setCurrentBranch(res.ok && res.status ? res.status.branch : null);
    })();
    return () => {
      cancelled = true;
    };
  }, [repo]);

  const needCheckout = currentBranch !== null && currentBranch !== target;

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    void (async () => {
      const res = await previewGitMerge(repo, fromSha, target);
      if (cancelled) return;
      setLoading(false);
      if (!res.ok || !res.preview) {
        setError(res.error ?? '读合并预览失败');
        return;
      }
      setPreview({
        commits: res.preview.commits.length,
        files: res.preview.files,
        ff: res.preview.fastForward,
        upToDate: res.preview.alreadyUpToDate,
      });
    })();
    return () => {
      cancelled = true;
    };
  }, [repo, fromSha, target]);

  const copy = async () => {
    if (!actor || working) return;
    setWorking(true);
    const result = await cherryPickCommit(repo, targetSha, fromSha, actor.id, actor.name, target);
    setWorking(false);
    if (result.code === 'merge-conflict' && result.conflicted) {
      onConflict(result.conflicted);
      return;
    }
    if (!result.ok) {
      onNotify(`复制失败：${gitErrorText(result.code, result.error)}`);
      return;
    }
    onNotify(result.result?.cleanupWarning || (result.result?.alreadyApplied
      ? '目标已包含这次改动，未生成新提交'
      : `已复制到 ${target}`));
    onMerged();
    onClose();
  };

  const { closing, requestClose: handleClose } = useExitClose(onClose);

  const confirm = async () => {
    if (!actor || working) return;
    setWorking(true);
    const res = await mergeIntoSelectedTarget(repo, targetSha, fromSha, actor, target);
    setWorking(false);
    if (res.code === 'merge-conflict' && res.conflicted) {
      onConflict(res.conflicted);
      handleClose();
      return;
    }
    if (!res.ok) {
      onNotify(`合并失败：${gitErrorText(res.code, res.error)}`);
      return;
    }
    onNotify(mergeOutcomeText(res.result, source, target));
    onMerged();
    handleClose();
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !working) handleClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [working, handleClose]);

  return (
    // 居中弹窗（老大 2026-12-09：「弹窗问我是否合并然后取消键跟确定键」）。
    // 壳跟前端已有的居中弹窗一致：backdrop-scrim + blur + glass-island-strong + ghost/primary 按钮。
    <div
      className="backdrop-in"
      data-closing={closing || undefined}
      onClick={working ? undefined : handleClose}
      style={{
        position: 'fixed',
        inset: 0,
        background: 'var(--backdrop-scrim)',
        backdropFilter: 'blur(4px)',
        zIndex: 'var(--z-modal)',
        display: 'grid',
        placeItems: 'center',
        pointerEvents: 'auto',
      }}
    >
      <div
        className="glass-island-strong modal-pop"
        role="dialog"
        aria-modal="true"
        aria-label="确认合并"
        onClick={(e) => e.stopPropagation()}
        style={{
          width: 360,
          maxWidth: '92%',
          maxHeight: '80%',
          overflowY: 'auto',
          padding: 20,
          display: 'flex',
          flexDirection: 'column',
          gap: 14,
        }}
      >
        <div style={{ fontWeight: 600, fontSize: 13.5, color: 'var(--text-primary)' }}>合并分支？</div>
        <div style={{ fontSize: 13, color: 'var(--text-primary)' }}>
          将 {source} 合入 {target}
        </div>
        <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>{repo}</div>

        {!actor && <NoIdentityNotice />}
        {needCheckout && (
          <div style={{ fontSize: 11.5, color: 'var(--accent-amber)' }}>
            确认后将切到 {target} 并合并。
          </div>
        )}

        {loading && <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>正在生成合并预览…</div>}
        {error && <div style={{ fontSize: 12, color: 'var(--accent-red)' }}>{error}</div>}

        {/* 老大 2026-12-09：「这种就只有几个字的弹窗也没必要用上那么大页面」——
            原来这里铺了一整列文件清单 + 说明卡，砍成一句话摘要。 */}
        {preview && !loading && (
          <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
            {preview.upToDate
              ? `${target} 已经包含 ${source} 的改动，什么都不会变。`
              : `会带进去 ${preview.commits} 笔提交、动 ${preview.files.length} 个文件${
                  preview.ff ? '（只把标签往前挪，不多画节点）' : '（两边各有新提交，会长一颗汇合节点）'
                }。合并不等于推送。`}
          </div>
        )}

        <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
          <button type="button" className="ghost-btn" disabled={working} onClick={handleClose}>
            取消
          </button>
          <button type="button" className="ghost-btn" disabled={!actor || working} aria-busy={working} onClick={() => void copy()}>
            复制这次改动
          </button>
          <button
            type="button"
            className="primary-btn"
            disabled={!actor || working || !preview || preview.upToDate}
            aria-busy={working}
            onClick={() => void confirm()}
          >
            {working ? '处理中…' : '合并分支'}
          </button>
        </div>
      </div>
    </div>
  );
}

// ── 历史中间点合并（定案 #4750）────────────────────────────────────────────

/**
 * 拖到**历史中间节点**时的确认弹窗。
 *
 * 与「合到分支末端」不同：这里会**另建一条本地分支**（`uc-merge/...`）再合并，
 * 原分支及其后续提交一动不动。在历史提交上直接合并只会得到游离提交，刷新就没了。
 */
export function MergeIntoCommitModal({
  repo,
  source,
  targetSha,
  targetShort,
  fromSha,
  actor,
  onClose,
  onMerged,
  onConflict,
  onNotify,
}: {
  repo: string;
  source: string;
  targetSha: string;
  targetShort: string;
  /** 被拖的那个节点：复制改动时复制这一笔 */
  fromSha: string;
  actor?: PanelActor;
  onClose: () => void;
  onMerged: () => void;
  onConflict: (files: string[]) => void;
  onNotify: (msg: string) => void;
}) {
  const [working, setWorking] = useState(false);

  /** 复制改动：真 cherry-pick，只复制被拖的那一笔（定案 #4752） */
  const pick = async () => {
    if (!actor || working) return;
    setWorking(true);
    const res = await cherryPickCommit(repo, targetSha, fromSha, actor.id, actor.name);
    setWorking(false);
    if (!res.ok) {
      if (res.code === 'merge-conflict' && res.conflicted) {
        onNotify('复制改动有冲突，逐个文件解（解完点「完成合并」提交这一笔）');
        onConflict(res.conflicted);
        return;
      }
      onNotify(`复制改动失败：${gitErrorText(res.code, res.error)}`);
      return;
    }
    if (res.result?.alreadyApplied) {
      onNotify(res.result.cleanupWarning || '目标已包含这次改动，未生成新提交');
      onMerged();
      onClose();
      return;
    }
    const nb = res.result?.newBranch ?? '';
    onNotify(nb ? `已把这一笔复制到新分支 ${nb}（原分支没动）` : '已把这一笔复制过去');
    onMerged();
    onClose();
  };


  const submit = async () => {
    if (!actor || working) return;
    setWorking(true);
    const res = await mergeGitIntoCommit(repo, targetSha, source, actor.id, actor.name);
    setWorking(false);
    if (!res.ok) {
      if (res.code === 'merge-conflict' && res.conflicted) {
        onNotify('合并有冲突，逐个文件解（解完点「完成合并」才会生成新分支上的合并提交）');
        onConflict(res.conflicted);
        return;
      }
      onNotify(`合并失败：${gitErrorText(res.code, res.error)}`);
      return;
    }
    onNotify(mergeOutcomeText(res.result, source, targetShort));
    onMerged();
    onClose();
  };

  return (
    <GitModal
      title="合到历史提交"
      badge="新建分支"
      badgeTone="amber"
      subtitle={`${source} → ${targetShort}`}
      onClose={onClose}
      dismissable={!working}
    >
      {!actor && <NoIdentityNotice />}
      <div
        style={{ fontSize: 12.5, color: 'var(--text-secondary)', lineHeight: 1.5 }}
        title="原分支及后续提交不受影响，不自动推送；若发生冲突可逐处解决或取消"
      >
        将以 <span className="mono" style={{ color: 'var(--text-primary)' }}>{targetShort}</span> 新建本地分支并合入{' '}
        <span className="mono" style={{ color: 'var(--text-primary)' }}>{source}</span>
      </div>

      <div style={{ display: 'flex', gap: 8, marginTop: 'auto' }}>
        <button type="button" className="ghost-btn" disabled={working} onClick={onClose} style={{ flex: 1 }}>
          取消
        </button>
        <button
          type="button"
          className="ghost-btn"
          disabled={!actor || working}
          aria-busy={working}
          onClick={() => void pick()}
          style={{ flex: 1 }}
          title="只复制被拖的那一个提交（真 cherry-pick），不合并整条分支"
        >
          复制改动
        </button>
        <button
          type="button"
          className="primary-btn"
          disabled={!actor || working}
          aria-busy={working}
          onClick={() => void submit()}
          style={{ flex: 2 }}
        >
          {working ? '合并中…' : '新建分支并合并'}
        </button>
      </div>
    </GitModal>
  );
}

// ── Shift 双选：对比 / 合并（#4751）────────────────────────────────────────

/**
 * 按住 Shift 点第二个节点后弹出的对比面板。
 *
 * 只做三件事：看两个提交的差异、把 A 合到 B（走**同一条真链路**：新建本地分支再合并，
 * 不擅自改原分支）、以及「复制改动」（真 cherry-pick，只复制 A 这一笔，同样新建分支）、取消。
 */
export function CompareCommitsModal({
  repo,
  aSha: firstSha,
  bSha: secondSha,
  aLabel: firstLabel,
  bLabel: secondLabel,
  actor,
  canWrite,
  tipsAt,
  onClose,
  onMerged,
  onConflict,
  onNotify,
}: {
  repo: string;
  aSha: string;
  bSha: string;
  /** A 所属分支名或短 SHA（当合并源） */
  aLabel: string;
  bLabel: string;
  actor?: PanelActor;
  canWrite: boolean;
  /** B 那个提交上有哪些本地分支末端（多于一条必须让用户选，#4777③） */
  tipsAt?: (sha: string) => string[];
  onClose: () => void;
  onMerged: () => void;
  onConflict: (files: string[], source: string, target: string) => void;
  onNotify: (msg: string) => void;
}) {
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [diff, setDiff] = useState<{
    files: { path: string; oldPath: string | null; status?: string }[];
    patch: string;
    truncated: boolean;
  } | null>(null);
  const [working, setWorking] = useState(false);
  const [reverse, setReverse] = useState(false);
  const [operation, setOperation] = useState<'compare' | 'merge' | 'copy' | null>(null);
  const [openCompareFile, setOpenCompareFile] = useState<string | null>(null);
  const [aSha, bSha] = reverse ? [secondSha, firstSha] : [firstSha, secondSha];
  const [aLabel, bLabel] = reverse ? [secondLabel, firstLabel] : [firstLabel, secondLabel];
  const bTips = tipsAt ? tipsAt(bSha) : [];
  const [chosenTip, setChosenTip] = useState('');
  const targetBranch = bTips.includes(chosenTip) ? chosenTip : bTips.length === 1 ? bTips[0] : undefined;

  useEffect(() => {
    if (operation !== 'compare') return;
    let cancelled = false;
    setDiff(null);
    setOpenCompareFile(null);
    setLoading(true);
    setError(null);
    void (async () => {
      const r = await fetchGitDiffBetween(repo, aSha, bSha);
      if (cancelled) return;
      setLoading(false);
      if (!r.ok || !r.result) {
        setError(r.error ?? '读差异失败');
        return;
      }
      setDiff({ files: r.result.files, patch: r.result.patch, truncated: r.result.truncated });
    })();
    return () => {
      cancelled = true;
    };
  }, [repo, aSha, bSha, operation]);

  /** 复制改动：真 cherry-pick，只复制 A 这一笔 */
  const pick = async () => {
    if (!canWrite || !actor || working) return;
    setWorking(true);
    const r = await cherryPickCommit(repo, bSha, aSha, actor.id, actor.name, targetBranch);
    setWorking(false);
    if (!r.ok) {
      if (r.code === 'merge-conflict' && r.conflicted) {
        onNotify('复制改动有冲突，逐个文件解（解完点「完成合并」提交这一笔）');
        onConflict(r.conflicted, aLabel, targetBranch || bLabel);
        return;
      }
      onNotify(`复制改动失败：${gitErrorText(r.code, r.error)}`);
      return;
    }
    if (r.result?.alreadyApplied) {
      onNotify(r.result.cleanupWarning || '目标已包含这次改动，未生成新提交');
      onClose();
      return;
    }
    const branch = r.result?.targetBranch ?? r.result?.newBranch ?? '';
    onNotify(
      branch
        ? `已把 ${aLabel} 这一笔复制到 ${branch}`
        : `已把 ${aLabel} 这一笔复制过去`,
    );
    onMerged();
    onClose();
  };

  const merge = async () => {
    if (!canWrite || !actor || working) return;
    // 多条分支同指 B：必须用户先选一条（后端也会拒 ambiguous-target）
    if (bTips.length > 1 && !targetBranch) {
      onNotify(`B 上有 ${bTips.length} 条分支末端（${bTips.join('、')}），先选一条再合`);
      return;
    }
    setWorking(true);
    const r = await mergeIntoSelectedTarget(repo, bSha, aSha, actor, targetBranch);
    setWorking(false);
    if (!r.ok) {
      if (r.code === 'merge-conflict' && r.conflicted) {
        onNotify('合并有冲突，逐个文件解（解完点「完成合并」才生成新分支上的合并提交）');
        onConflict(r.conflicted, aLabel, targetBranch || bLabel);
        return;
      }
      onNotify(`合并失败：${gitErrorText(r.code, r.error)}`);
      return;
    }
    onNotify(mergeOutcomeText(r.result, aLabel, bLabel));
    onMerged();
    onClose();
  };

  return (
    <GitModal
      title={operation === 'compare' ? '对比提交' : operation === 'copy' ? '复制改动' : operation === 'merge' ? '合并分支' : '已选两个提交'}
      width={operation === 'compare' ? 760 : 380}
      dismissable={!working}
      badge={`${aLabel} → ${bLabel}`}
      badgeTone="amber"
      subtitle={repo}
      onClose={onClose}
    >
      {operation !== null && operation !== 'compare' && !actor && <NoIdentityNotice />}
      {operation !== null && (
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <button type="button" className="ghost-btn" disabled={working} onClick={() => setOperation(null)}>
            返回
          </button>
          <button
            type="button"
            className="ghost-btn"
            disabled={working}
            onClick={() => {
              setReverse((value) => !value);
              setChosenTip('');
            }}
          >
            交换方向
          </button>
        </div>
      )}
      {operation === 'compare' && loading && <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>正在读差异…</div>}
      {operation === 'compare' && error && <div style={{ fontSize: 12.5, color: 'var(--accent-red)' }}>{error}</div>}
      {operation === 'compare' && diff && (() => {
        const parsedFiles = splitPatchByFile(diff.patch);
        const totalAdded = parsedFiles.reduce((sum, f) => sum + f.added, 0);
        const totalRemoved = parsedFiles.reduce((sum, f) => sum + f.removed, 0);
        return (
          <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            <Card>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
                <span style={{ fontSize: 12, color: 'var(--text-primary)', fontWeight: 500 }}>
                  {diff.files.length === 0 ? '这两个提交之间没有文件差异' : `共 ${diff.files.length} 个文件不同`}
                </span>
                <GitDiffStatBadge added={totalAdded} removed={totalRemoved} />
              </div>
            </Card>
            {parsedFiles.length > 0 ? (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                {parsedFiles.map((f) => {
                  const isOpen = openCompareFile === f.path || (openCompareFile === null && parsedFiles.length === 1);
                  return (
                    <div key={f.path} className="git-diff-file-card">
                      <button
                        type="button"
                        className="git-diff-file-head mono"
                        aria-expanded={isOpen}
                        onClick={() => setOpenCompareFile(isOpen ? '__none__' : f.path)}
                      >
                        <span style={{ fontSize: 12, flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                          {isOpen ? '▾' : '▸'} {f.path}
                        </span>
                        <GitDiffStatBadge added={f.added} removed={f.removed} />
                      </button>
                      {isOpen && (
                        <div style={{ borderTop: '1px solid var(--hairline)' }}>
                          <GitDiffViewer patch={f.body} hideFileHeader embedded maxHeight="none" />
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            ) : (
              <GitDiffViewer patch={diff.patch} hideFileHeader={false} maxHeight={380} />
            )}
            {diff.truncated && (
              <div style={{ fontSize: 11, color: 'var(--accent-amber)' }}>差异太大，只显示了前一部分</div>
            )}
          </div>
        );
      })()}

      {/* 多条分支同指 B：让用户明确选一条，不替他猜（#4777③） */}
      {(operation === 'merge' || operation === 'copy') && bTips.length > 1 && (
        <Card>
          <div style={{ fontSize: 12, color: 'var(--accent-amber)', marginBottom: 6 }}>
            选择目标分支
          </div>
          <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
            {bTips.map((t) => (
              <button
                key={t}
                type="button"
                className={chosenTip === t ? 'primary-btn' : 'ghost-btn'}
                style={{ fontSize: 11.5, padding: '3px 10px' }}
                disabled={working}
                aria-pressed={chosenTip === t}
                onClick={() => setChosenTip(t)}
              >
                {t}
              </button>
            ))}
          </div>
        </Card>
      )}

      {(operation === 'merge' || operation === 'copy') && (
        <Card>
          <strong>{operation === 'copy' ? '确认复制这次改动' : '确认合并分支'}</strong>
          <p>{aLabel} → {targetBranch || bLabel}</p>
          {!targetBranch && bTips.length === 0 && <p>从目标提交创建本地分支。</p>}
          {targetBranch && <p>必要时会切到 {targetBranch}。</p>}
          <button type="button" className="primary-btn"
            disabled={!canWrite || !actor || working || (bTips.length > 1 && !targetBranch)}
            onClick={() => void (operation === 'copy' ? pick() : merge())}>确认</button>
        </Card>
      )}

      {!operation && (
        <div className="git-compare-actions">
          <button type="button" className="primary-btn" onClick={() => setOperation('compare')}>对比</button>
          <button type="button" className="ghost-btn" disabled={!canWrite}
            title={canWrite ? undefined : '先选择此仓库'} onClick={() => setOperation('merge')}>合并</button>
          <button type="button" className="ghost-btn" disabled={!canWrite}
            title={canWrite ? undefined : '先选择此仓库'} onClick={() => setOperation('copy')}>复制改动</button>
          <button type="button" className="ghost-btn" onClick={onClose}>取消</button>
        </div>
      )}
    </GitModal>
  );
}

// ── 右键「合并到指定提交」（#4751）────────────────────────────────────────

/**
 * 输入目标提交（哈希或分支名），把源分支合到它上面。
 *
 * 走的是与拖拽同一条真链路：目标是分支末端就是那条分支；是历史提交就另建本地分支。
 * 这一步只负责把目标交给后端，判定由后端按真实 Git 状态做（不在这里猜）。
 */
export function MergeToModal({
  repo,
  source,
  actor,
  tipsAt,
  onClose,
  onMerged,
  onConflict,
  onNotify,
}: {
  repo: string;
  source: string;
  actor?: PanelActor;
  /** 某个提交上有哪些本地分支末端（多于一条时必须让用户选，见 #4777③） */
  tipsAt?: (sha: string) => string[];
  onClose: () => void;
  onMerged: () => void;
  /** 冲突时把「目标短 SHA」一起交回去，弹冲突面板要用 */
  onConflict: (files: string[], targetShort: string) => void;
  onNotify: (msg: string) => void;
}) {
  const [target, setTarget] = useState('');
  const [working, setWorking] = useState(false);
  const value = target.trim();
  const tips = value ? tipsAt?.(value) ?? [] : [];
  const needsChoice = tips.length > 1;
  const [chosen, setChosen] = useState('');
  useEffect(() => {
    setChosen('');
  }, [value]);
  const explicit = chosen || (tips.length === 1 ? tips[0] : undefined);
  const canSubmit = !!actor && !!value && !working && (!needsChoice || tips.includes(chosen));

  const submit = async () => {
    if (!canSubmit) return;
    setWorking(true);
    const r = await mergeIntoSelectedTarget(repo, value, source, actor!, explicit);
    setWorking(false);
    if (!r.ok) {
      if (r.code === 'merge-conflict' && r.conflicted) {
        onNotify('合并有冲突，逐个文件解（解完点「完成合并」才生成提交）');
        onConflict(r.conflicted, value.length > 7 ? value.slice(0, 7) : value);
        return;
      }
      onNotify(`合并失败：${gitErrorText(r.code, r.error)}`);
      return;
    }
    onNotify(mergeOutcomeText(r.result, source, value));
    onMerged();
    onClose();
  };

  return (
    <GitModal title="合并到指定提交" dismissable={!working} badge={source} badgeTone="amber" subtitle={repo} onClose={onClose}>
      {!actor && <NoIdentityNotice />}
      <Card>
        <input
          value={target}
          onChange={(e) => setTarget(e.target.value)}
          aria-label="目标提交或分支"
          placeholder="输入目标分支名或提交哈希"
          title={explicit ? `将在 ${explicit} 上合并，必要时自动切换分支` : '合入历史提交时将自动另建本地分支'}
          onKeyDown={(e) => {
            if (e.key === 'Enter') void submit();
          }}
          style={{
            width: '100%',
            padding: '7px 10px',
            borderRadius: 'var(--radius-sm)',
            background: 'var(--surface-input)',
            border: '1px solid var(--border-glass)',
            color: 'var(--text-primary)',
            fontSize: 12.5,
            fontFamily: 'var(--font-mono, monospace)',
          }}
        />
        {/* 多条分支同指这个提交：让用户明确选一条，不替他猜（#4777③） */}
        {needsChoice && (
          <div className="enter-swap" style={{ marginTop: 10 }}>
            <div style={{ fontSize: 12, color: 'var(--accent-amber)', marginBottom: 6 }}>
              选择目标分支
            </div>
            <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
              {tips.map((t) => (
                <button
                  key={t}
                  type="button"
                  className={chosen === t ? 'primary-btn' : 'ghost-btn'}
                  style={{ fontSize: 11.5, padding: '3px 10px' }}
                  onClick={() => setChosen(t)}
                >
                  {t}
                </button>
              ))}
            </div>
          </div>
        )}
      </Card>

      <div style={{ display: 'flex', gap: 8, marginTop: 'auto' }}>
        <button type="button" className="ghost-btn" disabled={working} onClick={onClose} style={{ flex: 1 }}>
          取消
        </button>
        <button
          type="button"
          className="primary-btn"
          disabled={!canSubmit}
          aria-busy={working}
          onClick={() => void submit()}
          style={{ flex: 2 }}
        >
          {working ? '合并中…' : '合并'}
        </button>
      </div>
    </GitModal>
  );
}
