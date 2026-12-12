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
    /// 消化候选条数（用于判断离阈值还有多远）
    pub digest_candidates: usize,
}

impl TickOutcome {
    /// 有没有真的干了活（日志分级用）。
    pub fn did_work(&self) -> bool {
        self.digest_task.is_some() || self.dream_task.is_some() || self.sunk_moved > 0
    }

    pub fn to_json(&self) -> Value {
        json!({
            "expiredLeases": self.expired_leases,
            "sunkMoved": self.sunk_moved,
            "dreamGateOpen": self.dream_gate_open,
            "dreamGateWhy": self.dream_gate_why,
            "digestTask": self.digest_task,
            "dreamTask": self.dream_task,
            "digestCandidates": self.digest_candidates,
        })
    }
}

/// 跑一轮调度。**纯函数式**：不碰定时器、不读时钟以外的全局状态，
/// 这样测试可以直接调它，不用等一小时。
///
/// `last_nightly_ms` 由调用方保存（HTTP 那边也有同一个语义的变量）。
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
    if let Ok(v) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tasks::expire_leases(db)
    })) {
        out.expired_leases = v.get("expired").and_then(Value::as_i64).unwrap_or(0);
    }

    // ── ② 沉降（每小时一次，**不受**做梦闸门约束）─────────────────────────
    // 旧版注释：「沉降按里程判，等『新条目攒够 20 条』才转等于永远不转」。
    if let Ok(v) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lifecycle::tick(db, now_ms, cfg)
    })) {
        if let Some(m) = v.get("moved") {
            let pick = |k: &str| m.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
            out.sunk_moved = pick("toDynamic") + pick("toBuffer") + pick("toHot") + pick("toCold");
        }
    }

    // ── ③ 消化任务：候选达到 refine_note_count 才建 ───────────────────────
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

/// 消化（提炼）的取料：竞争档里实时热度掉到 `sink_pct` 以下的活跃条目。
///
/// ⚠️ 必须走 `lifecycle::realtime_sunk`（实时热度的唯一正本）。
///    直接读 `heat.heat_pct < 30` 会**恒回 0 条** —— heat_pct 是上次结算时
///    贴的静态值，不会自己掉。这个坑旧版记过（2026-11-09）。
///
/// ⚠️ `SunkRow` 不带 version，所以这里只回 id；版本由 `candidates_payload`
///    现读（旧版注释强调「版本要现读，候选里不带版本，提交时就没法做校验」）。
fn digest_candidates(db: &Connection, now_ms: i64, cfg: &LifecycleCfg) -> Vec<i64> {
    let rows = lifecycle::realtime_sunk(
        db,
        now_ms,
        cfg.sink_pct,
        cfg.half_life_hours,
        true, // pool_only：只从竞争档取料
        true, // active_only
    );
    let take = rows.len().min(cfg.refine_note_count.max(1));
    rows.iter().take(take).map(|r| r.id).collect()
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
fn dream_candidates(db: &Connection, limit: usize) -> Vec<i64> {
    let sql = "SELECT i.id FROM items i
               LEFT JOIN heat h ON h.item_id = i.id
               WHERE i.status = 'active'
                 AND i.domain = 'memory'
                 AND COALESCE(i.origin,'') != 'pool'
                 AND i.pinned = 0
                 AND COALESCE(i.inject_kind,'none') != 'always'
               ORDER BY COALESCE(h.last_review, 0) ASC, i.id ASC
               LIMIT ?1";
    let mut stmt = match db.prepare(sql) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[memory3] 做梦候选查询失败: {e}");
            return Vec::new();
        }
    };
    let rows = stmt.query_map([limit as i64], |r| r.get::<_, i64>(0));
    match rows {
        Ok(it) => it.filter_map(Result::ok).collect(),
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
fn candidates_payload(db: &Connection, ids: &[i64]) -> Value {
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
/// `last_nightly_ms` 用 `Arc<Mutex<i64>>` 共享：HTTP 的 `/nightly` 也读它，
/// 保证「界面问的闸门状态」与「调度器实际判断」是同一个数。
pub async fn run_scheduler(
    main_db: std::sync::Arc<std::sync::Mutex<Connection>>,
    data_root: std::path::PathBuf,
    last_nightly_ms: std::sync::Arc<std::sync::Mutex<i64>>,
) {
    tokio::time::sleep(FIRST_TICK_DELAY).await;
    loop {
        // ⚠️ 锁必须在**独立的同步块**里用完再离开 —— `MutexGuard` 不是 Send，
        //    带着它跨 `.await` 编译不过（tokio::spawn 要求 future 是 Send）。
        let outcome: Option<TickOutcome> = {
            match main_db.lock() {
                Ok(g) => {
                    let last = last_nightly_ms.lock().map(|x| *x).unwrap_or(0);
                    let cfg = LifecycleCfg::default();
                    let now = chrono::Utc::now().timestamp_millis();
                    Some(run_tick(&g, &data_root, now, &cfg, last))
                }
                Err(e) => {
                    eprintln!("[memory3] 调度器拿不到库锁，跳过本轮: {e}");
                    None
                }
            }
        };

        if let Some(outcome) = outcome {
            // 闸门开过 ⇒ 记下这一轮时间，下轮「距上次多少天」从这里算。
            if outcome.dream_gate_open {
                if let Ok(mut g) = last_nightly_ms.lock() {
                    *g = chrono::Utc::now().timestamp_millis();
                }
            }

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
}
