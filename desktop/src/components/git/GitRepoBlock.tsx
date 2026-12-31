import { useMemo, useState } from 'react';
import { BLOCK_HEADER_H, COL_START_X, LANE_START_Y, NODE_R, commitCaptions, commitEdgePath, commitHitLimits, commitHitRadius, uncommittedNodePosition, type CanvasRepoBlock, type RepoOrigin } from '../gitCanvasLayout';
import { resolveNodeSyncState, syncStateColor } from '../gitVisualSystem';
import { resolveCanvasLod } from '../gitNavigationModel';

// ── 单个仓库块 ─────────────────────────────────────────────────────────────

interface RepoBlockProps {
  block: CanvasRepoBlock;
  selectedSha: string | null;
  hoveredSha: string | null;
  hoverRepo: string | null;
  /** 整仓平移的偏移（世界坐标）。块内部不动 ⇒ 节点、连线、标签相对位置不变。 */
  origin: RepoOrigin;
  /** 聚焦别的仓库时变灰（定案第 1 节「其他仓库显示为灰色」） */
  dimmed: boolean;
  /** 锁定了别的仓库：变灰且不可操作（定案第 1 节） */
  lockedOut: boolean;
  /** 点卡片定位时短暂高亮该仓库轨道 */
  highlighted?: boolean;
  /** 单击仓库名展开的简要信息（定案第 1 节「单击展开简要信息，详情在侧栏」） */
  showInfo: boolean;
  /** 仓库名按钮的缩放系数：常用区间内保持屏幕大小（定案第 1 节） */
  nameScale: number;
  /** 仓库名按钮按下（长按拖动整仓平移 / 单击展开简要信息） */
  onNameDown: (e: React.MouseEvent, repo: string) => void;
  /** 聚焦这个仓库 */
  onFocus: () => void;
  /** 被拖节点的视觉位置（块内坐标）。逻辑位置不变，只是画的时候挪一下。 */
  zoom: number;
  screenTop: number;
  screenBottom: number;
  dropSha?: string;
  dragSourceSha?: string;
  onHover: (h: { repo: string; sha: string; cx: number; cy: number } | null) => void;
  onSelect: (repo: string, sha: string) => void;
  onOpenTag?: (tag: string) => void;
  onOpenCommit: (repo: string, sha: string, compact?: boolean) => void;
  onOpenUncommitted: (repo: string, action?: 'commit' | 'discard') => void;
  onCheckoutEmptyBranch?: (branchName: string) => void;
  onStashPop?: (repo: string, stashRef?: string) => void;
  onWorkingMenu?: (repo: string, kind: 'uncommitted' | 'stashed', x: number, y: number, stashRef?: string) => void;
  /** 按住节点。越过阈值后由画布上报成拖拽 */
  onStartDrag: (e: React.MouseEvent, repo: string, sha: string) => void;
  /** 右键节点：弹切分支菜单（任务二） */
  onNodeMenu?: (repo: string, sha: string, x: number, y: number, origin: SVGElement) => void;
  /** Shift+点第二个节点（#4751：对比/合并） */
  onShiftSelect?: (repo: string, sha: string) => void;
  /**
   * 纯远端仓库块（path 形如 `github://owner/name`，#4720 / #4690）。
   *
   * 这种块**没有本地副本**：只画远端提交图，不拖拽建分支、不弹切分支/推送菜单、
   * 点节点打开的是外部仓库独立画布。
   */
  remoteOnly?: boolean;
}

export function RepoBlock({
  block,
  selectedSha,
  hoveredSha,
  hoverRepo,
  origin,
  dimmed,
  lockedOut,
  highlighted = false,
  showInfo,
  nameScale,
  onNameDown,
  onFocus,
  zoom,
  screenTop,
  screenBottom,
  dropSha,
  dragSourceSha,
  onHover,
  onSelect,
  onOpenTag,
  onOpenCommit,
  onOpenUncommitted,
  onCheckoutEmptyBranch,
  onStashPop,
  onWorkingMenu,
  onStartDrag,
  onNodeMenu,
  onShiftSelect,
  remoteOnly = false,
}: RepoBlockProps) {
  const [keyboardSha, setKeyboardSha] = useState<string | null>(null);
  const focusedSha = keyboardSha && block.pos.has(keyboardSha) ? keyboardSha : null;
  const graphH = block.height - BLOCK_HEADER_H - 16;
  const isHoverRepo = hoverRepo === block.path;

  /** 某个 sha 的画点：被拖的那个用视觉位置，其余用布局位置。 */
  const at = (sha: string) => {
    const p = block.pos.get(sha);
    if (!p) return null;
    return p;
  };

  // ⚠️ 冲突方框整块删除（dot #4653 / #4709）：冲突直接弹窗，画布不再画框。

  // 未提交虚化节点的位置：**当前分支**末端右边一列
  // （⚠️ 2026-12-09 自查修：原来取的是「全局最新那笔提交」，远端分支更新时它会跑到别的道上去）
  const uncommittedPos = useMemo(
    () =>
      uncommittedNodePosition({
        dirty: block.dirty,
        branch: block.branch,
        commits: block.commits,
        branches: block.branches,
        pos: block.pos,
        // 用本块实际列距（拥挤时缩过档），不是默认列距
        spacing: block.spacing,
        // 当前分支自己那一行（空分支时纠正「落在父行」的重叠）
        currentLaneY: block.branchLaneY[block.branch],
      }),
    [block],
  );

  /**
   * 「还没有自己提交」的本地分支（新建的分支就是这种）：自己一条道、末端右边一列放虚化节点，
   * 虚线连回末端那颗实节点。老大 2026-12-09：真提交第一笔才变成实心。
   */
  const currentBranch = block.branches.find((branch) => !branch.remote && branch.name === block.branch);
  const tabStopSha = focusedSha || selectedSha || currentBranch?.head || block.commits[0]?.sha;
  const currentTip = currentBranch ? block.pos.get(currentBranch.head) : undefined;
  const tipsBySha = useMemo(() => {
    const tips = new Map<string, typeof block.branches>();
    for (const branch of block.branches) {
      if (branch.remote) continue;
      const group = tips.get(branch.head);
      if (group) group.push(branch);
      else tips.set(branch.head, [branch]);
    }
    return tips;
  }, [block.branches]);
  const emptyGhosts = block.emptyGhosts.filter((ghost) => !uncommittedPos || ghost.branch.name !== block.branch);
  const divergedTips = useMemo(() => {
    const s = new Set<string>();
    for (const b of block.branches) {
      if (!b.remote && (b.diverged || ((b.ahead ?? 0) > 0 && (b.behind ?? 0) > 0))) {
        s.add(b.head);
      }
    }
    return s;
  }, [block.branches]);
  const conflictSet = useMemo(() => new Set(block.conflictTips ?? []), [block.conflictTips]);
  const stashedEntry = useMemo(() => {
    if (block.dirty || block.stashCount <= 0) return null;
    return block.stashes.find((s) => s.branch === block.branch) ?? block.stashes[0] ?? null;
  }, [block.dirty, block.stashCount, block.stashes, block.branch]);

  const stashedPos = useMemo(() => {
    if (!stashedEntry) return null;
    return uncommittedNodePosition({
      dirty: true,
      branch: block.branch,
      commits: block.commits,
      branches: block.branches,
      pos: block.pos,
      spacing: block.spacing,
      currentLaneY: block.branchLaneY[block.branch],
    });
  }, [stashedEntry, block]);

  const workingNodeColor = block.hasRemoteRefs ? 'var(--git-sync-local)' : 'var(--git-sync-offline)';
  const showEmptyRoot = block.commits.length === 0 && !block.dirty && !stashedPos;
  const lod = resolveCanvasLod(zoom);
  const branchWidths = useMemo(() => {
    const widths = new Map<string, number>();
    for (const [sha, tips] of tipsBySha) {
      const label = tips.length > 1 ? tips[0].name + ' +' + (tips.length - 1) : tips[0].name;
      const chars = Array.from(label).slice(0, 16);
      widths.set(sha, Math.max(32, chars.reduce((w, ch) => w + (ch.codePointAt(0)! > 255 ? 11 : 7), 12)));
    }
    return widths;
  }, [tipsBySha]);
  const hasPending = Boolean(uncommittedPos || stashedPos);
  const hoveredCommit = isHoverRepo ? hoveredSha : null;
  const captions = useMemo(() => lod === 'overview' ? null : commitCaptions(
    block.commits, block.pos, zoom, currentBranch?.head, selectedSha, hoveredCommit, hasPending, branchWidths,
  ), [lod, block.commits, block.pos, zoom, currentBranch?.head, selectedSha, hoveredCommit, hasPending, branchWidths]);
  const hitLimits = useMemo(
    () => commitHitLimits(block.pos, [
      ...block.emptyGhosts.filter((ghost) => !uncommittedPos || ghost.branch.name !== block.branch),
      ...(uncommittedPos ? [uncommittedPos] : []),
      ...(stashedPos ? [stashedPos] : []),
    ]),
    [block.pos, block.emptyGhosts, block.branch, uncommittedPos, stashedPos],
  );

  return (
    // ⚠️ 故意**不用** glass-island / 任何卡片底色：仓库块直接浮在全局点阵上，
    // 跟向量图谱一个做法（那边是 clearRect 清成透明，节点直接浮着）。
    // 套了玻璃卡就会把点阵和鼠标四色流光盖掉 —— 老大 2026-12-09 明确要求背景是圆点矩阵。
    <article
      className="git-repo-block fade-in"
      data-block-path={block.path}
      data-dimmed={dimmed || lockedOut}
      data-highlighted={highlighted || undefined}
      style={{
        position: 'absolute',
        // 整仓平移：只挪块的外框，块内部一律不动（定案第 1 节「相对位置不变」）
        left: origin.x,
        top: origin.y,
        width: block.width,
        height: block.height,
        padding: 16,
        display: 'flex',
        flexDirection: 'column',
        gap: 8,
        background: 'transparent',
        pointerEvents: lockedOut ? 'none' : undefined,
      }}
    >
      {/* 块头：仓库名（按钮）+ 本地路径 + 当前分支 */}
      <header
        style={{
          display: 'flex',
          alignItems: 'flex-start',
          justifyContent: 'space-between',
          gap: 10,
          paddingBottom: 8,
          position: 'relative',
          minHeight: BLOCK_HEADER_H - 16,
        }}
      >
        <div style={{ minWidth: 0, flex: 1 }}>
          {/*
            仓库名做成按钮，不用图案（定案第 1 节）。
            · 单击 → 展开简要信息（详情在侧栏）
            · 长按拖动 → 整仓平移（松手保留新位置，不改 Git）
            · 常用缩放区间内保持屏幕大小（nameScale 反向缩放）
          */}
          <button
            type="button"
            className="ghost-btn"
            onMouseDown={(e) => onNameDown(e, block.path)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                onFocus();
              }
            }}
            title={block.path}
            style={{
              // 文字按钮：不要 ghost-btn 的边框底色，只要字
              padding: 0,
              border: 'none',
              background: 'transparent',
              fontSize: 13.5,
              fontWeight: 600,
              color: 'var(--text-primary)',
              cursor: 'grab',
              // 反向缩放 → 常用区间内屏幕大小恒定
              transform: `scale(${nameScale})`,
              transformOrigin: '0 0',
              maxWidth: '100%',
              overflow: 'hidden',
              textOverflow: 'ellipsis',
              whiteSpace: 'nowrap',
              display: 'block',
            }}
          >
            {block.name}
          </button>
          {/*
            单击展开的简要信息（定案第 1 节「单击展开简要信息，详情在侧栏」）。
            ⚠️ 这里只给概览：当前分支、提交数、分支数、有没有未提交改动。
               完整详情在侧栏（点节点打开 CommitDetailDrawer）。
          */}
          {showInfo && (
            <div
              className="mono fade-in"
              style={{
                position: 'absolute',
                top: 26,
                left: 0,
                zIndex: 2,
                padding: '6px 8px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-chip)',
                border: '1px solid var(--hairline)',
                fontSize: 11,
                color: 'var(--text-secondary)',
                lineHeight: 1.7,
                // 简要信息跟着名字一起保持屏幕大小
                transform: `scale(${nameScale})`,
                transformOrigin: '0 0',
                width: 'max-content',
              }}
            >
              <div>当前分支：{block.branch || '（未知）'}</div>
              <div>提交 {block.commits.length} 笔 · 本地分支 {block.branches.filter((b) => !b.remote).length} 条</div>
              <div>{block.dirty ? `有 ${block.dirtyCount} 个文件未提交` : '工作区干净'}</div>
            </div>
          )}
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
          {/* 纯远端仓库：没有本地副本，只画远端提交图（#4690 / #4720） */}
          {remoteOnly && (
            <span
              className="mono"
              title="纯远端仓库：没有本地副本。点节点打开独立画布看详情。"
              style={{
                fontSize: 11,
                padding: '3px 8px',
                borderRadius: 'var(--radius-pill)',
                background: 'var(--surface-chip)',
                border: '1px solid var(--hairline)',
                color: 'var(--text-muted)',
                whiteSpace: 'nowrap',
              }}
            >
              远端
            </span>
          )}
          {/*
            合并状态未判定（dot #1288：历史不足时标出来，**不能当成未合并**）。
            ⚠️ 只在真有分支判不出来时才画 —— 平时块头不留多余文字。
            节点上不标（老大 2026-12-09：「这种废话都不要」），具体是哪条分支在悬浮提示里给。
          */}
          {block.incompleteBranches.length > 0 && (
            <span
              className="mono"
              title={`这些分支的历史被截断，合并状态判不出来：${block.incompleteBranches.join('、')}`}
              style={{
                fontSize: 11,
                padding: '3px 8px',
                borderRadius: 'var(--radius-pill)',
                background: 'var(--accent-amber-soft)',
                border: '1px solid var(--hairline)',
                color: 'var(--accent-amber)',
                whiteSpace: 'nowrap',
              }}
            >
              合并状态未判定 · {block.incompleteBranches.length}
            </span>
          )}
          {/* 仅在缩远 overview（隐藏节点分支胶囊）或空仓时在块头右上角显示分支名，避免与节点上的分支胶囊重复出现两个 main */}
          {(resolveCanvasLod(zoom) === 'overview' || block.commits.length === 0) && (
            <span
              className="mono"
              style={{
                flexShrink: 0,
                fontSize: 11,
                padding: '3px 8px',
                borderRadius: 'var(--radius-pill)',
                background: 'var(--surface-chip)',
                border: '1px solid var(--hairline)',
                color: 'var(--accent-blue)',
              }}
            >
              {block.branch || '（未知分支）'}
            </span>
          )}
        </div>
      </header>

      {/* 提交图 */}
      <svg className="git-repo-graph" width={block.width - 32} height={graphH} style={{ overflow: 'visible', display: 'block' }}>
        {/* ⚠️ 轨道虚线删了（老大 2026-12-09：「会有那条线也不要」）。
            只留节点和按真实父提交关系连的贝塞尔线。 */}

        {/* ⚠️ 冲突框整块删除（dot #4653 / #4709）：冲突直接弹窗，画布不再画框。 */}

        {/* 连线：按真实父提交关系，贝塞尔 */}
        {block.commits.map((c) => {
          const p2 = at(c.sha);
          if (!p2) return null;
          return c.parents.map((parent) => {
            const p1 = at(parent);
            if (!p1) return null;
            const activeRow = block.branchLaneY[block.branch];
            const active = p1.y === activeRow && p2.y === activeRow;
            const related = (isHoverRepo && (hoveredSha === c.sha || hoveredSha === parent))
              || selectedSha === c.sha || selectedSha === parent;
            return (
              <path
                key={`${parent}->${c.sha}`}
                d={commitEdgePath(p1, p2)}
                className="git-commit-edge"
                data-edge-style="solid"
                data-active={active}
                data-related={related}
                data-merge={parent !== c.parents[0]}
              />
            );
          });
        })}

        {block.commits.map((commit) => {
          const tags = commit.tags;
          const pos = tags?.length ? block.pos.get(commit.sha) : undefined;
          if (!tags?.length || !pos) return null;
          const first = Array.from(tags[0]);
          const dense = block.spacing * zoom < 38;
          const condensed = dense && selectedSha !== commit.sha && hoveredCommit !== commit.sha;
          // 展开显示时至少保留 8 字符（如 v0.5.0 完整可读，不再被截成 v0…）
          const limit = Math.max(8, Math.min(18, Math.floor((block.spacing * zoom - 10) / 6.5)));
          const label = first.length > limit ? first.slice(0, limit - 1).join('') + '…' : tags[0];
          const text = tags.length > 1 ? `${label} +${tags.length - 1}` : label;
          // A neighboring branch chip can cover a dense tag. Lift expanded tags above that row.
          const lift = dense && !condensed && !tipsBySha.has(commit.sha) ? 22 : 0;
          const width = Math.max(38, Array.from(text).reduce((sum, char) => sum + (char.codePointAt(0)! > 255 ? 10 : 6.4), 16));
          return (
            <g key={commit.sha} className="git-version-tag" data-action={!!onOpenTag}
              onMouseDown={(event) => { if (onOpenTag && event.button === 0) event.stopPropagation(); }}
              onClick={(event) => {
                if (!onOpenTag) return;
                event.stopPropagation();
                onOpenTag(tags[0]);
              }}
              transform={`translate(${pos.x} ${pos.y - NODE_R - (6 + lift) / zoom}) scale(${1 / zoom})`}>
              {condensed ? <rect x={-4} y={-6} width={8} height={3.5} rx={1.75} className="git-version-tag-marker" />
                : <><rect x={-width / 2} y={-19} width={width} height={18} rx={9} />
                    <text x={0} y={-6.5} textAnchor="middle">{text}</text></>}

            </g>
          );
        })}

        {/* 空仓起点：无提交且无改动时的半透明占位 */}
        {showEmptyRoot && (
          <g
            data-empty-root={block.path}
            style={{ cursor: 'default' }}
            onMouseEnter={(e) => onHover({ repo: block.path, sha: '__empty_root__', cx: e.clientX, cy: e.clientY })}
            onMouseMove={(e) => onHover({ repo: block.path, sha: '__empty_root__', cx: e.clientX, cy: e.clientY })}
            onMouseLeave={() => onHover(null)}
          >
            <circle cx={COL_START_X} cy={LANE_START_Y} r={NODE_R + 0.5} className="git-node-empty-root" />
            {isHoverRepo && hoveredSha === '__empty_root__' && (
              <text
                x={COL_START_X}
                y={LANE_START_Y + 18}
                textAnchor="middle"
                fontSize={11}
                fontFamily="var(--font-mono, monospace)"
                fill="var(--text-secondary)"
                style={{ pointerEvents: 'none' }}
              >
                空仓起点
              </text>
            )}
          </g>
        )}

        {/* 节点 */}
        {block.commits.map((c) => {
          const p = at(c.sha);
          if (!p) return null;
          const isSelected = selectedSha === c.sha;
          const isHovered = isHoverRepo && hoveredSha === c.sha;
          const isDiverged = divergedTips.has(c.sha);
          const isConflict = conflictSet.has(c.sha);
          const syncState = resolveNodeSyncState(c.state, block.hasRemoteRefs, isDiverged);
          const color = syncStateColor(syncState);
          const isCurrent = currentBranch?.head === c.sha;
          const isDrop = dropSha === c.sha;
          const hitRadius = commitHitRadius(hitLimits.get(c.sha) ?? Infinity, zoom);
          const cx = p.x;
          const cy = p.y;
          const localBranchesHere = tipsBySha.get(c.sha) ?? [];
          const screenY = screenTop + cy * zoom;
          const caption = screenY > 96 && screenY + 32 < screenBottom ? captions?.get(c.sha) : undefined;
          const tagged = Boolean(c.tags?.length);
          const coreRadius = Math.min(hitRadius, NODE_R + (isCurrent ? 1.5 : tagged ? 1 : 0.5));
          const showHalo = lod !== 'overview' && (isCurrent || tagged) &&
            !isConflict && !isDiverged && !isSelected && !isHovered && !isDrop;

          return (
            <g
              key={c.sha}
              data-node-sha={c.sha}
              data-node-repo={block.path}
              className="git-commit-node"
              role="button"
              tabIndex={c.sha === tabStopSha && !lockedOut ? 0 : -1}
              onFocus={() => setKeyboardSha(c.sha)}
              aria-label={c.short + ' ' + c.subject}
              aria-pressed={isSelected}
              onKeyDown={(event) => {
                if (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) {
                  event.preventDefault();
                  const rect = event.currentTarget.getBoundingClientRect();
                  onNodeMenu?.(block.path, c.sha, rect.right, rect.bottom, event.currentTarget);
                  return;
                }
                const direction = event.key === 'ArrowLeft' ? [-1, 0] : event.key === 'ArrowRight' ? [1, 0]
                  : event.key === 'ArrowUp' ? [0, -1] : event.key === 'ArrowDown' ? [0, 1] : null;
                if (direction) {
                  event.preventDefault();
                  let nearest = '';
                  let distance = Infinity;
                  for (const [sha, point] of block.pos) {
                    const dx = point.x - cx;
                    const dy = point.y - cy;
                    const forward = dx * direction[0] + dy * direction[1];
                    if (forward <= 0) continue;
                    const lateral = Math.abs(dx * direction[1] + dy * direction[0]);
                    const score = forward + lateral * 3;
                    if (score < distance) {
                      distance = score;
                      nearest = sha;
                    }
                  }
                  if (nearest) event.currentTarget.ownerSVGElement
                    ?.querySelector<SVGElement>(`[data-node-sha="${CSS.escape(nearest)}"]`)?.focus();
                  return;
                }
                if (event.key !== 'Enter' && event.key !== ' ') return;
                event.preventDefault();
                if (event.shiftKey && onShiftSelect) onShiftSelect(block.path, c.sha);
                else if (event.key === 'Enter') {
                  onSelect(block.path, c.sha);
                  onOpenCommit(block.path, c.sha);
                }
                else onSelect(block.path, c.sha);
              }}
              onMouseEnter={(e) => onHover({ repo: block.path, sha: c.sha, cx: e.clientX, cy: e.clientY })}
              onMouseMove={(e) => onHover({ repo: block.path, sha: c.sha, cx: e.clientX, cy: e.clientY })}
              onMouseLeave={() => onHover(null)}
              onClick={(e) => {
                e.stopPropagation();
                // Shift+点：进入「对比 / 合并」的第二个节点（#4751）
                if (e.shiftKey && onShiftSelect) {
                  onShiftSelect(block.path, c.sha);
                  return;
                }
                onSelect(block.path, c.sha);
                if (e.detail <= 1) onOpenCommit(block.path, c.sha, true);
              }}
              onDoubleClick={(e) => {
                e.stopPropagation();
                onOpenCommit(block.path, c.sha);
              }}
              onMouseDown={(e) => onStartDrag(e, block.path, c.sha)}
              onContextMenu={(e) => {
                e.preventDefault();
                e.stopPropagation();
                onNodeMenu?.(block.path, c.sha, e.clientX, e.clientY, e.currentTarget);
              }}
            >
              {showHalo && (
                <circle className="git-tip-halo" cx={cx} cy={cy} r={Math.min(hitRadius, coreRadius + 2.5)}
                  stroke={tagged ? 'var(--accent-amber)' : 'var(--accent-blue)'} />
              )}
              <circle cx={cx} cy={cy} r={hitRadius} fill="transparent" />
              {isDiverged && !isConflict && (
                <circle className="git-node-diverged-ring" cx={cx} cy={cy} r={NODE_R + 3.2} />
              )}
              {isConflict && (
                <circle className="git-node-conflict-ring" cx={cx} cy={cy} r={NODE_R + 3.8} />
              )}
              <circle
                className="git-commit-ring"
                data-visible={isSelected || isHovered || isDrop}
                data-drop={isDrop}
                cx={cx} cy={cy}
                r={NODE_R + 4.5}
              />
              <circle
                className="git-commit-core"
                cx={cx} cy={cy}
                r={coreRadius}
                fill={color}
                data-current={isCurrent}
                data-source={dragSourceSha === c.sha}
                data-sync={syncState}
              />

              {/* LOD 分级标注：normal 显示分支胶囊与近期摘要，detail 额外显示作者与时间，overview 仅留点与块头 */}
              {lod !== 'overview' && screenY > (tagged ? 102 : 86) && screenY < screenBottom && localBranchesHere.length > 0 && (
                <g
                  transform={`translate(${cx} ${cy - NODE_R - (tagged ? 26 : 10) / zoom}) scale(${1 / zoom})`}
                  style={{ pointerEvents: 'none' }}
                >
                  {(() => {
                    const branchLabel = localBranchesHere.length > 1
                      ? `${localBranchesHere[0].name} +${localBranchesHere.length - 1}`
                      : localBranchesHere[0].name;
                    const clipped = branchLabel.length > 16 ? `${branchLabel.slice(0, 15)}…` : branchLabel;
                    const w = branchWidths.get(c.sha) ?? 32;
                    const isHeadBranch = localBranchesHere.some((b) => b.name === block.branch);
                    return (
                      <>
                        <rect
                          x={-w / 2}
                          y={-18}
                          width={w}
                          height={18}
                          rx={9}
                          fill={isHeadBranch ? 'var(--accent-blue-soft, rgba(59,130,246,0.18))' : 'var(--surface-chip, rgba(128,128,128,0.14))'}
                          stroke={isHeadBranch ? 'var(--accent-blue)' : 'var(--border-glass)'}
                          strokeWidth={1}
                        />
                        <text
                          x={0}
                          y={-5.5}
                          textAnchor="middle"
                          fontSize={10.5}
                          fontWeight={isHeadBranch ? 600 : 500}
                          fontFamily="var(--font-mono, monospace)"
                          fill={isHeadBranch ? 'var(--accent-blue)' : 'var(--text-primary)'}
                        >
                          {clipped}
                        </text>
                      </>
                    );
                  })()}
                </g>
              )}

              {caption && (
                <g
                  transform={`translate(${cx + caption.offset / zoom} ${cy + coreRadius + 18 / zoom}) scale(${1 / zoom})`}
                  style={{ pointerEvents: 'none' }}
                >
                  <text
                    x={0}
                    y={0}
                    textAnchor={caption.end ? 'end' : 'middle'}
                    fontSize={12.5}
                    fontWeight={isCurrent || isSelected ? 600 : 500}
                    fill="var(--text-primary)"
                  >
                    {caption.subject}
                  </text>
                  {caption.meta && screenY + 48 < screenBottom && (
                    <text
                      x={0}
                      y={16}
                      textAnchor={caption.end ? 'end' : 'middle'}
                      fontSize={11}
                      fill="var(--text-secondary)"
                    >
                      {caption.meta}
                    </text>
                  )}
                </g>
              )}
            </g>
          );
        })}

        {/* 空分支：从来源节点正下方占位，与实线共享完全一致的几何路径，仅以虚线区分 */}
        {emptyGhosts.map((g) => {
          const hoverKey = `__empty__:${g.branch.name}`;
          const hovered = isHoverRepo && hoveredSha === hoverKey;
          const isActiveGhost = g.branch.name === block.branch;
          const canSwitchGhost = !remoteOnly && !isActiveGhost && !!onCheckoutEmptyBranch;
          return (
            <g
              key={`empty-${g.branch.ref}`}
              data-empty-branch={g.branch.name}
              className="git-commit-node"
              role={canSwitchGhost ? 'button' : undefined}
              tabIndex={canSwitchGhost && !lockedOut ? 0 : undefined}
              aria-label={canSwitchGhost ? `切换到新分支 ${g.branch.name}` : `当前空分支 ${g.branch.name}`}
              style={{ cursor: canSwitchGhost ? 'pointer' : 'default' }}
              onMouseEnter={(e) => onHover({ repo: block.path, sha: hoverKey, cx: e.clientX, cy: e.clientY })}
              onMouseMove={(e) => onHover({ repo: block.path, sha: hoverKey, cx: e.clientX, cy: e.clientY })}
              onMouseLeave={() => onHover(null)}
              onKeyDown={(e) => {
                if (!canSwitchGhost || (e.key !== 'Enter' && e.key !== ' ')) return;
                e.preventDefault();
                onCheckoutEmptyBranch?.(g.branch.name);
              }}
              onClick={(e) => {
                if (!canSwitchGhost) return;
                e.stopPropagation();
                onCheckoutEmptyBranch?.(g.branch.name);
              }}
            >
              <path
                d={commitEdgePath({ x: g.fromX, y: g.fromY }, g)}
                className="git-commit-edge"
                data-edge-style="dashed"
                data-active={isActiveGhost}
                style={{ stroke: isActiveGhost ? undefined : workingNodeColor }}
              />
              <circle
                cx={g.x}
                cy={g.y}
                r={Math.max(NODE_R + 4, Math.min(block.spacing / 2 - 1, 10 / zoom))}
                fill="transparent"
              />
              <circle
                cx={g.x}
                cy={g.y}
                r={NODE_R}
                className="git-node-virtual"
                style={{ fill: workingNodeColor, stroke: workingNodeColor }}
              />
              {hovered && (
                <text
                  x={g.x}
                  y={g.y + 18}
                  textAnchor="middle"
                  fontSize={11}
                  fontFamily="var(--font-mono, monospace)"
                  fill={workingNodeColor}
                  style={{ pointerEvents: 'none' }}
                >
                  {canSwitchGhost ? `${g.branch.name}（点击切换）` : `${g.branch.name}（尚无提交）`}
                </text>
              )}
            </g>
          );
        })}

        {/* 未提交：半透半实（实线外环 + 半透填充 + 实心内核），与虚线共享统一几何 */}
        {uncommittedPos && (
          <g
            data-uncommitted-repo={block.path}
            className='git-commit-node'
            role='button'
            tabIndex={lockedOut ? -1 : 0}
            aria-label='查看未提交改动'
            onMouseEnter={(e) => onHover({ repo: block.path, sha: '__uncommitted__', cx: e.clientX, cy: e.clientY })}
            onMouseMove={(e) => onHover({ repo: block.path, sha: '__uncommitted__', cx: e.clientX, cy: e.clientY })}
            onMouseLeave={() => onHover(null)}
            onKeyDown={(e) => {
              if (e.key !== 'Enter' && e.key !== ' ') return;
              e.preventDefault();
              onOpenUncommitted(block.path);
            }}
            onClick={(e) => {
              e.stopPropagation();
              onOpenUncommitted(block.path, 'commit');
            }}
            onContextMenu={(e) => {
              if (!onWorkingMenu || lockedOut) return;
              e.preventDefault();
              e.stopPropagation();
              onWorkingMenu(block.path, 'uncommitted', e.clientX, e.clientY);
            }}
          >
            {currentTip && (
              <path
                className="git-commit-edge"
                data-edge-style="dashed"
                data-active="true"
                d={commitEdgePath(currentTip, uncommittedPos)}
              />
            )}
            <circle cx={uncommittedPos.x} cy={uncommittedPos.y}
              r={Math.max(NODE_R + 3, Math.min(block.spacing / 2 - 1, 10 / zoom))} fill="transparent" />
            <circle
              cx={uncommittedPos.x}
              cy={uncommittedPos.y}
              r={NODE_R + 0.4}
              className="git-node-uncommitted-outer"
              style={{ fill: workingNodeColor, stroke: workingNodeColor }}
            />
            <circle
              cx={uncommittedPos.x}
              cy={uncommittedPos.y}
              r={2.3}
              className="git-node-uncommitted-inner"
              style={{ fill: workingNodeColor }}
            />
            {isHoverRepo && hoveredSha === '__uncommitted__' && (
              <text
                x={uncommittedPos.x}
                y={uncommittedPos.y + 18}
                textAnchor="middle"
                fontSize={11}
                fontFamily="var(--font-mono, monospace)"
                fill={workingNodeColor}
                style={{ pointerEvents: 'none' }}
              >
                {block.dirtyCount > 0 ? `未提交 · ${block.dirtyCount}` : '未提交'}
              </text>
            )}
          </g>
        )}

        {/* 临时搁置：原位变灰占位，点击或右键可恢复未提交样式 */}
        {stashedPos && stashedEntry && (
          <g
            data-stashed-repo={block.path}
            className="git-commit-node"
            role="button"
            tabIndex={lockedOut ? -1 : 0}
            aria-label="恢复临时搁置的改动"
            onMouseEnter={(e) => onHover({ repo: block.path, sha: '__stashed__', cx: e.clientX, cy: e.clientY })}
            onMouseMove={(e) => onHover({ repo: block.path, sha: '__stashed__', cx: e.clientX, cy: e.clientY })}
            onMouseLeave={() => onHover(null)}
            onKeyDown={(e) => {
              if (e.key !== 'Enter' && e.key !== ' ') return;
              e.preventDefault();
              onStashPop?.(block.path, stashedEntry.ref);
            }}
            onClick={(e) => {
              e.stopPropagation();
              onStashPop?.(block.path, stashedEntry.ref);
            }}
            onContextMenu={(e) => {
              if (!onWorkingMenu || lockedOut) return;
              e.preventDefault();
              e.stopPropagation();
              onWorkingMenu(block.path, 'stashed', e.clientX, e.clientY, stashedEntry.ref);
            }}
          >
            {currentTip && (
              <path
                className="git-commit-edge"
                data-edge-style="dashed"
                d={commitEdgePath(currentTip, stashedPos)}
              />
            )}
            <circle cx={stashedPos.x} cy={stashedPos.y}
              r={Math.max(NODE_R + 3, Math.min(block.spacing / 2 - 1, 10 / zoom))} fill="transparent" />
            <circle
              cx={stashedPos.x}
              cy={stashedPos.y}
              r={NODE_R + 0.2}
              className="git-node-stashed"
            />
            {isHoverRepo && hoveredSha === '__stashed__' && (
              <text
                x={stashedPos.x}
                y={stashedPos.y + 18}
                textAnchor="middle"
                fontSize={11}
                fontFamily="var(--font-mono, monospace)"
                fill="var(--git-node-stash)"
                style={{ pointerEvents: 'none' }}
              >
                {block.stashCount > 1 ? `已搁置 · ${block.stashCount}（点此恢复）` : '已搁置（点此恢复）'}
              </text>
            )}
          </g>
        )}
      </svg>
    </article>
  );
}
