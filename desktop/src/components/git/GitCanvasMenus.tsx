import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Archive, ArchiveRestore, CheckCircle2, Crosshair, Focus, FolderOpen, FolderPlus, GitBranch, GitMerge, Lock, Radar, RotateCcw, Tag, Trash2, Upload, X } from 'lucide-react';
import { type CanvasRepoBlock } from '../gitCanvasLayout';
import { pickFolder } from '../../api/client';

// ── 空白处右键菜单 ─────────────────────────────────────────────────────────

/**
 * 空白处右键菜单（定案第 1 节）。
 *
 * 五项：新建 Git 仓库、添加已有仓库、扫描本地仓库、定位当前提交、聚焦仓库。
 *
 * 新建 / 添加都先弹**原生文件夹选择器**选位置（定案第 1 节）；选择器调不起来时
 * （插件没注册 / 权限没放行 / 网页版）退回手填输入框 —— 手填入口按 #4701 保留。
 *
 * 新建多一步**确认**（dot #4712「确认后仅在用户选的空目录执行」）：
 * 选完目录先把路径摆出来，用户点「确认新建」才真跑 git init。
 *
 * 「定位当前提交」和「聚焦仓库」都要选仓库：
 *   · 已聚焦 / 已锁定时直接作用于那个仓库，不再展开列表
 *   · 否则展开仓库列表（定案第 1 节「未聚焦且画布有多个仓库时，空白右键『定位当前提交』展开仓库列表」）
 */
function useGitMenuPosition(x: number, y: number) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const menu = ref.current;
    if (!menu) return;
    const update = () => {
      const { width, height } = menu.getBoundingClientRect();
      menu.style.left = `${Math.max(8, Math.min(x, window.innerWidth - width - 8))}px`;
      menu.style.top = `${Math.max(8, Math.min(y, window.innerHeight - height - 8))}px`;
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(menu);
    window.addEventListener('resize', update);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', update);
    };
  }, [x, y]);
  return ref;
}

function navigateGitMenu(event: React.KeyboardEvent<HTMLDivElement>) {
  if (event.target instanceof HTMLInputElement || event.target instanceof HTMLTextAreaElement) return;
  if (!['ArrowUp', 'ArrowDown', 'Home', 'End'].includes(event.key)) return;
  const items = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('button:not(:disabled)'));
  if (!items.length) return;
  event.preventDefault();
  const current = items.indexOf(document.activeElement as HTMLButtonElement);
  const next = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1
    : event.key === 'ArrowDown' ? (current + 1) % items.length
    : (current <= 0 ? items.length - 1 : current - 1);
  items[next]?.focus();
}

export function BlankMenu({
  x,
  y,
  repos,
  locateOnly = false,
  onClose,
  onAdd,
  onCreate,
  onScan,
  onLocate,
  onFocus,
}: {
  x: number;
  y: number;
  repos: Array<{ path: string; name: string }>;
  locateOnly?: boolean;
  onClose: () => void;
  onAdd: (path: string) => void;
  onCreate: (path: string) => void;
  onScan: (root: string) => void;
  onLocate: (repo: string) => void;
  onFocus: (repo: string) => void;
}) {
  const menuRef = useGitMenuPosition(x, y);
  const [sub, setSub] = useState<'locate' | 'focus' | null>(null);
  const [adding, setAdding] = useState(false);
  const [scanning, setScanning] = useState(false);
  const [input, setInput] = useState('');
  /** 选好目录、等着用户确认的新建目标。null = 没在等确认 */
  const [pendingCreate, setPendingCreate] = useState<string | null>(null);
  /** 选择器调不起来时的提示（退到手填） */
  const [pickerNote, setPickerNote] = useState<string | null>(null);

  useEffect(() => {
    const first = menuRef.current?.querySelector<HTMLButtonElement>('button:not(:disabled)');
    first?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    const onDown = () => onClose();
    window.addEventListener('keydown', onKey);
    window.addEventListener('pointerdown', onDown);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('pointerdown', onDown);
    };
  }, [menuRef, onClose]);

  /** 弹原生文件夹选择器；取消返回 null，调不起来抛错（调用方退到手填）。 */
  const pick = async (title: string): Promise<string | null> => pickFolder(title);

  if (locateOnly) {
    return (
      <div ref={menuRef} onKeyDown={navigateGitMenu} className="glass-island-strong git-menu git-locate-menu uc-menu-pop"
        role="menu" aria-label="选择要定位的仓库" onPointerDown={(event) => event.stopPropagation()}>
        <div className="git-menu-header">选择要定位的仓库</div>
        {repos.map((repo) => (
          <button key={repo.path} type="button" role="menuitem" className="uc-menu-item git-menu-item"
            title={repo.path} onClick={() => onLocate(repo.path)}>
            <span className="git-menu-item-main">
              <Crosshair size={13} className="git-menu-icon" />
              <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{repo.name}</span>
            </span>
          </button>
        ))}
      </div>
    );
  }

  return (
    <div
      ref={menuRef}
      onKeyDown={navigateGitMenu}
      className="glass-island-strong git-menu uc-menu-pop"
      role="menu"
      aria-label="画布操作"
      onPointerDown={(e) => e.stopPropagation()}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
      style={{
        position: 'fixed',
        left: x,
        top: y,
        width: 244,
        maxHeight: 'min(360px, calc(100vh - 16px))',
        overflowY: 'auto',
        zIndex: 'var(--z-menu)',
      }}
    >
      <div className="git-menu-header">画布操作</div>
      {/*
        新建 Git 仓库：先弹原生选择器选空目录，再让用户确认（dot #4712）。
        ⚠️ 后端只做最小 git init：目录必须已存在且为空，不覆盖文件、不做首提、不接远端。
      */}
      {pendingCreate === null ? (
        <button
          type="button"
          role="menuitem"
          className="uc-menu-item git-menu-item"
          onClick={() => {
            setSub(null);
            setAdding(false);
            setScanning(false);
            void (async () => {
              try {
                const picked = await pick('选择要新建仓库的空目录');
                // 取消 = 不留节点（定案第 1 节），什么都不做
                if (picked) setPendingCreate(picked);
              } catch (e) {
                setPickerNote(
                  `调不起系统文件夹选择器（${e instanceof Error ? e.message : String(e)}），下面手填`,
                );
                setAdding(true);
              }
            })();
          }}
        >
          <span className="git-menu-item-main">
            <FolderPlus size={13} className="git-menu-icon" />
            <span>新建 Git 仓库</span>
          </span>
        </button>
      ) : (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 4, padding: '4px 6px' }}>
          <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>将在这个空目录新建仓库：</div>
          <div
            className="mono"
            style={{
              fontSize: 11,
              color: 'var(--text-primary)',
              wordBreak: 'break-all',
              padding: '4px 6px',
              borderRadius: 'var(--radius-sm)',
              background: 'var(--surface-subtle)',
            }}
          >
            {pendingCreate}
          </div>
          <div style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
            目录必须是空的；已有仓库请用「添加已有仓库」。只建空仓库，不提交、不接远端。
          </div>
          <div style={{ display: 'flex', gap: 6 }}>
            <button
              type="button"
              className="primary-btn"
              style={{ fontSize: 11.5, padding: '4px 10px', flex: 1 }}
              onClick={() => onCreate(pendingCreate)}
            >
              确认新建
            </button>
            <button
              type="button"
              className="ghost-btn"
              style={{ fontSize: 11.5, padding: '4px 10px' }}
              onClick={() => setPendingCreate(null)}
            >
              取消
            </button>
          </div>
        </div>
      )}

      {!adding && !scanning && pendingCreate === null && (
        <button
          type="button"
          role="menuitem"
          className="uc-menu-item git-menu-item"
          onClick={() => {
            setSub(null);
            void (async () => {
              try {
                const picked = await pick('选择要添加的 Git 仓库目录');
                if (picked) onAdd(picked);
              } catch (e) {
                setPickerNote(
                  `调不起系统文件夹选择器（${e instanceof Error ? e.message : String(e)}），下面手填`,
                );
                setAdding(true);
              }
            })();
          }}
        >
          <span className="git-menu-item-main">
            <FolderOpen size={13} className="git-menu-icon" />
            <span>添加已有仓库</span>
          </span>
        </button>
      )}
      {adding && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 4, padding: '4px 6px' }}>
          <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>仓库目录的绝对路径</div>
          {pickerNote && <div style={{ fontSize: 10.5, color: 'var(--accent-amber)' }}>{pickerNote}</div>}
          <input
            className="mono"
            autoFocus
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && input.trim()) onAdd(input.trim());
            }}
            placeholder="D:\path\to\repo"
            style={{
              padding: '5px 8px',
              borderRadius: 'var(--radius-sm)',
              background: 'var(--surface-input)',
              border: '1px solid var(--border-glass)',
              fontSize: 12,
            }}
          />
          <button
            type="button"
            className="primary-btn"
            style={{ fontSize: 11.5, padding: '4px 10px' }}
            disabled={!input.trim()}
            onClick={() => input.trim() && onAdd(input.trim())}
          >
            添加
          </button>
        </div>
      )}

      {!adding && !scanning && pendingCreate === null && (
        <button
          type="button"
          role="menuitem"
          className="uc-menu-item git-menu-item"
          onClick={() => {
            setSub(null);
            setScanning(true);
          }}
        >
          <span className="git-menu-item-main">
            <Radar size={13} className="git-menu-icon" />
            <span>扫描本地仓库</span>
          </span>
        </button>
      )}
      {scanning && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 4, padding: '4px 6px' }}>
          <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>扫描起点（目录或盘符）</div>
          <input
            className="mono"
            autoFocus
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && input.trim()) onScan(input.trim());
            }}
            placeholder="D:\ 或 D:\work"
            style={{
              padding: '5px 8px',
              borderRadius: 'var(--radius-sm)',
              background: 'var(--surface-input)',
              border: '1px solid var(--border-glass)',
              fontSize: 12,
            }}
          />
          <button
            type="button"
            className="primary-btn"
            style={{ fontSize: 11.5, padding: '4px 10px' }}
            disabled={!input.trim()}
            onClick={() => input.trim() && onScan(input.trim())}
          >
            扫描
          </button>
        </div>
      )}

      <div className="hairline" style={{ margin: '2px 0' }} />

      {/* 定位当前提交 / 聚焦仓库：都要选仓库 */}
      {(['locate', 'focus'] as const).map((kind) => (
        <div key={kind}>
          <button
            type="button"
            role="menuitem"
            className="uc-menu-item git-menu-item"
            disabled={repos.length === 0}
            onClick={() => setSub((cur) => (cur === kind ? null : kind))}
          >
            <span className="git-menu-item-main">
              {kind === 'locate' ? <Crosshair size={13} className="git-menu-icon" /> : <Focus size={13} className="git-menu-icon" />}
              <span>{kind === 'locate' ? '定位当前提交' : '聚焦仓库'}</span>
            </span>
            <span style={{ fontSize: 10, color: 'var(--text-muted)' }}>{sub === kind ? '▴' : '▾'}</span>
          </button>
          {sub === kind && (
            <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 1 }}>
              {repos.map((r) => (
                <button
                  key={r.path}
                  type="button"
                  role="menuitem"
                  className="uc-menu-item git-menu-item"
                  style={{ paddingLeft: 28, fontSize: 12 }}
                  onClick={() => (kind === 'locate' ? onLocate(r.path) : onFocus(r.path))}
                >
                  <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={r.path}>
                    {r.name}
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>
      ))}
    </div>
  );
}

// ── 右键节点：切分支菜单（任务二）────────────────────────────────────────

/**
 * 右键节点弹的切分支菜单。
 *
 * ## 为什么是右键菜单
 * 上一轮定案「平时节点就是个干净圆点」（分支名标签整块删了），任何常驻文字或按钮
 * 都会破坏这个观感。右键不占常驻像素，入口仍然落在每个节点上。
 *
 * ## 只列本地分支
 * 后端 `branch_checkout` 先查 `refs/heads/<name>`，拿 `origin/main` 去切会被判「分支不存在」。
 * 所以这里过滤掉 `remote === true` 的引用。
 *
 * 菜单本身只负责「用户选了哪个分支」，checkout 由 GitPage 调 tryCheckout 做
 * （身份认定、dirty-worktree 提示、刷新画布都在那边）。
 */
export function BranchMenu({
  block,
  sha,
  x,
  y,
  onClose,
  locked,
  onLock,
  onPick,
  onPush,
  pushEnabled,
  pushDisabledReason,
  onMergeTo,
  onCreateTag,
  onRollback,
}: {
  block: CanvasRepoBlock;
  sha: string;
  x: number;
  y: number;
  onClose: () => void;
  locked: boolean;
  onLock: () => void;
  onPick: (name: string) => void;
  onPush: (branch: string) => void;
  pushEnabled: boolean;
  pushDisabledReason?: string;
  onMergeTo: (branch: string) => void;
  onCreateTag?: () => void;
  onRollback?: () => void;
}) {
  const menuRef = useGitMenuPosition(x, y);
  /** 右键的这个节点若是某条本地分支的末端，就是它 —— 推送 / 合并到都按它来 */
  const tips = block.branches.filter((branch) => !branch.remote && branch.head === sha);
  const nodeBranchName = tips.length === 1 ? tips[0].name : null;

  // 打开后把焦点移进第一个可用项，键盘用户不用先 Tab 一圈。
  useEffect(() => {
    const first = menuRef.current?.querySelector<HTMLButtonElement>('button:not(:disabled)');
    first?.focus();
  }, [menuRef]);

  const locals = useMemo(
    () => block.branches.filter((b) => !b.remote).sort((a, b) => a.name.localeCompare(b.name)),
    [block.branches],
  );

  return (
    <div
      ref={menuRef}
      onKeyDown={navigateGitMenu}
      className="glass-island-strong git-menu uc-menu-pop"
      role="menu"
      aria-label="切分支"
      // ⚠️ 点菜单内部不能触发外层的「点外面就关」
      onPointerDown={(e) => e.stopPropagation()}
      // 菜单上再右键：别让全局 CustomContextMenu 弹「复制」盖住它
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
      style={{
        position: 'fixed',
        left: x,
        top: y,
        width: 236,
        maxHeight: 'min(360px, calc(100vh - 16px))',
        overflowY: 'auto',
        zIndex: 'var(--z-menu)',
      }}
    >
      <div className="git-menu-header">
        <span>提交节点</span>
        <span className="git-menu-pill mono">{sha.slice(0, 7)}</span>
      </div>

      {!locked && (
        <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onLock}>
          <span className="git-menu-item-main">
            <Lock size={13} className="git-menu-icon" />
            <span>选择此仓库</span>
          </span>
        </button>
      )}

      {locals.length === 0 && (
        <div style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '6px 9px' }}>
          这个仓库没有本地分支
        </div>
      )}

      {locals.map((b) => {
        const isCurrent = b.name === block.branch;
        const atThisCommit = b.head === sha;
        const switchDisabled = !locked || isCurrent || block.dirty;
        return (
          <button
            key={b.ref}
            type="button"
            role="menuitem"
            className="uc-menu-item git-menu-item"
            disabled={switchDisabled}
            title={
              block.dirty && !isCurrent
                ? '当前有未提交改动，请先提交或清理后再切换分支'
                : b.name
            }
            onClick={() => onPick(b.name)}
          >
            <span className="git-menu-item-main">
              <GitBranch size={13} className="git-menu-icon" />
              <span
                className="mono"
                style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
              >
                {b.name}
              </span>
            </span>
            {isCurrent ? (
              <span className="git-menu-pill" data-tone="blue">当前</span>
            ) : atThisCommit ? (
              <span className="git-menu-pill">在此提交</span>
            ) : null}
          </button>
        );
      })}

      <div className="hairline" style={{ margin: '3px 0' }} />

      {/*
        推送（#4720：推送在节点右键）。
        ⚠️ 未登录或断网时禁用 —— 远端凭据走 gh，没登录就没有票。
        ⚠️ 这里只负责「用户点了推」，二次确认在 GitPage 里弹（画布不碰后端）。
      */}
      {(() => {
        // ⚠️ 2026-12-10 收口复审（#4749）：推送要按**右键的这个节点**所属的分支来，
        //    不能一律递当前分支 —— 右键一个 feature 末端却推了 main，推的内容和点的不一致。
        const nodeBranch = nodeBranchName;
        const canPushThis = locked && pushEnabled && tips.length > 0;
        return (
          <button
            type="button"
            role="menuitem"
            className="uc-menu-item git-menu-item"
            disabled={!canPushThis || !nodeBranch}
            title={
              !nodeBranch
                ? (tips.length ? '选择要推送的本地分支' : '仅分支末端可推送')
                : canPushThis
                  ? ''
                  : (pushDisabledReason ?? '未登录或断网，不能推送')
            }
            onClick={() => nodeBranchName && onPush(nodeBranchName)}
          >
            <span className="git-menu-item-main">
              <Upload size={13} className="git-menu-icon" />
              <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {nodeBranchName ? `推送 ${nodeBranchName}` : tips.length ? '推送到远端…' : '推送到远端'}
              </span>
            </span>
          </button>
        );
      })()}

      {tips.length > 1 && locked && pushEnabled && tips.map((branch) => (
        <button key={branch.ref} type="button" role="menuitem" className="uc-menu-item git-menu-item"
          onClick={() => onPush(branch.name)}>
          <span className="git-menu-item-main">
            <Upload size={13} className="git-menu-icon" />
            <span>推送 {branch.name}</span>
          </span>
        </button>
      ))}

      {/*
        合并到…（#4751）：把这个节点所属的分支合到用户输入的提交上。
        与拖到历史节点同一条真链路（落到分支末端就是那条分支，落到历史提交就新建分支）。
      */}
      <button
        type="button"
        role="menuitem"
        className="uc-menu-item git-menu-item"
        disabled={!locked}
        onClick={() => onMergeTo(sha)}
      >
        <span className="git-menu-item-main">
          <GitMerge size={13} className="git-menu-icon" />
          <span>合并到指定提交…</span>
        </span>
      </button>

      {locked && onCreateTag && (
        <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onCreateTag}>
          <span className="git-menu-item-main">
            <Tag size={13} className="git-menu-icon" />
            <span>添加版本标签…</span>
          </span>
        </button>
      )}

      {onRollback && (
        <button
          type="button"
          role="menuitem"
          className="uc-menu-item git-menu-item"
          data-danger="true"
          disabled={!locked || block.dirty}
          title={block.dirty ? '当前有未提交改动，请先提交、搁置或丢弃后再退回' : '选择「生成新提交」或「恢复当时提交」'}
          onClick={onRollback}
        >
          <span className="git-menu-item-main">
            <RotateCcw size={13} className="git-menu-icon" />
            <span>退回到这次提交…</span>
          </span>
        </button>
      )}

      <div className="hairline" style={{ margin: '3px 0' }} />

      <button
        type="button"
        role="menuitem"
        className="uc-menu-item git-menu-item"
        onClick={onClose}
      >
        <span className="git-menu-item-main">
          <X size={13} className="git-menu-icon" />
          <span>取消</span>
        </span>
      </button>
    </div>
  );
}

/** 未提交 / 临时搁置节点右键菜单 */
export function WorkingNodeMenu({
  kind,
  x,
  y,
  onClose,
  onCommit,
  onDiscard,
  onStashPush,
  onStashPop,
}: {
  kind: 'uncommitted' | 'stashed';
  x: number;
  y: number;
  onClose: () => void;
  onCommit: () => void;
  onDiscard: () => void;
  onStashPush?: () => void;
  onStashPop?: () => void;
}) {
  const menuRef = useGitMenuPosition(x, y);

  useEffect(() => {
    const first = menuRef.current?.querySelector<HTMLButtonElement>('button:not(:disabled)');
    first?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    const onDown = () => onClose();
    window.addEventListener('keydown', onKey);
    window.addEventListener('pointerdown', onDown);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('pointerdown', onDown);
    };
  }, [menuRef, onClose]);

  return (
    <div
      ref={menuRef}
      onKeyDown={navigateGitMenu}
      className="glass-island-strong git-menu uc-menu-pop"
      role="menu"
      aria-label={kind === 'uncommitted' ? '未提交改动操作' : '临时搁置操作'}
      onPointerDown={(e) => e.stopPropagation()}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
      style={{
        position: 'fixed',
        left: x,
        top: y,
        width: 204,
        zIndex: 'var(--z-menu)',
      }}
    >
      <div className="git-menu-header">
        <span>{kind === 'uncommitted' ? '未提交改动' : '临时搁置'}</span>
      </div>
      {kind === 'uncommitted' ? (
        <>
          <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onCommit}>
            <span className="git-menu-item-main">
              <CheckCircle2 size={13} className="git-menu-icon" />
              <span>提交改动…</span>
            </span>
          </button>
          {onStashPush && (
            <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onStashPush}>
              <span className="git-menu-item-main">
                <Archive size={13} className="git-menu-icon" />
                <span>临时搁置改动</span>
              </span>
            </button>
          )}
          <button type="button" role="menuitem" className="uc-menu-item git-menu-item" data-danger="true" onClick={onDiscard}>
            <span className="git-menu-item-main">
              <Trash2 size={13} className="git-menu-icon" />
              <span>丢弃改动…</span>
            </span>
          </button>
        </>
      ) : (
        onStashPop && (
          <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onStashPop}>
            <span className="git-menu-item-main">
              <ArchiveRestore size={13} className="git-menu-icon" />
              <span>恢复搁置改动</span>
            </span>
          </button>
        )
      )}
      <div className="hairline" style={{ margin: '3px 0' }} />
      <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onClose}>
        <span className="git-menu-item-main">
          <X size={13} className="git-menu-icon" />
          <span>取消</span>
        </span>
      </button>
    </div>
  );
}
