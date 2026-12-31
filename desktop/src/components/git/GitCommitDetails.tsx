import { useEffect, useState } from 'react';
import { createGitTag, fetchGitBranchStatus, fetchGitShow, previewGitPush, pushGit } from '../../api/client';
import type { GitAttributionBySha, GitShow } from '../../api/types';
import { GitDiffStatBadge, GitDiffViewer } from '../GitDiffViewer';
import { formatFullTime } from '../gitCanvasLayout';
import { copyText } from '../../utils/clipboard';
import { splitPatchByFile } from './gitPanelUtils';
import { type PanelActor, NoIdentityNotice, GitModal, SectionLabel, Card } from './GitPanelShared';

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
