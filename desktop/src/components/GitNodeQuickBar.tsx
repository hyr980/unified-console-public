import { Eye, GitBranch, GitMerge, Lock, RotateCcw, Upload } from 'lucide-react';
import type { CanvasRepoBlock } from './gitCanvasLayout';

interface GitNodeQuickBarProps {
  block: CanvasRepoBlock;
  sha: string;
  screenX: number;
  screenY: number;
  locked: boolean;
  pushEnabled: boolean;
  pushDisabledReason?: string;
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
 * - 保留右键菜单、拖拽与 Shift 双选。
 */
export function GitNodeQuickBar({
  block,
  sha,
  screenX,
  screenY,
  locked,
  pushEnabled,
  pushDisabledReason,
  onLock,
  onOpenDetail,
  onCreateBranch,
  onCheckoutBranch,
  onPushBranch,
  onMergeTo,
  onRollback,
}: GitNodeQuickBarProps) {
  const localBranchesAtSha = block.branches.filter((b) => !b.remote && b.head === sha);
  const switchableBranch = localBranchesAtSha.find((b) => b.name !== block.branch);
  const primaryBranch = localBranchesAtSha[0]?.name ?? null;
  const targetLabel = `${block.name}${block.branch ? ` · ${block.branch}` : ''}`;

  return (
    <div
      data-git-quick-bar
      className="glass-island-strong git-node-quick-bar fade-in"
      style={{
        left: Math.max(12, screenX),
        top: Math.max(64, screenY - 50),
      }}
      onMouseDown={(e) => e.stopPropagation()}
      onClick={(e) => e.stopPropagation()}
    >
      <span className="git-quick-bar-target mono" title={`已选中 ${sha.slice(0, 7)}（${locked ? '已锁定可写' : '只读选中'}）`}>
        {targetLabel}
      </span>

      <button type="button" className="ghost-btn git-quick-btn" onClick={onOpenDetail} title="查看完整改动差异">
        <Eye size={12} aria-hidden /> 详情
      </button>

      {!locked ? (
        <button
          type="button"
          className="primary-btn git-quick-btn"
          onClick={onLock}
          title={`锁定「${block.name}」以开启提交、建分支、合并、推送等写操作`}
        >
          <Lock size={12} aria-hidden /> 锁定操作
        </button>
      ) : (
        <>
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

          {primaryBranch && onPushBranch && (
            <button
              type="button"
              className="ghost-btn git-quick-btn"
              disabled={!pushEnabled}
              title={pushEnabled ? `同步 / 推送 ${block.name} · ${primaryBranch}` : pushDisabledReason}
              onClick={() => onPushBranch(primaryBranch)}
            >
              <Upload size={12} aria-hidden /> 同步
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
        </>
      )}
    </div>
  );
}
