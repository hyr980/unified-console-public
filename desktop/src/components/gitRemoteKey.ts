/**
 * 远端层的「身份键」（#4768②）—— 纯函数，断言在 gitRemoteKey.check.ts。
 *
 * 为什么需要它：远端层的刷新原来只依赖 `remoteAvailable` 这个布尔值。
 * 从账号 A 切到账号 B 时布尔值一直是 true，effect 不会重跑，画布上还挂着 A 的
 * 远端仓库；换号/掉线期间返回的旧响应也可能把新号的数据盖掉。
 *
 * 现在改用「账号 + 联网态 + gh 版本」拼出来的键：
 *   · 同一账号反复刷新 → 键不变（不做无谓重拉）；
 *   · A → B → 键变，必须重拉；
 *   · 掉线/未登录/没装 gh → 统一 'off'（整层隐藏，不删仓库、不退出账号）；
 *   · 响应回来时键已经变了 → 判定过期，丢弃。
 */

export interface RemoteStatusLike {
  ghInstalled?: boolean;
  loggedIn?: boolean;
  online?: boolean;
  login?: string;
  ghVersion?: string;
}

/** 远端层可用 = 装了 gh + 已登录 + 联网。 */
export function remoteLayerUsable(s: RemoteStatusLike | null | undefined): boolean {
  return s?.ghInstalled === true && s.loggedIn === true && s.online === true;
}

/** 身份键：可用时是 `账号|on|gh版本`，否则统一 `off`。 */
export function remoteLayerKey(s: RemoteStatusLike | null | undefined): string {
  if (!remoteLayerUsable(s)) return 'off';
  return `${s?.login ?? ''}|on|${s?.ghVersion ?? ''}`;
}

/**
 * 这次响应还算不算数。
 *
 * ⚠️ 键不同就是过期：比如请求发出时是 A，回来时已经切到 B（或掉线），
 * 那份数据属于上一个账号，不能写进当前画布。
 */
export function isStaleResponse(responseKey: string, currentKey: string): boolean {
  return responseKey !== currentKey;
}
