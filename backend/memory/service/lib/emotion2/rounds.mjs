// 「这一行轮次记录自不自洽」—— 脏行的唯一判据。
//
// ⚠️ 为什么单独一个文件：这条判据有**三个读点**（费劲度基线、agent 清单的轮数、
//    当前状态取最近一行），分散在三处各写一遍条件，迟早漂移成三种口径。
//    而且它必须被 engine 和 store 同时引用，放任何一个里面都会让另一个反向依赖。
//
// ⚠️ 判据为什么是「有工具调用但 0 步」而不是「0 步 0 字」：
//    工具调用**必然**发生在某个 step 里（`step/start` 计数）。0 步却有工具调用
//    在物理上不自洽 —— 这是数据自身的不变量，不是拍出来的阈值。
//
// 实证（2026-11-19，生产库）：
//   · 这条判据精确命中 fish 库里 2026-11-02～11-18 攒下的 2327 行（`round_id` 全空），
//     它们承载 3958 次工具调用 —— 数与「有工具」自相矛盾
//   · antigravity / codex **各命中 0 行**
//   · 对照组「有步数但没思考」的 80 行合法数据**一条没误伤**（只调工具不思考是正常的）
//   · 反过来，绝不能拿 `reasoning_chars=0` 单独当条件：antigravity 报的是整场累计，
//     它的 0 字是**真的没有 reasoning**，不是脏。
//
// 历史：那批脏行是「去抖报上来的那一轮还没结束」造成的重复上报。根因已在代码层修掉
// （`d18acc2` 轮次边界 / `824162b` 分清"刚结束"与"当前" / `c3c0699` 空 round_id 绕过唯一索引），
// 2026-11-19 当天新脏行 0 条。这里的判据只用于**读的时候剔掉历史脏行**，不删数据。

/** SQL 片段：直接拼进 WHERE（调用方负责拼 `AND`/`WHERE` 的位置） */
export const SANE_ROUND_SQL = 'NOT (COALESCE(steps,0)=0 AND COALESCE(tool_calls,0)>0)'

/**
 * 同一条判据的 JS 版。
 * @param {object} row 一行 emo2_rounds（字段名可带下划线或驼峰）
 * @returns {boolean} true＝这一行自洽，可以进统计/基线
 */
export function isRoundRowSane(row) {
  if (!row) return false
  const steps = Number(row.steps) || 0
  const tools = Number(row.tool_calls ?? row.toolCalls) || 0
  return !(steps === 0 && tools > 0)
}

export default { SANE_ROUND_SQL, isRoundRowSane }
