import { resolveCanvasLod } from '../gitNavigationModel';
import type { GitAttributionBySha } from '../../api/types';

// ── 传给画布的视图模型 ─────────────────────────────────────────────────────

export interface CanvasCommitVM {
  sha: string;
  short: string;
  parents: string[];
  author: string;
  date: string;
  subject: string;
  state?: 'both' | 'local' | 'remote';
  /** 归因：谁提交的、谁推送的（undefined = 外面跑的 git，显示「操作者未知」） */
  attribution?: GitAttributionBySha;
}

export interface CanvasBranchVM {
  ref: string;
  name: string;
  head: string;
  remote: boolean;
  diverged?: boolean;
  ahead?: number;
  behind?: number;
}

export interface RepoBlockInput {
  path: string;
  name: string;
  branch: string;
  originNormalized?: string | null;
  commits: CanvasCommitVM[];
  branches: CanvasBranchVM[];
  dirty: boolean;
  dirtyCount: number;
  hasRemoteRefs: boolean;
  /** 冲突中的两个分支末端 sha（后端 merge-conflict 后填） */
  conflictTips?: [string, string];
}

export interface DragState {
  kind: 'branch' | 'merge';
  fromRepo: string;
  fromSha: string;
  /**
   * 起点：**屏幕坐标（client）**，mousedown 时记下。
   *
   * ⚠️ 2026-12-09 修：这两个字段一直是 client 坐标（阈值判定要用同坐标系比），
   * 但预览线曾经直接拿它当画布世界坐标画 —— 起点就跑偏到屏幕右下角去了。
   * 画预览前必须先 `toWorld()` 换算。
   */
  fromX: number;
  fromY: number;
  /** 终点：**画布世界坐标**（跟鼠标走） */
  toX: number;
  toY: number;
  /**
   * 鼠标离开起点超过 `DRAG_BRANCH_THRESHOLD` 了没。
   *
   * false = 只是按在节点上（点一下），此时既不画预览也不上报给外层；
   * true 才算拖拽。原先一 mousedown 就上报，点一下节点也会弹「建分支」抽屉。
   */
  moved?: boolean;
  /** 落在哪个节点上（merge 才有） */
  targetSha?: string;
  targetRepo?: string;
}

/**
 * 纯远端块的 path 约定：`github://owner/name`（#4720 / #4690）。
 *
 * 用伪路径而不是本地路径：画布上「这个块没有本地副本」必须一眼分得清，
 * 否则本地那套交互（拖出分支、切分支、推送）会落到一个不存在的仓库上。
 */
export function remotePath(owner: string, name: string): string {
  return `github://${owner}/${name}`;
}

/** 认得出 `github://owner/name` 就返回 {owner, name}，否则 null（本地块）。 */
export function parseRemotePath(path: string): { owner: string; name: string } | null {
  const PREFIX = 'github://';
  if (!path.startsWith(PREFIX)) return null;
  const rest = path.slice(PREFIX.length);
  const i = rest.indexOf('/');
  if (i <= 0 || i === rest.length - 1) return null;
  return { owner: rest.slice(0, i), name: rest.slice(i + 1) };
}

/**
 * Git 无限画布（2026-12-09 重做）。
 *
 * ## 为什么用 SVG 而不是 canvas
 * 节点要能挂 hover / click / dblclick / 拖拽四种交互，SVG 每个节点是真实元素，
 * 命中判定和事件冒泡由浏览器负责；canvas 得自己算命中还要处理 DPR。
 * 节点数量级是「几个仓库 × 几十笔提交」，SVG 完全够用。
 *
 * ## 透明底（硬要求）
 * 画布**不画底色**，让全局那层带鼠标动效的点阵（UcSplashAndDots）透出来。
 * 同 VectorGraph3DCanvas 的做法 —— 那边踩过：画布不透明会把点阵和四色流光整个盖掉。
 *
 * ## 不套物理模拟
 * 老大明确「节点漂移就不要」。固定轨道、左旧右新、连线按真实父提交关系。
 */
export function readableZoom(zoom: number) {
  return resolveCanvasLod(zoom) === 'overview' ? 1 : zoom;
}
