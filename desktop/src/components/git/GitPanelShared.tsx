import { useEffect, useRef } from 'react';
import { X } from 'lucide-react';
import { checkoutGitBranch, fetchGitStatus, mergeGitIntoCommit } from '../../api/client';
import { useExitClose } from '../../hooks/usePresence';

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
export function NoIdentityNotice({ pending }: { pending?: boolean }) {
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

export async function mergeIntoSelectedTarget(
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

export function SectionLabel({ children }: { children: React.ReactNode }) {
  return <div className="git-section-label">{children}</div>;
}

export function Card({ children }: { children: React.ReactNode }) {
  return <div className="git-panel-card">{children}</div>;
}
