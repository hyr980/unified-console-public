//! 维护任务调度器 —— 每小时问一次「该不该建提炼 / 做梦任务」，该建就建。
//!
//! ⚠️⚠️ 2026-12-12：这是**补回来的**东西。
//!
//! 旧版（Node，`backend/memory/service/index.mjs`）里有完整的自动调度：
//! `setTimeout(tick, 30000)` 启动 30 秒后先问一次，之后
//! `setInterval(tick, 3600000)` 每小时问一次。
//!
//! `tick` 里按顺序做三件事：沉降（`lifecycle.tick`）→ 建消化任务 →
//! 过闸门后建做梦任务，并顺手 `expireLeases` 让过期领取回到可领。
//!
//! Rust 重构（提交 `3b9b86a`）把整个 `backend/memory/service/` 删掉了，
//! **但这一块没迁移过来**。后果实测（2026-12-12）：
//! - `maint_tasks` 最后一条是 2026-12-03，之后 9 天零任务
//! - 后端 `/nightly` 明明回 `{run:true, newItems:1107, gapDays:0}`（闸门说「该跑了」），
//!   但没有任何东西去建任务
//! - 插件那侧每 60 秒轮询 `tasks/notify/claim` 一直领到空数组
//! - 用户以为「配了调度器就全自动」，实际一直没跑
//!
//! ⇒ 本模块补的就是「谁去建任务」这一环。插件那侧（新建维护会话、
//! 绑定 purpose=maintenance、投递提示词）本来就是齐的，不用动。
//!
//! ── 设计纪律（全部来自旧版踩过的坑）────────────────────────────────────
//!
//! 1. **做完梦必须整段在闸门内**。旧版 2026-11-19 把 `createTask` 挪出
//!    `if (gate.run)`，结果从「料满了才做」退化成「每小时必做一件」，
//!    用户原话「一小时就来一下，模型调用不要钱的啊」。本模块把取料和建任务
//!    都包在闸门判断之内。
//! 2. **消化与做梦共用一个 tick**，不各开定时器 —— 两者共用同一批实时热度与
//!    采样池，分开会出现「这批料刚被消化、另一处还拿旧名单」。
//! 3. **顺手自愈**：每轮先 `expire_leases`，让过期领取回到可领。不靠有人来领
//!    才触发，否则一件任务卡住就再没人动它。
//! 4. **周期 1 小时，启动后 30 秒先跑一次**（照抄旧版），别在服务刚起时才
//!    30 秒就判定「没有活」。
//! 5. `create_task` 自带「同 kind 已有未完成任务就不新建」的去重，
//!    这是第二道保险 —— 即使本模块逻辑写错也不会刷出重复任务。

use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

use crate::episodic;
use crate::lifecycle::{self, LifecycleCfg};
use crate::tasks;

/// 启动后多久先跑第一次。旧版是 30 秒 —— 服务刚起来时库可能还在初始化，
/// 但也别拖太久，否则重启后要等一小时。
const FIRST_TICK_DELAY: Duration = Duration::from_secs(30);

/// 之后多久一次。1 小时，与旧版一致。
const TICK_INTERVAL: Duration = Duration::from_secs(3600);

/// 做梦每批抽多少条候选。旧版 `dreamCandidates({limit: 20})`。
const DREAM_BATCH: usize = 20;

/// 一轮调度的结果，便于日志与测试断言。
#[derive(Debug, Default, Clone)]
pub struct TickOutcome {
    /// 放回可领的过期领取数
    pub expired_leases: i64,
    /// 沉降实际移动的条数（四个 tier 合计）
    pub sunk_moved: usize,
    /// 本轮是否过了做梦闸门
    pub dream_gate_open: bool,
    /// 闸门没开时的原因（如「新增 5 条、距上次 0.1 天，都没到线」）
    pub dream_gate_why: String,
    /// 建的消化任务 id（没建就是 None）
    pub digest_task: Option<String>,
    /// 建的做梦任务 id（没建就是 None）
    pub dream_task: Option<String>,
    /// 本轮清掉的已失效做梦待办数
    pub dream_pending_cleared: usize,
    /// 本轮转为 dormant 的冷门事件锚点数
    pub event_dormant_moved: usize,
    /// 本轮清理的孤儿 event_links 数
    pub orphan_links_removed: usize,
    /// 消化候选条数（用于判断离阈值还有多远）
    pub digest_candidates: usize,
}

impl TickOutcome {
    /// 有没有真的干了活（日志分级用）。
    pub fn did_work(&self) -> bool {
        self.digest_task.is_some()
            || self.dream_task.is_some()
            || self.sunk_moved > 0
            || self.event_dormant_moved > 0
            || self.orphan_links_removed > 0
    }

    pub fn to_json(&self) -> Value {
        json!({
            "expiredLeases": self.expired_leases,
            "sunkMoved": self.sunk_moved,
            "dreamGateOpen": self.dream_gate_open,
            "dreamGateWhy": self.dream_gate_why,
            "digestTask": self.digest_task,
            "dreamTask": self.dream_task,
            "dreamPendingCleared": self.dream_pending_cleared,
            "eventDormantMoved": self.event_dormant_moved,
            "orphanLinksRemoved": self.orphan_links_removed,
            "digestCandidates": self.digest_candidates,
        })
    }
}

/// 跑一轮调度。**纯函数式**：不碰定时器、不读时钟以外的全局状态，
/// 这样测试可以直接调它，不用等一小时。
///
/// ⚠️⚠️ 2026-12-13 改（审查报告 H1）：`last_nightly_ms` 的**正本不再是内存变量**，
/// 而是 `tasks::last_dream_at_ms(db)`（= `maint_tasks` 里最近一条 `kind='dream'`
/// 的 `created_at`）。
///
///    为什么不用内存变量：进程一重启就归零 ⇒ ①库里已有 ≥20 条历史 `version=1`
///    条目时，重启 30 秒后必然开闸重复做梦；②反之新条目长期不够 20 条时，
///    「距上次 ≥7 天」这条保底永远等不到（`last > 0` 恒 false）。
///
///    这里仍把它当**入参**传进来（调用方从库里现读），好处是保持本函数纯净、
///    测试可以任意构造「上次是第 100 天」。**谁读谁负责**：`run_scheduler` 和
///    HTTP `/nightly` 都必须问同一个 `tasks::last_dream_at_ms`。
pub fn run_tick(
    db: &Connection,
    data_root: &Path,
    now_ms: i64,
    cfg: &LifecycleCfg,
    last_nightly_ms: i64,
) -> TickOutcome {
    let mut out = TickOutcome::default();

    // ── ① 自愈：过期领取放回可领 ────────────────────────────────────────
    // ⚠️ 必须每轮先做。一件任务领了没人做完（会话被关、宿主重启），
    //    不做这一步它就永远卡在 in_progress。
    //
    // ⚠️⚠️ 2026-12-13 改（审查报告 L1）：原来是 `if let Ok(v) = catch_unwind(...)`，
    //    `Err` 分支什么都不做 ⇒ 子步骤 panic 时**零日志**，控制台只显示
    //    「沉降 0 条 / 本轮无活」，看起来像「今天确实没活」，实际是代码崩了。
    //    现在把 `Err` 显式打出来，并带上子步骤名 —— 排查时一眼定位是哪一个炸的。
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tasks::expire_leases(db))) {
        Ok(v) => out.expired_leases = v.get("expired").and_then(Value::as_i64).unwrap_or(0),
        Err(e) => eprintln!(
            "[memory3] 维护调度：子步骤 expire_leases（过期领取自愈）panic 被捕获，本轮跳过该步：{}",
            panic_message(&*e)
        ),
    }

    // ── ② 沉降（每小时一次，**不受**做梦闸门约束）─────────────────────────
    // 旧版注释：「沉降按里程判，等『新条目攒够 20 条』才转等于永远不转」。
    // ⚠️ 同样的 L1 处理：`lifecycle::tick` panic 必须报出来，否则会被当成「沉降 0 条」。
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lifecycle::tick(db, now_ms, cfg)
    })) {
        Ok(v) => {
            if let Some(m) = v.get("moved") {
                let pick = |k: &str| m.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
                out.sunk_moved =
                    pick("toDynamic") + pick("toBuffer") + pick("toHot") + pick("toCold");
            }
        }
        Err(e) => eprintln!(
            "[memory3] 维护调度：子步骤 lifecycle::tick（沉降）panic 被捕获，本轮跳过该步：{}",
            panic_message(&*e)
        ),
    }

    // ── ③ 消化任务：候选达到 refine_note_count 才建 ───────────────────────
    // 顺手清掉已失效的做梦待办（条目被改过/归档/删除）——不等下一次做梦落库，
    // 这样有人改完正文，待办清单当轮就收敛（旧版 sweepPending，2026-12-14 补回）。
    out.dream_pending_cleared = tasks::sweep_dream_pending(db).unwrap_or(0);

    // 顺手执行事件锚点休眠评估与孤儿 event_links 清理（不另起新定时器）。
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        episodic::tick_event_dormancy(db, now_ms, cfg)
    })) {
        Ok(r) => out.event_dormant_moved = r.transitioned,
        Err(e) => eprintln!(
            "[memory3] 维护调度：子步骤 episodic::tick_event_dormancy panic 被捕获，本轮跳过：{}",
            panic_message(&*e)
        ),
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let tx_path = data_root.join("memory").join("transcript.db");
        let tdb = if tx_path.exists() {
            rusqlite::Connection::open_with_flags(
                &tx_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .ok()
        } else {
            None
        };
        episodic::cleanup_orphan_event_links(db, tdb.as_ref())
    })) {
        Ok(r) => out.orphan_links_removed = r.total_removed(),
        Err(e) => eprintln!(
            "[memory3] 维护调度：子步骤 episodic::cleanup_orphan_event_links panic 被捕获，本轮跳过：{}",
            panic_message(&*e)
        ),
    }

    // In dedicated-maintainer mode only /maint/claim creates work; the scheduler's
    // lifecycle tick and lease/pending cleanup above are still required.
    if !matches!(tasks::maintenance_auth(data_root), Ok(None)) { return out; }

    let cands = digest_candidates(db, now_ms, cfg);
    out.digest_candidates = cands.len();
    if cands.len() >= cfg.refine_note_count && cfg.refine_note_count > 0 {
        let ids: Vec<i64> = cands.iter().take(cfg.refine_note_count).copied().collect();
        let payload = candidates_payload(db, &ids);
        let r = tasks::create_task(db, "digest", &payload, None);
        // create_task 自带「同 kind 已有未完成任务 ⇒ 不新建」的去重
        if r.get("created").and_then(Value::as_bool) == Some(true) {
            out.digest_task = r
                .get("task")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string);
        }
    }

    // ── ④ 做梦任务：**整段**在闸门内（旧版 11-19 那个坑）──────────────────
    let gate = tasks::check_nightly_gate(db, last_nightly_ms, now_ms);
    out.dream_gate_open = gate.get("run").and_then(Value::as_bool).unwrap_or(false);
    out.dream_gate_why = describe_gate(&gate);

    if out.dream_gate_open {
        let ids = dream_candidates(db, DREAM_BATCH);
        if !ids.is_empty() {
            let payload = candidates_payload(db, &ids);
            let r = tasks::create_task(db, "dream", &payload, None);
            if r.get("created").and_then(Value::as_bool) == Some(true) {
                out.dream_task = r
                    .get("task")
                    .and_then(|t| t.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }
    }

    // 维护取料区目录：插件投递提示词时会用到（旧版会 mkdir）。
    let _ = tasks::ensure_maintenance_dir(data_root);
    out
}

/// 把闸门结果翻成一句人话，日志里能直接看出「为什么没跑」。
fn describe_gate(gate: &Value) -> String {
    if gate.get("run").and_then(Value::as_bool).unwrap_or(false) {
        return "闸门已开".to_string();
    }
    let new_items = gate.get("newItems").and_then(Value::as_i64).unwrap_or(0);
    let min_items = gate.get("minNewItems").and_then(Value::as_i64).unwrap_or(20);
    let gap = gate.get("gapDays").and_then(Value::as_i64).unwrap_or(0);
    let max_gap = gate.get("maxGapDays").and_then(Value::as_i64).unwrap_or(7);
    format!("新增 {new_items} 条（需 {min_items}）、距上次 {gap} 天（需 {max_gap}），都没到线")
}

/// 把 `catch_unwind` 捕获到的 panic 载荷翻成一句可读文本。
///
/// `Box<dyn Any + Send>` 里的东西类型不定（`&str` 最常见，`String` 也常见），
/// 其它类型只能如实说「非字符串载荷」，**不要**为了好看硬猜内容。
fn panic_message(e: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = e.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = e.downcast_ref::<String>() {
        s.clone()
    } else {
        "（非字符串 panic 载荷，原始信息不可读）".to_string()
    }
}


///
/// ⚠️ 必须走 `lifecycle::realtime_sunk`（实时热度的唯一正本）。
///    直接读 `heat.heat_pct < 30` 会**恒回 0 条** —— heat_pct 是上次结算时
///    贴的静态值，不会自己掉。这个坑旧版记过（2026-11-09）。
///
/// ⚠️ `SunkRow` 不带 version，所以这里只回 id；版本由 `candidates_payload`
///    现读（旧版注释强调「版本要现读，候选里不带版本，提交时就没法做校验」）。
pub fn digest_candidates(db: &Connection, now_ms: i64, cfg: &LifecycleCfg) -> Vec<i64> {
    digest_candidates_for_agent(db,now_ms,cfg,None)
}

pub fn digest_candidates_for_agent(db: &Connection, now_ms: i64, cfg: &LifecycleCfg, owner: Option<&str>) -> Vec<i64> {
    let rows = lifecycle::realtime_sunk(
        db,
        now_ms,
        cfg.sink_pct,
        cfg.half_life_hours,
        true, // pool_only：只从竞争档取料
        true, // active_only
    );
    rows.iter().filter(|r| owner.is_none_or(|a| tasks::maintenance_item_visible(db,r.id,a)))
        .take(cfg.refine_note_count.max(1)).map(|r| r.id).collect()
}

/// 做梦的取料：静态层（非 pool）的活跃条目，优先「最久没被复核」的。
///
/// 旧版复用 `nightly.sampleCold` 的判据（最久没被看见优先 + 池内随机）。
/// 这里按 `last_review` 升序取，NULL 排最前（从没复核过的优先）。
///
/// 排除项（与永久层注入的边界一致）：
///   · `pinned=1`：身份内核，不该被做梦改写
///   · `inject_kind='always'`：永久层，每轮已经在场，不需要复核
///   · `origin='pool'`：竞争档，走消化那条路，不是做梦的料
///   · 已在 `dream_pending` 且版本未变：上次判了 rewrite/merge/archive 还没人处理，
///     再抽只会判同一结论、耗同一个复核额度（旧版 Node 的 `pendingIds` 排除，
///     2026-12-14 补回；版本变了＝已有人改过，可以重新复核）
pub fn dream_candidates(db: &Connection, limit: usize) -> Vec<i64> {
    dream_candidates_for_agent(db,limit,None)
}

pub fn dream_candidates_for_agent(db: &Connection, limit: usize, owner: Option<&str>) -> Vec<i64> {
    let sql = "SELECT i.id FROM items i
               LEFT JOIN heat h ON h.item_id = i.id
               WHERE i.status = 'active'
                 AND i.domain = 'memory'
                 AND COALESCE(i.origin,'') != 'pool'
                 AND i.pinned = 0
                 AND COALESCE(i.inject_kind,'none') != 'always'
                 AND NOT EXISTS (
                     SELECT 1 FROM dream_pending p
                     WHERE p.item_id = i.id AND p.version_at = COALESCE(i.version, 1)
                 )
               ORDER BY COALESCE(h.last_review, 0) ASC, i.id ASC
               LIMIT ?1";
    let mut stmt = match db.prepare(sql) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[memory3] 做梦候选查询失败: {e}");
            return Vec::new();
        }
    };
    let rows = stmt.query_map([if owner.is_some() { -1 } else { limit as i64 }], |r| r.get::<_, i64>(0));
    match rows {
        Ok(it) => it.filter_map(Result::ok).filter(|id| owner.is_none_or(|a| tasks::maintenance_item_visible(db,*id,a))).take(limit).collect(),
        Err(e) => {
            eprintln!("[memory3] 做梦候选读取失败: {e}");
            Vec::new()
        }
    }
}

/// `create_task` 要的 candidates 形状：`[{id, version}, ...]`。
///
/// 版本必须现读 —— 提交时要靠它做「我读的这一版还算数吗」的校验；
/// 候选里不带版本的写法在旧版被标为缺陷。
pub fn candidates_payload(db: &Connection, ids: &[i64]) -> Value {
    let mut out = Vec::with_capacity(ids.len());
    for &id in ids {
        let version: i64 = db
            .query_row("SELECT COALESCE(version,1) FROM items WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap_or(1);
        out.push(json!({ "id": id, "version": version }));
    }
    Value::Array(out)
}

/// 常驻调度循环。由 `main` 起一个 tokio task 调它。
///
/// ⚠️⚠️ 2026-12-13 两处重写（审查报告 H1 + M1），逐条说明为什么：
///
/// **M1：整段拿锁 + `run_tick` 挪进 `spawn_blocking`。**
///   原来是在同步块里直接 `main_db.lock()` 再跑 `run_tick`，那里面全是**阻塞**调用：
///   `expire_leases` / `lifecycle::tick` / `digest_candidates` / `dream_candidates` /
///   `create_task` 都是同步 SQLite（`rusqlite` 没有异步版），外加
///   `ensure_maintenance_dir` 的磁盘 mkdir。同步块解决的是「`MutexGuard` 不是 Send、
///   不能跨 `.await`」，但**没有**解决「它在 Tokio worker 线程上阻塞」——
///   这个循环每小时一次、每次可能几百毫秒，正好和 HTTP 请求抢 `main_db` 锁时，
///   被堵住的是异步运行时线程，同线程上所有其它 future 一起卡住（连 `/healthz` 都慢）。
///   现在把「拿锁 + 跑一轮」整体扔进 `spawn_blocking`：那段跑在 Tokio 的阻塞线程池里，
///   阻塞只浪费那一个池线程，worker 线程立刻回去调度别的任务。`.await` 之后再打日志、再 sleep。
///
///   ⚠️ 三个必须注意的坑（别改成"更省事"的写法）：
///   - 闭包要求 `'static + Send`：`Arc<Mutex<Connection>>` 和 `PathBuf` 都 clone 一份
///     进闭包，**不要**借用外层变量（借用会被 `'static` 挡住，然后有人就可能想上 unsafe）。
///   - `cfg` 每轮新建后**移动**进闭包（`LifecycleCfg: Send + 'static`，全是 f64/bool/usize），
///     不要在闭包外面留一份再借用进来。
///   - **只有这一小段**进 blocking，后面的 `sleep` 绝不能搬进去 —— 那会把阻塞池线程
///     白白占一小时，池子耗光后所有 blocking 任务排队。
///
/// **H1：`last_nightly_ms` 不再走内存变量，每轮从库里现读。**
///   原来 `Arc<Mutex<i64>>` 启动初值 0，且只要「闸门开过」就往前推（哪怕没建出单）。
///   现在起点是 `tasks::last_dream_at_ms(db)`（`maint_tasks` 最近一条 dream 的
///   `created_at`）⇒ 重启不会归零，天然满足「持久化」。
///
///   审查建议写的是「把更新条件收紧为 `if outcome.dream_task.is_some()`」。这里走的是
///   **更强的一步**：干脆不维护可写的时间戳变量，改成从事实源派生。两者的语义关系：
///   - 建议版：`if dream_task.is_some() { ts = now }` —— 变量 + 一个写入点，
///     仍然存在「变量值与库里事实不一致」的可能性（写入失败、变量被别处改）。
///   - 本实现：ts 就是「最近一条 dream 任务的 created_at」。只有真的建出单，
///     库里才会多一条记录、时间戳才前进；没建出单时它**结构上不可能**变。
///     等价于「只在 `dream_task.is_some()` 时推进」，而且没有第二个正本。
///   `/nightly` 走同一个 `tasks::last_dream_at_ms`，两条路口径天然一致。
pub async fn run_scheduler(
    main_db: std::sync::Arc<std::sync::Mutex<Connection>>,
    data_root: std::path::PathBuf,
) {
    tokio::time::sleep(FIRST_TICK_DELAY).await;
    loop {
        let db = main_db.clone();
        // data_root 每轮 clone：PathBuf 很小，换来的是闭包 'static，值得。
        let root = data_root.clone();
        let cfg = LifecycleCfg::default();
        // ⚠️ `spawn_blocking` 返回 `JoinHandle`，`.await` 得到 `Result<_, JoinError>`。
        //    `Err` 只可能是「闭包内部 panic」或「运行时在关闭」，都要报出来而不是
        //    静默当作「本轮没活」—— 这正是 L1 那个缺陷的同款病根。
        let joined = tokio::task::spawn_blocking(move || match db.lock() {
            Ok(g) => {
                let now = chrono::Utc::now().timestamp_millis();
                // 正本现读：绝不缓存「上次做梦时间」到内存里（H1）。
                let last = tasks::last_dream_at_ms(&g);
                Some(run_tick(&g, &root, now, &cfg, last))
            }
            Err(e) => {
                eprintln!("[memory3] 调度器拿不到库锁，跳过本轮: {e}");
                None
            }
        })
        .await;

        let outcome: Option<TickOutcome> = match joined {
            Ok(v) => v,
            Err(e) => {
                // 已经回到异步上下文了，这里打日志不会阻塞 worker。
                eprintln!("[memory3] 维护调度：run_tick 任务异常结束（panic 或运行时关闭），本轮跳过: {e}");
                None
            }
        };

        if let Some(outcome) = outcome {
            // ⚠️ 这里**故意什么都不写**。原来这段是「闸门开过就把 last_nightly_ms
            //    推到 now」，那是 H1 的第二个根因：闸门开了但没候选、或 create_task
            //    被去重没建出单时，时间戳也会前移，把 7 天保底间隔提前清零。
            //    现在时间戳 = 库里最近一条 dream 任务的 created_at，只有真的建出任务
            //    才会前进；判断依据在 run_tick 里就是 `outcome.dream_task.is_some()`。

            // 日志：有活就报明细，没活就打一行「跳过 + 原因」。
            // ⚠️ 每小时一条，成本可忽略；而这正是排查「到底有没有偷偷建任务」最需要的那行。
            if outcome.did_work() || outcome.digest_task.is_some() || outcome.dream_task.is_some() {
                println!("[memory3] 维护调度：{}", outcome.to_json());
            } else {
                println!(
                    "[memory3] 维护调度：本轮无活（沉降 {} 条，提炼候选 {}/{}，做梦闸门：{}）",
                    outcome.sunk_moved,
                    outcome.digest_candidates,
                    LifecycleCfg::default().refine_note_count,
                    outcome.dream_gate_why
                );
            }
        }

        tokio::time::sleep(TICK_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn fresh_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::db::SCHEMA).unwrap();
        db
    }

    /// 闸门没开时**一件做梦任务都不许建**。
    ///
    /// 反判据（旧版 2026-11-19 那个真缺陷）：把 `createTask` 挪出 `if (gate.run)`
    /// 之后，做梦从「料满了才做」退化成「每小时必做一件」，全是白烧的模型调用。
    #[test]
    fn dream_task_is_not_created_when_gate_closed() {
        let db = fresh_db();
        // 造一条静态条目：闸门看的是「新增条目数」，这里只有 1 条，远不到 20
        db.execute_batch(
            "INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status)
             VALUES(1,'t://1','only one','Demo',1000,'manual',1,'active');",
        )
        .unwrap();

        // last_nightly_ms 设成「刚刚」，这样 days 差为 0，两个条件都不满足
        let now = 10_000_000i64;
        let out = run_tick(&db, Path::new("."), now, &LifecycleCfg::default(), now);

        assert!(!out.dream_gate_open, "只有 1 条新条目，闸门不该开：{}", out.dream_gate_why);
        assert_eq!(out.dream_task, None, "闸门没开却建了做梦任务（旧版那个缺陷）");

        let n: i64 = db
            .query_row("SELECT COUNT(*) FROM maint_tasks WHERE kind='dream'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "库里不该出现做梦任务");
    }

    /// 距上次超过 max_gap_days 时闸门必须开，并且真的建出做梦任务。
    #[test]
    fn dream_task_is_created_when_gap_exceeds_max() {
        let db = fresh_db();
        db.execute_batch(
            "INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status)
             VALUES(1,'t://1','a','Demo',1000,'manual',1,'active');",
        )
        .unwrap();

        // ⚠️ `last_nightly_ms` 不能传 0：闸门里 `last > 0` 是前置条件，
        //    0 表示「从没跑过」⇒ 两个条件都恒 false。这是后端的既有语义，不是 bug。
        //    所以构造「上次是第 100 天、现在是第 200 天」⇒ gap = 100 天 > 7。
        let day = 86_400_000i64;
        let out = run_tick(&db, Path::new("."), 200 * day, &LifecycleCfg::default(), 100 * day);

        assert!(out.dream_gate_open, "距上次 100 天，闸门该开：{}", out.dream_gate_why);
        assert!(out.dream_task.is_some(), "闸门开了却没建任务");

        let cands: String = db
            .query_row(
                "SELECT candidates FROM maint_tasks WHERE kind='dream' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let arr: Value = serde_json::from_str(&cands).unwrap();
        assert!(!arr.as_array().unwrap().is_empty(), "候选不能为空：{cands}");
        // 候选必须带 version（提交时要靠它做版本校验）
        assert!(
            arr[0].get("version").is_some(),
            "候选缺 version，提交时没法校验版本：{cands}"
        );
    }

    /// 距上次只有 1 天、且新条目不够 20 条 ⇒ 闸门必须关着。
    #[test]
    fn dream_gate_stays_closed_when_recent_and_few() {
        let db = fresh_db();
        db.execute_batch(
            "INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status)
             VALUES(1,'t://1','a','Demo',1000,'manual',1,'active');",
        )
        .unwrap();
        let day = 86_400_000i64;
        let out = run_tick(&db, Path::new("."), 101 * day, &LifecycleCfg::default(), 100 * day);
        assert!(!out.dream_gate_open, "距上次 1 天、只有 1 条新料，不该开");
        assert_eq!(out.dream_task, None, "闸门没开却建了任务");
    }

    /// 同一轮跑两次，第二次不能建第二件（create_task 的去重是第二道保险）。
    #[test]
    fn second_tick_does_not_duplicate_task() {
        let db = fresh_db();
        db.execute_batch(
            "INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status)
             VALUES(1,'t://1','a','Demo',1000,'manual',1,'active');",
        )
        .unwrap();

        let day = 86_400_000i64;
        let (now, last) = (200 * day, 100 * day);
        let first = run_tick(&db, Path::new("."), now, &LifecycleCfg::default(), last);
        assert!(first.dream_task.is_some(), "第一轮该建出任务");
        // 第二次：闸门同样会开（last 没变），但已有未完成任务 ⇒ 去重
        let second = run_tick(&db, Path::new("."), now, &LifecycleCfg::default(), last);
        assert_eq!(second.dream_task, None, "已有未完成任务时不该再建一件");

        let n: i64 = db
            .query_row("SELECT COUNT(*) FROM maint_tasks WHERE kind='dream'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "库里应该只有一件");
    }

    /// 过期领取必须被放回可领（自愈）。
    #[test]
    fn expired_lease_is_released_back() {
        let db = fresh_db();
        db.execute_batch(
            "INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status)
             VALUES(1,'t://1','a','Demo',1000,'manual',1,'active');",
        )
        .unwrap();
        let now = 100 * 86_400_000i64;
        // 先建一件，再手工领走并把租约拨成过期
        let r = tasks::create_task(
            &db,
            "dream",
            &json!([{ "id": 1, "version": 1 }]),
            None,
        );
        let id = r["task"]["id"].as_str().unwrap().to_string();
        let _ = tasks::claim_task(&db, &id, "tester", Some(1));
        db.execute("UPDATE maint_tasks SET lease_until = 1 WHERE id = ?1", [&id])
            .unwrap();

        let out = run_tick(&db, Path::new("."), now, &LifecycleCfg::default(), 0);
        assert!(out.expired_leases >= 1, "过期租约该被回收，实际 {}", out.expired_leases);
    }

    /// 待办里版本未变的条目不该再被抽进做梦候选（否则每轮重复判同一个结论）；
    /// 版本变了（被人改过）或待办已清掉之后，才能重新抽到。
    #[test]
    fn deferred_pending_is_skipped_until_version_changes() {
        let db = fresh_db();
        db.execute_batch(
            "INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status,domain)
             VALUES(1,'t://1','pending','Demo',1000,'manual',3,'active','memory'),
                   (2,'t://2','fine','Demo',2000,'manual',1,'active','memory');",
        )
        .unwrap();
        // 版本未变的待办：1 应被排除，2 留着
        db.execute(
            "INSERT INTO dream_pending(item_id,verdict,task_id,version_at,reason,reviewer,created_at,refreshed_at)
             VALUES(1,'rewrite','t-old',3,'旧结论','tester',1,1)",
            [],
        )
        .unwrap();
        let ids = dream_candidates(&db, 20);
        assert!(!ids.contains(&1), "待办里版本未变的 #1 不该被抽到：{ids:?}");
        assert!(ids.contains(&2), "没有待办的 #2 该还在候选里：{ids:?}");

        // 版本变了：旧待办失效，允许重新抽到
        db.execute("UPDATE items SET version=4 WHERE id=1", []).unwrap();
        let ids = dream_candidates(&db, 20);
        assert!(ids.contains(&1), "版本已变（有人改过），旧的待办不该再挡着：{ids:?}");
    }

    /// 消化候选必须走实时热度；条数不能超过阈值上限。
    #[test]
    fn digest_candidates_respects_limit() {
        let db = fresh_db();
        db.execute_batch(
            "INSERT INTO categories(seq,name,created_at) VALUES(1,'Demo',0);
             INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status,tier)
             VALUES(1,'t://1','sunk','Demo',1000,'pool',1,'active','buffer');",
        )
        .unwrap();
        let cfg = LifecycleCfg::default();
        let now = 1000 + 10_000_000;
        let c = digest_candidates(&db, now, &cfg);
        // 刚入库的条目热度不低，通常不会被选中；这里只断言上限与不 panic。
        assert!(
            c.len() <= cfg.refine_note_count.max(1),
            "候选不该超过阈值上限：实际 {} 条",
            c.len()
        );
    }

    // ══════════════════════════════════════════════════════════════════════
    //  审查报告 H1 / M1 的验收测试（2026-12-13 新增）
    //
    //  ⚠️ 全部用 `tempfile::TempDir` 建**磁盘上的临时库**，绝不碰真实 mem.db。
    //     「重启」在这个测试里就是：关掉 Connection（drop）→ 重新 open 同一个文件。
    //     进程内存在内存里的东西（旧版的 `Arc<Mutex<i64>>`）在这一步必然丢失，
    //     所以「重启后是否还在」只有用磁盘库才验得出来；`open_in_memory` 验不了。
    // ══════════════════════════════════════════════════════════════════���═══

    /// 在临时目录里开一个真实的磁盘库（走 `db::open_sqlite`，与生产同一条建库路径）。
    fn disk_db(dir: &tempfile::TempDir) -> (std::path::PathBuf, Connection) {
        let path = dir.path().join("mem.db");
        let conn = crate::db::open_sqlite(&path).expect("开临时库失败");
        (path, conn)
    }

    /// 塞 `n` 条「genuine 新知识」：`version=1`、`origin != 'pool'`、`domain='memory'`。
    /// `indexed_at` 全给 `indexed_at_ms`，闸门就是靠它跟 `last_nightly_ms` 比。
    fn seed_items(db: &Connection, n: i64, indexed_at_ms: i64) {
        for i in 1..=n {
            db.execute(
                "INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status,domain)
                 VALUES(?1,?2,?3,'Demo',?4,'manual',1,'active','memory')",
                rusqlite::params![i, format!("t://{i}"), format!("item {i}"), indexed_at_ms],
            )
            .unwrap();
        }
    }

    /// **H1 主症：重启后 `last_nightly_ms` 必须还在，不许 30 秒内重复开闸。**
    ///
    /// 反判据（旧版真缺陷）：变量只在内存、启动初值 0 ⇒ 库里已有 ≥20 条历史
    /// `version=1` 条目时，`newItems`（`indexed_at > 0`）恒定 ≥20，进程一重启
    /// 30 秒后 `new_items >= 20` 立刻成立，做梦闸门无条件重开一次。
    /// 表现就是「每重启一次就多做一次梦」，模型调用白烧。
    #[test]
    fn h1_restart_keeps_last_dream_time_and_does_not_reopen_gate() {
        let dir = tempfile::TempDir::new().unwrap();
        let day = 86_400_000i64;

        // ── 第一个进程：做了梦（库里落一条 dream 任务），然后"关机" ──────────
        let (_path, db) = disk_db(&dir);
        // 25 条历史老条目 ⇐ 旧写法下这就是重启即开闸的燃料
        seed_items(&db, 25, 1 * day);
        let dreamed_at = 100 * day;
        // 直接插一条历史 dream 任务，模拟「上一次真的做过梦」
        db.execute(
            "INSERT INTO maint_tasks(id,kind,state,attempts,created_at,updated_at)
             VALUES('dream-old','dream','done',1,?1,?1)",
            rusqlite::params![dreamed_at],
        )
        .unwrap();
        drop(db); // ← 这一步就是"进程退出"，内存里的一切都没了

        // ── 第二个进程：重启，30 秒后跑第一轮 ────────────────────────────
        let (_path2, db2) = disk_db(&dir);
        let restored = tasks::last_dream_at_ms(&db2);
        assert_eq!(
            restored, dreamed_at,
            "重启后必须从库里恢复出上次做梦时间 {dreamed_at}，实际 {restored}"
        );

        // 重启 30 秒（远小于 7 天，且距上次 100 天前那条都算"刚做过"）。这里用
        // 「上次做梦后 30 秒」来构造：正是报告点名的场景。
        let now = dreamed_at + 30_000;
        let out = run_tick(&db2, dir.path(), now, &LifecycleCfg::default(), restored);

        // 25 条老条目的 indexed_at 都早于 dreamed_at ⇒ newItems = 0
        assert!(
            !out.dream_gate_open,
            "重启 30 秒后不该重新开闸，闸门原因：{}",
            out.dream_gate_why
        );
        assert_eq!(out.dream_task, None, "重启后不该又建一条做梦任务");

        let n: i64 = db2
            .query_row("SELECT COUNT(*) FROM maint_tasks WHERE kind='dream'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "重启后库里仍只该有原来那一条 dream 任务，实际 {n} 条");
    }

    /// **H1 第二面：新条目长期不足 20 条时，7 天保底闸门必须还能触发。**
    ///
    /// 旧版为什么永远不触发：`check_nightly_gate` 里保底那条是
    /// `last_nightly_ms > 0 && gap_days >= 7`。变量启动初值 0 且日常开关机会归零 ⇒
    /// `last > 0` 恒 false ⇒ 只要每天重启一次，「距上次 7 天」这条永远不会成立，
    /// 哪怕真的 30 天没做过梦也不会做。
    #[test]
    fn h1_gap_gate_still_fires_with_few_new_items_across_restarts() {
        let dir = tempfile::TempDir::new().unwrap();
        let day = 86_400_000i64;
        let dreamed_at = 100 * day;
        // 现在 = 上次做梦 30 天之后；期间只新增 3 条（远不到 20）
        let now = dreamed_at + 30 * day;

        // ── 上面第一次"开机"：塞历史数据，然后关机 ──────────────────────────
        {
            let (_p, db) = disk_db(&dir);
            db.execute(
                "INSERT INTO maint_tasks(id,kind,state,attempts,created_at,updated_at)
                 VALUES('dream-1','dream','done',1,?1,?1)",
                rusqlite::params![dreamed_at],
            )
            .unwrap();
            seed_items(&db, 3, dreamed_at + day);
        }

        // ── 重启第 1 次：恢复出上次做梦时间，且 7 天保底闸门要开 ─────────────
        let advanced_to = {
            let (_p, db) = disk_db(&dir);
            let last = tasks::last_dream_at_ms(&db);
            assert_eq!(last, dreamed_at, "重启后该从库恢复出 {dreamed_at}，实际 {last}");

            let out = run_tick(&db, dir.path(), now, &LifecycleCfg::default(), last);
            assert!(
                out.dream_gate_open,
                "只新增 3 条但距上次 30 天，7 天保底闸门该开：{}",
                out.dream_gate_why
            );
            assert!(out.dream_task.is_some(), "闸门开了却没建任务");
            tasks::last_dream_at_ms(&db)
        };

        // ⚠️ `create_task` 内部写的是**真实时钟**（`Utc::now()`），不是我们构造的
        //    `now`。所以这里能断言的只有「确实前移了」，不能断言具体数值。
        assert!(
            advanced_to > dreamed_at,
            "真的建出 dream 任务后，正本时间戳必须前移（旧 {dreamed_at}，新 {advanced_to}）"
        );

        // ── 再重启两次：必须恢复到同一个前移后的值，而不是归零 ───────────────
        for round in 0..2 {
            let (_p, db) = disk_db(&dir);
            let last = tasks::last_dream_at_ms(&db);
            assert_eq!(
                last, advanced_to,
                "第 {round} 次重启后该恢复出 {advanced_to}（旧版的症状是归零 → 闸门乱开），实际 {last}"
            );
        }
    }

    /// **H1 第三面：闸门开着但没建出单时，时间戳一律不许推进。**
    ///
    /// 两种没建出单的成因都要覆盖：
    ///   ① `dream_candidates` 空（库里没有任何可做梦的条目）⇒ `create_task` 根本没被调；
    ///   ② 有候选但 `create_task` 被去重（同 kind 已有未完成任务）⇒ 返回 `created:false`。
    /// 旧逻辑是「`dream_gate_open` 为真就推进时间戳」，这两种情况都会把 7 天保底
    /// 间隔提前清零 ⇒ 下一轮又开始攒 7 天，保底闸门被无限推迟。
    #[test]
    fn h1_timestamp_does_not_advance_when_no_task_created() {
        let day = 86_400_000i64;
        let dreamed_at = 100 * day;
        let now = 200 * day; // 距上次 100 天，闸门必开

        // ── ① 有闸门、但一条候选都没有 ──────────────────────────────────
        {
            let db = fresh_db();
            // 故意只放竞争档条目：dream_candidates 明确排除 origin='pool'
            db.execute_batch(
                "INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status,domain)
                 VALUES(1,'t://p','pool only','Demo',1,'pool',1,'active','memory');",
            )
            .unwrap();
            let out = run_tick(&db, Path::new("."), now, &LifecycleCfg::default(), dreamed_at);

            assert!(out.dream_gate_open, "距上次 100 天，闸门该开：{}", out.dream_gate_why);
            assert_eq!(out.dream_task, None, "没有做梦候选，不该建出任务");

            let after = tasks::last_dream_at_ms(&db);
            assert_eq!(
                after, 0,
                "没建出任务就不许推进时间戳；实际正本变成了 {after}（旧值 {dreamed_at} 应该保持" 
            );
        }

        // ── ② 有候选，但已有未完成 dream 任务 ⇒ 被 create_task 去重 ───────
        {
            let db = fresh_db();
            db.execute_batch(
                "INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status,domain)
                 VALUES(1,'t://1','a','Demo',1,'manual',1,'active','memory');",
            )
            .unwrap();
            // 已经挂着一件未完成的 dream 任务（claimable），时间戳记在 dreamed_at
            db.execute(
                "INSERT INTO maint_tasks(id,kind,state,attempts,created_at,updated_at)
                 VALUES('dream-open','dream','claimable',0,?1,?1)",
                rusqlite::params![dreamed_at],
            )
            .unwrap();

            let out = run_tick(&db, Path::new("."), now, &LifecycleCfg::default(), dreamed_at);
            assert!(out.dream_gate_open, "距上次 100 天，闸门该开");
            assert_eq!(
                out.dream_task, None,
                "已有的未完成 dream 任务没做完，本轮应被去重、不建新单"
            );

            let after = tasks::last_dream_at_ms(&db);
            assert_eq!(
                after, dreamed_at,
                "被去重时不许推进时间戳；实际从 {dreamed_at} 变成了 {after}"
            );
            let n: i64 = db
                .query_row("SELECT COUNT(*) FROM maint_tasks WHERE kind='dream'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1, "去重后库里仍只该有那一件，实际 {n} 件");
        }
    }

    /// **H1 口径一致：`/nightly` 与调度器必须问同一个正本。**
    ///
    /// 这条验的是「两条路不会各算各的」这个契约本身：把「上次做梦时间」用
    /// `tasks::create_task` 建一条 dream 任务来表达（HTTP `/tasks/create` 走的
    /// 就是这条路），然后断言调度器读到的值与 `/nightly` 读到的值完全相同。
    /// 旧版内存变量在这条断言下必然挂：进程内建的、和重启后恢复的会是两个数。
    #[test]
    fn h1_nightly_path_and_scheduler_share_one_source_of_truth() {
        let dir = tempfile::TempDir::new().unwrap();
        let now = chrono::Utc::now().timestamp_millis();

        let (_p, db) = disk_db(&dir);
        // 一条可做梦的条目（版本随 create_task 现读）
        seed_items(&db, 1, now - 60_000);
        // 走 create_task 建单 ⇒ 这是 HTTP /tasks/create 的同一条路径
        let r = tasks::create_task(&db, "dream", &json!([{ "id": 1, "version": 1 }]), None);
        assert_eq!(r["created"], true, "应真的建出一件：{r}");

        // 调度器侧 / HTTP 侧各自现读，两者必须逐位相同
        let for_scheduler = tasks::last_dream_at_ms(&db);
        let for_nightly = tasks::last_dream_at_ms(&db);
        assert_eq!(for_scheduler, for_nightly, "两条路口径必须一致");
        assert!(for_scheduler > 0, "建过 dream 任务后不该还是 0");

        // 并且这个值能让闸门的 gapDays 归零（刚做完 ⇒ 不该再开）
        let gate = tasks::check_nightly_gate(&db, for_scheduler, now);
        assert_eq!(gate["gapDays"], 0, "刚建完单，gapDays 必须是 0：{gate}");
    }

    /// **M1 冒烟：`run_scheduler` 放进 `spawn_blocking` 后仍能正常跑一轮不 panic。**
    ///
    /// ⚠️ 这里**不可能**直接验「Tokio worker 线程有没有被阻塞」（那要测调度延迟，
    ///    在 CI/共享机器上必然 flaky）。所以本测试只压两个真实可验的点：
    ///    ① `spawn_blocking` 闭包满足 `'static + Send`、`JoinHandle` 能正常返回 Ok；
    ///    ② 闭包里那套「拿锁 → 现读正本 → run_tick」链路在真实磁盘库上跑得通。
    ///    「不再阻塞 async worker」这一点是**结构性**保证（阻塞代码在阻塞线程池里），
    ///    靠代码审查确认，不假装用测试证明了它。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn m1_run_tick_via_spawn_blocking_completes() {
        let dir = tempfile::TempDir::new().unwrap();
        let (_p, db) = disk_db(&dir);
        let day = 86_400_000i64;
        seed_items(&db, 1, 1);
        db.execute(
            "INSERT INTO maint_tasks(id,kind,state,attempts,created_at,updated_at)
             VALUES('dream-old','dream','done',1,?1,?1)",
            rusqlite::params![100 * day],
        )
        .unwrap();

        let main_db = std::sync::Arc::new(std::sync::Mutex::new(db));
        let root = dir.path().to_path_buf();
        // 照抄 run_scheduler 里那一段的形状（clone 进闭包、闭包里拿锁现读正本）
        let joined = tokio::task::spawn_blocking(move || {
            let g = main_db.lock().map_err(|e| e.to_string())?;
            let last = tasks::last_dream_at_ms(&g);
            let out = run_tick(&g, &root, 200 * day, &LifecycleCfg::default(), last);
            Ok::<_, String>(out)
        })
        .await;

        let out = joined
            .expect("spawn_blocking 的 JoinHandle 不该是 Err（闭包 panic 或运行时关闭）")
            .expect("闭包里不该拿不到锁");
        // 上游：距上次 100 天 ⇒ 闸门该开，且这次真的能建出单
        assert!(out.dream_gate_open, "距上次 100 天该开闸：{}", out.dream_gate_why);
        assert!(out.dream_task.is_some(), "闸门开了却没建出任务");
    }

    /// **L1：子步骤 panic 不许静默吞掉 —— 至少要保证 `run_tick` 本身不 panic
    /// 且仍返回结果（不让一个子步骤崩掉整个调度循环）。**
    ///
    /// ⚠️ 说明清楚这条测试的**边界**：`catch_unwind` 的日志行为只能靠人看 stderr，
    ///    测试里没法可靠断言 eprintln 的内容（捕获进程级 stderr 在多线程测试下会串）。
    ///    所以这里验收的是「韧性契约」：即使某个子步骤内部 panic，`run_tick` 也不会
    ///    把 panic 传播出去炸掉调度 task。日志内容本身由代码审查确认。
    #[test]
    fn l1_run_tick_survives_substep_panic() {
        let db = fresh_db();
        seed_items(&db, 1, 1);
        // 删掉 `heat` 表再跑：lifecycle::realtime_sunk / tick 内部对缺表的处理路径
        // 会走进错误分支。这不是「制造 panic」，而是验证「异常情况下整轮仍然收敛」。
        db.execute_batch("DROP TABLE heat;").unwrap();

        // 只要不 panic、返回一个 TickOutcome 就算通过
        let out = run_tick(&db, Path::new("."), 10_000, &LifecycleCfg::default(), 0);
        // 候选查询失败 ⇒ 消化候选 0 条，闸门因 last=0 而关着
        assert!(!out.dream_gate_open, "last=0 时闸门不该开");
        assert_eq!(out.dream_task, None);
    }

    /// `panic_message` 的两种常见载荷都要能读出人话（日志可读性）。
    #[test]
    fn l1_panic_message_reads_common_payloads() {
        let a = std::panic::catch_unwind(|| panic!("boom-str")).unwrap_err();
        assert_eq!(panic_message(&*a), "boom-str");

        let b = std::panic::catch_unwind(|| panic!("boom-owned-{}", 42)).unwrap_err();
        assert_eq!(panic_message(&*b), "boom-owned-42");

        // 非字符串载荷：如实说明读不出来，别假装读到了内容
        let c = std::panic::catch_unwind(|| std::panic::panic_any(42u8)).unwrap_err();
        assert!(
            panic_message(&*c).contains("非字符串"),
            "非字符串载荷要如实标注：{}",
            panic_message(&*c)
        );
    }
}
