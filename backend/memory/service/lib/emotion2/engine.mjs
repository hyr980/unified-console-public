// 编排层：一轮事实 → 完整情绪状态。
//
// 数据流：
//   客观事实（steps/tools/fails/reasoning字数） ──算术──→ 费劲度
//   英文结算句 ──goemotions 模型──→ 正负分布 ──→ 成果度
//                    ↓
//        ┌───────────┴───────────┐
//      连续 VA                支配度（算术）
//        ↓
//   心境（慢积分） → 落差 → 情绪强度
//        ↓
//   词表贴词 → 情绪词（可混合）
//
// 设计原则：模型只读语言，算术只算事实，两边不越界。
import { effortOf, outcomeOf } from './signal.mjs'
import { vadOf, dominanceOf, rpeOf } from './affect.mjs'
import { updateMood, deviation } from './mood.mjs'
import { updateRelation, relationGain, allowedTowardUser } from './relation.mjs'
import { labelOf, labelFromDistribution, adjustByEffort, loadLexicon } from './label.mjs'
import { scoreOutcome, outcomeFromScore } from './outcome.mjs'
import { vaFromDistribution, modulateByEffort } from './vector.mjs'
import { roundProbe } from './session.mjs'
import { SANE_ROUND_SQL } from './rounds.mjs'
import { pushEpisode, sootheNegatives, queueToItems, ensureEpisodeTable, WORK_MIN_IMPORTANCE, WORK_MIN_EFFORT, categoryOf, moodDrive, maybeRuminate } from './episodes.mjs'
import { ingestUserTurn } from './empathy.mjs'

/**
 * 由客观计数生成英文结算句。
 *
 * 为什么这句由后端拼、不让插件写：
 *   插件只该填事实；「这话怎么说」的判断留在后端，插件换版本不用跟着改。
 * 为什么是英文：
 *   实测中文送进 goemotions 会被 ByteLevel BPE 切成 UTF-8 字节碎片，
 *   28 个标签全判 neutral 0.97。英文零成本且模型读得准。
 * 为什么把「费劲」也写进去：
 *   只写成败时，模型对「绕圈完成」和「一次做成」都给 approval 0.5 左右，分不开；
 *   把过程写进同一句后，模型能读到「many wrong turns」这层差别。
 *
 * @param {object} f {turn, steps, toolCalls, toolFails, reasoningChars}
 * @param {string} verdict 'success' | 'minor' | 'fail'
 */
export function settlementSentence(f, verdict) {
  const head = `Round ${f.turn ?? '?'}: ${f.steps || 0} steps, ${f.toolCalls || 0} tool calls, ${f.toolFails || 0} failures.`

  // 费劲描述：按步数、思考量、**工具调用次数**分档。
  // ⭐ 2026-11-02 18:33 用户定：工具调用次数才是费劲度的主信号
  //    （成败不看它，见 verdictOf）。阈值是初值：一次做成大约十来个调用，
  //    来回绕圈会到二三十。跑久了看日志调。
  const steps = Number(f.steps) || 0
  const chars = Number(f.reasoningChars) || 0
  const tools = Number(f.toolCalls) || 0
  let effortPhrase = ''
  if (steps <= 8 && chars < 5000 && tools <= 10) effortPhrase = ' It went quickly and smoothly, first try.'
  else if (steps >= 25 || chars >= 25000 || tools >= 40) effortPhrase = ' It took a long time of careful work and many steps, going back and forth.'
  else if (steps >= 15 || chars >= 12000 || tools >= 25) effortPhrase = ' It took a fair amount of steady work.'

  if (verdict === 'success') return `${head}${effortPhrase} The task succeeded. Everything is done.`
  if (verdict === 'minor') return `${head}${effortPhrase} The task succeeded overall, with one minor issue along the way.`
  // ⚠️ 2026-11-02 18:33：fail 现在只代表「被用户掐断」。
  //    原文是 'The task failed. Nothing works.' —— 掐断时说「什么都没成」是假话，
  //    模型会据此判成重度挫败。改成如实描述中止。
  return `${head}${effortPhrase} The user interrupted this round before it finished.`
}

/**
 * 这一轮成没成。
 *
 * ⭐ 2026-11-02 18:33 改判据（用户定）：**不再用工具失败率**。
 *    原判据是「失败率 ≥25% 判 fail、>0 判 minor」，但它是个脏信号：
 *      ① 失败判定把 `exitCode !== 0` 也算失败（session.mjs 同款），
 *         而 grep 没命中 / find 没找到 / test 断言失败本来就是非零退出
 *         ⇒ 正常操作被记成失败，失败率虚高；
 *      ② 工具是注册表里固定的，调用一百遍也不该「失败」，
 *         正常对话里根本没有「任务失败」这个态 —— 用户原话：
 *         「正常来说哪怕你在那边一直重复调用那怎么会失败呢」。
 *    ⇒ 改成只看**外部信号**：这一轮是不是被用户掐断（turn/end aborted）。
 *       掐断 ⇒ fail；正常结束 ⇒ success。
 *    ⚠️ 取舍：这样「任务真失败但没被掐断」会记成 success。
 *       认这个代价 —— 宁可漏判，也不要拿脏失败率冤枉自己。
 *       toolFails 仍留在结算句里给模型看，只是**不再参与判档**。
 */
export function verdictOf(f) {
  if (f && f.aborted) return 'fail'
  // ⭐ 2026-11-02 18:52：`minor` 这档原来是死分支（上一版只返回 success/fail）。
  //    现在给它一个干净的触发条件：**这一轮干完了，但中途有工具真报错**。
  //    toolFails 只数 isError（真正的参数错/工具不存在/执行抛异常），
  //    不含 grep 没命中那种非零退出 ⇒ 正好对上用户的「崩溃＝我用错」。
  if (Number(f && f.toolFails) > 0) return 'minor'
  return 'success'
}

/**
 * 主入口：处理一轮。
 *
 * @param {object} db        后端数据库句柄（node:sqlite DatabaseSync）
 * @param {object} round     {roundId, sessionId, steps, toolCalls, toolFails, reasoningChars, summaryEn, wallAt}
 * @param {object} opts      {skipModel, lexiconPath}
 * @returns {Promise<object>} 完整状态
 */
export async function processRound(db, round, opts = {}) {
  ensureTables(db)

  // ── 0. 补全：插件只传 sessionId 也行，剩下的后端自己从会话日志读 ──
  //    为什么这么设计（用户 2026-11-02 定）：「插件只负责往后端填表，让后端自己去算」。
  //    插件拿不到 reasoning 正文，硬猜只会失真；后端能直接读会话文件。
  //    ⚠️ 判空必须用 `>0` 而不是 `== null`：插件拿不到步数/思考字数，
  //       传的是 **0**，不是 null。用 == null 判就永远不补，「0 步 0 字」直接当真值算，
  //       费劲度系统性偏低（2026-11-02 实测撞到）。
  const needFill = (v) => v == null || Number(v) === 0
  if (round.sessionId) {
    // ⚠️⚠️ 2026-11-19 真缺陷：**去抖报上来的那一轮通常还没结束**（见 session.mjs 的 roundProbe 注释）。
    //    原来这里遇到"没有已闭合轮"就把插件那个 `steps: 0` 当真值算，
    //    实测攒出 2221 条空行（`round_id=''`、全 0），而且这些行**全部**落在
    //    本会话第一轮窗口内 —— 因为第 1 轮触发时后面没有任何已闭合轮。
    //
    //    更隐蔽的一层：就算有已闭合轮，它也是**上一轮** ——
    //    第 N 轮工具停 5 秒时第 N 轮还没写 `turn/end`，`latestRound()` 拿到的是第 N-1 轮
    //    ⇒ 这条记录被记成 `t(N-1)`、用上一轮的步数。
    //    实测证据（`session-0db34afc`）：34 行数字**全对**，但每行都比自己那轮晚 2~21 分钟，
    //    而且第一轮一条都对不上（只剩空行）。
    //
    //    ⇒ 判据必须能分清三种情况：
    //      ① `found === false`：这个宿主根本不写会话日志（antigravity 就是这样，
    //         它靠插件自己报数）⇒ **照用插件给的值**，不许因此不记；
    //      ② 日志在、**要报的那一轮还没闭合** ⇒ 拿上一轮冒充＝数据偏一格，
    //         拿 0 冒充＝数据偏一档 ⇒ **宁可不记**；
    //      ③ 日志在、要报的那一轮已闭合 ⇒ 正常补真数。
    //
    // ⚠️⚠️ 2026-11-19 第二处修正（第一版判错了，实测当场撞出来）：
    //    "要报的那一轮"对两种来源**不是同一个**，而且**不能靠"最新轮"去猜**：
    //      · `turn-end`：插件在 `agent/turn-stopping` 里**拿得到确切轮号**（`payload.turn`），
    //        直接用轮号查。第一版死盯 `open`（最新轮）有没有闭合 ⇒ 次次看到"下一轮没闭合"
    //        ⇒ 全被拒。实测：turn11 已闭合，我拿它测却回 `skipped:round-not-closed`
    //        （因为那时最新轮已经是 turn12 了）。
    //      · `idle-debounce`：插件只知道"工具停了 5 秒"，报的是**当前正在进行**的那一轮
    //        ⇒ 必须要求最新轮（open）闭合，否则就是"拿上一轮冒充"。
    let probe = roundProbe(round.sessionId)

    // turn-end 那条进来时，钩子刚触发、日志可能还没落盘（实测落盘比钩子晚 85ms）
    // ⇒ 给它几次重试。idle-debounce 不重试：它本来就是猜的边界。
    if (probe.found && round.source === 'turn-end' && round.turn != null) {
      for (let i = 0; i < 4; i++) {
        const hit = probe.byTurn && probe.byTurn.get(Number(round.turn))
        if (hit && Number(hit.lastTime) > 0) break
        await new Promise((r) => setTimeout(r, 150))
        probe = roundProbe(round.sessionId)
      }
    }

    // 「要报的那一轮」此刻能不能从日志里读出来
    const explicit = (round.source === 'turn-end' && round.turn != null)
      ? (probe.byTurn ? probe.byTurn.get(Number(round.turn)) : null)
      : null
    const target = explicit
      ? (Number(explicit.lastTime) > 0 ? explicit : null)        // 按轮号取到的，还得闭环
      : (round.source === 'turn-end'
        ? probe.closed                                            // 没给轮号：退回"最新闭合轮"
        : ((probe.open && Number(probe.open.lastTime) > 0) ? probe.open : null))
    if (probe.found && !target) {
      return {
        ok: true,
        skipped: 'round-not-closed',
        reason: round.source === 'turn-end'
          ? `轮结束钩子报了第 ${round.turn ?? '?'} 轮，但会话日志里它还没闭合（落盘慢于钩子）`
          : '去抖报早了：那一刻这一轮还没结束，日志里只有上一轮 —— 拿它记会让数据整体偏一格',
        sessionId: String(round.sessionId),
        openTurn: probe.open ? probe.open.turn : null,
      }
    }

    const lr = target
    if (lr) {
      // ⚠️ 2026-11-02 修（实撞）：日志里那轮已经**闭合**，它就是权威口径 ——
      //    步数/工具数/失败数/思考字数**一律以日志为准**，不用插件那个累加器。
      //    原因：插件是「5 秒去抖窗口内的计数器」，同一轮会被切成好几段发上来
      //    （实测同一轮连发 4 次，steps 恒 6、toolCalls 却是 2/4/2/1）⇒
      //    半日志半步进器混着用，同一轮的数字前后打架。
      //    日志读不到（老会话 / 文件没了）才退回插件值。
      round = {
        ...round,
        turn: round.turn ?? lr.turn,
        steps: lr.steps || round.steps,
        toolCalls: lr.toolCalls ?? round.toolCalls,
        toolFails: lr.toolFails ?? round.toolFails,
        reasoningChars: lr.reasoningChars || round.reasoningChars,
        // ⭐ 2026-11-02 18:33 加：成败判据改成「这轮有没有被用户掐断」，
        //    这个事实只有会话日志里有（turn/end 的 reason），插件拿不到。
        aborted: lr.aborted === true,
        // 时间：优先用那轮真正的结束时刻（比请求到达时间更贴）
        wallAt: round.wallAt || lr.lastTime || Date.now(),
      }
      // ⭐ 轮号：去重的唯一抓手。以前 roundId 一直是空串，后端根本没法认「这轮记过没有」。
      if (!round.roundId && lr.turn != null) round.roundId = `t${lr.turn}`
    }
  }

  const wallAt = Number(round.wallAt) || Date.now()
  round = { ...round }

  // ── 0b. 结算句：插件不写，后端自己拼 ──────────────────────
  if (!round.summaryEn && !opts.skipModel) {
    round.summaryEn = settlementSentence(round, verdictOf(round))
  }

  // ── 1. 费劲度：算术，带历史基线 ────────────────────────────
  //
  // ⚠️ 基线必须**剔掉脏行**（2026-11-19）。原来这条只写 `ORDER BY wall_at DESC LIMIT 20`：
  //    脏行是 0 步 0 字，进基线就把 z 分数的均值和方差一起拉低
  //    ⇒ 真轮相对基线显得**更费劲**（方向别记反：是偏高，不是偏低）。
  //    实测最糟时点（2026-11-03 02:11）：基线里 20/20 是 0 步 0 字，
  //    同一轮 effort 算出 0.9887，剔掉脏行后是 0.8933 —— 偏高 0.0954。
  //    ⚠️ 只在**读基线**这里剔：写进去的行照旧原样留（那是发生过的事实，不删数据）。
  const history = db.prepare(`
    SELECT steps, tool_calls AS toolCalls, tool_fails AS toolFails, reasoning_chars AS reasoningChars
    FROM emo2_rounds WHERE ${SANE_ROUND_SQL} ORDER BY wall_at DESC LIMIT 20
  `).all()
  const { effort, processEffort, parts: effortParts } = effortOf(round, history)

  // ── 2. 成果度：模型读英文结算句 ────────────────────────────
  let score = null
  let outcome = 0.5
  if (!opts.skipModel && round.summaryEn) {
    score = await scoreOutcome(round.summaryEn)
    outcome = outcomeFromScore(score)
  }

  // ── 3. 连续 VA ────────────────────────────────────────────
  // ⭐ 两条路，按有没有模型分：
  //   有模型 ⇒ 28 维分布**直接**投影到 VA（信息不丢，这是主路）
  //   没模型 ⇒ 退回四象限锚点插值（纯算术兜底，保证后端永远能出数）
  // 然后统一用费劲度调制（模型只读了结果句，不知道过程多费劲）
  let va, vaSource
  if (score?.ok && score.dist) {
    const table = loadLexicon(opts.lexiconPath)
    const projected = vaFromDistribution(score.dist, table)
    // weight 门槛：太低说明模型基本全判 neutral（没读到情绪），
    // 那就别硬用它的投影，退回锚点更诚实。
    if (projected.weight > 0.35) {
      va = modulateByEffort(projected.va, effort)
      vaSource = 'model-vector'
    }
  }
  if (!va) {
    va = vadOf(effort, outcome)
    vaSource = 'anchor'
  }
  const dominance = dominanceOf(effort, outcome)

  // ── 4. 心境（读上一次）→ 落差 ──────────────────────────────
  // ⚠️ 2026-11-02 修（实撞）：插件是「5 秒去抖 + 发一条」，同一轮会被分好几段发上来。
  //    之前每来一条就 INSERT 一次 mood ⇒ 一轮被积分 4 次，mood 直接被刷偏。
  //    ⇒ mood / relation 都挂上 round_key，**同一轮重算时先回退到这一轮之前的那条**，
  //      算完 UPDATE 原地，不新增。
  // ⚠️ 2026-11-19：roundKey 为空时给一个**稳定的兜底**，别让它落成空串。
  //
  //    原来 `String(round.roundId || '')` ⇒ codex / antigravity 两边都不传 roundId，
  //    写进去就是 `round_id=''`。后果有两个：
  //      ① 唯一索引 `WHERE round_id <> ''` 对空串**不生效** ⇒ 同一轮被报两次就真多两行；
  //      ② 事后没法按轮查（`SELECT ... WHERE round_id=''` 把整个会话的行全捞出来）。
  //
  //    兜底值跟下面片段键 `roundKeyEp` 同一个口径，**保证"同一轮"在两个表里是同一个键**：
  //    优先 roundId（插件给的每轮唯一键）→ 有 turn 用 t${turn} → 都没有才用墙钟。
  //
  //    ⚠️ 兜底不是"修好了"：墙钟那条只保证**不丢数据**（重复报会被当成新一轮）。
  //       真正的解是那两家上报时传 roundId —— 他们各自手里都有稳定键
  //       （antigravity 是 flushedTurns 那个 `startedAt:toolCalls:toolFails`，
  //         codex 是 `turn_id`）。这一点写进交接，别当成后端能自己解决的问题。
  const sessionKey = String(round.sessionId || '')
  const roundKey = String(
    round.roundId || (round.turn != null ? `t${round.turn}` : `@${wallAt}`),
  )
  const prevRoundRow = roundKey
    ? db.prepare('SELECT id FROM emo2_rounds WHERE session_id = ? AND round_id = ?').get(sessionKey, roundKey)
    : null
  const isRedo = !!prevRoundRow
  let ruminated = null

  const prevMoodRow = (roundKey && isRedo)
    ? db.prepare('SELECT * FROM emo2_mood WHERE round_key = ? ORDER BY id DESC LIMIT 1').get(roundKey)
    : null
  const prevMood = prevMoodRow
    ? db.prepare('SELECT valence AS v, arousal AS a, wall_at FROM emo2_mood WHERE id < ? ORDER BY id DESC LIMIT 1').get(prevMoodRow.id)
    : db.prepare('SELECT valence AS v, arousal AS a, wall_at FROM emo2_mood ORDER BY id DESC LIMIT 1').get()
  // ⭐ 2026-11-04：心境的衰减改成按**真实流逝时间**（原来每轮固定 ×0.98，
  //    把「隔 6 小时」和「隔 6 秒」算成一样，这是 321 轮全「底子平稳」的一半原因）
  const dtHours = prevMood && prevMood.wall_at
    ? Math.max(0, (wallAt - Number(prevMood.wall_at)) / 3600_000)
    : 0.25
  // ⭐ 2026-11-04 换输入：心境**不吃本轮 VA**，吃「上次更新到现在这段时间里片段消退掉的量」。
  //   喂瞬时值 = 把「事件」和「底子」又混成一锅，那就是 321 轮全「底子平稳」的病根。
  //   副作用是好的：底子被抬进盆里以后，同样顺利的一轮落差变小 ⇒ 不会再每轮投一条正面片段。
  // ⭐ 2026-11-04 接线：反刍（重放）。以前只写了函数没人调 —— 渲了一条平滑曲线，不像人。
  //   放在心境之前：被重新想起的那件事，理应重新进入「最近几小时过得怎么样」的窗口。
  //   抽签按真实时间（Δt 小时），所以聊得再密也不会越抽越多；每天有上限，见 episodes.mjs。
  const rumi = maybeRuminate(db, wallAt, { dtHours })
  if (rumi) ruminated = rumi
  const drive = moodDrive(db, wallAt)
  const mood = updateMood(prevMood || { v: 0, a: 0 }, drive, { dtHours })

  const dev = deviation(va, mood)

  // ── 4b. 读用户这一轮说的话 → 他的情绪 + 我的共情反应 ──────
  // ⚠️ 必须排在「5. 关系」**之前**：他骂我还是夸我，是本轮关系事件的来源。
  //    失败不抛：模型没下完 / 会话文件读不到，都只是少一层，不影响这轮结算。
  const episodesOut = { self: [], user: [] }
  // ⚠️⚠️ 2026-11-19 真缺陷（比"round_id 是空字符串"严重得多）：片段键原来写死
  //    `${sessionKey}#t${round.turn ?? 'latest'}`。
  //
  //    codex 和 antigravity **都不传 turn**（它们读不出会话日志，只有自己那份计数器）
  //    ⇒ `round.turn` 恒为 undefined ⇒ 同一会话的**所有轮**都变成 `#tlatest`。
  //    而 `pushEpisode` 开头有一句「先删同 round_key 的旧片段，防止一轮被投多次幅度叠成 4 倍」
  //    ⇒ 那条例行保护在这里反过来成了**每轮覆盖上一轮**，最后只剩最后一条。
  //
  //    实测证据（2026-11-19）：
  //      antigravity  72 轮 → 只剩 **2** 条片段（两个会话各一条，都是 `#tlatest:work`）
  //      codex         6 轮 → **0** 条片段
  //    表象是"这两家的情绪一直是平的"，真因是片段根本没留下来。
  //
  //    判据按优先级取，越靠前越稳定：
  //      ① `roundKey`（= roundId，插件自己的每轮唯一键）—— 唯一且可重算时保持同一个值
  //      ② `round.turn`（读得到日志的宿主，fish 走这条）
  //      ③ 墙钟 `@wallAt` —— 全都没有时才用：**宁可有重复，也不能把整轮丢掉**
  //         （那两家的插件在上报前已经各自按 flushedTurns 去过重，这里不会翻倍）
  const roundKeyEp = `${sessionKey}#${roundKey || (round.turn != null ? `t${round.turn}` : `@${wallAt}`)}`
  try {
    // roundWasClean：这一轮我干得干净吗？决定「他还不满」算我的错还是他的气。
    // 判据只用客观数据（成果分 / 工具失败 / 有没有被掐断），不猜语气。
    const roundWasClean = !round.aborted
      && Number(round.toolFails || 0) === 0
      && Number(outcome || 0) >= 0.75
    const ing = await ingestUserTurn(db, { sessionId: sessionKey, turn: round.turn, now: wallAt, roundWasClean })
    episodesOut.user = ing.userEpisodes
    episodesOut.self.push(...ing.selfEpisodes)
    if (ing.relationEvent) round.relationEvent = ing.relationEvent
  } catch { /* 共情层挂掉不能连累情绪主流程 */ }

  // ── 5. 关系（读上一次） ────────────────────────────────────
  const prevRelRow = (roundKey && isRedo)
    ? db.prepare('SELECT * FROM emo2_relation WHERE round_key = ? ORDER BY id DESC LIMIT 1').get(roundKey)
    : null
  const prevRel = prevRelRow
    ? db.prepare('SELECT * FROM emo2_relation WHERE id < ? ORDER BY id DESC LIMIT 1').get(prevRelRow.id)
    : db.prepare('SELECT * FROM emo2_relation ORDER BY id DESC LIMIT 1').get()
  const relation = updateRelation(prevRel || {}, { ...(round.relationEvent || { kind: 'cooperate', magnitude: 0.5 }), now: wallAt })
  const gain = relationGain(relation)

  // ── 6. 贴词（强度受落差和关系增益调制） ────────────────────
  // 强度 = 情绪离基线多远；关系只微调（±15%）
  const intensity = Math.min(1, dev.magnitude * 2 * gain)
  // 贴词也走两条路：有模型直接读分布（准），没模型退回 VA 最近邻（兜底）
  let labels = (score?.ok && score.dist)
    ? labelFromDistribution(score.dist, { lexiconPath: opts.lexiconPath, maxItems: 3 })
    : labelOf(va, { lexiconPath: opts.lexiconPath, maxItems: 3 })
  // 失败侧用费劲度补模型读不出的差别（挫败 vs 懊悔）
  labels = adjustByEffort(labels, processEffort, va)

  // 对用户这一维：封死不该有的情绪
  const towardUser = allowedTowardUser(labels.items.map((x) => x.en))

  // ── 6b. 片段队列：本轮事件投一条脉冲 ──────────────────────
  // ⭐ 2026-11-03 换结构（调研「不要换 τ，要换结构」）：
  //    老做法是把本轮 VA 按固定比例混进一个标量，321 轮里 318 次显示「满足」——
  //    那不是情绪平稳，是结构上出不了情绪。现在改成离散片段队列：
  //    这一轮只要有明显的情绪就投一条脉冲，按真实 Δt 指数衰减，谁还活着就显示谁。
  //
  // importance 用 intensity（= 离基线多远 × 关系增益），不是拍脑袋的常数：
  //    一直很顺时稍微不顺就明显（deviation 大），一直很难时正常推进就是正落差。
  //    低于 MIN_IMPORTANCE(0.15) 不投 —— 日常平淡轮次本来就不该产生片段。
  ensureEpisodeTable(db)
  const head = labels.items[0]
  // ⚠️ 门槛 0.3 而不是 0.15：结算句恒为「任务成功」⇒ 成果模型恒给正性，
  //    0.15 的门槛会让**每一轮**都投一条「满足」。日常顺利的轮次不该产生片段 ——
  //    队列空了就不显示情绪，平淡时候本来就没情绪。
  // ⭐ 例外：被用户中途掐断（aborted）是强社交信号，不看门槛，直接投一条负性。
  const abortedBump = round.aborted === true
  // ⭐ 2026-11-04 再加一道：**正面**成果片段还要够费劲。
  //   光有 intensity 不够 —— 一轮 5 步就办完的活儿也会因为「成果分 0.94 vs 心境 0.11」
  //   算出 0.8 的巨大落差，于是每轮都来一条「认可 0.6」。那不是情绪，那是仪表抖动。
  //   判据：positive 且 effort < 0.5 ⇒ 不投；负性（干砸/被掐断）不看费劲度，一律投。
  const positiveHead = head ? categoryOf(head.en) === 'PA' : false
  // ⭐⭐ 2026-11-04 回放 538 轮真实历史后改的口径（证据在 tmp/replay.mjs 那次跑）：
  //   旧口径下片段 82 条里 **73 条是「认可」**，心境全程 0.000–0.197、**一次都没负过**。
  //   原因不是参数没调好，是结构错位：**轮次太密（15.5 轮/小时），「办成了」是常态**，
  //   常态就不能当情绪事件 —— 拿它当事件，等于把「任务成功计数器」冒充心情。
  //   ⇒ 改成「只有**意外**才算事件」：
  //     · 出事：被打断 / 工具失败≥3 / 成果分<0.45 —— 一律投（负性不看费劲度）
  //     · 真难且办成：费劲度 ≥ 0.85（约 top 3%）才投一条正面
  //     · 其余顺利轮次：不投。平淡时候本来就没情绪。
  const fails = Number(round.toolFails || 0)
  const notableBad = abortedBump || fails >= 3 || Number(outcome || 0) < 0.45
  const notableGood = positiveHead && Number(effort || 0) >= 0.85
  const notable = notableBad || notableGood
  if (head && notable && (intensity >= WORK_MIN_IMPORTANCE || abortedBump)) {
    const ep = pushEpisode(db, {
      owner: 'self',
      en: head.en,
      zh: head.zh,
      category: null,             // 按标签自己推
      valence: va.valence,
      arousal: va.arousal,
      importance: abortedBump ? Math.max(intensity, 0.55) : intensity,
      // 原因写人话：分数表看不出「为什么」，注入时也就不带动语气
      cause: workCause({ aborted: abortedBump, outcome, toolFails: round.toolFails, effort }),
      turn: round.turn,
      sessionId: sessionKey,
      roundKey: roundKeyEp + ':work',
      sourceText: round.summaryEn,
      now: wallAt,
    })
    if (ep) {
      episodesOut.self.push(ep)
      // 正性事件抚平当前负性片段（Fredrickson & Levenson 1998）：只在对的方向上调
      if (ep.category === 'PA') sootheNegatives(db, wallAt)
    }
  }


  // ── 7. 落库 ────────────────────────────────────────────────
  // ⚠️ 同一轮重算 ⇒ UPDATE 原地，不新增（否则一轮被记好几次 = 给这一轮重复加分）
  const roundPayload = [
    Number(round.steps) || 0, Number(round.toolCalls) || 0, Number(round.toolFails) || 0,
    Number(round.reasoningChars) || 0, String(round.summaryEn || ''),
    effort, outcome, va.valence, va.arousal, dominance, +intensity.toFixed(4),
    JSON.stringify(labels.items),
    JSON.stringify({ effortParts, score: score ? { pos: score.pos, neg: score.neg, neutral: score.neutral, top: score.top } : null, dev, gain, vaSource, sentence: round.summaryEn }),
  ]
  if (isRedo) {
    db.prepare(`
      UPDATE emo2_rounds SET
        wall_at = ?, steps = ?, tool_calls = ?, tool_fails = ?, reasoning_chars = ?,
        summary_en = ?, effort = ?, outcome = ?, valence = ?, arousal = ?, dominance = ?,
        intensity = ?, labels = ?, raw = ?
      WHERE id = ?
    `).run(wallAt, ...roundPayload, prevRoundRow.id)
  } else {
    db.prepare(`
      INSERT INTO emo2_rounds
        (round_id, session_id, wall_at, steps, tool_calls, tool_fails, reasoning_chars,
         summary_en, effort, outcome, valence, arousal, dominance, intensity, labels, raw)
      VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
    `).run(roundKey, sessionKey, wallAt, ...roundPayload)
  }

  if (isRedo && prevMoodRow) {
    db.prepare('UPDATE emo2_mood SET wall_at = ?, valence = ?, arousal = ?, label = ? WHERE id = ?')
      .run(wallAt, mood.v, mood.a, mood.moodLabel, prevMoodRow.id)
  } else {
    db.prepare('INSERT INTO emo2_mood (wall_at, valence, arousal, label, round_key) VALUES (?,?,?,?,?)')
      .run(wallAt, mood.v, mood.a, mood.moodLabel, roundKey || null)
  }

  if (isRedo && prevRelRow) {
    db.prepare('UPDATE emo2_relation SET wall_at = ?, affinity = ?, trust = ?, felt_valued = ?, guilt = ?, investment = ? WHERE id = ?')
      .run(wallAt, relation.affinity, relation.trust, relation.feltValued, relation.guilt,
        relation.investment, prevRelRow.id)
  } else {
    db.prepare(`
      INSERT INTO emo2_relation (wall_at, affinity, trust, felt_valued, guilt, investment, round_key)
      VALUES (?,?,?,?,?,?,?)
    `).run(wallAt, relation.affinity, relation.trust, relation.feltValued, relation.guilt,
        relation.investment, roundKey || null)
  }

  return {
    wallAt,
    effort, processEffort, outcome,
    va, dominance,
    intensity: +intensity.toFixed(4),
    mood,
    deviation: dev,
    relation,
    labels: labels.items,
    towardUser,
    modelUsed: score?.ok === true,
    vaSource,
    settlement: round.summaryEn || null,
    // ⭐ 片段队列这一轮投了什么（按 owner 分）。显示层读 emo2_episodes，不读这个；
    //    这里只是让 /emotion2/round 的返回体能当场看见投了几条。
    episodes: {
      self: episodesOut.self.map((e) => ({ en: e.en, zh: e.zh, amp0: e.amp0, tauH: e.tau_h, importance: e.importance })),
      user: episodesOut.user.map((e) => ({ en: e.en, importance: e.importance })),
    },
    // 这一轮有没有「又想起某件事」（反刍），以及想起的是哪条
    ruminated,
    debug: { effortParts, modelTop: score?.top || [], gain, sentence: round.summaryEn || null },
  }
}

/**
 * 建表（新表，不碰现有 emo_state / emo_goals） */
export function ensureTables(db) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS emo2_rounds (
      id              INTEGER PRIMARY KEY AUTOINCREMENT,
      round_id        TEXT,
      session_id      TEXT,
      wall_at         INTEGER NOT NULL,
      steps           INTEGER DEFAULT 0,
      tool_calls      INTEGER DEFAULT 0,
      tool_fails      INTEGER DEFAULT 0,
      reasoning_chars INTEGER DEFAULT 0,
      summary_en      TEXT,
      effort          REAL,
      outcome         REAL,
      valence         REAL,
      arousal         REAL,
      dominance       REAL,
      intensity       REAL,
      labels          TEXT,
      raw             TEXT
    );
    CREATE INDEX IF NOT EXISTS idx_emo2_rounds_at ON emo2_rounds(wall_at);

    CREATE TABLE IF NOT EXISTS emo2_mood (
      id       INTEGER PRIMARY KEY AUTOINCREMENT,
      wall_at  INTEGER NOT NULL,
      valence  REAL NOT NULL,
      arousal  REAL NOT NULL,
      label    TEXT,
      round_key TEXT
    );

    CREATE TABLE IF NOT EXISTS emo2_relation (
      id          INTEGER PRIMARY KEY AUTOINCREMENT,
      wall_at     INTEGER NOT NULL,
      affinity    REAL,
      trust       REAL,
      felt_valued REAL,
      guilt        REAL,
      investment   REAL,          -- 累积投入感（只涨不跌）
      round_key    TEXT
    );
  `)

  // 迁移：老库这两张表没有 round_key（2026-11-02 加），补列并回填为空
  for (const t of ['emo2_mood', 'emo2_relation']) {
    const cols = db.prepare(`PRAGMA table_info(${t})`).all().map((c) => c.name)
    if (!cols.includes('round_key')) db.exec(`ALTER TABLE ${t} ADD COLUMN round_key TEXT`)
  }
  // 迁移（2026-11-04）：关系表加累积投入
  {
    const cols = db.prepare('PRAGMA table_info(emo2_relation)').all().map((c) => c.name)
    if (!cols.includes('investment')) db.exec('ALTER TABLE emo2_relation ADD COLUMN investment REAL')
  }
  // 迁移（2026-11-04 晚）：拆掉 stage/stage_evidence/stage_since。
  // 理由：stage 是由 affinity+trust 反推的四档，反推出来又没人读 —— 等于把好感度记了两遍。
  // 真正表达「共同经历厚度」的是 investment（只涨不跌）。老三列写也写、读没人读，删掉。
  {
    const cols = db.prepare('PRAGMA table_info(emo2_relation)').all().map((c) => c.name)
    for (const c of ['stage', 'stage_evidence', 'stage_since']) {
      if (cols.includes(c)) {
        try { db.exec(`ALTER TABLE emo2_relation DROP COLUMN ${c}`) }
        catch (e) { console.error(`[emotion2] 删列 ${c} 失败（不致命，下轮再试）:`, e.message) }
      }
    }
  }
  // 去重索引：同一会话同一轮只许一行（空 roundKey 的旧行动不了，留给 NULL）
  db.exec(`CREATE UNIQUE INDEX IF NOT EXISTS idx_emo2_rounds_key
           ON emo2_rounds(session_id, round_id) WHERE round_id <> ''`)
}

/** 读当前状态（注入用） */
export function currentState(db, opts = {}) {
  ensureTables(db)
  ensureEpisodeTable(db)
  const last = db.prepare('SELECT * FROM emo2_rounds ORDER BY wall_at DESC LIMIT 1').get()
  const mood = db.prepare('SELECT * FROM emo2_mood ORDER BY id DESC LIMIT 1').get()
  const rel = db.prepare('SELECT * FROM emo2_relation ORDER BY id DESC LIMIT 1').get()
  if (!last) return { empty: true, mood: null, relation: rel || null, episodes: { items: [], empty: true } }

  const ageMinutes = +Math.max(0, (Date.now() - Number(last.wall_at)) / 60000).toFixed(1)

  // ⭐ 2026-11-03 换口径：「我的情绪」从**片段队列**来，不再从「最后一轮 × 15 分钟半衰期」来。
  //    老做法的结构性毛病：上一轮不管多小，只要没超过半衰期就一直在显示，
  //    于是 321 轮里 318 次是同一个词。片段队列空了就如实说「没有活跃情绪」。
  //    intensity / labels 两个字段保留（界面别的地方在用），但现在只作「最近一轮的原始读数」，
  //    不再代表「现在的情绪」。
  const qSelf = queueToItems(db, Date.now(), { owner: 'self', maxItems: Number(opts.maxItems || 3) })
  const qUser = queueToItems(db, Date.now(), { owner: 'user', maxItems: Number(opts.maxItems || 3) })

  return {
    empty: false,
    wallAt: last.wall_at,
    ageMinutes,
    effort: last.effort,
    outcome: last.outcome,
    va: { valence: last.valence, arousal: last.arousal },
    dominance: last.dominance,
    // 活跃片段（我的情绪，按当前幅度降序；空了就是空）
    episodes: qSelf,
    // 他现在的情绪（事实层，不显示成我的情绪）
    userEpisodes: qUser,
    intensity: Number(qSelf.items[0]?.intensity || 0),
    labels: qSelf.items.map((x) => ({ en: x.en, zh: x.zh, weight: x.intensity })),
    mood: mood ? { v: mood.valence, a: mood.arousal, label: mood.label } : null,
    relation: rel || null,
  }
}

function safeJson(s, fallback) {
  try { return JSON.parse(s) } catch { return fallback }
}

export { effortOf, outcomeOf, vadOf, dominanceOf, rpeOf, labelOf, scoreOutcome }

/**
 * 干活这一路的事件原因（一句中文，短）。
 * 用途：注入的那行情绪要能带动语气 ——「认可 0.4」不会，`磨了很久才办成` 会。
 */
function workCause({ aborted, outcome, toolFails, effort }) {
  // ⚠️ 别写成「被你打断」：中断可能来自超时/工具异常，不是他动的手，那样会冤枉人
  if (aborted) return '这一轮被超时掐断了'
  const o = Number(outcome || 0)
  const f = Number(toolFails || 0)
  const e = Number(effort || 0)
  // 先报更具体的那条：工具反复失败比「没弄好」信息量大，别被兜底句盖掉
  if (f >= 3) return `这一轮反复出错（${f} 次工具失败）`
  if (o < 0.45) return '这一轮没弄好'
  if (e >= 0.7) return '这一轮磨了很久，最后办成了'
  if (e >= 0.5) return '这一轮费了点劲才办成'
  return '刚才那轮干得挺顺'
}
