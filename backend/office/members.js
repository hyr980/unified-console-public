'use strict';

/**
 * M5 · 成员与卡 —— 成员卡五格 + 接入自动建卡 + 可派发名单现算
 *
 * 依据：
 *   - 模块\M5-成员与卡.md
 *   - 规范\02-成员卡-草案v1-20261002.md（整份）
 *   - 规范\03-状态机制-草案v1-20261002.md §5 / §7
 *   - 规范\04-功能清单-草案v1-20261002.md §7.1
 *
 * 分工（跨块约定接口，别改名）：
 *   ensureMember(id)                   首次接入 ⇒ 自动建最小卡（只有 id＋joined）
 *   reportIdentity(id, {name, model})  ⚠️ 2026-11-18 起**不再写身份**（见函数注释）；只为兼容保留
 *   setIcon(id, imageBytes)            传图片本身（不是路径）
 *   getMember(id)                      → {id,name,joined,model,icon,presence,busy}
 *   listAssignable(byMemberId)         → [{id,name,nick,busy,assignable:true|false,why:"等验收"}]
 *
 * ⭐ 2026-11-18（交接第八节第 5 项）：**身份只有一个正本 —— 控制面注册表**。
 *    本文件的 `members.json` 只留**运行时状态**（门牌号 host/hostAt、在线、忙闲、头像）。
 *    name／nick／model 一律由 `identityOf()` 现读控制面，不落盘、不从本地回退
 *    （唯一例外：控制面**读不到**时退回本地，见 `controlAgents()` 那个三态说明）。
 *
 * 关键设计：
 *   - 卡的静态目录**只剩运行时状态**（权威在服务端），存于 <数据>\members.json；
 *   - 成员集合（有卡）与可派发候选是两个集合：boss 在成员集、永不在候选（规范 02 §7）；
 *   - 可派发名单现算（派发者 × 目标 的关系），不落卡、不写死（规范 03 §5）；
 *   - 卡集合变化时同步注入 M2 envelope / M3 status 的 setMembers 注入点。
 *
 * 约束：零第三方依赖；不改 M1/M2/M3/M4 的代码与接口。
 */

const fs = require('fs');
const path = require('path');
const dataLayer = require('./data-layer');
const statusModule = require('./status');
const envelopeModule = require('./envelope');

const BOSS = 'boss';

/** 本地时间戳：YYYYMMDDHHMMSS（与 M1 任务 id 时间串同格式，供按天筛选） */
function localStamp() {
  const n = new Date();
  const p = (x) => String(x).padStart(2, '0');
  return `${n.getFullYear()}${p(n.getMonth() + 1)}${p(n.getDate())}${p(n.getHours())}${p(n.getMinutes())}${p(n.getSeconds())}`;
}

/** 把"图片本身"（Buffer/Uint8Array/数组/base64 字符串）转 base64 存卡；不是路径（规范 02 §3） */
function toBase64(imageBytes) {
  if (typeof imageBytes === 'string') return imageBytes;
  if (imageBytes instanceof Buffer) return imageBytes.toString('base64');
  if (imageBytes instanceof Uint8Array) return Buffer.from(imageBytes).toString('base64');
  if (Array.isArray(imageBytes)) return Buffer.from(imageBytes).toString('base64');
  throw new Error('icon 必须是图片本身（字节），不是路径');
}

/**
 * 造一个成员卡模块实例（数据层可注入：默认用 M1 数据层；自验/测试可注入隔离副本）
 * @param {object} dl 数据层（至少 DATA_DIR/TASK_STATES；提供 listTasks/readMessages 供现算用）
 * @param {{status?:object, envelope?:object}} [deps] 注入 M3 状态机 / M2 信封（须含 setMembers/getMembers）
 */
function createMembers(dl, deps) {
  const status = (deps && deps.status) || statusModule;
  const envelope = (deps && deps.envelope) || envelopeModule;
  const MEMBERS_FILE = path.join(dl.DATA_DIR, 'members.json');
  /**
   * 控制面的数据目录（`<DATA_ROOT>/control`）。
   * ⚠️ 办公室只拿到 `OFFICE_DATA_DIR = <DATA_ROOT>/office`，控制面是它的**兄弟目录**。
   *   按兄弟关系算，不写死绝对路径 —— 开发实例换了数据根这里跟着换。
   */
  const CONTROL_DATA_DIR = (deps && deps.controlDataDir)
    || path.join(path.dirname(dl.DATA_DIR), 'control');

  /** 卡集合：id -> {id, name?, joined, model?, icon?(base64)} */
  let cards = {};

  function loadCards() {
    if (fs.existsSync(MEMBERS_FILE)) {
      try {
        cards = JSON.parse(fs.readFileSync(MEMBERS_FILE, 'utf8')) || {};
      } catch (_) {
        throw new Error(`成员卡文件损坏: ${MEMBERS_FILE}`);
      }
    }
    // boss 在成员集合里（他要能收回报，规范 02 §7）——卡文件没有就建最小卡
    if (!cards[BOSS]) {
      cards[BOSS] = { id: BOSS, joined: localStamp() };
      saveCards();
    }
  }

  function saveCards() {
    fs.mkdirSync(dl.DATA_DIR, { recursive: true });
    fs.writeFileSync(MEMBERS_FILE, JSON.stringify(cards, null, 2), 'utf8');
  }

  /** 卡集合变化 ⇒ 同步注入 M2/M3 成员集合（boss 在内；可派发候选由 listAssignable 现算，不走这里） */
  function syncMembers() {
    const ids = Object.keys(cards);
    // M3 setMembers 接受 {id,name,icon} 对象数组：把静态卡名字顺带给状态机；
    // boss 传字符串（boss 不进状态机，避免建状态记录）
    //
    // ⚠️ 2026-11-18（第 5 项）：这里原来直接把 `cards[id].name`（本地卡）送出去，
    //    等于身份又从办公室流进了状态机。改成走 `identityOf()` —— 跟界面看到的是同一份。
    status.setMembers(
      ids.map((id) => (id === BOSS ? BOSS : { id, name: identityOf(id, cards[id]).name }))
    );
    envelope.setMembers(ids);
  }

  /** 首次接入 ⇒ 自动建最小卡（只有 id＋joined，规范 02 §5）；已有卡 ⇒ 原样返回 */
  function ensureMember(id) {
    if (typeof id !== 'string' || id.trim() === '') {
      throw new Error('成员 id 必须是非空字符串（＝消息里的 source）');
    }
    if (!cards[id]) {
      cards[id] = { id, joined: localStamp() };
      saveCards();
      syncMembers();
    }
    return cards[id];
  }

  /**
   * 成员报到时**不再写身份**（2026-11-18，交接第八节第 5 项）。
   *
   * ⭐ 用户 2026-11-17 定：「旧的成员卡就不要了，接进去统一给新的」——
   *    身份（宿主进程名／昵称／模型）的正本在**控制面注册表**。
   *
   * ⚠️⚠️ 原来这里会把传进来的 name/nick/model **写进 `members.json`**，
   *    于是办公室成了第二个身份写入方：
   *    实测（2026-11-18）拿一个只在办公室报到、控制面压根没登记过的 id 调一次 `register`，
   *    卡上就有了 `name: "POKE.exe"`、`nick: "皮"`、`model: "m1"` ——
   *    一个**从来不存在于控制面**的身份，就这样在办公室生成了。
   *    而且它还会顺着 `syncMembers`／`listAssignable` 流进状态机与派发名单。
   *
   * ⇒ 现在这个函数只做一件合法的事：**保证卡存在**（运行时状态要有地方挂）。
   *   身份字段一律不落盘，读的时候由 `identityOf()` 从控制面取。
   *
   * @param {string} id
   * @param {object} [info] 兼容旧调用方而保留，但**不会被采纳**
   * @returns {object} 本地卡（只含运行时状态）
   */
  function reportIdentity(id, info) {
    if (!cards[id]) ensureMember(id); // 没卡先自动建（接入）；但只建"id＋joined"这张最小卡
    // ⚠️ 有意不写 name/nick/model —— 见上面那段。传进来的值直接丢弃。
    void info
    saveCards();
    syncMembers();
    return cards[id];
  }

  /**
   * ⭐ 记"门牌号"（`接入\01` §2.4）：插件从宿主请求头里学到的自己的端点（`host:port`）。
   * 办公室靠它**主动推**（叫醒／插话）—— 规范要求"这些信息都记进成员卡"；只第一次报到要报。
   *
   * ⚠️ 同时记下**这个地址是什么时候的事**（`hostAt`，2026-11-17 gpt 第四/五轮）：
   *    门牌号和"办公绑定里的地址"是**两份都可能是旧的**事实 ——
   *    插件重启换了端口，卡变新、绑定变旧；用户改绑，绑定变新、卡变旧。
   *    只靠"哪个优先"的固定顺序，必有一边是错的 ⇒ 得比时间。
   *
   * @param {string} id
   * @param {string} host 门牌号 `host:port`
   * @param {string|number} [at] **这个地址的事实时刻**（ISO 串或毫秒）。
   *   ⚠️ 不传＝"就是现在上报的"（插件报到、换端口走这条）；
   *      补卡那条路要传**来源那份数据的时间** —— 它只是把别处已有的地址抄过来，
   *      用 `now()` 会让卡每次都变成"最新"，把改绑／插件新上报全盖回去（我上一版差点这么写）。
   */
  function setHost(id, host, at) {
    if (!cards[id]) ensureMember(id);
    const h = typeof host === 'string' ? host.trim() : '';
    if (!h) return cards[id];
    const when = at == null
      ? new Date().toISOString()
      : (typeof at === 'number' ? new Date(at).toISOString() : String(at));
    cards[id].host = h;
    cards[id].hostAt = Number.isNaN(Date.parse(when)) ? new Date().toISOString() : when;
    saveCards();
    return cards[id];
  }

  /** 头像上限（base64 字符数，512KB）：正常宿主图标几十 KB 封顶 —— 这道闸防的是
   *  "往成员卡里塞大块数据"（`loadCards()` 每次全量读它，`attachAlive` 的 `compareCard` 每条连接还要逐格比）。 */
  const ICON_MAX_CHARS = 512 * 1024;

  /** 传图片本身（不是路径）：base64 存卡；之后可以改（规范 02 §3） */
  function setIcon(id, imageBytes) {
    if (!cards[id]) ensureMember(id);
    const b64 = toBase64(imageBytes);
    // ⭐ 2026-10-05 加：**长度上限**（原来不限 ⇒ 一个成员能把任意大的字符串塞进成员卡，
    //    而这张卡每次加载全量读、每条连接还要整串比一遍）。
    if (typeof b64 === 'string' && b64.length > ICON_MAX_CHARS) {
      throw new Error(`头像太大：${b64.length} 字符，超过上限 ${ICON_MAX_CHARS}，已拒收`);
    }
    cards[id].icon = b64;
    saveCards();
    return cards[id];
  }

  // ─────────────── 身份字段从控制面来（2026-11-17 合并） ───────────────
  //
  // ⭐ 用户：「旧的成员卡就不要了，接进去统一给新的」。
  //
  // 做了什么：**身份不再由办公室存**。`name`（宿主进程名）/`nick`/`model`/`joined`/`icon`
  //   这几个字段改从控制面注册表读；办公室手里的 `members.json` 只留
  //   **运行时状态**（门牌号 `host`、以及 M3 那套 presence/busy/断开标记）。
  //
  // ⚠️ 为什么不干脆删掉 members.json：
  //   · 门牌号是插件从宿主请求头里学到的**当下事实**，控制面只有"历史上见过哪些"，
  //     判不了"现在推得到哪个"；
  //   · 在线/忙闲是办公室按 SSE 心跳算的，控制面根本没有这份数据。
  //   ⇒ 两份数据本来就该分家，以前的问题是**办公室把身份也存了一份**，于是三处各自维护。
  //
  // ⚠️ 读不到控制面（它没起／文件还没有）⇒ 退回用本地卡里那份，**不留空**。
  //   宁可显示旧名字，也不能因为控制面没起来就让人"没有名字"。

  /** 控制面注册表（缓存 2 秒：`get_members` 一次要问所有人，别一人读一次盘） */
  //
  // ⚠️⚠️ 返回值必须能分清三件事（2026-11-18，交接第八节第 5 项）：
  //    ① **读到了注册表，里面也有这个 id** ⇒ `{ available:true, agents, has:true }`
  //    ② **读到了注册表，但没有这个 id** ⇒ `{ available:true, agents, has:false }`
  //       ⚠️ 这一档**不能退回本地卡**：本地卡里有名字，只说明"办公室以前有人替它填过"，
  //       不说明这个名字现在还算数。退回本地就等于身份还留在办公室手里。
  //    ③ **读不到注册表**（控制面没起 / 文件还没有）⇒ `{ available:false }`
  //       这一档才该退回本地卡 —— 宁可显示旧名字，也不能因为控制面没起来就让人"没有名字"。
  //    ⚠️ 原来只返回 `agents` 空表，②③ 长得一模一样 ⇒ 分不出"没这个人"和"没读到"。
  let identityCache = { at: 0, available: false, agents: {} };
  function controlAgents() {
    const now = Date.now();
    if (now - identityCache.at < 2000) return identityCache;
    let agents = {}
    let available = false
    try {
      const file = path.join(CONTROL_DATA_DIR, 'agents.json');
      const s = JSON.parse(fs.readFileSync(file, 'utf8'));
      agents = (s && s.agents) || {};
      available = true;              // 文件读到了、也解析得出 ⇒ 这份注册表是可信的
    } catch (_) { /* 读不到 ⇒ available=false，各字段退回本地 */ }
    identityCache = { at: now, available, agents };
    return identityCache;
  }

  /**
   * 把控制面的身份字段叠到本地卡上。
   *
   * ⭐ 2026-11-18（交接第八节第 5 项）：**身份以控制面为唯一正本**。
   *    - 控制面里**有**这个 id ⇒ 用它的字段（它没给的格子才回退本地；`hostName` 空就是空）；
   *    - 控制面里**没有**这个 id ⇒ 身份格子一律 `null`，**不拿本地卡顶**。
   *      本地卡上那些 name/nick/model 是历史遗留的，不能当成"当前身份"。
   *    - 控制面**读不到** ⇒ 退回本地（这是唯一允许回退的场合，见 `controlAgents` 那段）。
   *
   * @param {string} id
   * @param {object} card 本地卡
   * @returns {object} 合并后的身份字段
   */
  function identityOf(id, card) {
    const reg = controlAgents();
    const a = reg.agents[id] || null;

    // ── ③ 读不到注册表 ⇒ 退回本地（唯一允许的一档）──
    if (!reg.available) {
      return {
        name: card.name || null,
        nick: card.nick ?? null,
        model: card.model || null,
        joined: card.joined,
        icon: card.icon ?? null,
        identityFrom: 'local-fallback',
      };
    }

    // ── ② 读到了，但注册表里没这个人 ⇒ 身份格子全空，不拿本地顶 ──
    //
    // ⚠️ 但要留一个**看得见的标记**（`identityFrom`）：界面和排查时能一眼分出
    //    "这人根本没在控制面登记过"，而不是"它没填昵称"。两者长得一样，处理方式完全不同。
    if (!a) {
      return {
        name: null,
        nick: null,
        model: null,
        joined: card.joined,       // 加入时间仍用本地（控制面没这条就说明它没来登记过）
        icon: null,
        identityFrom: 'not-registered',
      };
    }

    // ── ① 注册表里有它 ⇒ 用控制面的 ──
    //
    // ⚠️ 加入时间：控制面记的是 ISO（`firstSeenAt`），办公室用的是 `YYYYMMDDHHMMSS` 本地串。
    //    两套格式别混着返回 —— 前端和 `compareCard` 都按本地串比。控制面有新值时按本地格式重写一遍。
    let joined = card.joined;
    if (a.firstSeenAt) {
      try {
        const d = new Date(a.firstSeenAt);
        if (!Number.isNaN(d.getTime())) {
          const p = (x) => String(x).padStart(2, '0');
          joined = `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`;
        }
      } catch (_) { /* 格式不对就用本地那个 */ }
    }
    return {
      // ⚠️ `hostName` 是空串时**不能**写成 `a.hostName || card.name` ——
      //    那就把身份又漏回本地卡了（实测：`fish` 的 hostName 是 `''`，
      //    于是它卡上那个旧 `name` 一直能显示成"当前"名字）。
      //    控制面明确说了"这个名字是空"，就该显示空。
      name: a.hostName || null,
      nick: a.nick !== undefined ? (a.nick || null) : null,
      model: a.model || null,
      joined: joined || card.joined,
      // ⚠️ 头像是**办公室的实际处境**（客户端传图存下来的），不是身份字段 —— 控制面没有这一格
      icon: card.icon ?? null,
      identityFrom: 'control',
    };
  }

  /** 一查全给：静态卡 ＋ 在线 ＋ 忙闲（规范 03 §7；忙闲不在卡里）
   *  ⚠️ taskCount（原"手上有几件事"）2026-10-03 按用户口径删掉：一个人同一时间只有一件任务，那数能从 busy 推出来
   *  ⭐ 2026-11-17：身份字段改由 `identityOf()` 从控制面取，本地卡只出运行时状态。 */
  function getMember(id) {
    const card = cards[id];
    if (!card) return null;
    const who = identityOf(id, card);
    if (id === BOSS) {
      // boss 不进状态机：开程序＝在、关＝不在（规范 03 §2.3/§5）
      return {
        id,
        name: who.name,
        nick: who.nick,
        joined: who.joined,
        model: who.model,
        icon: who.icon,
        // ⚠️ boss 也一样带上这格：界面按同一个形状读，不该为 boss 单开一个分支
        identityFrom: who.identityFrom,
        host: card.host ?? null,
        hostAt: card.hostAt ?? null,
        presence: 'online',
        // ⚠️ 第二态对 boss 恒 false：他不走 MCP、也不存在"没挂连接"这回事 ——
        //    但这一格必须给（界面按同一形状读，不为 boss 单开分支）。
        aliveViaMcp: false,
        busy: 'idle',
      };
    }
    const m = (status.listMembers() || []).find((x) => x.id === id) || null;
    return {
      id,
      name: who.name,
      nick: who.nick,
      joined: who.joined,
      model: who.model,
      icon: who.icon,
      // ⭐ 2026-11-18（第 5 项）：告诉界面"这些身份字段是从哪来的"。
      //    `control`＝控制面有它；`not-registered`＝控制面读到了但没这个人（名字空是**正常**的，
      //    不该显示成"未填昵称"，更不该拿本地缓存顶）；`local-fallback`＝控制面读不到，用的本地那份。
      //    ⚠️ 没有这一格，界面分不清"它没名字"和"我们不知道它叫什么"—— 这两种要给用户的话完全不同。
      identityFrom: who.identityFrom,
      host: card.host ?? null,   // 门牌号（办公室主动推给它用）
      hostAt: card.hostAt ?? null,   // 这个门牌号是什么时候写进来的（跟绑定比新旧用）
      presence: m ? m.presence : 'offline',
      // ⭐ 2026-11-18（用户拍板选「加第二态」）：`true` ＝ 没挂连接、但 MCP 最近还活着。
      //    界面据此画「在线（未连）」，而不是直接画「离线」—— 后者会让
      //    "派发能派到（list_members 说 assignable）、卡片却说离线"这个矛盾露在脸上。
      //    ⚠️ `presence` 一个字不改（那两套验收断言它必须仍是 offline，见 `status.listMembers` 的注释）。
      aliveViaMcp: m ? Boolean(m.aliveViaMcp) : false,
      // ⚠️ 离线／断开的：忙闲那一栏空着（"状态不显示"＝那一栏空着，`状态\02`）
      busy: m ? m.busy : null,
    };
  }

  /** 全部成员卡一查全给（界面用；含 boss；只读，M10 前端接真数据用） */
  function listAll() {
    return Object.keys(cards).map((id) => getMember(id));
  }

  /** awaiting 的人是谁在等验收（＝派发者；打回目标由系统认定，规范 03 §3） */
  function findAssignerOfAwaiting(memberId) {
    for (const t of dl.listTasks()) {
      if (t.closed) continue;
      const hasDelivered = t.subtasks.some(
        (st) => st.to === memberId && st.state === dl.TASK_STATES.DELIVERED
      );
      if (!hasDelivered) continue;
      const assignMsg = dl.readMessages().find(
        (m) => m.type === 'task.assign' && m.data && m.data.task === t.id
      );
      return assignMsg ? assignMsg.source : null;
    }
    return null;
  }

  /**
   * 可派发名单：现算，不是存下来的（规范 03 §5）
   * 名单 ＝ 有卡的成员 − boss − 隐身/离线的 − 忙的（busy）− 别人手里的 awaiting
   * @param {string} byMemberId 谁在查（派发者视角）
   * @returns {{id:string, name:string|null, nick:string|null, busy:string, assignable:boolean, why:string}[]}
   */
  function listAssignable(byMemberId) {
    const statusList = status.listMembers(); // 服务端现算 presence/busy
    const byId = new Map(statusList.map((m) => [m.id, m]));
    const out = [];
    for (const id of Object.keys(cards)) {
      if (id === BOSS) continue; // boss 永不在候选（规范 03 §5）
      const m = byId.get(id);
      // ⚠️ 2026-10-05 注：`status.listMembers()` 内部会给每张卡建状态记录（`ensureState`）
      //    ⇒ 这句实际**不会命中**，留作防御。原来那句注释（"无状态记录＝从未报到"）与实现不符。
      if (!m) continue;
      // ⚠️⭐ 4.0（2026-11-17 用户拍板「把 MCP 连接当在线证据」）：
      //    判据改成 `status.isOnline()`（presence ∪ MCP 活动），不是单看 `m.presence`。
      //    ⚠️ 不改的话会出现一种**更难查的分裂**：`canAssign` 说"能派"，
      //    可名单里压根没有他（因为名单只认 presence）⇒ 界面看不到能派的人，但后端说可以。
      //    两处判据必须是同一个函数，这是"一条规则只许一处正本"在这里的落法。
      const online = (typeof status.isOnline === 'function') ? status.isOnline(id) : (m.presence === 'online');
      if (!online) continue; // 离线/断开的不进名单（"隐身"整档 2026-10-04 砍掉）
      // ⭐ 「等验收」不是状态档（`状态\02` 2026-10-04）⇒ 用**账本**判：名下有"已交付、未验收"的任务。
      //    规范 `流程\02`：这种人**显示、不隐藏** —— 派发者看"只能打回"，别人看"不可派（等验收）"。
      const assigner = findAssignerOfAwaiting(id);
      // ⚠️ 2026-11-18（第 5 项）：名字一律走 `identityOf()`，不直读本地卡 ——
      //    原来这里 `cards[id].name` 会让"办公室自己存过的旧名字"混进名单。
      const who = identityOf(id, cards[id]);
      if (assigner) {
        if (assigner === byMemberId) {
          out.push({ id, name: who.name, nick: who.nick, busy: 'busy', assignable: true, why: '等验收（只能打回）' });
        } else {
          out.push({ id, name: who.name, nick: who.nick, busy: 'busy', assignable: false, why: '等验收' });
        }
        continue;
      }
      if (m.busy === 'busy') continue; // 忙的不进名单
      out.push({ id, name: who.name, nick: who.nick, busy: 'idle', assignable: true, why: '' });
    }
    return out;
  }

  loadCards();
  syncMembers();

  return {
    ensureMember,
    reportIdentity,
    setHost,
    setIcon,
    getMember,
    listAll,
    listAssignable,
  };
}

// 默认实例：用 M1 数据层 + M3 状态机 + M2 信封（生产路径）
const members = createMembers(dataLayer, { status: statusModule, envelope: envelopeModule });

module.exports = {
  createMembers,
  ensureMember: members.ensureMember,
  reportIdentity: members.reportIdentity,
  setHost: members.setHost,
  setIcon: members.setIcon,
  getMember: members.getMember,
  listAll: members.listAll,
  listAssignable: members.listAssignable,
};
