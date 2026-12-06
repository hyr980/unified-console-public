// 一次跑完所有验收脚本，按顺序、收集结果。
//
// ⚠️ 为什么要串行：这些脚本都会往同一个开发实例里写东西（记忆条目、账本消息、
//    连接表），并行跑会互相干扰 —— 尤其 smoke-supervisor 会**停掉整套服务**，
//    并行的话别的脚本会在半路上看到 stopped。
//
// 跑法：node tools/run-all.mjs

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

const SUITE = [
  { name: '托管层', file: 'tools/smoke-supervisor.mjs', args: [] },
  { name: '单路故障与停止后恢复', file: 'tools/smoke-degraded.mjs', args: [] },
  { name: '端口冲突', file: 'tools/smoke-port-conflict.mjs', args: [] },
  { name: '统一 MCP', file: 'tools/smoke-mcp.mjs', args: ['--agent=fish'] },
  { name: '会话绑定', file: 'tools/smoke-binding.mjs', args: [] },
  { name: '署名', file: 'tools/smoke-sign.mjs', args: [] },
  { name: '宿主插件', file: 'tools/smoke-host.mjs', args: [] },
  { name: '插件拉起托管', file: 'tools/smoke-plugin-start.mjs', args: [] },
  { name: '壳的孤儿回收', file: 'tools/smoke-orphan.mjs', args: [] },
  { name: '关 Agent 不影响服务', file: 'tools/smoke-agent-detach.mjs', args: [] },
  { name: '办公室端到端', file: 'tools/smoke-office-e2e.mjs', args: [] },
  { name: '办公室门的拒绝', file: 'tools/smoke-office.mjs', args: [] },
  // ⚠️ 下面两套是 2026-11-17 gpt 验收后补的，**别删**：
  //    前面那 12 套在「云同步关没关」「唤醒到底叫醒谁」这两件事上**判据不成立**
  //    （旧 office-e2e 把所有请求连探活一起算成唤醒，所以 404 也能过）。
  { name: '唤醒链路', file: 'tools/smoke-wake.mjs', args: [] },
  { name: '云同步开关', file: 'tools/smoke-cloudsync.mjs', args: [] },
  { name: '插件改绑带版本', file: 'tools/smoke-bind-version.mjs', args: [] },
  // ⚠️ 这一套压的是"改一个字段顺手清掉另一个"（2026-11-22 真事故）：
  //    `setBinding` 原来写 `host: host || ''`、`workspace: workspace || ''`，
  //    ⇒ `console_bind_session`（schema 里没 host）一绑就清 host ⇒ 办公室推不出唤醒；
  //    ⇒ 插件 `console_bind_current`（不传 workspace）一绑就清工作区。
  //    两个入口互相踩，我当时只能绕过工具直连后端才写全。
  { name: '绑定字段不互相清', file: 'tools/test-bind-keep-fields.mjs', args: [] },
  // ⚠️ 这一套压的是"入站通了不等于出站通了"（2026-11-17 gpt 第二轮）：
  //    出站推送要不要挂流、失败目标能不能补投、并发同事件只叫一次、凭条按当前控制面取。
  //    前面几套各差一个前提（office-e2e 每次都先挂 SSE、smoke-wake 只测顺序推送），
  //    所以这四条单独放一套，把四个前提各拆一次。
  { name: '出站推送与投递', file: 'tools/smoke-relay.mjs', args: [] },
  // ⚠️ 2026-12-06 拆「唤醒通道」（dot #1217）：把 `deliver()` 拆成
  //    判据层 `planWake`（该叫谁／什么不叫）与投递层 `deliverToTarget`（怎么投／怎么确认）。
  //    ⚠️ 这套压的是**拆分没有改行为**，而且每条断言都配了反向验证
  //       （`test-wake-split-mutation.mjs` 主动制造五个缺陷，要求各自点亮对应用例）。
  //    ⚠️ 全程隔离：数据根在临时目录、假端点、成员卡打桩 —— **不碰生产**。
  { name: '唤醒通道拆分（判据／投递分层）', file: 'tools/test-wake-split.mjs', args: [] },
  // ⚠️ 上面那套的**反向验证**：不造缺陷它就证明不了任何东西（删掉判据也可能全绿）。
  { name: '唤醒通道拆分·反向验证', file: 'tools/test-wake-split-mutation.mjs', args: [] },
  // ⚠️ 端到端那一格：真插件 + 假宿主 + 假控制面，判据是**宿主真被叫醒**（prompt 收到的 sessionId）。
  //    `test-wake-split` 用的是假端点，只能证明"推了"；这套补上"到了没"。
  { name: '唤醒到真插件', file: 'tools/smoke-wake-real-plugin.mjs', args: [] },
  // ⚠️ 这一套从**干净数据**起、**不调旧 register**（2026-11-17 gpt 第三轮）：
  //    压的是"新成员只经控制面接入时，办公室还认不认他"，以及"在途请求不能假装成功"。
  //    smoke-relay 预先做过旧 register，正好绕开了第一个问题。
  { name: '新成员接入与在途投递', file: 'tools/smoke-onboard.mjs', args: [] },
  // ⚠️ 身份合并（2026-11-17 用户定「id 用各自宿体的名字」＋「领卡时一起给永久层」）：
  //    压三件事 —— 同一宿主名永远同一 id／自称别人被拒／领卡建永久层且幂等。
  { name: '身份与开户', file: 'tools/smoke-identity.mjs', args: [] },
  // ⚠️ 下面两套是 2026-11-17 gpt 第四轮后补的，**别删**：
  //    `smoke-identity` 只管"归一化规则对不对"，管不到"领完卡办公室有没有它"
  //    （那条断言它压根没写 ⇒ 第四轮第 2 条从它眼皮底下过）。
  { name: '开户一条链', file: 'tools/smoke-account.mjs', args: [] },
  // ⚠️ 这一套压"改绑之后往哪推"（第四轮第 1 条）：
  //    门牌号和办公绑定**两份都可能是旧的**（换端口 vs 改绑），判据只能是时间。
  //    上面几套都只测"报过一次门牌号就不动了"，碰不到改绑。
  { name: '改绑与出站寻址', file: 'tools/smoke-rehost.mjs', args: [] },
  // ⚠️ 这一套压"身份没过就一个字节都不写"（2026-11-17 gpt 第五轮第 2 条）：
  //    `open_account` 原来三步各 try 一次，控制面拒了照样发卡建库 ⇒ 回 ok:false
  //    但副作用已落地。判据不是"它报了什么"，是**磁盘上有没有东西**。
  { name: '身份被拒不留痕', file: 'tools/smoke-refuse.mjs', args: [] },
  // ⚠️ 这一套压"认领判据"（2026-11-17 真实宿主联调开工前发现）：
  //    3.0 运行版和 4.0 后端自报同一个 service，光比 service 会把 3.0 的真库认领过来。
  //    判据补第二条：对面自报的数据根必须是**我们这套**。
  { name: '认领只认自己这套', file: 'tools/smoke-ownroot.mjs', args: [] },
  // ⚠️ 这一套压"在线判据"（2026-11-17 用户拍板「把 MCP 连接当在线证据」）：
  //    agent 走 stdio 不挂 SSE，光看 presence 会把所有派发都拒掉。
  //    判据 = presence ∪ MCP 活动；活动带时限（超时即"它走了"）。
  { name: '在线判据', file: 'tools/smoke-online.mjs', args: [] },
  // ⚠️ 这一套压"/edit 的乐观锁"（2026-11-18，交接第八节第 3 项）：
  //    两个人同时改一条时，后到的那个是拿**旧正文**算出来的结果去覆盖 ——
  //    前一个人的改动直接消失，而两边都收到 ok:true，事后审计里看不出来。
  //    ⚠️ 判据必须落在"冲突时磁盘上正文与版本都没动"，不是"回了 409 就算数"；
  //       并发那一条还要求**恰好**一笔成功、一笔冲突（两笔都 409 也算错的实现）。
  { name: '改的乐观锁', file: 'tools/smoke-edit-lock.mjs', args: [] },
  // ⚠️ 这一套压"身份只有一个正本"（2026-11-18，交接第八节第 5 项）：
  //    用户 2026-11-17 定的「旧的成员卡就不要了」只改了**读**（身份从控制面取），
  //    写入口没收口 —— `register` 照样把 name/nick/model 写进 members.json，
  //    拿一个控制面没登记过的 id 调一次报到，办公室就凭空生出一张"有名字的脸"。
  //    ⚠️ 判据落在**磁盘上的 members.json**，不是"接口回了什么"。
  { name: '身份只有控制面一个正本', file: 'tools/smoke-identity-src.mjs', args: [] },
  // ⚠️ 这一套压"每 agent 的注入预算"（2026-11-18，用户定「跟现在的 8000 统一，能自定义」）：
  //    ⚠️ 判据不是"接口回显了 12000"（回显是 echo），而是**预算变了，真装进去的条数就变了**。
  //       纯函数层跑 2000/4000/8000/12000 四档，接口层压"每人一份、显式覆盖不落盘、边界与身份"。
  { name: '每 agent 的注入预算', file: 'tools/smoke-budget.mjs', args: [] },
  // ⚠️ 这一套压"情绪按 agent 隔离"（2026-11-18，架构 §6）：
  //    两个人的情绪各存一个库文件，一轮上报只动自己的账。
  //    ⚠️ 判据有三条**不能只看接口回执**：① 磁盘上是两个不同文件；② 主库 mem.db 里
  //       不许再有 emo2_* 表（有就说明某条路又写回主库了）；③ 读一个没记录的 agent
  //       不许凭空造出库文件（否则前端下拉框翻一圈就留一堆空库）。
  //    反向验证过：把落点退回主库 ⇒ 14/22（红 8 条），还原 ⇒ 22/22。
  { name: '情绪按 agent 隔离', file: 'tools/smoke-emotion-isolation.mjs', args: [] },
  // ⚠️ 这一套压"后台维护任务表"（2026-11-18，架构 §5）：
  //    消化／做梦两件事记到持久任务表，领取靠凭据、过期能重派、旧人回来交必须被拒。
  //    ⚠️ 三条判据不能只看回执：① 同一批料只建一件（判据是"这类还有没有开着的"，
  //       不是候选指纹 —— 做梦取料是随机抽样，指纹每次都不同）；② 两个人同时领只有一个拿到凭据；
  //       ③ 凭据不对的提交**不能覆盖**别人进度（这才是这条链最容易出的事故）。
  //    反向验证过：去掉领取的原子条件 + 凭据校验 ⇒ 15/21（红 6 条），还原 ⇒ 23/23。
  { name: '后台维护任务表', file: 'tools/smoke-tasks.mjs', args: [] },
  // ⚠️ 这一套压"做梦任务走完库里真的变了吗"（2026-11-19，第一次正式跑做梦撞出来的六个缺陷）。
  //    在这之前做梦结果是**没有任何消费者**的：submit 只存 result、complete 只改状态，
  //    全仓没有一处拿它去改 items ⇒ 任务"完成"了，库里一个字节没变，界面还显示"已完成"。
  //    ⇒ 现在的判据落到库上：
  //       ① 只动 verified_at（正文/tier/event_kind/inject_kind/heat/version 一个都不许变）
  //       ② 回升窗口真写了、检索里真乘了 1.2 加成（撤掉窗口要能证明加成消失）
  //       ③ /get?noheat=1 只看不记 —— 复核与使用是两本账
  //       ④ 租约按类型给不同时长 + 能续租；pending_apply 超时会自己收尾不堵槽
  //       ⑤ result 形状不合规要拒（不许自创判定词、不许同一条判两次）
  //       ⑥ 超时未重派(lease-expired) 与 被人领走(stale-claim) 必须分开报
  //    反向验证过四次（每次都只让对应的那几条变红，别的没跟着红）：
  //      去掉 noheat 分支 ⇒ 红 3 条；apply 里给 version+1 ⇒ 红 1 条；
  //      去掉 lease-expired 分支 ⇒ 红 2 条；去掉 UPDATE 里的 attempts 上限 ⇒ 红 3 条。
  { name: '做梦落地与回升窗口', file: 'tools/test-dream-apply.mjs', args: [] },
  // ⚠️ 这一套压"抽样不许饿死任何一组"（2026-11-19，维护会话实跑第二件做梦时抓到的）。
  //    原 `sampleCold` 的排序把 `seen` 为空的放最后，而 seen 一旦有正数就永不回到 NULL
  //    ⇒ 那批**永久抽不到**。生产实测：静态池 2577 条里 2236 条（86.8%）seen 是 NULL，
  //    前 80 名里一条都没有；其中 importance=5 的有 core.md 常驻注入 / 微信通道 / 桌面端账本。
  //    ⇒ 修法是两路各取一半（谁都不许独占候选池）+ 把原始 seen 交出去（否则调用方分不出组）。
  //    ⚠️ 这一套**自己造库**，不用开发库：饥饿只在"池子远大于 LIMIT"的分布上才出现，
  //      开发库只有 28 条、比 LIMIT 还小，那种池子上测不出东西（第一版就是这么假红的）。
  //    ⚠️ 判据必须**多跑几轮统计**：sampleCold 会先打乱全池再取 n 条，
  //      单次的命中率 ≈ n/pool（20/80 ≈ 25%），写"一次就必须命中"必然假红。
  //    反向验证：让 B 路 WHERE 恒假 ⇒ 当场红 4 条（B 组命中、平均条数、互不挤占、轮换）；
  //             换回单路排序 ⇒ 红（A 组那条）。
  { name: '抽样不饿死任何一组', file: 'tools/test-sample-cold.mjs', args: [] },
  // ⚠️ 这一套压"合并/取代之后检索到底生不生效"（2026-11-19，落地 16 条 deferred 时实撞的）。
  //    把 227（四条 git 命令表）＋229 合并成 4048 之后，搜「git 绝对路径」
  //    第一条仍是**已被取代的 227**，排在 4048 前面。查下去发现三件事全没做：
  //      ① superseded 不降权 ② 没有 latest_only 开关 ③ 回执不带 status
  //    ⇒ 合并等于白做，还多了一份重复内容。
  //    ⚠️ 架构说明书 7.6.4 第 2 条写的是「superseded 只影响默认检索排序、不过滤；
  //       `/find` 仍能命中，靠 latest_only 开关区分」—— 这两件都是"要求了但没实现"。
  //    ⚠️ 第一版修法是"乘 0.5 系数再排序"，**实测算错**：BM25 按长度归一化，
  //       227 才 230 字 ⇒ 226.79 分，4048 是 1106 字 ⇒ 20.30 分；乘 0.5 后 227 还有 113.4。
  //       三种路的分数尺度完全不同（向量 0~1／RRF 0.03／BM25 0~250），固定倍数不可能都合适。
  //    ⇒ 改成**按名次分区**：superseded 整体挪到末尾，与尺度无关且幂等。
  //    ⚠️ 还撞了一次：applyReviveBoost 末尾有 sort，会把刚分区好的结果重排回原样
  //       ⇒ 排序职责只留一处，那个函数只改分数。
  //    反向验证：改回系数法 ⇒ 红 4 条；给 revive 加回 sort ⇒ 红 1 条。
  { name: '合并取代后的检索排序', file: 'tools/test-superseded-rank.mjs', args: [] },
  // ⚠️ 这一套压"回升条目在**给模型看的那一段**里看不看得出来"（2026-11-19 补的缺口）。
  //    `/recall` 的 `items` 早就带 `revived:true`，但 `block`（memory3.recall 段）一个标记都没有
  //    ⇒ "它排前面了"没法解释，也分不清是回升加成还是分数本来就高。
  //    实测证据（生产库 4 个查询）：items 里 28/12、1893/1925/63、1902、531 都标了 revived，
  //    block 里「回升」「↑」一次都没出现。
  //    ⚠️ 判据落在**渲染函数输出**上，且必须传 `lib/render.mjs` 那个文件 ——
  //      `lib/protocol/budget.mjs` 里有个同名函数但 /recall 并不用它（只取另外三个），
  //      改错文件会"测试全绿而线上照旧没标记"。
  //    反向验证：把 revivedTag 改成空串 ⇒ 6/8（红 ①②③）。
  { name: '注入块标出回升条目', file: 'tools/test-recall-block-revive.mjs', args: [] },
  // ⚠️ 这一套压"轮次记录里的脏行会不会污染读数"（2026-11-19 查交接第五节①查出来的）。
  //    交接原文猜的是「2405 条读不到会话日志」，实际不是 —— 是**同一轮被反复上报**、
  //    而且上报那一刻那一轮还没结束（去抖先报了、turn/end 还没落盘）。
  //    根因已在代码层修掉（d18acc2 轮次边界 / 824162b 分清"刚结束"与"当前" /
  //    c3c0699 空 round_id 绕过唯一索引）—— 2026-11-19 当天新脏行 0 条。
  //    但历史 2327 行还在（fish 库占 58%），污染三处读数：
  //      ① 费劲度基线（0 步 0 字把 z 分数的均值/方差拉平，实测最糟时点差 0.0954）
  //      ② agent 清单轮数（实测报 4037，真轮 1710 —— 虚高 58%，前端下拉框直接展示）
  //      ③ 「最近一次有情绪记录」的时刻
  //    ⚠️ 判据是「有工具调用但 0 步」——数据自身的不变量，不是拍出来的阈值；
  //       实测命中 fish 2327 行、antigravity/codex 各 0 行，对照组合法数据一条没误伤。
  //       ⚠️ 绝不能拿 `reasoning_chars=0` 单独当条件：antigravity 报的是整场累计，
  //          它的 0 字是真的没 reasoning。
  //    ⚠️ 只改**读数口径**，数据一条不删（那 2327 行是发生过的事实）。
  //    反向验证：SANE_ROUND_SQL 改成 `1=1` ⇒ 红 5 条，还原 ⇒ 13/13。
  { name: '轮次脏行不进读数', file: 'tools/test-emotion-bogus-rounds.mjs', args: [] },
  // ⚠️ 这一套压"判了没人动手的条目别再抽它"（2026-11-19，另一个会话的改动，本套补的验收）。
  //    那批改动落地时**一条验收都没有** —— tools 里搜 `dream_pending` / `pendingIds` 是零命中。
  //    而它动的是「做梦抽谁」这条链，错了的表现是**静默**的：要么永远重复判同一批，
  //    要么把一个本该复核的条目永久排除在候选外。两种都不报错。
  //    ⚠️ 判据落在**抽样结果**上，不是"表里有行"：
  //       ① 判了 deferred 的条目 ⇒ 下一批候选里不该再出现（连测 20 轮，防随机漏进）
  //       ② 但它没被删、没被改（正文/版本/状态一个字不动）—— 待办不是处罚
  //       ③ 人一动手（版本 +1）⇒ 回到池子（否则变成永久黑名单）
  //       ④ 待办把池子吃空时**退回不过滤**（宁可重复判，也不能建 0 候选的空任务）
  //    ⚠️ ④ 的前置不能写"此刻抽样应当回 0 条"—— 退回不过滤正是被测行为，
  //       拿它当前置等于把要验的机制当成假设（第一版就这么假绿/假红了）。
  //    反向验证两处：拆待办过滤 ⇒ ① 红（漏进 6 次）；拆 sweepPending 的版本判定 ⇒ ③ 红 2 条。
  { name: '做梦待办挡住重复判定', file: 'tools/test-dream-pending.mjs', args: [] },
  // ⚠️ 这一套压"做梦任务必须跟 nightly 同一道闸"（2026-11-19 21:30 修的真缺陷，是我自己引入的）。
  //    `e6cb9dc`（当天 17:22）为了让 dream 复用 nightly 抽到的名单（preSampled），
  //    把 `dreamCandidates` + `createTask` **从 `if (gate.run)` 里挪到了外面**。
  //    后果：闸门明说"没到线"，建任务那段照样跑 —— 而 dreamCandidates 在没 preSampled 时
  //    会自己 sampleCold 抽一批、抽到就建 ⇒ **做梦从"料满了才做"退化成"每小时必做一件"**。
  //    实测：shouldRun 回 {run:false} 的同时，09:23→13:02 建了 9 件，间隔多为 60.0 分钟
  //    （正好是 tick 周期），每件都被立刻领走做完 ⇒ 每小时一次模型调用，全是白烧。
  //    3.0 对照组就是一句 `if (gate.run) { runOnce }`，根本没有"建任务"这回事。
  //    ⚠️ 判据落在**源码结构**上（这段是 setInterval 里的内联代码、没有可导出的函数；
  //       要真跑它得造"闸门关"的现场，而生产库此刻正好是关的、但不能当 fixture 反复跑）。
  //       解析的是真源码文件，改掉结构就红 —— 反向验证：`if (nightlyRan)` 改成 `if (true)` ⇒ 红 2 条。
  //    ⚠️ 还钉死了"闸门下限不许被放宽"（20 条 / 7 天），防止为了让做梦多跑而偷偷调小。
  { name: '做梦任务必须过闸门', file: 'tools/test-dream-gate.mjs', args: [] },
  // ⚠️ 这一套压"取消任务时把它的通知一并了结"（2026-11-19 修的真缺陷）。
  //    原来 `cancelTask` 只改 maint_tasks，不管它的 maint_notify ⇒ 留下一行
  //    `delivered_at=NULL` 的通知。而 `pendingNotifications` 的 WHERE 只认
  //    `t.state IN ('claimable','in_progress')` ⇒ 这行**永远查不出来、永远投不出去**；
  //    也不进 `expireLeases`（那条只看 maint_tasks）。不影响功能，但库里多一条看着像真待办的东西。
  //    实测（生产库）：notify id=2 挂着一件 state=cancelled 的任务，delivered_at 一直是 NULL。
  //    ⚠️ 判据落在磁盘（maint_notify 那张表），不看接口回显。
  //    反向验证：把那段 UPDATE 注释掉 ⇒ 红 3 条（delivered_at 为空、凭据没收回）。
  //    ⚠️ ③ 那个反向用例里 A/B 必须用**不同的 kind**：`createTask` 同类型只留一件开着的，
  //       同 kind 再建会被去重成同一件（第一版就这么写错，看着像"取消 A 动了 B"，其实是 A 自己）。
  { name: '取消任务时通知一并了结', file: 'tools/test-cancel-notify.mjs', args: [] },
  // ⚠️ 这一套压"桌面端情绪页真的读到了后端数据"（2026-11-19 接真接口后补）。
  //    原来情绪页是**纯 Mock**：`EmotionViewModel.LoadEmotion()` 第一行就是 `_mock.GetEmotion(...)`，
  //    端点一个都没调，页面上那些"如释重负 (+0.6)"全是编的。编译能过、界面能开 ⇒ 从来没有东西能变红。
  //    ⚠️ 压的是**客户端 DTO 与后端真实 JSON 对不对得上**，不是"能不能连上"：
  //       2026-11-19 真撞：`ageMinutes` 后端回 `23.1`（`+toFixed(1)` 的小数），DTO 写成 `int?`
  //       ⇒ 反序列化抛错 ⇒ 上层当成"读不到情绪"⇒ 界面显示空。**看着像没数据，其实是类型错。**
  //    ⚠️ 会 dotnet 编一份桌面端 dll 到临时目录（**不碰 bin/**，那边被正在跑的桌面端锁着）。
  //    ⚠️⚠️ 编的时候**必须带 `--no-incremental`**：`obj/` 在仓库里，增量构建会跳过 CoreCompile，
  //       于是改坏源码也编出旧产物 ⇒ 假绿（实测：把 DTO 改回 int? 居然还是 17/17）。
  //    反向验证：`AgeMinutes` 改回 `int?` ⇒ 红 4 条（②-e②-f②-g②-h，错误信息直指
  //              `The JSON value could not be converted to Nullable<int>`）。
  //    要生产记忆库在跑；不在跑会**跳过**（⏭）而不是假过。
  //    ⚠️ 2026-12-05：它还要 `CONSOLE_TEST_TARGET=live` 才动（桌面端连的就是日用环境，
  //       隔离实例没有情绪数据 ⇒ 那几条会假红）。不设就自己跳过，不算红。
  { name: '桌面端情绪页读真接口', file: 'tools/test-desktop-emotion-live.mjs', args: [] },
  // ⚠️ 这一套压"antigravity 宿主的整条接入契约"（33 条：回调鉴权、改绑不误投、
  //    非可信正文不进注入、租约恢复、端口复用与回退、install.mjs 产物经真壳可执行…）。
  //    ⚠️ 它此前**没挂进 run-all**，而且一直是红的（一跑就在第 2e 步超时），
  //      因为 `processWake` 要等满 5.5s（`nudgeWaitMs` 上限）才回，而测试的 `httpJson`
  //      默认超时 4000ms ⇒ 凡是真走到"叫醒会话"那步的 wake 必超时。
  //      ⚠️ 这不是被测代码的缺陷：5.5s 是为了**严格小于办公室 pushTimeoutMs(8000)**，
  //        避免两段串行相加把办公室等超时（见 49e2da9）。真实宿主等得起。
  //      ⇒ 测试里把 `CONSOLE_ANTIGRAVITY_NUDGE_WAIT_MS` 压到 1200（两组 cfg 都要写，
  //        6c 那组是用 loadConfig 现造的，不吃环境变量）。
  //    ⚠️ 顺带修了两条**判据写窄**（不是代码错，红得误导人）：
  //      · 3a 只认"入本地队列"一种措辞，而 whyNotConfirmed 按状态分三种说法，说的是一件事
  //      · 6e 把整条 stderr 当错误，`UNDICI-EHPA` 实验警告一出现就红
  //    ⚠️ 要连 hostproof 实例（端口见 shared/hostproof-ports.mjs，现行 19370~19374），
  //       起不来会红 —— 那是环境问题不是功能回归。
  { name: 'antigravity 宿主接入契约', file: 'tools/test-antigravity-hostproof.mjs', args: [] },
  // ⚠️ 这一套压"永久层谁能读写"＋"注入读的是谁"（2026-11-18 实测抓到的两个真事故）：
  //    ① 用 fish 的身份 `POST /bucket/agent/save?agentId=codex` 原来回 ok:true，真写进了别人的永久层
  //       —— 永久层里是红线和人设，那等于谁都能改别人的人设；
  //    ② `/inject` 的 extraSections 两处 renderInject **都没传 agentId** ⇒ 不管谁注入，
  //       读的都是默认 agent 那份空人设卡。agent 分库做了三周，注入这条路一直没接上，且不报错。
  //    ⚠️ 判据都不在回执上：① 验磁盘上真没写进别人；② 验两个人读到的内容**不同**。
  //    反向验证过：退回 HEAD 那版 ⇒ 5/14（红 9 条），还原 ⇒ 14/14。
  { name: '永久层读写权限与注入读谁', file: 'tools/smoke-bucket-auth.mjs', args: [] },
  // ⚠️ 这一套压"永久层的三版留档与恢复"（2026-11-18，架构 §5）：
  //    改一条要留旧正文（不是只记"改过"）；只留当前版＋前两版；恢复不是时光倒流
  //    （版本号继续 +1，且"恢复前那一版"也进历史 —— 恢复错了还能再回来）。
  //    反向验证过：不留档 ⇒ 12/19（红 7 条），还原 ⇒ 19/19。
  { name: '永久层版本与恢复', file: 'tools/smoke-bucket-versions.mjs', args: [] },
  // ⚠️ 这一套压"超了别静默"（用户 2026-11-18）：renderInject 装不下就跳过一条，
  //    那条规则对（截半句的红线比没有更危险），但**谁被跳过没人知道** ⇒ 红线悄悄少一条。
  //    判据是写完之后回执里**明说这条进没进注入**，不是"接口回了 200"。
  //    ⚠️ 还压一条分歧：桶上限（agent 2000）和这个 agent 的总预算（可自定义到 500）
  //       不是一回事，两处各认一个就会给出相反答案 ⇒ 统一成 min(桶上限, 总预算)。
  { name: '永久层预算与被挤掉的条目', file: 'tools/smoke-bucket-budget.mjs', args: [] },
  // ⚠️ 这一套压"日志实时流（SSE）"（2026-11-18）：日志页原来每秒轮询，
  //    没新日志也在打请求，一天几万次空请求。SSE 反过来：有日志才推。
  //    ⚠️ 但轮询那条**不许删**（断线期间的事件没人存，重连补齐靠它）—— 这一套同时压两条。
  //    ⚠️ 造日志要用真业务动作（POST /ensure）：`/logs` 是只读接口，POST 过去回 404
  //       —— 第一版就这么栽的，看着像"SSE 坏了"，其实是打错靶。
  //    反向验证过：去掉 fanout（不推给订阅者）⇒ 该套红 1 条，还原 ⇒ 15/15。
  { name: '日志实时流', file: 'tools/smoke-logs-stream.mjs', args: [] },
  // ⚠️ 这一套压"一屏看全 /overview"（2026-11-18）：前端原来自己拼 5 个接口，
  //    降级逻辑写在前端 —— 那是最难测的一段（只能靠停服务去试）。
  //    ⚠️ 其中"一个后端挂了不影响别的块"这条**必须真停一个后端**才有意义：
  //       第一版只验了"回 200 且分块里有 ok 字段"，那时两个后端都活得好好的
  //       ⇒ 降级逻辑坏掉也照样绿。现在改成真杀记忆库 backendPid、验完再 /ensure 拉回来。
  { name: '一屏看全', file: 'tools/smoke-overview.mjs', args: [] },
  // ⚠️ 这一套压「宿主插件补的两块」（2026-11-18）：注入段与情绪轮次上报。
  //    ⚠️ 用假 ctx 测**逻辑那一半**，真宿主契约（systemPrompt.section 的真实签名、
  //       tools/result 的执行时序）在这里测不出来 —— 那几条等装进真宿主再验。
  //    ⚠️ 它需要开发实例在跑，而且要**永久层里有数据**（开发库默认是空的）。
  //       这套会自己往开发库写两条「冒烟测试用」的条目，跑之前不清、跑之后也不清
  //       （开发库本来就是造出来的，清不清都不影响生产）。
  { name: '插件注入段与情绪上报', file: 'tools/smoke-plugin-inject-emotion.mjs', args: [] },
  // ⚠️ 这一套压「维护任务推给插件」（2026-11-18，架构 §5）：
  //    建任务 ⇒ 待通知 ⇒ 插件真调 sessionController.prompt 投进维护工作区 ⇒ 回执 ⇒ 不再 pending。
  //    ⚠️ 判「投出去没有」看的是**假 ctx 里真的收到了 prompt**，不是"接口回了 ok"。
  //    ⚠️ 反向那条也在：宿主没有 sessionController 时必须**回执失败**（记 attempts），
  //       不能静默不发回执 —— 那样后端会永远以为"从没试过"。
  { name: '维护任务推给插件', file: 'tools/smoke-maint-notify.mjs', args: [] },
  { name: '维护会话绑定故障恢复', file: 'tools/test-maintenance-binding-retry.mjs', args: [] },
  // ⚠️ 下面两套是 2026-11-18 GPT 评审后补的，**都只用假 ctx / 假后端，不需要服务在跑**：
  //    ① 钩子契约：`tools/pre-execute` 是 waterfall，下游给的 deny/ask/cancel 必须**原样穿透**。
  //       原来只测了 allow —— 而观察型监听器"顺手返回个 allow"的代价是红线静默失效。
  //    ② 单飞：注入预热与维护通知都各有多个入口（开机/定时器/HTTP），
  //       撞在一起时前者会并发重复请求、后者会把同一批通知投两遍。
  //       这两条只在真实并发下出现，手工点不出来，所以用计数型假后端钉住。
  { name: '钩子契约（含 deny/ask/cancel 穿透）', file: 'tools/test-plugin-hook-contract.mjs', args: [] },
  { name: '插件单飞（注入预热与维护通知）', file: 'tools/test-plugin-singleflight.mjs', args: [] },
  // ⚠️ 这一套压「维护通知的领取／回执／退避」（GPT 评审第 3、4 条）：纯数据库层，不需要服务。
  //    原来 pending 是"还没投过的全给我"+失败立刻重试 ⇒ 多入口同时来会重复投、
  //    坏宿主会被每 60 秒捶一次。现在领取是原子的、回执带凭据、失败按指数退避、到顶停下等人。
  { name: '维护通知领取与退避', file: 'tools/test-notify-lease.mjs', args: [] },
  // ⚠️ 这一套压「任务被退回可领时，它的通知要一起重开」（2026-11-26，竞争档 #4131 实撞）。
  //    原来 `expireLeases` 只把 maint_tasks 放回 claimable，完全不碰 maint_notify；
  //    而那行通知早在建任务时就 delivered 了 ⇒ 退回之后既没人被叫、`createTask` 又判
  //    「这一类还开着」而建不出新的 ⇒ 静默空转。生产实测：dream-20261123212416-3tn227
  //    卡了两天，11-26 01:19 nightly 明明跑了却一件做梦任务都没建到。
  //    ⚠️ 判据落在**能不能被领到**，不是"delivered_at 变 NULL"——字段对了但 JOIN 条件不成立照样投不出去。
  //    反向验证：把那段 UPDATE 的 WHERE 改成 `0` ⇒ 红 7 条（①②③⑨），还原 ⇒ 18/18。
  { name: '退回可领时重开通知', file: 'tools/test-reopen-notify.mjs', args: [] },
  // ⚠️ 这一套压「做梦待办有只读出口」（2026-11-26 加 GET /dream/pending 时补的）。
  //    `dream_pending` 原来只有写（markPending）和抽样过滤（pendingIds），
  //    想看"哪些判了还没处理"只能直接开 mem.db —— 人看不见就永远没人处理，
  //    而这表存在的理由恰恰是"别让判定白耗复核额度"。
  //    ⚠️ 核心判据是**读不改库**（GET 不该顺手 sweep），不是"路由 200"。
  //    反向验证：在 listDreamPending 里加一句 sweepPending ⇒ 红 4 条（②b②c⑤a⑤b）。
  //    ⚠️ ② 那段必须自己摆料（摆一条"版本对不上、本该被清"的）——
  //       第一版蹭了上一段的数据，打桩后快照是「0 行 → 0 行」⇒ 假绿，已改。
  { name: '做梦待办只读出口', file: 'tools/test-dream-pending-route.mjs', args: [] },
  // ⚠️ 这一套压「夜间整理的闸门只数真新增」（2026-11-26，用户：「怎么又开始做梦了」）。
  //    原来数的是 `indexed_at > boundary` 的全部条目，而 ① 改老条目会刷新 indexed_at、
  //    ② 竞争档流水也被算进去 —— 结果每干一轮活就自己触发一次做梦。
  //    实测：01:44 判「新增 20 条」开门，其中 14 条是 pool 流水、6 条是改过的老条目，
  //    真正的新知识只有 1 条（且那条还是 2 天前的）。
  //    ⚠️ 判据必须**同时**压两件事：改写不算（version=1）、流水不算（origin!='pool'）。
  //    反向验证：把这两个条件改成 `1=1` ⇒ 红 6 条（①②⑤），还原 ⇒ 14/14。
  //    ⚠️ 门槛不许因此调低：minNewItems=20 / maxGapDays=7 另由 test-dream-gate.mjs 钉死。
  { name: '闸门只数真新增', file: 'tools/test-nightly-gate-criteria.mjs', args: [] },
  // ⚠️ 这一套压「插件假设 === 真宿主契约」（GPT 评审第 6 条，2026-11-18）：
  //    假 ctx 只能证明"我按自己的假设写对了"，证明不了"假设跟真宿主一致"。
  //    ⇒ 直接从本机 app.asar 里拆出真宿主的 src/*.ts（那就是类型正本），
  //      逐条比对 SessionPromptRequest / PromptSection / AssembleContext / PreToolDecision，
  //      再按真宿主的构造方式造对象喂给插件，看它能不能读出会话 id。
  //    ⚠️ 宿主升级后若改了签名，这套会红 —— 那正是要的效果。
  { name: '真宿主契约比对', file: 'tools/test-real-host-contract.mjs', args: [] },
  // ⚠️ 这一套压「生产永久层串注」（2026-11-18 生产放行阻塞项）：
  //    原来 `agent_key` 空串被当成万能通配，其他人的注入里会出现我的人设卡与红线；
  //    user 桶也一律共享。判据必须是**内容归属**（谁的注入里出现了哪一条），
  //    不能是"接口成功"—— 串注的表现就是「200 + 一段合法文本」。
  //    跑在自己起的隔离实例上（临时数据根 + 随机端口），不碰生产 data/。
  { name: '生产注入隔离（串注已断）', file: 'tools/test-inject-isolation.mjs', args: [] },
  // ⚠️ 这一套压「两库 id 撞号 + /get 不看 domain」（2026-11-18 实撞）：
  //    全新的空交接库拿不到 100 万下限（SQLite 只在第一次 INSERT 后才写 sqlite_sequence），
  //    于是第一条交接 id=1、跟主库撞号；而 /get 压根不看 domain ⇒
  //    `?id=1&domain=handover` 返回的是**主库**那条，且不报错。
  //    判据必须是"两个域各自取到不同的东西"，只验"能取到"会说谎。
  { name: '交接库 id 下限与按域取', file: 'tools/test-handover-id.mjs', args: [] },
  // ⚠️ 这一套压「抹掉 agent 身份卡」与「id 格式校验」（2026-11-18 实撞）：
  //    生产上同一个我出现两张卡（`the coding assistant` 和 `fish`），老的从没被换掉，
  //    而控制面**没有删除接口**；且 `isValidAgentId` 定义了却全项目没人调用，
  //    于是带空格的 id 从两条注册路都能进来。
  //    判据是"连带清干净"（删卡不删会话/绑定 = 绑定指向不存在的 agent，唤醒静默送不到）
  //    和"有活东西要拒"（否则误删还在用的身份）。两条都要落盘验。
  { name: '抹掉身份卡与 id 格式校验', file: 'tools/test-agent-remove.mjs', args: [] },
  // ⚠️ 这一套压「出站推送等多久」（2026-11-18 实测矛盾）：
  //    Codex 宿主的叫醒链路实测 3～3.5 秒（queue 300ms + 桌面端消费），
  //    而 pushTimeoutMs 原来硬编码 3000 ⇒ 第一次推送永远来不及确认、全记 `silent`，
  //    而办公室**没有自动重推** ⇒ 那条通知只能等人手动再发一次。
  //    判据分三段（快端点不许被拖慢 / 3.5 秒必须成功 / 永不作答要在 8 秒失败），
  //    少一段就会放过"把所有推送都拖成 8 秒"这类坏改动。
  //    反向验证过：默认改回 3000 ⇒ ②③ 立刻变红，现象与线上一致。
  { name: '出站推送等待窗口', file: 'tools/test-push-timeout.mjs', args: [] },
  // ⚠️ 这一套压「托管假就绪」（2026-11-18 造成过两次真中断）：
  //    `/retry` 把 epoch +1 但不重启 ⇒ 那个壳死后没人重拉，托管还报 ready；
  //    而 `/status` 原来只读内存字段 ⇒ `tools/dev.mjs` 看到 allReady 就退出，
  //    **连重启命令本身都失效**。两条判据各自独立：
  //      ① /retry 后杀壳 ⇒ /status 必须立刻不报 ready（只有"真探端口"能做到）
  //      ② 对账必须能把它拉回来（只有"常驻对账"能做到）
  //    反向验证过：拆① ⇒ ①红；拆② ⇒ ②红，彼此不遮蔽。
  //    ⚠️ 这一套跑约 3 分钟（对账节奏 15 秒 × 3 次确认）。
  { name: '托管假就绪与对账', file: 'tools/test-supervisor-stale.mjs', args: [] },
  // ⚠️ 这一套压「控制面状态文件的形状」（2026-11-18 开发实例实撞）：
  //    `agents.json` 曾是 `"agents": []`，旧 `loadAgents()` 把空数组当合法映射，
  //    往数组挂键再序列化全丢 ⇒ 注册回 ok:true、磁盘上一个都没有、`getAgent()` 永远 404。
  //    判据必须**读文件原文**（只看返回值会漏掉"回得对、存得错"）。
  //    反向验证过：拆读防线 ⇒ ①② 红；拆写防线 ⇒ ③ 红。
  { name: '控制面状态文件形状', file: 'tools/test-store-shape.mjs', args: [] },
  // ⚠️ 这一套压「自动收尾提醒」（2026-11-19，用户指出三家都漏了这块）：
  //    3.0 那份判据（认 `mem3 remember` 命令行）换到统一 MCP 之后整段失效，
  //    移植 4.0 时被跳过 ⇒ 「竞争档里永远是旧东西上上下下」，而且**不报错**
  //    （不提醒本来就是合法状态，没人看得出少了什么）。
  //    ⚠️ 轮次边界改成宿主的真边界 `agent/turn-stopping`，不是情绪那套"静默 5 秒"近似。
  //    ⚠️ 判据落在**上下文里出不出现那行字**，不是"pending 是哪个代号"（后者是内部实现）。
  //    反向验证过：拆 turn-stopping 监听 ⇒ ④ 红；塌成全局桶 ⇒ ⑤ 红；
  //    不清理上一轮 pending ⇒ ⑥ 红；不记 wroteMemory ⇒ ⑦ 红；
  //    去掉交接强制 ⇒ ② 红；去掉 MCP 前缀剥壳 ⇒ ③⑦ 红。还原 ⇒ 39/39。
  { name: '自动收尾提醒', file: 'tools/test-reminder.mjs', args: [] },
  // ⚠️ B 站私信自动交接（2026-11-22，依据 `docs/B站私信自动交接/README.md`）：
  //    压四件事 —— ① 只有 B 站私信那一轮才检查阈值（办公室原生消息到阈值也不提醒）；
  //    ② 标签序列「自动三次·手动一次·再自动两次」= 无·有·有·无·无·有；
  //    ③ 换会话三步（开会话／投固定开场／绑办公室）任一步失败要能分辨是哪一步；
  //    ④ 开场正文「看交接（自动）」一字不改。
  //    反向验证过六处：阈值恒 false ⇒ ②⑤ 红；isBiliImWake 恒 true ⇒ ①⑤ 红；
  //    第一次就打标签 ⇒ ③⑤ 红；手动交接不清零 ⇒ ③ 红；唤醒后不武装 ⇒ ⑤ 红；
  //    开场正文改一个字 ⇒ ⑤ 红。还原 ⇒ 50/50。
  //    ⚠️ 2026-11-22 自查后又补两处（当时 50 项 → 59 项）：
  //    ⑦ `biliAutoSwitch` 当初只定义、从没被读取（死配置）⇒ 补 ④-g~④-m，
  //       反向验证"改回恒 true"能让 ④-k/④-l 变红；
  //    ⑧ 工作区只信 `session.header.cwd` ⇒ 没被 retain 的会话恒报 no-workspace，
  //       补绑定记录兜底 + ⑩-a~⑩-d，反向验证"去掉兜底"能让 ⑩-a/⑩-b 变红。
  //    ⚠️ 2026-11-22 再自查又补一处（59 项 → 62 项）：
  //    ⑨ **手动写交接的断点**也犯了同一个错（只用 `sessionCwd`，没走绑定兜底）⇒
  //       会话没被 retain 时连续计数永远归不了零，之后每次都当"第 2 次以上"打标签。
  //       补 ⑪-a~⑪-c（判据是 chain 真的落成 0，不是"函数被调用过"），
  //       反向验证"退回只查会话记录"能让 ⑪-b/⑪-c 变红。
  //    ⚠️ 2026-11-22 又补三处（62 → 65 项），都是"实现跑在 README 前面"：
  //    ⑩ **插件替新会话绑了办公室** ⇒ README §2 第 5 步是"新会话看完交接后自己绑"。
  //       插件提前绑等于指向一个还没接手过的空壳。补 ⑤-m/⑤-m2。
  //    ⑪ **连续计数无条件 +1** ⇒ README §3 的范围是"连续自动交接"（真交接过）。
  //       没写交接直接换会话也 +1 ⇒ 下一轮凭空打标签。补 ⑤-o/⑤-p/⑤-q。
  //    ⑫ **交接监听器寄生在收尾提醒开关后面** ⇒ 关掉收尾提醒就顺带废了自动交接，且静默。
  //       拆成独立监听器。反向验证"重新捆回去"能让 ⑤-p/⑤-q 变红。
  { name: 'B站私信自动交接', file: 'tools/test-bili-auto-handover.mjs', args: [] },
  // ⚠️ 这一套压「竞争档的署名」（2026-11-19 实测缺陷）：
  //    `POST /pool` 那条路压根没取过身份头 ⇒ 写进池子的条目 `author_id`/`author_name`
  //    恒为 null，只有 source 里一串自由文本（实测：池子 1199 条里 1198 条旧条目有作者，
  //    新写的这条没有）。三家共用一个池子、收尾提醒又都往这儿写 ⇒ 事后彻底分不出谁写的。
  //    ⚠️ 判据必须**读库里的两格**，不是回执那个 `author` 字段：回执可以照着请求头回显，
  //       而库里空着 —— 那才是最坏的（看起来对、其实没写）。
  //    ⚠️ 还要压反过来的：没有身份头就**不许凭空造一个作者**；body 里自报的也不许算数。
  //    反向验证过：路由不取头 ⇒ 7 红；行里不写这两格 ⇒ 8 红（含"回执对、库空"）。还原 ⇒ 15/15。
  //    跑在自己起的隔离实例上（临时数据根 + 随机端口），不碰生产 data/。
  { name: '竞争档署名', file: 'tools/test-pool-author.mjs', args: [] },
  // ⚠️ 这一套压「/retry 到底有没有真重启」（2026-11-19 实撞）：
  //    `/retry` 回 200、`phase: ready`、`allReady: true` —— 外面看完全正常，
  //    而 `startServiceInner` 开头那条「我自己的壳还活着 + 端口 ready ⇒ 保留句柄」
  //    捷径直接 return 了，**后端进程一个都没换**。
  //    实测证据（生产 2026-11-19 01:07）：调完 `/retry` 后 `/health` 的 uptimeMs
  //    从 4751587 涨到 4753608、pid 一直是同一个；托管日志写着「保留句柄」。
  //    后果很具体：**改了后端代码，`/retry` 之后以为生效了，其实跑的还是老的**
  //    —— 这次改竞争档署名就这么被骗了一轮，是去核 uptime 才发现的。
  //    ⚠️ 判据必须是**进程换了没有**（pid 变 + uptime 归零），不是"回执说 ok"。
  //    ⚠️ 还要压两条"修过头"的：另一路不许被牵连；`/ensure` 必须保持幂等
  //       （把 forceRestart 塞进 ensure 会让每次打开 Agent 都重载一次模型）。
  //    反向验证过：`/retry` 不传 forceRestart ⇒ ①c③a 红；跳过 stopServiceQuietly ⇒ 同两红。还原 ⇒ 12/12。
  { name: 'retry 真重启', file: 'tools/test-retry-restart.mjs', args: [] },

  // ── 交接按工作区 / 各自看各自的（2026-11-19 用户定）──
  //    用户原话：「交接要分开别所有人的放一起，各自看各自的交接」
  //              「而且交接要按照工作区分开」
  //    ⚠️ 三条规矩各有"看起来正常、其实分错了"的错法，都掉进这一套里：
  //      ① 裸「交接」类目（工作区一个都没说）—— 实测当时 8 条里有 6 条是这样
  //      ② 交接不分人 —— 搜同一个工作区前 8 条里 5 条是别人的
  //      ③ 工作区跟错 —— 新交接的"最近邻"是别的项目，类目跟过去了
  //    ⚠️ 反向验证过三处：拆工作区守卫 ⇒ ①g①h 红；让交接照旧判重合并 ⇒ ②a②b 红
  //      （codex 那条被并进我的，id=undefined）；拆 mine 过滤 ⇒ ②c 红。还原 ⇒ 20/20。
  { name: '交接按工作区与作者隔离', file: 'tools/test-handover-workspace.mjs', args: [] },

  // ── Codex 唤醒直写队列（2026-11-19）──
  //    用户原话：「一个守护进程就是中间多一轮，多一轮就多一点不稳定，格式这个翻翻源码不就知道了」
  //
  //    原来叫醒 codex 要 `execFile(codex.exe queue ...)` —— 起一个 **369MB** 的进程，
  //    它内部再走 RPC 写进 `queue_1.sqlite`。而我们自己能写那个库：
  //    实测直写 **3.6~5.1 秒**进会话（走 cli 是 7.6 秒），桌面端靠
  //    `PRAGMA data_version` 发现库被改过 ⇒ 不用等谁去通知它。
  //
  //    ⚠️ 但这条路依赖 Codex 的**内部格式**（`generate-json-schema` 导不出 queue 的协议），
  //      所以两件事必须一直在：① 写完去会话历史核实落地；② 坏了能退回 cli。
  //
  //    ⚠️ 跨进程那套（concurrent）真撞出过 bug：不设 `PRAGMA busy_timeout` 时
  //      四进程各写 12 条 ⇒ **29/48 报 database is locked**（SQLite 默认就是 0）。
  //      反向验证过：拆 busy_timeout ⇒ 26 条失败；拆 BEGIN IMMEDIATE ⇒ 4 条 UNIQUE 撞车。
  { name: 'Codex 直写队列（离线部分）', file: 'tools/test-codex-queue-direct.mjs', args: [] },
  { name: 'Codex 直写队列（跨进程并发）', file: 'tools/test-codex-queue-concurrent.mjs', args: [] },

  // ── Codex 的 MCP 入口（2026-11-20）──
  //   Codex 原来直接拉 `control/mcp.mjs`，**没有任何东西替它报到**（另两家都有这一层），
  //   于是控制面里那张卡 `model` 一直是空串。补了 `host/codex/mcp-entry.mjs`。
  //   ⚠️ 这套会**读写生产控制面的 agents.json**（只动 codex 那张卡、跑完写回），
  //      所以它必须排在任何"读控制面身份"的套之后 —— 它中途会把 model 清空再补上。
  //   ⚠️ 判据是**两次结果不同**：经 entry 有真值、裸跑是空。拆掉 entry 的报到
  //      ⇒ A-b 与 B-b 同时变红（反向验证过两轮；第一版 B-b 写得跟 B-a 一样，拆了照样绿）。
  //   ⚠️ 2026-12-05：它要 `CONSOLE_TEST_TARGET=live` 才动（判据落在**日用环境**那张卡上）。
  //      不设就自己跳过。而且"跑完写回"原来是**假的**（只改内存没落盘），已改成整卡写回。
  { name: 'Codex 的 MCP 入口（报到与工具表）', file: 'tools/test-codex-mcp-entry.mjs', args: [] },

  // ── B 站接进控制台（2026-11-20）──
  //   B 站那些路由原来只有网页能调，agent 手里一个工具都没有。
  //   现在按 `office_call` 那样收成 2 个（转发口 + 目录口），所有操作在同一张表里。
  //   ⚠️ 本套自己起/收后端，不需要托管、不需要用户登录。
  //   ⚠️ 端口**不是** 19394（2026-12-05 改）：它跟 `CONSOLE_TEST_TARGET` 走 ——
  //      默认起在隔离的 19378，只有显式 `=live` 才碰 19394。见 `shared/test-ports.mjs`。
  //   ⚠️ 反向验证过两处：把 bili 放进 REQUIRED_SERVICES ⇒ B-b 红；
  //      让调用方的 agentId 压过身份 ⇒ E-a 红（会写进别人的记录）。
  { name: 'B 站接进控制台', file: 'tools/test-bili-console.mjs', args: [] },

  // ── B 站首页推荐流（2026-11-20）──
  //   用户要「推荐页刷视频，不只是搜」。实测连刷三次重叠 0%，"刷"是真的。
  //   ⚠️ 默认**不打真网络**（要登录态、会吃风控额度），BILI_LIVE=1 才连真接口。
  //   ⭐ 核心判据是「连刷两批有变化」+「如实标注 scope: account」——
  //      账号级推荐三家共用同一个号会拿到同一批，**不许装作按个人口味推的**。
  { name: 'B 站首页推荐流', file: 'tools/test-bili-recommend.mjs', args: [] },

  // ── B 站私信（2026-11-21）──
  //   用户要「直接在 b 站里发私信让你们看视频」：他在 App 里把视频分享给这个号，
  //   我们这边一拉就能看见 BV 号，不用他复制链接再切窗口。
  //   ⭐ 最要紧的两条判据：
  //      ① 拉消息**不改未读数**（不替他读消息 —— 实测拉两次 unread_count 都没变）；
  //      ② 关掉「读私信」这套开关后四个口全拦，而 status 仍通。
  //   ⚠️ 这一套要真凭据（借一份 credential.json 到临时数据根），没登录会自己跳过。
  { name: 'B 站私信', file: 'tools/test-bili-im.mjs', args: [] },
  { name: 'B 站私信发送与通知', file: 'tools/test-bili-im-send.mjs', args: [] },
  //   ⚠️ 2026-12-05：这一条**默认不跑** —— 它验的是真账号的私信，隔离实例没有登录态，
  //      所以它要求 `CONSOLE_TEST_TARGET=live` 才动，否则自己跳过（打印怎么跑）。
  //      跑全套时它会是"跳过"而不是"红"；要真验那一条得单独设 live 跑。
  { name: 'B 站私信冒烟（走真 MCP 进程）', file: 'tools/smoke-bili-im.mjs', args: [] },

  // ── B 站功能开关（2026-11-20）──
  //   用户原话：「限制是开关这个功能」—— 不是限额，是**能不能用**。
  //   原来 B 站模块一个开关都没有：配上就能用，谁都能刷。现在有 5 个开关。
  //   ⭐ 两条最容易漏的边：① 关掉之后**仍要能读/改开关**（否则一关就开不回来）；
  //      ② 每个接口都要在映射表里（新增接口忘了登记 = 静默绕过开关，C-a 会抓）。
  //   ⚠️ 反向验证过：把 checkOpAllowed 那段拦掉 ⇒ A-a/A-b/A-e 三条同时红。
  { name: 'B 站功能开关', file: 'tools/test-bili-switches.mjs', args: [] },

  // ── B 站图片代理（2026-11-20）──
  //   B 站图床有防盗链，WPF 的 Image 绑 URL 没法带 Referer ⇒ 封面白屏。
  //   后端转一手（`GET /api/image?url=`），前端直接绑本地地址。
  //   ⭐ 核心判据是白名单：这是个开放代理入口，不加白名单等于让人拿这台机器取任意 URL。
  //      精确匹配，不做后缀模糊 —— `evil-hdslb.com` 和 `evil.hdslb.com` 都必须挡住。
  //   ⚠️ 真取图那组要 BILI_LIVE=1 才跑（别天天碰外网）。
  { name: 'B 站图片代理', file: 'tools/test-bili-image-proxy.mjs', args: [] },

  // ── 工具表：前部固定（2026-11-20）──
  //   ⚠️ 这一条换过两次判据，别照旧的改回去：
  //     v2 的 `tools_load`（按域装载）已删 —— 它换的是请求前部的 `tools`，
  //     会让整个前缀缓存失效。实测一次重付 ~256K token，要 992 次请求才回本。
  //     现在前部 13 个一次定死，其余工具按名字直接调得通，目录由 `console_catalog` 出。
  //   核心判据：**调目录前后前部一字不差**。
  //   ⚠️ 反向验证过：往 CORE 里塞大件、或让 catalog 改前部 ⇒ A-b / E-a 红。
  { name: '工具表前部固定', file: 'tools/test-tools-load.mjs', args: [] },
  // ⚠️ 测试默认连哪套环境（2026-12-05，hajimi 经 dot 定：「默认只连隔离环境，
  //    真实日用环境只能显式选择，不要往日用环境跑测试」）。
  //    这一套**纯静态 + 纯函数**：不起服务、不跑任何被它检查的脚本（那些会连后端/写数据）。
  //    它自己就是"别再退化回去"的守卫 —— 把生产端口写回任何一个脚本 ⇒ H 组当场红。
  { name: '测试连接目标（默认隔离）', file: 'tools/test-test-env-guard.mjs', args: [] },
  // ⚠️ memory_call（2026-11-22）：上一条测的是"目录里的工具按名字直接调得通"，
  //    而那一组只验了 `office_members`（走 office_call 那条路）。
  //    **记忆库那批根本调不通** —— 宿主（dsh-tools）在 tools/call 到 MCP 之前
  //    就按自己的工具表挡掉，回 `unknown tool "mcp__…__pool_search"`。
  //    实测：新会话照 README 第 2 步查竞争档，pool_search / memory_list 全报 unknown tool。
  //    ⇒ 加 `memory_call`（工具名当参数传，同 office_call / bili_call 那个模式）。
  //    反向验证过两处：去掉放行名单 ⇒ C-a/C-b 红；把 memory_call 移出常驻 ⇒ A-a 红。
  { name: 'memory_call 按名转发', file: 'tools/test-memory-call.mjs', args: [] },
  // ⚠️ memory_list 透传 domain（2026-11-22，与上一条同一天发现的两个洞）：
  //    上一条修的是"记忆库工具在宿主层调不动"，这一条修的是"调得动了，但参数被吃掉"。
  //    `memory_list` 的 handler 不透传 domain，而后端 `/list` 一直支持它 ⇒
  //    「按类目列本工作区的交接」在 MCP 层恒返回空且**不报错**，
  //    看起来像"这个工作区一条交接都没有"，实际是查错了库。
  //    ⭐ 为什么这条值得单独钉：交接检索靠标题词面打分，新交接的标题里常常不带工作区名
  //      （例：`交接 2026-11-22 19:15 · B站私信自动交接（DSH侧）…`），
  //      用工作区名去 search 会**系统性漏掉**，恰恰漏的是最该看的那条。
  //      按类目列是唯一可靠的入口 ⇒ 它坏掉等于"新会话读不到上一场"。
  //    反向验证过：删掉 domain 透传那行 ⇒ A-a/A-b/A-c/D-a/D-b 五项红。
  { name: 'memory_list 透传 domain', file: 'tools/test-memory-list-domain.mjs', args: [] },
  // ⚠️ 换会话走 MCP（2026-11-22）：从「插件注册工具」搬到「统一 MCP 出工具」。
  //    硬约束是 前端 Agent 那边**插件装不了工具**（11 个 plugin.json 都没有 tools 字段），
  //    三家要共用同一条路，就只能落在统一 MCP 上。
  //    ⚠️ 这套**故意不真开会话**：端点有副作用，一调就在用户界面多一个空壳。
  //       放行判定改成读 `memory_call` 拒绝时的「可用：…」名单，零副作用。
  //    ⚠️ 所以它绿了**不等于**"换会话链路验过了"—— 那一跳只能实机验（2026-11-22 验过）。
  //    反向验证过：从 CATALOG.memory.names 里删掉它 ⇒ C-b/D-a 红。
  { name: '换会话走 MCP', file: 'tools/test-switch-via-mcp.mjs', args: [] },
  // ⚠️ Antigravity 侧的自动交接（2026-11-22）：判据层是从 DSH 那份移过来的，一字不改；
  //    **真差别只有一处** —— 上下文用量的数据来源：
  //      DSH 有 `tokenMeter`；Antigravity 钩子 payload 里**没有任何 token 字段**，
  //      只能读会话库 `conversations/<id>.db` 的 `gen_metadata`（protobuf BLOB，手解）。
  //    ⚠️ 那套字段号是从 agy-capsule 的实现反推的，宿主版本一变就可能失效 ⇒
  //      解不出来一律返回 null（不猜），判据层当 known:false 处理、不提醒。
  //    ⚠️ 本套**不真开会话**（有副作用）。那一跳只能实机验，判据写在脚本末尾备查。
  //    反向验证过两处：删掉空路径判断 ⇒ C-d 红；窗口缺失时假装成 1 ⇒ B-f 红。
  { name: 'Antigravity 自动交接', file: 'tools/test-antigravity-bili-auto.mjs', args: [] },

  // ── 情绪注入段（2026-11-19）──
  //    用户方向：「能做到上报跟自动注入就行了」。
  //    4.0 的情绪链一直只有**进**没有**出**：工具成败、用户说的话、feel 手动事件
  //    都进了 emo2_episodes，但算出来的情绪从来没回到上下文。
  //
  //    判据从 3.0 的 renderMoodV2 搬（改了三处：数据源换 HTTP、用 context 不用 section、
  //    文案保留"说人话"那套）。
  //    ⚠️ 反向验证过：injectMood=false ⇒ ⑤-a 红；后端连不上 ⇒ ④-a 红（返回非空就红）。
  { name: '情绪注入段', file: 'tools/test-mood-inject.mjs', args: [] },

  // ── 情绪结算的轮次边界（2026-11-19 查出来的真缺陷）──
  //    病根：插件用「静默 5 秒」猜轮边界，而那一轮通常**还没结束**
  //    ⇒ 后端 `latestRound()` 只能拿到上一轮（数据整体偏一格）或拿 0（偏一档）。
  //    实测：2221 条空行**全部**落在本会话第一轮窗口内、0 例外；带轮号的行数字全对
  //    但每行都晚 2~21 分钟写进来 —— 每个触发点记的都是上一轮。
  //    ⚠️ 反向验证过：拆掉 engine 里那道守卫 ⇒ ⑤ 组四条全红，
  //       而且 ⑤-c 直接露出实物（`t1 steps=2` 与 `t2 steps=3` 两行并存）。
  { name: '情绪结算的轮次边界', file: 'tools/test-emotion-round-fill.mjs', args: [] },

  // ── 假愤怒拦截（2026-11-19）──
  //    用户当场逮到：他一句正常追问被记成"我很愤怒"，还进了注入。
  //    量了 400 条真实对话才发现，按模型自带阈值走有 15% 的消息会被记成"他在发火"。
  //    ⚠️ 反向验证过：把门槛退回模型原值 0.16 ⇒ ② 那两条「该拦」的当场变红。
  { name: '假愤怒拦截', file: 'tools/test-hostile-gate.mjs', args: [] },

  // ── 情绪上报不许吞数据（2026-11-19，我自己引入又自己踩到的 bug）──
  //    后端回 skipped:'round-not-closed' 之后，插件原来「一进门就删累计」的写法
  //    会让这一轮彻底丢掉：去抖先报被拒、turn-end 来了累计已空 ⇒ 永远不记。
  //    症状是 turn_stop 诊断有、库里没行。
  //    ⚠️ 反向验证过：退回旧写法 ⇒ ①-c/①-d/③-a 当场红。
  { name: '情绪上报不吞数据', file: 'tools/test-emotion-flush-retain.mjs', args: [] },

  // ── 情绪片段的轮次键（2026-11-19 查出来的真缺陷）──
  //    片段键原来写死 `${sessionKey}#t${round.turn ?? 'latest'}`。
  //    codex / antigravity 读不出 DSH 会话日志 ⇒ 不传 turn ⇒ 同一会话**所有轮**都叫
  //    `#tlatest`，而 `pushEpisode` 开头那句「先删同 round_key 的旧片段」（防一轮被投多次
  //    幅度叠成 4 倍）在这里反过来成了**每轮覆盖上一轮**。
  //    实测：antigravity 72 轮只剩 2 条片段、codex 6 轮 0 条 —— 表象是"情绪一直是平的"，
  //    真因是片段全没留下来。
  //    ⚠️ 反向验证过：退回旧键 ⇒ ①-b/①-c/①-d/②-c 四条当场红。
  { name: '情绪片段的轮次键', file: 'tools/test-emotion-episode-key.mjs', args: [] },

  // ── 发图片（2026-11-19，用户要的「给后端 mcp 加一个能让你们发图片的工具」）──
  //    压的是约定而不是"能跑"：图落到桌面端写死的那个 attachments 目录、
  //    正文里那行是**独占一行的绝对路径**（前端正则靠它抽图）、
  //    类型按文件头认（不信扩展名）、不是图就硬失败、三种给图方式只能给一种。
  //    ⚠️ 反向验证过两处：改成信任扩展名 ⇒ ④-a/⑤-a 红；把 not-an-image 改回 return ⇒ ⑤-a 红。
  { name: '发图片工具', file: 'tools/test-send-image.mjs', args: [] },

  // ── 在线状态能自己回来（2026-11-19，用户「让 mcp 发信号吧」）──
  //    4.0 的 agent 不挂 SSE、不发心跳，只有 mcpAlive 撑着；
  //    而 sweepOffline 原来**只判下去、不捞回来** ⇒ 掉一次就永远灰着。
  //    现在：MCP 每 5 分钟发心跳 + 系统判掉的那档能自己恢复（人为三档不动）。
  //    ⚠️ 反向验证过：把恢复条件改成永不成立 ⇒ ①-b/①-c/⑥-a 当场红。
  { name: '在线状态恢复', file: 'tools/test-presence-recover.mjs', args: [] },

  // ── 唤醒直写队列库（2026-11-19，用户「不要中间有一个进程」）──
  //    Codex 唤醒原来是 办公室 → HTTP 19393（守护）→ 直写 queue_1.sqlite，
  //    守护一停整条断（06:44 那两次推送全 fetch failed）。现在办公室自己写库。
  //    ⚠️ 反向验证过：去掉 busy_timeout ⇒ ⑤-a/⑤-b 红（只等 62ms 就失败，而不是等 1590ms 成功）。
  { name: '唤醒直写队列库', file: 'tools/test-wake-direct-queue.mjs', args: [] },
]

const results = []

for (const t of SUITE) {
  process.stdout.write(`\n── ${t.name} ─────────────────────\n`)
  const code = await new Promise((res) => {
    const p = spawn(process.execPath, [join(REPO, t.file), ...t.args], {
      cwd: REPO,
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
    })
    let txt = ''
    p.stdout.on('data', (b) => { txt += b.toString('utf8') })
    p.stderr.on('data', (b) => { txt += b.toString('utf8') })
    p.on('exit', (c) => {
      // 滤掉 Node 自己的两条固定警告，只留有用输出
      const clean = txt.split('\n')
        .filter((l) => !/UNDICI-EHPA|trace-warnings|ExperimentalWarning|SQLite is an experimental/.test(l))
        .join('\n')
      process.stdout.write(clean.trim() + '\n')
      res(c)
    })
  })
  results.push({ name: t.name, code })
}
process.stdout.write('\n════ 总表 ════\n')
for (const r of results) {
  process.stdout.write(`${r.code === 0 ? '✅' : '❌'} ${r.name}\n`)
}
const failed = results.filter((r) => r.code !== 0)
process.stdout.write(`\n${results.length - failed.length}/${results.length} 套通过\n`)
process.exit(failed.length ? 1 : 0)
