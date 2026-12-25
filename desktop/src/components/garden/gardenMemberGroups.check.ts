/**
 * `gardenMemberGroups` 的可证伪断言（2026-12-16）。
 *
 * 跑法：node --experimental-strip-types desktop/src/components/garden/gardenMemberGroups.check.ts
 *
 * 反判据：
 *   - 如果实现里硬编码了任何成员名，下面「换一批完全不同的名字」那组会红；
 *   - 如果只把 dot-wake 成员一律归 remote 而不看本机直连证据，第 4 条会红（本机活着的成员在 dot-wake 里也应留在主列表）；
 *   - 如果所有成员都被塞进 remote，本地成员那条会红。
 */

import {
  classifyWakeMode,
  groupMembersByWakeMode,
  buildWakeEvidenceMap,
  dotWakeTargetIdSet,
} from './gardenMemberGroups.ts';

let passed = 0;
let failed = 0;
function check(name: string, cond: boolean, detail: unknown = '') {
  if (cond) {
    passed += 1;
    console.log(`  ok   ${name}`);
  } else {
    failed += 1;
    console.log(`  FAIL ${name}${detail === '' ? '' : ` —— ${String(detail)}`}`);
  }
}

// 1) 纯证据分类（与 memberClassification 统一判据对齐）
check('hosts 非空判定本机直连', classifyWakeMode({ hasHosts: true }) === 'local');
check('plugin wakeMethod 判定本机直连', classifyWakeMode({ isDotWakeTarget: true, hasPluginWakeMethod: true }) === 'local');
check('仅 office online（无 hosts/plugin）不再抵消 dot-wake（避免在线远程成员误判本地）', classifyWakeMode({ isDotWakeTarget: true, officeOnline: true }) === 'remote');
check('仅 officeBinding 不再单独抵消 dot-wake（避免 any_bind 误判）', classifyWakeMode({ isDotWakeTarget: true, hasOfficeBinding: true }) === 'remote');
check('仅历史 sessions 不再单独抵消 dot-wake', classifyWakeMode({ isDotWakeTarget: true, hasSessions: true }) === 'remote');
check('命中 dot-wake 且无任何本机证据 → remote', classifyWakeMode({ isDotWakeTarget: true }) === 'remote');
check(
  '命中 dot-wake 但本机有 hosts → 仍 local（不误藏活着的成员）',
  classifyWakeMode({ isDotWakeTarget: true, hasHosts: true }) === 'local',
);
check('两边都无证据默认 local', classifyWakeMode({}) === 'local');
check('null 证据默认 local', classifyWakeMode(null) === 'local');

// 2) 零硬编码：换一批完全不同的名字，分组只由证据决定
const alienMembers = [
  { id: 'alpha-xyz', name: 'A' },
  { id: 'beta-qqq', name: 'B' },
  { id: 'gamma-777', name: 'C' },
];
const alienEvidence = buildWakeEvidenceMap(
  [
    { id: 'alpha-xyz', hosts: { '127.0.0.1:1': {} }, sessions: 3, officeBinding: { sessionId: 's-a' } },
    { id: 'beta-qqq', hosts: {}, sessions: 0, officeBinding: null },
    { id: 'gamma-777', hosts: {}, sessions: 0, officeBinding: null },
  ],
  ['alpha-xyz'],
  ['beta-qqq'],
);
const alienGrouped = groupMembersByWakeMode(alienMembers, alienEvidence);
check(
  '任意名字都能按证据分组（首成员 local、命中 targets 且无直连的进 remote）',
  alienGrouped.localMembers.map((m) => m.id).join(',') === 'alpha-xyz,gamma-777' &&
    alienGrouped.remoteWakeMembers.map((m) => m.id).join(',') === 'beta-qqq',
  JSON.stringify({
    local: alienGrouped.localMembers.map((m) => m.id),
    remote: alienGrouped.remoteWakeMembers.map((m) => m.id),
  }),
);

// 3) 形状兼容：真实控制面 /overview agents 回包（含 hosts 对象、officeBinding）
const realAgents = [
  { id: 'a1', hosts: { '127.0.0.1:19392': { pid: null } }, sessions: 95, officeBinding: { purpose: 'office', sessionId: 'sid-1' } },
  { id: 'mail-only-1', hosts: {}, sessions: 0, officeBinding: null },
];
const realTargets = dotWakeTargetIdSet([{ id: 'mail-only-1' }, { id: '  ' }, { id: null }]);
const realMap = buildWakeEvidenceMap(realAgents, ['a1'], realTargets);
check('dot-wake id 集合规范化（去空白/空项）', realTargets.size === 1 && realTargets.has('mail-only-1'), [...realTargets].join(','));
const realGrouped = groupMembersByWakeMode(
  [
    { id: 'a1', name: 'A1' },
    { id: 'mail-only-1', name: 'Mail One' },
  ],
  realMap,
);
check('真实形状：live agent 留主列表、mail-only 进 remote', realGrouped.localMembers.length === 1 && realGrouped.localMembers[0].id === 'a1' && realGrouped.remoteWakeMembers.length === 1 && realGrouped.remoteWakeMembers[0].id === 'mail-only-1');

// 4) dot-wake 里登记了、但本机其实有直连 host 的成员必须留在主列表
const bothMap = buildWakeEvidenceMap(
  [{ id: 'both-x', hosts: { '127.0.0.1:2': {} }, sessions: 5, officeBinding: null }],
  [],
  ['both-x'],
);
check('既在 dot-wake 又有 hosts 的本机成员 → local', classifyWakeMode(bothMap.get('both-x')) === 'local');

// 5) target 里有、agents 里没有的 id → remote（没有本机证据）
const orphanMap = buildWakeEvidenceMap([], [], ['orphan-mail-1']);
check('agents 里缺席的 dot-wake 目标按 remote 处理', classifyWakeMode(orphanMap.get('orphan-mail-1')) === 'remote');

// 6) 缺省安全
check('agents 为 null 不抛错', buildWakeEvidenceMap(null, null, null).size === 0);
check('分组不改变原始顺序', (() => {
  const g = groupMembersByWakeMode(
    [
      { id: 'l2', name: 'l2' },
      { id: 'r1', name: 'r1' },
      { id: 'l1', name: 'l1' },
      { id: 'r2', name: 'r2' },
    ],
    new Map<string, { isDotWakeTarget?: boolean }>([
      ['r1', { isDotWakeTarget: true }],
      ['r2', { isDotWakeTarget: true }],
    ]) as never,
  );
  return g.localMembers.map((m) => m.id).join(',') === 'l2,l1' && g.remoteWakeMembers.map((m) => m.id).join(',') === 'r1,r2';
})());

// 7) 注意：本文件也在 tsc 的 include 内，不依赖 node 类型（项目没装 @types/node），
//    所以这里只做纯逻辑断言；「实现文件不含硬编码成员名」的静态检查由构建后 grep 验证。

console.log(`\n${passed} passed, ${failed} failed`);
if (failed > 0) throw new Error(`${failed} check(s) failed`);
