import { useCallback, useEffect, useRef, useState } from 'react';
import { FolderOpen, GitBranch, Lock, Plus, RefreshCw, Trash2 } from 'lucide-react';
import {
  addGitWorktree,
  fetchGitWorktrees,
  pickFolder,
  removeGitWorktree,
  type GitErrorCode,
} from '../api/client';
import type { GitWorktree } from '../api/types';
import { GitModal, gitErrorText, type PanelActor } from './GitPanels';

interface GitWorktreePanelProps {
  repo: string;
  repoName: string;
  actor: PanelActor | undefined;
  onClose: () => void;
  onChanged: () => void;
  onNotify: (msg: string) => void;
}

type PanelMode = 'list' | 'add' | 'add-confirm' | 'remove-confirm';

interface PanelNotice {
  tone: 'amber' | 'red';
  text: string;
}

function worktreeErrorText(code?: GitErrorCode, error?: string): string {
  switch (code) {
    case 'worktree-nested':
      return error ? `worktree-nested: ${error}` : 'worktree-nested';
    case 'locked-worktree':
      return error ? `locked-worktree: ${error}` : 'locked-worktree';
    default:
      return gitErrorText(code, error);
  }
}

function slugifyBranchName(branch: string): string {
  return branch
    .trim()
    .replace(/[\\/\s<>:"|?*\u0000-\u001f]+/g, '-')
    .replace(/-+/g, '-')
    .replace(/^[-.]+|[-.]+$/g, '');
}

function joinWorktreePath(parentDir: string, leafName: string): string {
  const parent = parentDir.trim();
  const leaf = leafName.trim().replace(/^[\\/]+/, '');
  if (!parent || !leaf) return '';
  const sep = parent.includes('\\') || /^[A-Za-z]:/.test(parent) ? '\\' : '/';
  const isWinDriveRoot = /^[A-Za-z]:[\\/]*$/.test(parent);
  const isPosixRoot = /^[\\/]+$/.test(parent);
  if (isWinDriveRoot) return `${parent.slice(0, 2)}${sep}${leaf}`;
  if (isPosixRoot) return `${sep}${leaf}`;
  const cleanParent = parent.replace(/[\\/]+$/, '');
  return `${cleanParent}${sep}${leaf}`;
}

const inputStyle: React.CSSProperties = {
  width: '100%',
  minWidth: 0,
  padding: '6px 10px',
  borderRadius: 'var(--radius-sm)',
  background: 'var(--surface-input)',
  border: '1px solid var(--border-glass)',
  color: 'var(--text-primary)',
  fontSize: 12,
  boxSizing: 'border-box',
};

const tagBaseStyle: React.CSSProperties = {
  fontSize: 10,
  lineHeight: '16px',
  padding: '0 6px',
  borderRadius: 'var(--radius-pill)',
  border: '1px solid var(--hairline)',
  background: 'var(--surface-chip)',
  color: 'var(--text-secondary)',
  whiteSpace: 'nowrap',
  flexShrink: 0,
};

function WorktreeTag({
  label,
  tone = 'neutral',
  icon,
}: {
  label: string;
  tone?: 'neutral' | 'blue' | 'amber';
  icon?: React.ReactNode;
}) {
  const style: React.CSSProperties =
    tone === 'blue'
      ? {
          ...tagBaseStyle,
          color: 'var(--accent-blue)',
        }
      : tone === 'amber'
        ? {
            ...tagBaseStyle,
            background: 'var(--accent-amber-soft)',
            borderColor: 'var(--accent-amber)',
            color: 'var(--accent-amber)',
          }
        : tagBaseStyle;

  return (
    <span className="mono" style={{ ...style, display: 'inline-flex', alignItems: 'center', gap: 3 }}>
      {icon}
      {label}
    </span>
  );
}

export function GitWorktreePanel({
  repo,
  repoName,
  actor,
  onClose,
  onChanged,
  onNotify,
}: GitWorktreePanelProps) {
  const [worktrees, setWorktrees] = useState<GitWorktree[]>([]);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [notice, setNotice] = useState<PanelNotice | null>(null);
  const [mode, setMode] = useState<PanelMode>('list');

  const [parentDir, setParentDir] = useState('');
  const [leafDir, setLeafDir] = useState('');
  const [leafEdited, setLeafEdited] = useState(false);
  const [manualPath, setManualPath] = useState('');
  const [pathEdited, setPathEdited] = useState(false);
  const [newBranch, setNewBranch] = useState('');
  const [newFromSha, setNewFromSha] = useState('');
  const [picking, setPicking] = useState(false);
  const [submitting, setSubmitting] = useState(false);

  const [target, setTarget] = useState<GitWorktree | null>(null);
  const [force, setForce] = useState(false);

  const seqRef = useRef(0);

  const loadWorktrees = useCallback(async () => {
    const seq = ++seqRef.current;
    setLoading(true);
    setLoadError(null);
    try {
      const res = await fetchGitWorktrees(repo);
      if (seq !== seqRef.current) return;
      if (!res.ok) {
        setWorktrees([]);
        setLoadError(worktreeErrorText(res.code, res.error));
        return;
      }
      setWorktrees(res.worktrees ?? res.result?.worktrees ?? []);
    } finally {
      if (seq === seqRef.current) setLoading(false);
    }
  }, [repo]);

  useEffect(() => {
    setMode('list');
    setTarget(null);
    setForce(false);
    setNotice(null);
    setParentDir('');
    setLeafDir('');
    setLeafEdited(false);
    setManualPath('');
    setPathEdited(false);
    setNewBranch('');
    setNewFromSha('');
    void loadWorktrees();
  }, [repo, loadWorktrees]);

  const assembledPath = joinWorktreePath(parentDir, leafDir);
  const effectivePath = pathEdited ? manualPath : assembledPath;
  const trimmedPath = effectivePath.trim();
  const trimmedBranch = newBranch.trim();
  const trimmedFromSha = newFromSha.trim();

  async function handlePickParentDir() {
    setPicking(true);
    try {
      const picked = await pickFolder('父目录');
      if (picked) {
        setParentDir(picked);
        setPathEdited(false);
      }
    } catch (e) {
      setNotice({ tone: 'red', text: e instanceof Error ? e.message : String(e) });
    } finally {
      setPicking(false);
    }
  }

  function handleBranchChange(value: string) {
    setNewBranch(value);
    if (!leafEdited) {
      setLeafDir(slugifyBranchName(value));
      setPathEdited(false);
    }
  }

  function handleLeafDirChange(value: string) {
    setLeafDir(value);
    setLeafEdited(value.trim().length > 0);
    setPathEdited(false);
  }

  function handleParentDirChange(value: string) {
    setParentDir(value);
    setPathEdited(false);
  }

  function handleManualPathChange(value: string) {
    setManualPath(value);
    setPathEdited(true);
  }

  function handleEnterAddConfirm() {
    if (!actor || !trimmedPath || !trimmedBranch) return;
    setNotice(null);
    setMode('add-confirm');
  }

  async function handleConfirmAdd() {
    if (!actor || !trimmedPath || !trimmedBranch || submitting) return;
    setSubmitting(true);
    setNotice(null);
    try {
      const res = await addGitWorktree({
        repo,
        path: trimmedPath,
        branch: trimmedBranch,
        fromSha: trimmedFromSha || null,
        confirm: true,
        agentId: actor.id,
        agentName: actor.name,
      });
      if (!res.ok) {
        const msg = worktreeErrorText(res.code, res.error);
        setNotice({ tone: 'red', text: msg });
        onNotify(msg);
        return;
      }
      const attrErr = res.result?.attributionError?.trim();
      if (attrErr) {
        const msg = `Git 操作成功，署名记录失败：${attrErr}`;
        setNotice({ tone: 'amber', text: msg });
        onNotify(msg);
      } else {
        onNotify(`已创建 ${trimmedBranch}`);
      }
      setParentDir('');
      setLeafDir('');
      setLeafEdited(false);
      setManualPath('');
      setPathEdited(false);
      setNewBranch('');
      setNewFromSha('');
      setMode('list');
      await loadWorktrees();
      onChanged();
    } finally {
      setSubmitting(false);
    }
  }

  function handleOpenRemove(wt: GitWorktree) {
    if (wt.main || !actor) return;
    setTarget(wt);
    setForce(false);
    setNotice(null);
    setMode('remove-confirm');
  }

  async function handleConfirmRemove() {
    if (!actor || !target || target.main || submitting) return;
    setSubmitting(true);
    setNotice(null);
    try {
      const res = await removeGitWorktree({
        repo,
        path: target.path,
        force: Boolean(force),
        confirm: true,
        agentId: actor.id,
        agentName: actor.name,
      });
      if (!res.ok) {
        const msg = worktreeErrorText(res.code, res.error);
        setNotice({ tone: 'red', text: msg });
        onNotify(msg);
        return;
      }
      const attrErr = res.result?.attributionError?.trim();
      if (attrErr) {
        const msg = `Git 操作成功，署名记录失败：${attrErr}`;
        setNotice({ tone: 'amber', text: msg });
        onNotify(msg);
      } else {
        onNotify(`已移除 ${target.branch || target.path}`);
      }
      setTarget(null);
      setForce(false);
      setMode('list');
      await loadWorktrees();
      onChanged();
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <GitModal
      title="Worktree"
      subtitle={repoName}
      badge={String(worktrees.length)}
      badgeTone="blue"
      width={420}
      docked
      onClose={onClose}
    >
      <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        {/* Toolbar */}
        {mode === 'list' && (
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              {!actor && <WorktreeTag label="无身份" tone="amber" />}
            </div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              <button
                type="button"
                className="ghost-btn"
                style={{ fontSize: 11.5, padding: '4px 8px' }}
                disabled={loading}
                aria-busy={loading}
                onClick={() => void loadWorktrees()}
              >
                <RefreshCw size={12} strokeWidth={1.8} className={loading ? 'uc-spin' : undefined} aria-hidden />
                刷新
              </button>
              <button
                type="button"
                className="primary-btn"
                style={{ fontSize: 11.5, padding: '4px 10px' }}
                disabled={!actor}
                onClick={() => {
                  setNotice(null);
                  setMode('add');
                }}
              >
                <Plus size={12} strokeWidth={2} aria-hidden />
                新建
              </button>
            </div>
          </div>
        )}

        {/* Notice banner (attributionError or action error) */}
        {notice && (
          <div
            role="alert"
            className="mono"
            style={{
              padding: '8px 10px',
              borderRadius: 'var(--radius-sm)',
              border: `1px solid ${notice.tone === 'amber' ? 'var(--accent-amber)' : 'var(--accent-red-border)'}`,
              background: notice.tone === 'amber' ? 'var(--accent-amber-soft)' : 'var(--accent-red-bg)',
              color: notice.tone === 'amber' ? 'var(--accent-amber)' : 'var(--accent-red)',
              fontSize: 11.5,
              wordBreak: 'break-word',
            }}
          >
            {notice.text}
          </div>
        )}

        {/* List View */}
        {mode === 'list' && (
          <>
            {loadError && (
              <div
                className="mono"
                style={{
                  padding: '8px 10px',
                  borderRadius: 'var(--radius-sm)',
                  border: '1px solid var(--accent-red-border)',
                  background: 'var(--accent-red-bg)',
                  color: 'var(--accent-red)',
                  fontSize: 11.5,
                  wordBreak: 'break-word',
                }}
              >
                {loadError}
              </div>
            )}

            {loading && worktrees.length === 0 && (
              <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '8px 0' }}>
                加载中…
              </div>
            )}

            {!loading && !loadError && worktrees.length === 0 && (
              <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '8px 0' }}>
                无 Worktree
              </div>
            )}

            <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
              {worktrees.map((wt) => (
                <div
                  key={wt.path}
                  style={{
                    display: 'flex',
                    flexDirection: 'column',
                    gap: 6,
                    padding: '8px 10px',
                    borderRadius: 'var(--radius-sm)',
                    background: 'var(--surface-subtle)',
                    border: '1px solid var(--hairline)',
                  }}
                >
                  <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 6 }}>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0, flexWrap: 'wrap' }}>
                      <GitBranch size={12} strokeWidth={1.8} style={{ color: 'var(--text-muted)', flexShrink: 0 }} aria-hidden />
                      <span
                        className="mono"
                        style={{
                          fontSize: 12,
                          fontWeight: 600,
                          color: 'var(--text-primary)',
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                          whiteSpace: 'nowrap',
                        }}
                      >
                        {wt.branch || 'detached'}
                      </span>
                      {wt.sha && (
                        <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                          {wt.sha.slice(0, 7)}
                        </span>
                      )}
                      {wt.main && <WorktreeTag label="main" tone="blue" />}
                      {wt.current && <WorktreeTag label="current" />}
                      {wt.locked && (
                        <WorktreeTag
                          label="locked"
                          tone="amber"
                          icon={<Lock size={9} strokeWidth={2} aria-hidden />}
                        />
                      )}
                      {wt.prunable && <WorktreeTag label="prunable" tone="amber" />}
                      {wt.bare && <WorktreeTag label="bare" />}
                    </div>

                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={wt.main || !actor}
                      style={{
                        fontSize: 11,
                        padding: '2px 8px',
                        flexShrink: 0,
                        opacity: wt.main ? 0.45 : undefined,
                      }}
                      title={wt.main ? 'main' : wt.locked ? 'locked' : '移除'}
                      onClick={() => handleOpenRemove(wt)}
                    >
                      <Trash2 size={11} strokeWidth={1.8} aria-hidden />
                      移除
                    </button>
                  </div>

                  <div
                    className="mono"
                    title={wt.path}
                    style={{
                      fontSize: 11,
                      color: 'var(--text-secondary)',
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                      whiteSpace: 'nowrap',
                    }}
                  >
                    {wt.path}
                  </div>
                </div>
              ))}
            </div>
          </>
        )}

        {/* Add Form (Step 1) */}
        {mode === 'add' && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
              <label className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
                父目录
              </label>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <input
                  className="mono"
                  value={parentDir}
                  onChange={(e) => handleParentDirChange(e.target.value)}
                  placeholder="父目录"
                  aria-label="父目录"
                  style={inputStyle}
                />
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={picking}
                  style={{ flexShrink: 0, fontSize: 11.5, padding: '6px 8px' }}
                  onClick={() => void handlePickParentDir()}
                >
                  <FolderOpen size={12} strokeWidth={1.8} aria-hidden />
                  选父目录
                </button>
              </div>
            </div>

            <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
              <label className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
                新目录名
              </label>
              <input
                className="mono"
                value={leafDir}
                onChange={(e) => handleLeafDirChange(e.target.value)}
                placeholder="新目录名"
                aria-label="新目录名"
                style={inputStyle}
              />
            </div>

            <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
              <label className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
                目标路径
              </label>
              <input
                className="mono"
                value={effectivePath}
                onChange={(e) => handleManualPathChange(e.target.value)}
                placeholder="绝对路径"
                aria-label="Worktree 绝对路径"
                style={inputStyle}
              />
            </div>

            <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
              <label className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
                分支
              </label>
              <input
                className="mono"
                value={newBranch}
                onChange={(e) => handleBranchChange(e.target.value)}
                placeholder="分支名"
                aria-label="分支名"
                style={inputStyle}
              />
            </div>

            <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
              <label className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
                fromSha
              </label>
              <input
                className="mono"
                value={newFromSha}
                onChange={(e) => setNewFromSha(e.target.value)}
                placeholder="SHA（可选）"
                aria-label="fromSha"
                style={inputStyle}
              />
            </div>

            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'flex-end', gap: 8, paddingTop: 4 }}>
              <button
                type="button"
                className="ghost-btn"
                style={{ fontSize: 12, padding: '5px 12px' }}
                onClick={() => {
                  setNotice(null);
                  setMode('list');
                }}
              >
                取消
              </button>
              <button
                type="button"
                className="primary-btn"
                style={{ fontSize: 12, padding: '5px 12px' }}
                disabled={!actor || !trimmedPath || !trimmedBranch}
                onClick={handleEnterAddConfirm}
              >
                下一步
              </button>
            </div>
          </div>
        )}

        {/* Add Confirm (Step 2) */}
        {mode === 'add-confirm' && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            <div
              style={{
                display: 'flex',
                flexDirection: 'column',
                gap: 6,
                padding: '10px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-subtle)',
                border: '1px solid var(--hairline)',
                fontSize: 11.5,
              }}
            >
              <div style={{ display: 'flex', gap: 8 }}>
                <span className="mono" style={{ color: 'var(--text-muted)', width: 52, flexShrink: 0 }}>
                  路径
                </span>
                <span className="mono" style={{ color: 'var(--text-primary)', wordBreak: 'break-all' }}>
                  {trimmedPath}
                </span>
              </div>
              <div style={{ display: 'flex', gap: 8 }}>
                <span className="mono" style={{ color: 'var(--text-muted)', width: 52, flexShrink: 0 }}>
                  分支
                </span>
                <span className="mono" style={{ color: 'var(--text-primary)' }}>
                  {trimmedBranch}
                </span>
              </div>
              <div style={{ display: 'flex', gap: 8 }}>
                <span className="mono" style={{ color: 'var(--text-muted)', width: 52, flexShrink: 0 }}>
                  fromSha
                </span>
                <span className="mono" style={{ color: 'var(--text-primary)' }}>
                  {trimmedFromSha || 'HEAD'}
                </span>
              </div>
            </div>

            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'flex-end', gap: 8 }}>
              <button
                type="button"
                className="ghost-btn"
                style={{ fontSize: 12, padding: '5px 12px' }}
                disabled={submitting}
                onClick={() => setMode('add')}
              >
                返回
              </button>
              <button
                type="button"
                className="primary-btn"
                style={{ fontSize: 12, padding: '5px 12px' }}
                disabled={submitting || !actor}
                aria-busy={submitting}
                onClick={() => void handleConfirmAdd()}
              >
                {submitting ? '创建中…' : '确认创建'}
              </button>
            </div>
          </div>
        )}

        {/* Remove Confirm (Step 2) */}
        {mode === 'remove-confirm' && target && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            <div
              style={{
                display: 'flex',
                flexDirection: 'column',
                gap: 6,
                padding: '10px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-subtle)',
                border: '1px solid var(--hairline)',
                fontSize: 11.5,
              }}
            >
              <div style={{ display: 'flex', gap: 8 }}>
                <span className="mono" style={{ color: 'var(--text-muted)', width: 42, flexShrink: 0 }}>
                  分支
                </span>
                <span className="mono" style={{ color: 'var(--text-primary)' }}>
                  {target.branch || 'detached'}
                </span>
                {target.main && <WorktreeTag label="main" tone="blue" />}
                {target.locked && (
                  <WorktreeTag
                    label="locked"
                    tone="amber"
                    icon={<Lock size={9} strokeWidth={2} aria-hidden />}
                  />
                )}
                {target.prunable && <WorktreeTag label="prunable" tone="amber" />}
              </div>
              <div style={{ display: 'flex', gap: 8 }}>
                <span className="mono" style={{ color: 'var(--text-muted)', width: 42, flexShrink: 0 }}>
                  路径
                </span>
                <span className="mono" style={{ color: 'var(--text-primary)', wordBreak: 'break-all' }}>
                  {target.path}
                </span>
              </div>
            </div>

            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 8,
                padding: '4px 2px',
              }}
            >
              <span
                id="uc-wt-force"
                className="mono"
                style={{
                  fontSize: 12,
                  color: force ? 'var(--accent-amber)' : 'var(--text-secondary)',
                }}
              >
                force
              </span>
              <button
                type="button"
                className="toggle-switch"
                role="switch"
                aria-checked={force}
                aria-labelledby="uc-wt-force"
                data-checked={force}
                disabled={submitting}
                onClick={() => setForce((prev) => !prev)}
              />
            </div>

            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'flex-end', gap: 8 }}>
              <button
                type="button"
                className="ghost-btn"
                style={{ fontSize: 12, padding: '5px 12px' }}
                disabled={submitting}
                onClick={() => {
                  setTarget(null);
                  setForce(false);
                  setNotice(null);
                  setMode('list');
                }}
              >
                取消
              </button>
              <button
                type="button"
                className="primary-btn"
                style={{
                  fontSize: 12,
                  padding: '5px 12px',
                  ...(force
                    ? {
                        background: 'var(--accent-amber)',
                        borderColor: 'var(--accent-amber)',
                      }
                    : null),
                }}
                disabled={submitting || !actor || target.main}
                aria-busy={submitting}
                onClick={() => void handleConfirmRemove()}
              >
                {submitting ? '移除中…' : '确认移除'}
              </button>
            </div>
          </div>
        )}
      </div>
    </GitModal>
  );
}
