import { useEffect, useRef, useState } from 'react';
import { createGitBranch, fetchGitRemote, previewGitPush, pullGit, pushGit, rollbackGitCommit } from '../../api/client';
import type { GitBranchStatus } from '../../api/types';
import { useExitClose } from '../../hooks/usePresence';
import { gitErrorText } from './gitPanelUtils';
import { type PanelActor, NoIdentityNotice, GitModal, Card } from './GitPanelShared';

/**
 * ⚠️ CancelMergeModal 已删（dot #4653 / #4709）。
 * 它原来挂在「点冲突框里空白处」这条路上，方框整块废除后零调用。
 * 取消合并现在在 ConflictDrawer 里点「取消合并」按钮（那里已经调 abortGitMerge）。
 */

// ── 建分支 ─────────────────────────────────────────────────────────────────

/**
 * 拖出分支松手后的**居中弹窗**（老大 2026-12-09 定案）。
 *
 * 内容就三样：标题「确定新建分支」、分支名输入框、取消 / 确定。
 * 没填分支名时「确定」是灰的（`button:disabled` 全局就是 0.45 透明度 + not-allowed）。
 *
 * 壳照抄前端已有的居中弹窗（MediaPage 的扫码/确认弹窗、QuickStartModal）：
 * `var(--backdrop-scrim)` + `backdropFilter: blur()` + `glass-island-strong` + `ghost-btn` / `primary-btn`。
 */
export function BranchCreateModal({
  repo,
  fromSha,
  actor,
  onClose,
  onCreated,
  onNotify,
}: {
  repo: string;
  fromSha: string;
  actor?: PanelActor;
  onClose: () => void;
  onCreated: () => void;
  onNotify: (msg: string) => void;
}) {
  const [name, setName] = useState('');
  const [working, setWorking] = useState(false);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const { closing, requestClose: handleClose } = useExitClose(onClose);

  useEffect(() => {
    inputRef.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !working) handleClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [working, handleClose]);

  const canConfirm = name.trim().length > 0 && !!actor && !working;

  const submit = async () => {
    if (!canConfirm || !actor) return;
    setWorking(true);
    // 只创建，不切过去 —— 切分支走右键节点菜单
    const res = await createGitBranch(repo, fromSha, name.trim(), false, actor.id, actor.name);
    setWorking(false);
    if (!res.ok) {
      onNotify(`建分支失败：${gitErrorText(res.code, res.error)}`);
      return;
    }
    onNotify(`已建分支 ${name.trim()}（还没有自己的提交，先是虚化的）`);
    onCreated();
    handleClose();
  };

  return (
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
        aria-label="确定新建分支"
        onClick={(e) => e.stopPropagation()}
        style={{ width: 340, padding: 20, display: 'flex', flexDirection: 'column', gap: 14 }}
      >
        <div style={{ fontWeight: 600, fontSize: 13.5, color: 'var(--text-primary)' }}>确定新建分支</div>
        <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
          从 {fromSha.slice(0, 7)} 拉出
        </div>

        {!actor && <NoIdentityNotice />}

        <input
          ref={inputRef}
          className="mono"
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="分支名"
          onKeyDown={(e) => {
            if (e.key === 'Enter') void submit();
          }}
          style={{
            width: '100%',
            padding: '6px 10px',
            borderRadius: 'var(--radius-sm)',
            background: 'var(--surface-input)',
            border: '1px solid var(--border-glass)',
            fontSize: 12.5,
          }}
        />

        <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
          <button type="button" className="ghost-btn" onClick={handleClose}>
            取消
          </button>
          <button
            type="button"
            className="primary-btn"
            disabled={!canConfirm}
            aria-busy={working}
            onClick={() => void submit()}
          >
            {working ? '创建中…' : '确定'}
          </button>
        </div>
      </div>
    </div>
  );
}

// ── 同步：fetch / pull / push ─────────────────────────────────────────────

/**
 * 同步面板：把三件事分开。
 *
 * 老大定案：
 *   - 自动刷新只更新画布，不碰手头文件
 *   - 「拉取」才把远端改动带回本地；分叉时先告知，走合并流程，不偷偷改历史
 *   - 「推送」先写清往哪个仓库、哪条分支、推几笔，确认才发；被拒说明原因，**不自动强推**
 */
export function SyncDrawer({
  repo,
  branch,
  status = null,
  statusError = null,
  remote = 'origin',
  noRemote = false,
  actor,
  pushEnabled = true,
  pushDisabledReason,
  onClose,
  onDone,
  onNotify,
}: {
  repo: string;
  branch: string;
  /**
   * **所选分支自己**的状态（`/api/branch/status`）。
   *
   * ⚠️ 定案 #4767①：原来拿页面当前分支的 `git status` 顶替，右键推别的分支时
   * ahead/behind/上游全是别人的。null = 还没读到 / 读失败 —— 这时**不让推**。
   */
  status?: GitBranchStatus | null;
  statusError?: string | null;
  /** 真实远端名（来自 `git remote`；不传就 origin）。⚠️ 不能写死 */
  remote?: string;
  /** 这个仓库一个远端都没有 —— 不能确认推送 */
  noRemote?: boolean;
  actor?: PanelActor;
  /** 未登录或断网时为 false —— 推送要凭据（#4720「离线/未登录禁用」） */
  pushEnabled?: boolean;
  pushDisabledReason?: string;
  onClose: () => void;
  onDone: () => void;
  onNotify: (msg: string) => void;
}) {
  const [working, setWorking] = useState<'fetch' | 'pull' | 'push' | null>(null);
  const [diverged, setDiverged] = useState<{ ahead: number; behind: number } | null>(null);

  // ⚠️ 首次推送的判据是「没有上游但本地有提交」：无上游时 ahead 恒 0，
  //    只看 ahead === 0 会**永远推不了新分支**（R2 复审抓到的真问题）。
  // ⚠️ 首次推送的判据与后端推送计划**同源**（#4777①）：用接口给的 firstPush，
  //    不要在本地另算一套（「配了上游但远端还没有这条引用」两边会打架）。
  const firstPush = status?.firstPush === true;

  // 状态读不到就不给推：数字都没有，凭什么让人确认
  const canPush = pushEnabled && !noRemote && !!status && (status.ahead > 0 || firstPush);
  // 预览/确认都指向这条分支与这个远端，不靠「当前浏览的节点」推断
  const remoteName = remote || 'origin';
  /** 远端那边这条分支的名字（异名上游时跟本地名不同） */
  const remoteBranch = status?.upstreamBranch ?? branch;
  // 首次推送时「笔数」算不清（无上游就没有可比的基线）—— 不显示虚高数字
  const pushLabel = firstPush
    ? `首次推送 ${branch} 到 ${remoteName}/${remoteBranch}`
    : `推送 ${status?.ahead ?? 0} 笔到 ${remoteName}/${remoteBranch}`;
  /** 拉取只作用于**当前分支** —— 面板里选的是别的分支就别让人误拉当前分支 */
  const pullBlockedReason =
    status && !status.current
      ? `这条面板说的是 ${branch}，拉取只会动当前分支。先在画布上切到 ${branch} 再拉。`
      : null;
  /** 推送的二次确认（#4720「写入需二次确认」）：点了「推送」先出确认条，确认了才真推 */
  const [confirmPush, setConfirmPush] = useState(false);
  /**
   * 推送预览（定案 #4759）：点「推送」先 dryRun 看要推什么，确认后才是真写。
   * 预览结果同时用于**绑定确认**（#4767①）：head / 目标分支对不上就重来。
   */
  const [pushPreview, setPushPreview] = useState<{
    head: string;
    branch: string;
    targetBranch: string;
    remote: string;
    shas: string[];
    total: number;
    truncated: boolean;
    firstPush: boolean;
    uncommitted: boolean;
  } | null>(null);
  const [previewing, setPreviewing] = useState(false);
  const previewSeqRef = useRef(0);

  // ⚠️ #4777①：切仓库/切分支/换远端之后，旧预览就不再是「用户看过的那一份」——
  // 直接丢掉，避免拿上一份基线去确认下一份推送。
  useEffect(() => {
    previewSeqRef.current += 1;
    setPreviewing(false);
    setPushPreview(null);
    setConfirmPush(false);
  }, [repo, branch, remoteName]);

  const doFetch = async () => {
    setWorking('fetch');
    const res = await fetchGitRemote(repo, remoteName);
    setWorking(null);
    if (!res.ok) {
      onNotify(`刷新远端失败：${res.error ?? '未知错误'}`);
      return;
    }
    onNotify(res.result?.updated ? '远端有更新，画布已刷新（没碰你的文件）' : '远端没变化');
    onDone();
  };

  const doPull = async () => {
    if (!actor) return;
    if (pullBlockedReason) {
      onNotify(pullBlockedReason);
      return;
    }
    setWorking('pull');
    const res = await pullGit(repo, actor.id, actor.name, remoteName);
    setWorking(null);
    if (res.code === 'diverged' && res.diverged) {
      setDiverged({ ahead: res.diverged.ahead, behind: res.diverged.behind });
      return;
    }
    if (!res.ok) {
      onNotify(`拉取失败：${res.error ?? '未知错误'}`);
      return;
    }
    onNotify(res.result?.fastForward ? '已快进到远端（没改历史）' : '已是最新');
    onDone();
    onClose();
  };

  const doPush = async () => {
    if (!actor) return;
    setWorking('push');
    // ⚠️ 第六个参数是「已确认」—— 不传 true 后端会直接拒（need-confirm）。
    // 第七个参数把**预览到的完整目标**带上（分支 / 远端 / 远端分支 / HEAD），
    // 后端核不上就报 stale-preview，不硬推（#4767① / #4777①）。
    const res = await pushGit(repo, actor.id, actor.name, remoteName, branch, true, {
      head: pushPreview?.head,
      branch: pushPreview?.branch,
      remote: pushPreview?.remote,
      targetBranch: pushPreview?.targetBranch,
    });
    setWorking(null);
    setConfirmPush(false);
    if (!res.ok) {
      // ⚠️ 被拒只说明原因，不自动强推；预览过期 / 没有基线都要让用户重看一遍
      if (res.code === 'stale-preview' || res.code === 'need-preview') {
        setPushPreview(null);
        onNotify(
          res.code === 'need-preview'
            ? '这次推送没有预览基线，先点「推送」预览一遍再确认。'
            : `预览过期了：${res.error ?? '本地又变了'}。重新点「推送」看一遍。`,
        );
        return;
      }
      onNotify(
        res.code === 'push-rejected'
          ? `推送被拒：${res.error ?? '远端有新提交'}。先拉取再推，不会替你强推。`
          : `推送失败：${res.error ?? '未知错误'}`,
      );
      return;
    }
    const n = res.result?.shas?.length ?? 0;
    const total = res.result?.total ?? n;
    const shown = res.result?.truncated ? `（列出前 ${n} 笔，共 ${total} 笔）` : '';
    onNotify(
      `已推 ${total} 笔到 ${remoteName}/${res.result?.targetBranch ?? remoteBranch}${shown}` +
        (res.uncommitted ? '（工作区还有未提交改动，没推上去）' : ''),
    );
    onDone();
    onClose();
  };

  return (
    <GitModal title="与远端同步" badge={branch} subtitle={repo} onClose={onClose}>
      {!actor && <NoIdentityNotice />}
      <Card>
        {status ? (
          <div style={{ fontSize: 12, color: 'var(--text-secondary)', display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
            <span>
              领先 {status.ahead} · 落后 {status.behind}
              {status.upstream ? ` · ${status.upstream}` : ' · 无上游'}
            </span>
            {!status.current && (
              <span className="git-meta-pill" title={`当前选中的是 ${branch}，并非当前检出分支`}>
                非当前分支
              </span>
            )}
          </div>
        ) : (
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
            {statusError ? `读取失败：${statusError}` : '正在读取同步状态…'}
          </div>
        )}
      </Card>

      <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
        <button
          type="button"
          className="ghost-btn"
          disabled={working !== null}
          title="仅更新远端引用并刷新画布，不改动本地工作区文件"
          onClick={() => void doFetch()}
        >
          {working === 'fetch' ? '刷新中…' : '刷新远端'}
        </button>
        <button
          type="button"
          className="ghost-btn"
          disabled={!actor || working !== null || !!pullBlockedReason}
          title={pullBlockedReason ?? '拉取远端改动到本地当前分支'}
          onClick={() => void doPull()}
        >
          {working === 'pull' ? '拉取中…' : '拉取'}
        </button>
        <button
          type="button"
          className="primary-btn"
          disabled={!actor || working !== null || previewing || !canPush}
          aria-busy={previewing || working === 'push'}
          title={pushEnabled ? '推送前先预览提交清单，被拒时不自动强推' : (pushDisabledReason ?? '未登录或离线，无法推送')}
          onClick={() => {
            if (!actor || previewing) return;
            const seq = ++previewSeqRef.current;
            setPreviewing(true);
            void (async () => {
              const r = await previewGitPush(repo, actor.id, actor.name, remoteName, branch);
              if (seq !== previewSeqRef.current) return;
              setPreviewing(false);
              if (!r.ok || !r.result) {
                onNotify(`预览推送失败：${r.error ?? '未知错误'}`);
                return;
              }
              setPushPreview({
                head: r.result.head,
                branch: r.result.branch,
                targetBranch: r.result.targetBranch,
                remote: r.result.remote,
                shas: r.result.shas,
                total: r.result.total,
                truncated: r.result.truncated,
                firstPush: r.result.firstPush,
                uncommitted: r.result.uncommitted,
              });
              setConfirmPush(true);
            })();
          }}
        >
          {previewing ? '预览中…' : working === 'push' ? '推送中…' : pushLabel}
        </button>
      </div>

      {noRemote && (
        <div style={{ fontSize: 11.5, color: 'var(--accent-amber)' }} title="请先为仓库配置 git remote">
          未配置远端仓库
        </div>
      )}

      {!pushEnabled && (
        <div style={{ fontSize: 11.5, color: 'var(--accent-amber)' }}>
          {pushDisabledReason ?? '未登录或离线，无法推送'}
        </div>
      )}

      {/* 二次确认：推的是已提交内容，未提交的不带走 */}
      {confirmPush && (
        <div className="enter-swap">
        <Card>
          <div style={{ fontSize: 12, color: 'var(--text-primary)', marginBottom: 8 }}>
            {/* 笔数用预览拿到的真实提交列表，不用本地估算（定案 #4759）
                异名上游要说清推到哪条远端分支（#4767①） */}
            {pushPreview
              ? pushPreview.firstPush
                ? `确认把 ${branch} 整条分支推送到 ${pushPreview.remote}/${pushPreview.targetBranch} 并建立上游？共 ${pushPreview.total} 个提交${
                    pushPreview.truncated ? `（列表只显示前 ${pushPreview.shas.length} 个）` : ''
                  }。`
                : `确认把 ${pushPreview.total} 笔已提交的改动推到 ${pushPreview.remote}/${pushPreview.targetBranch}？${
                    pushPreview.truncated ? `（列表只显示前 ${pushPreview.shas.length} 笔）` : ''
                  }`
              : `确认推送到 ${remoteName}/${remoteBranch}？`}
          </div>
          {pushPreview?.uncommitted && (
            <div style={{ fontSize: 11.5, color: 'var(--accent-amber)', marginBottom: 8 }}>
              工作区还有未提交的改动 —— 这次只推已提交的内容。
            </div>
          )}
          {/* 真实提交清单（#4777①）：不能只报个数，用户要能看见推的是哪几笔 */}
          {pushPreview && pushPreview.shas.length > 0 && (
            <div
              className="mono"
              style={{
                fontSize: 10.5,
                color: 'var(--text-secondary)',
                maxHeight: 96,
                overflowY: 'auto',
                marginBottom: 8,
                lineHeight: 1.6,
              }}
            >
              {pushPreview.shas.slice(0, 20).map((s) => (
                <div key={s}>{s.slice(0, 7)}</div>
              ))}
              {pushPreview.shas.length > 20 && (
                <div style={{ color: 'var(--text-muted)' }}>
                  … 列表里还有 {pushPreview.shas.length - 20} 笔
                </div>
              )}
            </div>
          )}
          <div style={{ display: 'flex', gap: 8 }}>
            <button
              type="button"
              className="primary-btn"
              disabled={working !== null}
              onClick={() => void doPush()}
            >
              {working === 'push' ? '推送中…' : '确认推送'}
            </button>
            <button
              type="button"
              className="ghost-btn"
              disabled={working !== null}
              onClick={() => {
                setConfirmPush(false);
                setPushPreview(null);
              }}
            >
              取消
            </button>
          </div>
        </Card>
        </div>
      )}

      {diverged && (
        <div className="enter-swap">
          <Card>
            <div style={{ fontSize: 12, color: 'var(--accent-amber)', fontWeight: 600 }}>
              本地领先 {diverged.ahead} · 远端领先 {diverged.behind}
            </div>
            <div style={{ fontSize: 11.5, color: 'var(--text-secondary)', marginTop: 4 }}>
              分支已分叉，可在画布拖动节点合并。
            </div>
          </Card>
        </div>
      )}
    </GitModal>
  );
}

// ── 退回到历史提交（明确区分「生成新提交」与「恢复当时提交」）───────────────

export function RollbackModal({
  repo,
  sha,
  branch,
  actor,
  onClose,
  onDone,
  onNotify,
}: {
  repo: string;
  sha: string;
  branch: string;
  actor?: PanelActor;
  onClose: () => void;
  onDone: () => void;
  onNotify: (msg: string) => void;
}) {
  const [mode, setMode] = useState<'revert' | 'reset'>('revert');
  const [working, setWorking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const short = sha.slice(0, 7);

  const run = async () => {
    if (!actor || working) return;
    setWorking(true);
    setError(null);
    try {
      const res = await rollbackGitCommit(repo, sha, mode, actor.id, actor.name);
      if (!res.ok) {
        setError(gitErrorText(res.code, res.error));
        return;
      }
      if (mode === 'revert') {
        onNotify(`已在 ${branch || '当前分支'} 生成新提交 ${res.result?.short ?? ''}（内容退回至 ${short}，历史保留）`);
      } else {
        onNotify(`已将 ${branch || '当前分支'} 指针恢复至提交 ${short}`);
      }
      onDone();
      onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : '退回请求失败');
    } finally {
      setWorking(false);
    }
  };

  const optionStyle = (active: boolean, danger = false): React.CSSProperties => ({
    width: '100%',
    textAlign: 'left',
    padding: '10px 12px',
    borderRadius: 'var(--radius-sm)',
    background: active ? (danger ? 'var(--accent-red-bg)' : 'var(--surface-chip-active)') : 'var(--surface-subtle)',
    border: `1px solid ${active ? (danger ? 'var(--accent-red)' : 'var(--accent-blue)') : 'var(--hairline)'}`,
    cursor: 'pointer',
    display: 'flex',
    flexDirection: 'column',
    gap: 4,
    transition: 'background 150ms ease, border-color 150ms ease, transform 160ms var(--spring)',
  });

  return (
    <GitModal
      title="退回到这次提交"
      badge={short}
      badgeTone={mode === 'reset' ? 'amber' : 'blue'}
      subtitle={`当前分支：${branch || '（未命名）'}`}
      onClose={onClose}
      dismissable={!working}
      width={460}
    >
      {!actor && <NoIdentityNotice />}
      <div style={{ fontSize: 12, color: 'var(--text-secondary)', lineHeight: 1.55 }}>
        目标提交：<span className="mono" style={{ color: 'var(--text-primary)' }}>{sha}</span>
      </div>

      <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
        <button
          type="button"
          style={optionStyle(mode === 'revert')}
          onClick={() => setMode('revert')}
          title={`保留当前分支所有历史记录，在末端新增一笔内容与 ${short} 一致的提交（适合已推送分支）`}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', width: '100%', gap: 8 }}>
            <span style={{ fontSize: 12.5, fontWeight: 600, color: 'var(--text-primary)' }}>生成新提交</span>
            <span className="git-meta-pill">保留历史</span>
          </div>
        </button>

        <button
          type="button"
          style={optionStyle(mode === 'reset', true)}
          onClick={() => setMode('reset')}
          title={`将 ${branch || '当前分支'} 直接重置到 ${short}（git reset --hard），之后的提交不再留在分支线上`}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', width: '100%', gap: 8 }}>
            <span style={{ fontSize: 12.5, fontWeight: 600, color: mode === 'reset' ? 'var(--accent-red)' : 'var(--text-primary)' }}>
              重置分支指针
            </span>
            <span className="git-meta-pill" style={mode === 'reset' ? { color: 'var(--accent-red)' } : undefined}>
              不可撤销
            </span>
          </div>
        </button>
      </div>

      {error && (
        <div style={{ fontSize: 12, color: 'var(--accent-red)', lineHeight: 1.5 }}>
          {error}
        </div>
      )}

      <div style={{ display: 'flex', gap: 8, marginTop: 4 }}>
        <button type="button" className="ghost-btn" disabled={working} onClick={onClose} style={{ flex: 1 }}>
          取消
        </button>
        <button
          type="button"
          className="primary-btn"
          disabled={!actor || working}
          aria-busy={working}
          onClick={() => void run()}
          style={{
            flex: 2,
            ...(mode === 'reset' ? { background: 'var(--accent-red)', borderColor: 'var(--accent-red)' } : {}),
          }}
        >
          {working
            ? '执行中…'
            : mode === 'revert'
              ? '确认退回'
              : '确认重置'}
        </button>
      </div>
    </GitModal>
  );
}
