/**
 * Runnable checks for `memberClassification` unified local/remote判定.
 *
 * Run:
 *   node --experimental-strip-types desktop/src/utils/memberClassification.check.ts
 */

import {
  buildMemberEvidenceMap,
  classifyMember,
  classifyMemberById,
  normalizeDotWakeTargetIds,
  partitionMembersByKind,
} from './memberClassification.ts';

let passed = 0;
let failed = 0;

function check(name: string, cond: boolean, detail: unknown = '') {
  if (cond) {
    passed += 1;
    console.log(`  ok   ${name}`);
  } else {
    failed += 1;
    console.log(`  FAIL ${name}${detail === '' ? '' : ` -- ${String(detail)}`}`);
  }
}

// 1) Confirmed local host evidence
check('hosts non-empty => local', classifyMember({ hasHosts: true }) === 'local');
check('wakeMethods plugin => local', classifyMember({ hasPluginWakeMethod: true }) === 'local');
check(
  'offline local member with hosts => still local',
  classifyMember({ hasHosts: true, online: false }) === 'local',
);
check(
  'offline local member with plugin wakeMethod => still local',
  classifyMember({ hasPluginWakeMethod: true, online: false }) === 'local',
);

// 2) Registered remote member WITHOUT local host evidence is remote regardless of online/offline
check(
  'offline remote target (no hosts/plugin) => remote',
  classifyMember({ isDotWakeTarget: true, online: false }) === 'remote',
);
check(
  'ONLINE remote target (no hosts/plugin, heartbeat only) => STILL remote',
  classifyMember({ isDotWakeTarget: true, online: true }) === 'remote',
);

// 3) Confirmed local host evidence overrides dot-wake membership
check(
  'dot-wake target WITH hosts => local',
  classifyMember({ isDotWakeTarget: true, hasHosts: true, online: false }) === 'local',
);
check(
  'dot-wake target WITH plugin wake => local',
  classifyMember({ isDotWakeTarget: true, hasPluginWakeMethod: true, online: false }) === 'local',
);

// 4) Fallback when no evidence exists (newly registered member)
check('no evidence => local', classifyMember({}) === 'local');
check('null evidence => local', classifyMember(null) === 'local');
check('online only without remote list => local fallback', classifyMember({ online: true }) === 'local');

// 5) Pitfall guards: email wakeMethod alone does NOT classify remote; online alone does NOT classify local
const pitfallMap = buildMemberEvidenceMap(
  [
    { id: 'remote-online-1', hosts: {} },
    { id: 'remote-offline-2', hosts: [] },
    { id: 'local-offline-plugin', hosts: {} },
    { id: 'local-offline-hosts', hosts: { '127.0.0.1:19392': {} } },
    { id: 'email-only-unlisted', hosts: {} },
    { id: 'brand-new-agent', hosts: {} },
  ],
  [
    { id: 'remote-online-1', online: true, wakeMethods: ['email'] },
    { id: 'remote-offline-2', online: false, wakeMethods: ['email'] },
    { id: 'local-offline-plugin', online: false, wakeMethods: ['plugin'] },
    { id: 'local-offline-hosts', online: false, wakeMethods: [] },
    { id: 'email-only-unlisted', online: false, wakeMethods: ['email'] },
    { id: 'brand-new-agent', online: false, wakeMethods: [] },
  ],
  [{ id: 'remote-online-1' }, { id: 'remote-offline-2' }],
);

check(
  'online remote member with wakeMethods=[email] & hosts=0 => remote',
  classifyMemberById('remote-online-1', pitfallMap) === 'remote',
);
check(
  'offline remote member with wakeMethods=[email] & hosts=0 => remote',
  classifyMemberById('remote-offline-2', pitfallMap) === 'remote',
);
check(
  'offline true local member with plugin wakeMethod => local',
  classifyMemberById('local-offline-plugin', pitfallMap) === 'local',
);
check(
  'offline true local member with hosts => local',
  classifyMemberById('local-offline-hosts', pitfallMap) === 'local',
);
check(
  'email wakeMethod alone (not in dot-wake targets) does NOT force remote',
  classifyMemberById('email-only-unlisted', pitfallMap) === 'local',
);
check(
  'brand new member with no evidence defaults to local',
  classifyMemberById('brand-new-agent', pitfallMap) === 'local',
);

// 6) Arbitrary IDs (zero hardcoded member names) & partition order preservation
const normalized = normalizeDotWakeTargetIds([
  { id: '  Zeta-Remote ' },
  { id: '' },
  { id: null },
]);
check('normalizeDotWakeTargetIds lowercases and filters blanks', normalized.size === 1 && normalized.has('zeta-remote'));

const arbitraryMap = buildMemberEvidenceMap(
  [
    { id: 'alpha-99', hosts: { '127.0.0.1:1': {} } },
    { id: 'beta-88', hosts: {} },
    { id: 'gamma-77', hosts: {} },
    { id: 'delta-66', hosts: {} },
  ],
  [
    { id: 'alpha-99', online: false, wakeMethods: [] },
    { id: 'beta-88', online: true, wakeMethods: ['email'] },
    { id: 'gamma-77', online: false, wakeMethods: ['plugin'] },
    { id: 'delta-66', online: false, wakeMethods: ['email'] },
  ],
  [{ id: 'beta-88' }, { id: 'delta-66' }],
);
const partitioned = partitionMembersByKind(
  [
    { id: 'alpha-99' },
    { id: 'beta-88' },
    { id: 'gamma-77' },
    { id: 'delta-66' },
  ],
  arbitraryMap,
);
check(
  'partition preserves order and keeps both online & offline remotes out of local',
  partitioned.local.map((m) => m.id).join(',') === 'alpha-99,gamma-77' &&
    partitioned.remote.map((m) => m.id).join(',') === 'beta-88,delta-66',
  JSON.stringify(partitioned),
);

console.log(`\n${passed} passed, ${failed} failed`);
if (failed > 0) throw new Error(`${failed} check(s) failed`);
