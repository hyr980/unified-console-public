import {
  buildRepoNavItems,
  checkRepoWriteAccess,
  computeRepoSnapshotFingerprint,
  pickInitialFocusRepo,
  resolveCanvasLod,
  searchAcrossRepos,
  type GitRepoSnapshot,
} from './gitNavigationModel.ts';
import type { GitRepo } from '../api/types';

let passed = 0;
let failed = 0;

function assert(cond: boolean, label: string) {
  if (cond) {
    passed += 1;
    console.log(`  ok   ${label}`);
  } else {
    failed += 1;
    console.error(`  FAIL ${label}`);
  }
}

function makeRepo(name: string): GitRepo {
  return { path: `D:\\repos\\${name}`, name, isRepo: true, origin: null, originNormalized: null };
}

function makeSnap(
  repo: GitRepo,
  opts: {
    branch?: string;
    dirty?: boolean;
    staged?: number;
    unstaged?: number;
    untracked?: number;
    upstream?: string | null;
    ahead?: number;
    behind?: number;
    graphError?: string | null;
    statusError?: string | null;
    commits?: Array<{ sha: string; subject: string; author: string; tags?: string[] }>;
  } = {},
): GitRepoSnapshot {
  const branch = opts.branch ?? 'main';
  const commits = (opts.commits ?? [{ sha: '1111111111111111111111111111111111111111', subject: 'init', author: 'Alice' }]).map((c) => ({
    sha: c.sha,
    short: c.sha.slice(0, 7),
    parents: [],
    author: c.author,
    authorEmail: `${c.author.toLowerCase()}@example.com`,
    date: '2026-12-30T00:00:00Z',
    subject: c.subject,
    tags: c.tags,
  }));
  const graph = opts.graphError
    ? null
    : {
        commits,
        branches: [{ ref: `refs/heads/${branch}`, name: branch, head: commits[0].sha, remote: false }],
        hasRemoteRefs: false,
      };
  const stagedCount = opts.staged ?? 0;
  const unstagedCount = opts.unstaged ?? 0;
  const untrackedCount = opts.untracked ?? 0;
  const dirtyCount = stagedCount + unstagedCount + untrackedCount;
  const status = opts.statusError
    ? null
    : {
        branch,
        dirty: opts.dirty ?? dirtyCount > 0,
        dirtyCount,
        stagedCount,
        unstagedCount,
        untrackedCount,
        stashes: [],
        stashCount: 0,
        ahead: opts.ahead ?? 0,
        behind: opts.behind ?? 0,
        upstream: opts.upstream === undefined ? 'origin/main' : opts.upstream,
        commitCount: commits.length,
      };
  const graphError = opts.graphError ?? null;
  const statusError = opts.statusError ?? null;
  return {
    repo,
    graph,
    status,
    attribution: {},
    graphError,
    statusError,
    error: graphError ?? statusError,
    fingerprint: computeRepoSnapshotFingerprint({ graph, status, attribution: {}, graphError, statusError }),
  };
}

console.log('场景1：首屏聚焦仓库选择（上次查看 > 有改动 > 首个可用，不自动锁定）');
{
  const r1 = makeRepo('alpha');
  const r2 = makeRepo('beta');
  const r3 = makeRepo('gamma');
  const map = new Map<string, GitRepoSnapshot>([
    [r1.path, makeSnap(r1, { dirty: false })],
    [r2.path, makeSnap(r2, { dirty: true, unstaged: 2 })],
    [r3.path, makeSnap(r3, { graphError: 'fatal: bad repo' })],
  ]);
  const items = buildRepoNavItems([r1, r2, r3], map);
  assert(pickInitialFocusRepo(items, r1.path) === r1.path, '优先上次查看的可用仓库');
  assert(pickInitialFocusRepo(items, r3.path) === r2.path, '上次查看的仓库失败时回退首个有改动仓库');
  assert(pickInitialFocusRepo(items, null) === r2.path, '无记录时选首个有改动的本地仓库');
  assert(pickInitialFocusRepo([items[0], items[2]], null) === r1.path, '无改动时选首个可用仓库');
  assert(pickInitialFocusRepo([items[2]], null) === null, '全部失败返回 null');
}

console.log('场景2：导航状态区分（错误 / 状态未知 / 冲突 / 有改动 / 无上游 / 无改动）');
{
  const rErr = makeRepo('err');
  const rStatusErr = makeRepo('status-err');
  const rConflict = makeRepo('conflict');
  const rNoUp = makeRepo('no-up');
  const rClean = makeRepo('clean');
  const map = new Map<string, GitRepoSnapshot>([
    [rErr.path, makeSnap(rErr, { graphError: 'disk io error' })],
    [rStatusErr.path, makeSnap(rStatusErr, { statusError: 'status timeout' })],
    [rConflict.path, makeSnap(rConflict, { dirty: true, unstaged: 1 })],
    [rNoUp.path, makeSnap(rNoUp, { upstream: null })],
    [rClean.path, makeSnap(rClean, { upstream: 'origin/main', ahead: 2, behind: 1 })],
  ]);
  const items = buildRepoNavItems([rErr, rStatusErr, rConflict, rNoUp, rClean], map, undefined, rConflict.path);
  const byName = (name: string) => items.find((i) => i.name === name)!;
  assert(byName('err').statusKind === 'error' && byName('err').graphError === 'disk io error', '图失败标 error 并保留原因');
  assert(byName('status-err').statusKind === 'error' && byName('status-err').statusError === 'status timeout', '状态失败不显示干净，标 error');
  assert(byName('conflict').statusKind === 'conflict' && byName('conflict').hasConflict, '冲突优先标 conflict');
  assert(byName('no-up').statusKind === 'no-upstream', '无上游独立区分');
  assert(byName('clean').statusKind === 'clean' && byName('clean').ahead === 2 && byName('clean').behind === 1, '无改动且保留领先/落后');
}

console.log('场景3：跨库搜索（库名 / 分支 / 标签 / 提交说明 / 作者 / SHA）');
{
  const r1 = makeRepo('alpha');
  const r2 = makeRepo('beta-app');
  const map = new Map<string, GitRepoSnapshot>([
    [
      r1.path,
      makeSnap(r1, {
        branch: 'feat/nav',
        commits: [
          { sha: 'abcdef1234567890abcdef1234567890abcdef12', subject: 'add sidebar search', author: 'Yirui', tags: ['v1.2.0'] },
        ],
      }),
    ],
    [
      r2.path,
      makeSnap(r2, {
        branch: 'main',
        commits: [
          { sha: '9988776655443322110099887766554433221100', subject: 'fix login', author: 'Bob' },
        ],
      }),
    ],
  ]);
  assert(searchAcrossRepos('beta', [r1, r2], map).some((h) => h.kind === 'repo' && h.repoPath === r2.path), '按库名命中');
  assert(searchAcrossRepos('feat/nav', [r1, r2], map).some((h) => h.kind === 'branch' && h.repoPath === r1.path), '按分支命中');
  assert(searchAcrossRepos('v1.2.0', [r1, r2], map).some((h) => h.kind === 'tag' && h.sha?.startsWith('abcdef1')), '按标签命中');
  assert(searchAcrossRepos('sidebar', [r1, r2], map).some((h) => h.kind === 'commit' && h.repoPath === r1.path), '按提交说明命中');
  assert(searchAcrossRepos('Yirui', [r1, r2], map).some((h) => h.kind === 'commit' && h.repoPath === r1.path), '按作者命中');
  assert(searchAcrossRepos('9988776', [r1, r2], map).some((h) => h.kind === 'commit' && h.repoPath === r2.path), '按短 SHA 命中');
}

console.log('场景4：指纹覆盖标签/暂存/stash（不只看 HEAD）');
{
  const r1 = makeRepo('alpha');
  const s1 = makeSnap(r1, { staged: 0, unstaged: 1 });
  const s2 = makeSnap(r1, { staged: 1, unstaged: 0 });
  const s3 = makeSnap(r1, {
    staged: 0,
    unstaged: 1,
    commits: [{ sha: '1111111111111111111111111111111111111111', subject: 'init', author: 'Alice', tags: ['v0.1'] }],
  });
  assert(s1.fingerprint !== s2.fingerprint, '暂存/未暂存变化触发指纹变化');
  assert(s1.fingerprint !== s3.fingerprint, '同 HEAD 新增标签触发指纹变化');
}

console.log('场景5：画布 LOD 缩放分级');
{
  assert(resolveCanvasLod(0.3) === 'overview', '缩远 < 0.45 走 overview');
  assert(resolveCanvasLod(0.62) === 'normal', '常规 0.45~0.95 走 normal');
  assert(resolveCanvasLod(1.0) === 'detail', '放大 >= 0.95 走 detail');
}

console.log('场景6：锁库跨库写防护（锁 A 禁写 B，给出明确提示）');
{
  const names = new Map([
    ['D:\\repos\\alpha', 'alpha'],
    ['D:\\repos\\beta', 'beta'],
  ]);
  const getName = (p: string) => names.get(p) ?? p;
  assert(checkRepoWriteAccess('D:\\repos\\alpha', null, getName).allowed === true, '未锁定时允许');
  assert(checkRepoWriteAccess('D:\\repos\\alpha', 'D:\\repos\\alpha', getName).allowed === true, '锁定本库时允许');
  const blocked = checkRepoWriteAccess('D:\\repos\\beta', 'D:\\repos\\alpha', getName);
  assert(blocked.allowed === false, '锁 A 时拒绝写 B');
  assert(!blocked.allowed && blocked.message.includes('alpha') && blocked.message.includes('beta') && blocked.message.includes('退出选择'), '拒绝提示明确包含锁定库、目标库与操作指引');
}

console.log('场景7：仓库导航按最近提交时间倒序（无提交/读取失败排后）');
{
  const rOld = makeRepo('old-repo');
  const rNew = makeRepo('new-repo');
  const rFail = makeRepo('fail-repo');
  const sOld = makeSnap(rOld);
  sOld.graph!.commits[0].date = '2026-12-01T10:00:00+08:00';
  const sNew = makeSnap(rNew);
  sNew.graph!.commits[0].date = '2026-12-30T15:00:00+08:00';
  const sFail = makeSnap(rFail, { graphError: '读取失败' });
  const sorted = buildRepoNavItems([rFail, rOld, rNew], new Map([[rOld.path, sOld], [rNew.path, sNew], [rFail.path, sFail]]));
  assert(
    sorted.map((x) => x.name).join(',') === 'new-repo,old-repo,fail-repo',
    '按最近提交时间倒序，失败/无提交排最后',
  );
}

console.log(`\n${passed} passed / ${failed} failed`);
if (failed > 0) throw new Error(`${failed} assertions failed`);
