/**
 * `gitRemoteKey` 的可证伪断言（#4768②）。
 *
 * 跑法：node --experimental-strip-types desktop/src/components/gitRemoteKey.check.ts
 *
 * 反判据：如果实现还是只看「可用/不可用」这个布尔值，
 * A → B 的键会完全一样（下面第 3 条会红），换号后根本不会重拉。
 */

import { remoteLayerKey, remoteLayerUsable, isStaleResponse } from './gitRemoteKey.ts';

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

const A = { ghInstalled: true, loggedIn: true, online: true, login: 'alice', ghVersion: '2.61.0' };
const B = { ghInstalled: true, loggedIn: true, online: true, login: 'bob', ghVersion: '2.61.0' };

// 1) 可用性判据：三项全真才算可用
check('三项全真才可用', remoteLayerUsable(A) === true);
check('没登录不可用', remoteLayerUsable({ ...A, loggedIn: false }) === false);
check('断网不可用', remoteLayerUsable({ ...A, online: false }) === false);
check('没装 gh 不可用', remoteLayerUsable({ ...A, ghInstalled: false }) === false);
check('没状态不可用', remoteLayerUsable(null) === false);

// 2) 同一账号刷新多次 → 键稳定（不该触发重拉）
check('同账号键稳定', remoteLayerKey(A) === remoteLayerKey({ ...A }));
check('键里带账号名', remoteLayerKey(A).includes('alice'));

// 3) A → B 键必须变（这就是「换号要重拉」的判据）
check('换号键要变', remoteLayerKey(A) !== remoteLayerKey(B), `${remoteLayerKey(A)} vs ${remoteLayerKey(B)}`);

// 4) 掉线 / 退出 / 没装 → 统一 off（整层隐藏，不删仓库不退出账号）
check('断网是 off', remoteLayerKey({ ...A, online: false }) === 'off');
check('退出登录是 off', remoteLayerKey({ ...A, loggedIn: false }) === 'off');
check('没装 gh 是 off', remoteLayerKey({ ...A, ghInstalled: false }) === 'off');
check('没状态是 off', remoteLayerKey(undefined) === 'off');

// 5) 掉线重连：off → 键恢复，重新可用
const offlineKey = remoteLayerKey({ ...A, online: false });
const backKey = remoteLayerKey(A);
check('重连后键恢复', offlineKey === 'off' && backKey !== 'off');

// 6) 过期响应判定
check('键相同不算过期', isStaleResponse(remoteLayerKey(A), remoteLayerKey(A)) === false);
check('切号后旧响应过期', isStaleResponse(remoteLayerKey(A), remoteLayerKey(B)) === true);
check('掉线后旧响应过期', isStaleResponse(remoteLayerKey(A), 'off') === true);
check('回连后掉线期间的响应过期', isStaleResponse('off', remoteLayerKey(A)) === true);

// 7) gh 版本变了也要重拉（升级 gh 后能力可能变）
check(
  'gh 版本变要重拉',
  remoteLayerKey(A) !== remoteLayerKey({ ...A, ghVersion: '2.62.0' }),
);

console.log(`\n${passed} passed / ${failed} failed`);
if (failed > 0) throw new Error(`${failed} 条断言失败`);
