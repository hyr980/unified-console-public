import { createPortal } from 'react-dom';
import { useLayoutEffect, useRef } from 'react';
import { Eye, GitBranch, GitMerge, Lock, RotateCcw, Upload, X } from 'lucide-react';
import type { CanvasRepoBlock } from './gitCanvasLayout';

interface GitNodeQuickBarProps {
  block: CanvasRepoBlock;
  sha: string;
  docked: boolean;
  screenX: number;
  screenY: number;
  locked: boolean;
  lockSlot?: HTMLDivElement | null;
  pushEnabled: boolean;
  pushDisabledReason?: string;
  onClose?: () => void;
  onLock: () => void;
  onOpenDetail: () => void;
  onCreateBranch?: () => void;
  onCheckoutBranch?: (branchName: string) => void;
  onPushBranch?: (branchName: string) => void;
  onMergeTo?: (branchName: string) => void;
  onRollback?: () => void;
}

/**
 * 选中节点后的就近浮动常用操作条：
 * - 清晰展示目标库与分支，区分「选中」与「锁定写权限」；
 * - 自动避开同行左侧粘性库名胶囊与视口边界，绝不叠在一起；
 * - 支持点画布空白、按 Esc 或点右侧 × 立即收起。
 */
export function GitNodeQuickBar({
  block,
  sha,
  docked,
  screenX,
  screenY,
  locked,
  lockSlot,
  pushEnabled,
  pushDisabledReason,
  onClose,
  onLock,
  onOpenDetail,
  onCreateBranch,
  onCheckoutBranch,
  onPushBranch,
  onMergeTo,
  onRollback,
}: GitNodeQuickBarProps) {
  const barRef = useRef<HTMLDivElement>(null);
  const localBranchesAtSha = block.branches.filter((b) => !b.remote && b.head === sha);
  const switchableBranch = localBranchesAtSha.find((b) => b.name !== block.branch);
  const primaryBranch = localBranchesAtSha[0]?.name ?? null;
  const targetLabel = `${block.name}${block.branch ? ` · ${block.branch}` : ''}`;
  // 留出节点上方版本 Tag / 分支胶囊高度，上方空间不足时自动翻到轨道下方安全区
  const aboveY = screenY - 72;
  const initialTop = aboveY >= 56 ? aboveY : screenY + 46;

  // 实时避让同行左侧粘性库名胶囊与画布左右边界，确保永不重叠
  useLayoutEffect(() => {
    const bar = barRef.current;
    const parent = bar?.offsetParent as HTMLElement | null;
    if (!bar || !parent) return;
    const update = () => {
      const parentRect = parent.getBoundingClientRect();
      const side = docked ? document.querySelector<HTMLElement>('[data-git-docked="true"]') : null;
      const available = side ? Math.max(0, side.getBoundingClientRect().left - parentRect.left) : parentRect.width;
      bar.style.maxWidth = Math.max(0, available - 24) + 'px';
      const barW = bar.offsetWidth || 240;
      const barH = bar.offsetHeight || 28;
      const pad = 12;

      const minTop = locked ? 124 : 56;
      let top = initialTop < minTop || screenY - initialTop < barH + 36 ? screenY + 58 : initialTop;
      let centerX = Math.max(pad + barW / 2, Math.min(available - pad - barW / 2, screenX));

      const sticky = parent.querySelector<HTMLElement>(`[data-git-sticky-repo="${CSS.escape(block.name)}"]`);
      if (sticky) {
        const sr = sticky.getBoundingClientRect();
        const stickyLeft = sr.left - parentRect.left;
        const stickyRight = sr.right - parentRect.left;
        const stickyTop = sr.top - parentRect.top;
        const stickyBottom = sr.bottom - parentRect.top;
        const verticalOverlap = top < stickyBottom + 6 && top + barH > stickyTop - 6;
        const barLeft = centerX - barW / 2;
        const barRight = centerX + barW / 2;
        if (verticalOverlap && barLeft < stickyRight + 10 && barRight > stickyLeft - 6) {
          const shiftedCenter = stickyRight + 10 + barW / 2;
          if (shiftedCenter + barW / 2 <= available - pad) {
            centerX = shiftedCenter;
          } else {
            // 右侧空间不够放下时，自动翻到轨道下方安全区（避开提交摘要）
            top = Math.min(parentRect.height - 84, screenY + 48);
          }
        }
      }

      bar.style.left = `${centerX}px`;
      bar.style.top = Math.max(minTop, Math.min(top, parentRect.height - barH - 60)) + "px";
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(parent);
    observer.observe(bar);
    return () => observer.disconnect();
  }, [docked, block.name, initialTop, screenX, screenY, locked]);

  const detailButton = (
    <button type="button" className="ghost-btn git-quick-btn" onClick={onOpenDetail} title="查看完整改动差异">
        <Eye size={12} aria-hidden /> 详情
      </button>
  );
  if (locked) {
    return lockSlot ? createPortal(
      <>
        <span className="git-nav-chip mono" title={sha}>{sha.slice(0, 7)}</span>
        {detailButton}
          {onCreateBranch && (
            <button
              type="button"
              className="ghost-btn git-quick-btn"
              onClick={onCreateBranch}
              title={`从 ${sha.slice(0, 7)} 新建分支（${block.name}）`}
            >
              <GitBranch size={12} aria-hidden /> 建分支
            </button>
          )}

          {switchableBranch && onCheckoutBranch && (
            <button
              type="button"
              className="ghost-btn git-quick-btn"
              onClick={() => onCheckoutBranch(switchableBranch.name)}
              title={`切换到 ${switchableBranch.name}（${block.name}）`}
            >
              <GitBranch size={12} aria-hidden /> 切到 {switchableBranch.name}
            </button>
          )}

          {primaryBranch && primaryBranch !== block.branch && onPushBranch && (
            <button
              type="button"
              className="ghost-btn git-quick-btn"
              disabled={!pushEnabled}
              title={pushEnabled ? `同步 / 推送 ${block.name} · ${primaryBranch}` : pushDisabledReason}
              onClick={() => onPushBranch(primaryBranch)}
            >
              <Upload size={12} aria-hidden /> 推送 {primaryBranch}
            </button>
          )}

          {primaryBranch && onMergeTo && (
            <button
              type="button"
              className="ghost-btn git-quick-btn"
              onClick={() => onMergeTo(primaryBranch)}
              title={`将 ${primaryBranch} 合并到指定分支或提交（${block.name}）`}
            >
              <GitMerge size={12} aria-hidden /> 合并
            </button>
          )}

          {onRollback && (
            <button
              type="button"
              className="ghost-btn git-quick-btn"
              onClick={onRollback}
              title={`回退到 ${sha.slice(0, 7)}（${block.name} · ${block.branch || '当前分支'}）`}
            >
              <RotateCcw size={12} aria-hidden /> 回退
            </button>
          )}
      </>,
      lockSlot,
    ) : null;
  }

  return (
    <div
      ref={barRef}
      data-git-quick-bar
      className="glass-island git-node-quick-bar fade-in"
      style={{
        left: Math.max(120, screenX),
        top: initialTop,
      }}
      onMouseDown={(e) => e.stopPropagation()}
      onClick={(e) => e.stopPropagation()}
    >
      <span className="git-quick-bar-target mono" title={`已选中 ${sha.slice(0, 7)}（${locked ? '已锁定可写' : '只读选中'}）`}>
        {targetLabel}
      </span>

      {detailButton}
        <button
          type="button"
          className="ghost-btn git-quick-btn git-quick-btn-accent"
          onClick={onLock}
          title={`锁定「${block.name}」以开启提交、建分支、合并、推送等写操作`}
        >
          <Lock size={12} aria-hidden /> 锁定操作
        </button>
      {onClose && (
        <button
          type="button"
          className="ghost-btn git-quick-btn"
          aria-label="关闭快捷操作条"
          title="关闭（也可点空白处或按 Esc）"
          style={{ padding: '0 4px', border: 'none' }}
          onClick={onClose}
        >
          <X size={12} aria-hidden />
        </button>
      )}
    </div>
  );
}
