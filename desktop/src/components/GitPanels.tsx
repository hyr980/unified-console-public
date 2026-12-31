import { useEffect, useRef, useState } from 'react';
import { Check, X } from 'lucide-react';
import {
  abortGitMerge,
  checkoutGitBranch,
  commitGit,
  createGitBranch,
  createGitTag,
  discardGitChanges,
  fetchGitBranchStatus,
  fetchGitDiff,
  fetchGitDiffBetween,
  fetchGitFile,
  fetchGitRemote,
  fetchGitShow,
  fetchGitStatus,
  finishGitMerge,
  cherryPickCommit,
  previewGitPush,
  mergeGitIntoCommit,
  previewGitMerge,
  pullGit,
  pushGit,
  resolveGitMerge,
  rollbackGitCommit,
  stashGitPush,
  type GitErrorCode,
} from '../api/client';
import type { GitAttributionBySha, GitBranchStatus, GitShow, GitStatus } from '../api/types';
import { applyConflictChoices, splitConflictText, unchosenHunks, type ConflictSegment } from './conflictText';
import { GitDiffStatBadge, GitDiffViewer } from './GitDiffViewer';
import { mergeOutcomeText } from './mergeOutcome';
import { formatFullTime } from './gitCanvasLayout';
import { copyText } from '../utils/clipboard';
import { useExitClose } from '../hooks/usePresence';

// ── 身份 ───────────────────────────────────────────────────────────────────

/**
 * 操作身份：谁在 UC 里干的这件事。
 *
 * ⚠️ 老大 2026-12-09 定案：UC 里提交/推送必须带成员身份，**没成员卡就提交不了**
 * —— 跟记忆库条目一个口径。身份按「谁绑定了这个仓库路径」认定（GitPage 里算好传进来）。
 * 认不到时这里收到 `undefined`，写按钮要禁用并说明原因，**不能**退化成「操作者未知」
 * —— 「操作者未知」只留给走 UC 外面跑的 git。
 */
export interface PanelActor {
  id: string;
  name: string;
}

/** 缺身份时的说明条 —— 提交/推送/合并/建分支面板共用。 */
function NoIdentityNotice({ pending }: { pending?: boolean }) {
  if (pending) {
    return (
      <div style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '4px 0' }}>
        正在认这个仓库的成员身份…
      </div>
    );
  }
  return (
    <div
      style={{
        padding: 10,
        borderRadius: 'var(--radius-sm)',
        background: 'var(--accent-amber-soft)',
        border: '1px solid var(--accent-amber)',
        fontSize: 11.5,
        color: 'var(--text-primary)',
      }}
    >
      <div style={{ fontWeight: 600, color: 'var(--accent-amber)', marginBottom: 3 }}>
        没有成员卡认领这个仓库，不能提交
      </div>
      <div style={{ color: 'var(--text-secondary)' }}>
        UC 里的提交和推送要带成员身份（跟记忆库条目一样）。去办公室把某个成员绑定到这个工作区，或者确认这个仓库路径在某个成员的工作区里。
      </div>
    </div>
  );
}

async function mergeIntoSelectedTarget(
  repo: string,
  sha: string,
  source: string,
  actor: PanelActor,
  targetBranch?: string,
): ReturnType<typeof mergeGitIntoCommit> {
  if (targetBranch) {
    const current = await fetchGitStatus(repo);
    if (!current.ok || !current.status) return { ok: false, error: current.error || '无法读取工作区状态' };
    if (current.status.branch !== targetBranch) {
      const checkout = await checkoutGitBranch(repo, targetBranch, actor.id, actor.name);
      if (!checkout.ok) return { ok: false, code: checkout.code, error: checkout.error };
    }
  }
  return mergeGitIntoCommit(repo, sha, source, actor.id, actor.name, targetBranch);
}

// ── 通用弹窗外壳 ───────────────────────────────────────────────────────────

interface ModalProps {
  title: string;
  subtitle?: string;
  badge?: string;
  badgeTone?: 'blue' | 'amber';
  onClose: () => void;
  children: React.ReactNode;
}

/**
 * Git 的弹窗外壳：**居中小弹窗**（老大 2026-12-09）。
 *
 * ⚠️ 原来这里是「右侧 420px 整高抽屉」—— 那不是老大说的，是别的 Agent 自己加的，
 * 老大原话：「这种就只有几个字的弹窗也没必要用上那么大页面」。
 * 所以壳换成前端已有的居中弹窗：backdrop-scrim + blur + glass-island-strong，
 * 宽度按内容给（默认 360），高度封顶 80% 自己滚。
 */
export function GitModal({
  title,
  subtitle,
  badge,
  badgeTone = 'blue',
  onClose,
  children,
  width = 360,
  dismissable = true,
  docked = false,
}: ModalProps & { width?: number; docked?: boolean; /** false = 不许 Esc/遮罩/X 隐式关闭（只能走面板里的明确按钮） */ dismissable?: boolean }) {
  const dialogRef = useRef<HTMLDivElement>(null);
  const { closing, requestClose } = useExitClose(onClose, docked ? 180 : 170);
  useEffect(() => {
    if (docked) return;
    const previousFocus = document.activeElement;
    dialogRef.current?.focus();
    return () => {
      if (previousFocus instanceof HTMLElement && previousFocus.isConnected) previousFocus.focus();
    };
  }, [docked]);

  return (
    <div
      className={docked ? undefined : 'backdrop-in'}
      data-git-docked={docked || undefined}
      data-closing={closing || undefined}
      onClick={!docked && dismissable ? requestClose : undefined}
      style={{
        position: 'fixed',
        inset: docked ? '108px 16px 76px auto' : 0,
        width: docked ? 'min(360px, 36vw)' : undefined,
        background: docked ? undefined : 'var(--backdrop-scrim)',
        backdropFilter: docked ? undefined : 'blur(4px)',
        zIndex: 'var(--z-modal)',
        display: 'grid',
        gridTemplateRows: docked ? 'minmax(0, 1fr)' : undefined,
        placeItems: docked ? 'start stretch' : 'center',
        pointerEvents: docked ? 'none' : 'auto',
      }}
    >
      <div
        className={`${docked ? 'glass-island docked-slide-in' : 'glass-island-strong modal-pop'}`}
        data-closing={closing || undefined}
        ref={dialogRef}
        role="dialog"
        aria-modal={!docked}
        aria-label={title}
        tabIndex={-1}
        onKeyDown={(event) => {
          if (event.key === 'Escape') {
            event.stopPropagation();
            if (dismissable) requestClose();
            return;
          }
          if (event.key !== 'Tab' || docked) return;
          const controls = Array.from(event.currentTarget.querySelectorAll<HTMLElement>(
            'button:not(:disabled), input:not(:disabled), textarea:not(:disabled), select:not(:disabled), a[href]',
          )).filter((control) => control.tabIndex >= 0 && control.getClientRects().length > 0);
          const first = controls[0];
          const last = controls.at(-1);
          const active = document.activeElement;
          if (!first || !last) {
            event.preventDefault();
          } else if (event.shiftKey && (active === first || active === event.currentTarget)) {
            event.preventDefault();
            last.focus();
          } else if (!event.shiftKey && active === last) {
            event.preventDefault();
            first.focus();
          }
        }}
        onClick={(e) => e.stopPropagation()}
        style={{
          width: docked ? '100%' : width,
          maxWidth: docked ? undefined : '92%',
          maxHeight: docked ? '100%' : '82%',
          pointerEvents: 'auto',
          display: 'flex',
          flexDirection: 'column',
          borderRadius: 'var(--radius-card)',
          overflow: 'hidden',
        }}
      >
        <header className="git-modal-header">
        <div style={{ minWidth: 0 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            {badge && (
              <span
                className="mono"
                style={{
                  fontSize: 11,
                  padding: '2px 8px',
                  borderRadius: 'var(--radius-pill)',
                  background: badgeTone === 'amber' ? 'var(--accent-amber-soft)' : 'var(--surface-chip)',
                  color: badgeTone === 'amber' ? 'var(--accent-amber)' : 'var(--accent-blue)',
                  border: '1px solid var(--hairline)',
                }}
              >
                {badge}
              </span>
            )}
            <span style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>{title}</span>
          </div>
          {subtitle && (
            <div
              className="mono"
              style={{
                fontSize: 11.5,
                color: 'var(--text-muted)',
                marginTop: 4,
                overflow: 'hidden',
                textOverflow: 'ellipsis',
                whiteSpace: 'nowrap',
              }}
              title={subtitle}
            >
              {subtitle}
            </div>
          )}
        </div>
        <button
          type="button"
          className="icon-btn hit-40"
          aria-label="关闭"
          // 不可隐式关闭时按钮不显示：面板里会给明确的「稍后处理」入口
          style={dismissable ? undefined : { display: 'none' }}
          onClick={requestClose}
        >
          <X size={14} strokeWidth={1.8} />
        </button>
      </header>
      <div className="git-modal-body">
        {children}
      </div>
      </div>
    </div>
  );
}

// ── 提交详情 ───────────────────────────────────────────────────────────────

function SectionLabel({ children }: { children: React.ReactNode }) {
  return <div className="git-section-label">{children}</div>;
}

function Card({ children }: { children: React.ReactNode }) {
  return <div className="git-panel-card">{children}</div>;
}

/**
 * 提交详情抽屉。
 *
 * 老大定案：
 *   - 双击节点打开，不离开画布
 *   - 看提交说明、哪个 Agent 提交／推送、改了哪些文件
 *   - **点某个文件才展开具体差异** —— 不点不加载
 *   - 差异是**跟它提交前的版本比**，不跟现在工作区文件比
 */
export function CreateTagModal({
  repo, sha, actor, onClose, onCreated,
}: {
  repo: string;
  sha: string;
  actor?: PanelActor;
  onClose: () => void;
  onCreated: (name: string) => void;
}) {
  const [name, setName] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [working, setWorking] = useState(false);
  return (
    <GitModal title="添加版本标签" badge={sha.slice(0, 7)} onClose={onClose} dismissable={!working}>
      {!actor && <NoIdentityNotice />}
      <form onSubmit={async (event) => {
        event.preventDefault();
        if (!actor || working || !name.trim()) return;
        setWorking(true);
        setError(null);
        try {
          const result = await createGitTag(repo, sha, name.trim(), actor.id, actor.name);
          if (result.ok) onCreated(name.trim());
          else setError(result.error || '添加标签失败');
        } finally {
          setWorking(false);
        }
      }}>
        <label className="git-tag-field">
          标签名称
          <input className="mono" value={name} placeholder="v0.1.0" disabled={working}
            onChange={(event) => { setName(event.target.value); setError(null); }}
            maxLength={255} autoComplete="off" spellCheck={false} aria-invalid={!!error} />
        </label>
        {error && <p role="alert" className="git-tag-error">{error}</p>}
        <div className="git-tag-actions">
          <button type="button" className="ghost-btn" disabled={working} onClick={onClose}>取消</button>
          <button type="submit" className="primary-btn" disabled={working || !actor || !name.trim()}>
            {working ? '添加中…' : '添加本地标签'}
          </button>
        </div>
      </form>
    </GitModal>
  );
}

export function CommitDetailDrawer({
  repo,
  sha,
  attribution,
  localOnly,
  resolveActorName,
  onClose,
  compact = false,
  onExpand,
  tags,
  onOpenTag,
  onOpenGithub,
}: {
  repo: string;
  sha: string;
  attribution?: GitAttributionBySha;
  localOnly?: boolean;
  /** 名字解析（成员卡当前称呼 → 名字快照）；不传就一律用快照 */
  resolveActorName?: (agentId: string | null | undefined, snapshot: string) => string;
  onClose: () => void;
  compact?: boolean;
  onExpand?: () => void;
  tags?: string[];
  onOpenTag?: (tag: string) => void;
  onOpenGithub?: () => void;
}) {
  const [show, setShow] = useState<GitShow | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [openFile, setOpenFile] = useState<string | null>(null);
  const [copiedSha, setCopiedSha] = useState(false);
  // 合并提交看哪一边：1 = 目标分支那边（默认），2 = 带进来的那边
  const [parent, setParent] = useState<number | undefined>(undefined);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    void (async () => {
      const res = await fetchGitShow(repo, sha, compact ? 1024 : undefined, parent);
      if (cancelled) return;
      setLoading(false);
      if (!res.ok || !res.show) {
        setError(res.error ?? '读改动失败');
        return;
      }
      setShow(res.show);
      setOpenFile(null);
    })();
    return () => {
      cancelled = true;
    };
  }, [repo, sha, parent, compact]);

  // ⚠️ 形状要点（2026-12-10 对齐）：committedBy 是名字字符串，结构化署名在 committed / pushed
  const committed = attribution?.committed ?? null;
  const pushed = attribution?.pushed ?? null;
  const pickName = (actor: typeof committed, fallback?: string): string => {
    const snapshot = actor?.agentName || fallback || '';
    if (!snapshot) return '';
    return resolveActorName ? resolveActorName(actor?.agentId ?? null, snapshot) : snapshot;
  };
  // ⚠️ 没记录时**不要拿兼容字段的「操作者未知」兜底**：那会让「没推过」显示成
  //    「推送：操作者未知」（2026-12-10 R2 复审点名）。没有结构化记录就是 null。
  const committedBy = committed ? pickName(committed, attribution?.committedBy) : null;
  const pushedBy = pushed ? pickName(pushed, attribution?.pushedBy) : null;
  const known = attribution?.known ?? false;

  // 从 patch 里按文件切分（`diff --git a/x b/x` 是分界）
  const files = splitPatchByFile(show?.patch ?? '');

  return (
    <GitModal
      title="提交详情"
      badge={show?.short ?? sha.slice(0, 7)}
      subtitle={show ? formatFullTime(show.date) : undefined}
      onClose={onClose}
      width={compact ? 460 : 660}
      docked={compact}
    >
      {loading && <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>正在读改动…</div>}
      {error && <div style={{ fontSize: 12.5, color: 'var(--accent-red)' }}>{error}</div>}
      {onOpenGithub && <button type="button" className="ghost-btn" onClick={onOpenGithub}>GitHub 概况</button>}
      {!!tags?.length && (
        <div className="git-tag-list" aria-label="版本标签">
          {tags.map((tag) => onOpenTag ? <button key={tag} type="button" className="ghost-btn mono" onClick={() => onOpenTag(tag)}>{tag}</button> : <span key={tag} className="mono">{tag}</span>)}
        </div>
      )}
      {show && !loading && (
        <>
          <Card>
            <div style={{ fontSize: 13, fontWeight: 600, color: 'var(--text-primary)', lineHeight: 1.45 }}>
              {show.subject}
            </div>
            {show.body && (
              <div style={{ fontSize: 12, color: 'var(--text-secondary)', marginTop: 6, whiteSpace: 'pre-wrap', lineHeight: 1.55 }}>
                {show.body}
              </div>
            )}
            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 8,
                marginTop: 10,
                paddingTop: 8,
                borderTop: '1px dashed var(--hairline)',
              }}
            >
              <div className="mono" style={{ overflowWrap: 'anywhere', userSelect: 'text', fontSize: 11, color: 'var(--text-muted)' }}>
                {show.sha}
              </div>
              <button
                type="button"
                className="ghost-btn"
                style={{ flexShrink: 0, fontSize: 11, padding: '2px 8px' }}
                onClick={() => {
                  void copyText(show.sha).then(() => {
                    setCopiedSha(true);
                    window.setTimeout(() => setCopiedSha(false), 1600);
                  }).catch(() => {});
                }}
              >
                {copiedSha ? '已复制' : '复制 SHA'}
              </button>
            </div>
          </Card>

          <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 10 }}>
            <div>
              <SectionLabel>提交者</SectionLabel>
              <Card>
                <div style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                  {show.author || '未知'}
                </div>
                {known && committedBy && (
                  <div style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>
                    UC 署名：{committedBy}
                  </div>
                )}
              </Card>
            </div>
            <div>
              <SectionLabel>推送者</SectionLabel>
              <Card>
                <div style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                  {pushedBy || (localOnly ? '未推送' : '无记录')}
                  {pushed?.at && <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>{formatFullTime(pushed.at)}</div>}
                </div>
              </Card>
            </div>
          </div>

          {!compact && show.merge && (show.parentCount ?? 0) > 1 && (
            <div>
              <SectionLabel>合并提交视角</SectionLabel>
              <div className="segmented" style={{ width: 'fit-content' }}>
                <button
                  type="button"
                  className={`segmented-btn${(show.parent ?? 1) === 1 ? ' active' : ''}`}
                  onClick={() => setParent(1)}
                >
                  带进目标分支的改动
                </button>
                <button
                  type="button"
                  className={`segmented-btn${show.parent === 2 ? ' active' : ''}`}
                  onClick={() => setParent(2)}
                >
                  另一边的改动
                </button>
              </div>
            </div>
          )}

          {compact ? (
            <button type="button" className="ghost-btn" onClick={onExpand}>查看改动</button>
          ) : (
            <>
              <div>
                <SectionLabel>改动文件（{files.length}）</SectionLabel>
                <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                  {files.length === 0 && (
                    <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>这次提交没有文本改动</div>
                  )}
                  {files.map((f) => {
                    const isOpen = openFile === f.path || (openFile === null && files.length === 1);
                    return (
                      <div key={f.path}>
                        <button
                          type="button"
                          className="git-diff-file-btn mono"
                          aria-expanded={isOpen}
                          onClick={() => setOpenFile(isOpen ? '__none__' : f.path)}
                        >
                          <span className="git-diff-file-name">
                            {isOpen ? '▾' : '▸'} {f.path}
                          </span>
                          <GitDiffStatBadge added={f.added} removed={f.removed} />
                        </button>
                        {isOpen && (
                          <GitDiffViewer patch={f.body} hideFileHeader maxHeight={340} />
                        )}
                      </div>
                    );
                  })}
                </div>
              </div>

              {show.truncated && (
                <div className="mono" style={{ fontSize: 11, color: 'var(--accent-amber)' }}>
                  ⚠️ 改动有 {show.totalBytes} 字节，这里只显示前 {show.patch.length} 字节（已截断）
                </div>
              )}
            </>
          )}
        </>
      )}
    </GitModal>
  );
}

/** 按 `diff --git` 把 patch 切成每文件一段，统计增删行数。 */
export function splitPatchByFile(patch: string): Array<{ path: string; body: string; added: number; removed: number }> {
  if (!patch.trim()) return [];
  const out: Array<{ path: string; body: string; added: number; removed: number }> = [];
  const lines = patch.split('\n');
  let current: { path: string; lines: string[]; added: number; removed: number } | null = null;

  for (const line of lines) {
    const m = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
    if (m) {
      if (current) out.push({ path: current.path, body: current.lines.join('\n'), added: current.added, removed: current.removed });
      current = { path: m[2], lines: [line], added: 0, removed: 0 };
      continue;
    }
    if (!current) continue;
    current.lines.push(line);
    if (line.startsWith('+') && !line.startsWith('+++')) current.added += 1;
    else if (line.startsWith('-') && !line.startsWith('---')) current.removed += 1;
  }
  if (current) out.push({ path: current.path, body: current.lines.join('\n'), added: current.added, removed: current.removed });
  return out;
}

// ── 未提交面板 ─────────────────────────────────────────────────────────────

/**
 * 未提交改动面板（虚化节点双击打开）。
 *
 * 老大定案：
 *   - 显示手头改了哪些文件，点文件看增删
 *   - **勾上这次要交的**，填一句提交说明，点「提交」
 *   - 成功后勾过的长成实心节点，没勾的留在下一颗虚化节点里
 *   - 提交不自动推送，**不默认全勾**
 */
export function InlinePush({ repo, branch, actor, remotes, disabledReason, onNotify, onDone }: {
  repo: string; branch: string; actor: PanelActor; remotes: string[];
  disabledReason?: string; onNotify: (text: string) => void; onDone: () => void;
}) {
  const [plan, setPlan] = useState<Awaited<ReturnType<typeof previewGitPush>>['result']>();
  const [busy, setBusy] = useState(false);

  async function run() {
    if (busy || disabledReason) return;
    setBusy(true);
    try {
      if (!plan) {
        const r = await fetchGitBranchStatus(repo, branch);
        const status = r.status;
        if (!r.ok || !status || !status.current || status.branch !== branch)
          return onNotify(r.error || '分支状态已变化，请刷新');
        if (!status.firstPush && !status.ahead) return onNotify('没有待推送的提交');
        const remote = status.upstream?.split('/')[0] || remotes[0];
        if (!remote || !remotes.includes(remote)) return onNotify('未找到目标远端');
        const preview = await previewGitPush(repo, actor.id, actor.name, remote, branch);
        if (!preview.ok || !preview.result || preview.result.remote !== remote || preview.result.branch !== branch)
          return onNotify(preview.error || '推送预览失败');
        setPlan(preview.result);
        return;
      }
      const { head, remote, targetBranch } = plan;
      const result = await pushGit(repo, actor.id, actor.name, remote, branch, true,
        { head, branch, remote, targetBranch });
      setPlan(undefined);
      if (!result.ok) return onNotify(result.error || '推送失败，请重新预览');
      onNotify(`已推送至 ${remote}/${targetBranch}`);
      onDone();
    } catch {
      setPlan(undefined);
      onNotify('请求失败，请刷新仓库状态');
    } finally {
      setBusy(false);
    }
  }

  return plan ? (
    <div className="git-panel-card enter-swap" style={{width:'100%', overflowWrap:'anywhere', fontSize:12}}>
      <strong>{plan.firstPush ? '首次推送 · ' : ''}{branch} → {plan.remote}/{plan.targetBranch} · {plan.total} 笔</strong>
      <div className="mono">{plan.shas.slice(0, 5).map(sha => sha.slice(0, 7)).join(' · ')}{plan.total > 5 && ' …'}</div>
      {plan.uncommitted && <div>不含未提交改动</div>}
      <div style={{display:'flex', gap:6, marginTop:8}}>
        <button type="button" className="ghost-btn" disabled={busy} onClick={() => setPlan(undefined)}>取消</button>
        <button type="button" className="primary-btn" disabled={busy || !!disabledReason} onClick={() => void run()}>
          {busy ? '推送中…' : '确认推送'}
        </button>
      </div>
    </div>
  ) : <button type="button" className="primary-btn" disabled={busy || !!disabledReason}
    title={disabledReason} onClick={() => void run()}>{busy ? '预览中…' : '推送'}</button>;
}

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

/** 错误码 → 给用户看的话。 */
export function gitErrorText(code?: GitErrorCode, error?: string): string {
  switch (code) {
    case 'no-identity':
      return 'UC 里提交/推送要带成员身份 —— 没有成员卡认领这个仓库，所以没执行。';
    case 'dirty-worktree':
      return '有未提交的改动挡住切换 —— 先提交或暂存起来，我不会替你丢改动。';
    case 'not-registered':
      return '这个仓库没登记过。';
    case 'merge-conflict':
      return '合并有冲突。';
    case 'diverged':
      return '本地和远端分叉了。';
    case 'push-rejected':
      return '推送被拒，远端有新提交。';
    case 'need-preview':
      return '没有预览基线 —— 先点「推送」预览要推什么，再确认。';
    case 'stale-preview':
      return '预览之后本地或目标变了，重新预览再确认。';
    case 'ambiguous-target':
      return '这个提交有多条分支末端指向它 —— 明确选一条再合。';
    case 'conflict-pending':
      return '还有一笔合并/复制没解完，先完成或取消它。';
    case 'merge-commit':
      return '这是合并提交，复制它要先指定主线，UC 现在不做这件事。';
    case 'need-internal':
      return '这个操作只接受 UC 自己的请求（本机凭条不对）—— 多半是数据目录和控制面对不上，重启 UC 再试。';
    default:
      return error ?? '未知错误';
  }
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
