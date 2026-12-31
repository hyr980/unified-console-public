import { type GitErrorCode } from '../../api/client';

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
