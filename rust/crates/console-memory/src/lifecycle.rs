//! 沉降机制：指数衰减 + 命中回血 + 低于阈值才沉。
//!
//! ⚠️⚠️ 2026-12-06 新增（补齐与旧 Node 的等价性）。
//!    这块原来是**整块缺失**的 —— Rust 版记忆只在库里躺着，永远不会因为
//!    "很久没被用到"而沉淀下去，也永远不会因为"刚被看过"而回血。
//!    后果不报错：只是分层永远停在入库那一刻的样子。
//!
//! 正本＝旧 Node `lib/protocol/lifecycle.mjs`（402 行）。**算法一个字都不能改**，
//! 因为它是按用户 2026-11-01 定的三条规则调出来的：
//!
//!   ① **慢慢掉，不是到点跳**：热度连续衰减，`tier` 只是跟着热度贴的标签；
//!   ② **只算有效时间**：t 用「有效小时」—— `events` 里有记录的那个小时才算一小时，
//!      一天里挂机的十几个小时不算（用户原话：「我们不是天，我们是有效时间」）；
//!   ③ **同会话重复看不叠加**：30 分钟内反复看只算一次；热度封顶 110。
//!
//! ⭐ 为什么不用 FSRS：FSRS 是按**闪卡主动回忆**标定的，答对一次稳定性翻十几倍。
//!    我们这个场景只是"读了一遍"（重读效应），拿闪卡的尺子量出来就是
//!    "看一次永乐大典能背一年"（实测看一次正文 S 从 2.3 天涨到 59 天）。

use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::{json, Value};

const MIN_MS: i64 = 60 * 1000;

/// 参数默认值（正本 `DEFAULTS`，每个数都有来处，别随手调）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleCfg {
    /// 半衰期（**有效小时**，不是天）。
    /// 按日均 5 个有效小时算，掉到 30% 要 156 小时 ≈ 31 天；
    /// 按日均 11.4 小时算 ≈ 14 天 —— 正好落在用户要的「半个月到一个月」。
    pub half_life_hours: f64,
    /// < 30% ⇒ dynamic → buffer
    pub sink_pct: f64,
    /// < 15% ⇒ buffer → hot
    pub hot_pct: f64,
    /// < 5% ⇒ hot → cold
    pub cold_pct: f64,
    /// 重要度高于这个值的不许进冷
    pub cold_importance_max: i64,
    /// 一次最多改几条 tier（防止某个小时突然大批量沉降）
    pub run_cap: usize,
    /// 同一场会话的近似窗口（分钟）
    pub same_session_min: f64,
    /// 入库时的初始热度
    pub init_pct: f64,
    /// 「满热度」的基准
    pub base_pct: f64,
    /// 热度上限
    pub max_pct: f64,
    /// 攒够这么多条实时热度低于 sinkPct ⇒ 该提炼了
    pub refine_note_count: usize,
    /// true = scan 照跑照算，但**不落库**（只报"本该移动多少条"）
    pub paused: bool,
}

impl Default for LifecycleCfg {
    fn default() -> Self {
        Self {
            half_life_hours: 90.0,
            sink_pct: 30.0,
            hot_pct: 15.0,
            cold_pct: 5.0,
            cold_importance_max: 2,
            run_cap: 6,
            same_session_min: 30.0,
            init_pct: 100.0,
            base_pct: 100.0,
            max_pct: 110.0,
            refine_note_count: 100,
            paused: false,
        }
    }
}

impl LifecycleCfg {
    /// 从 JSON 覆盖默认值（只认已知键，拼错的键忽略而不是报错 —— 与旧 Node 的 `{...DEFAULTS, ...cfg}` 同义）
    pub fn from_value(v: &Value) -> Self {
        let mut c = Self::default();
        let Some(o) = v.as_object() else { return c };
        let num = |o: &serde_json::Map<String, Value>, k: &str| o.get(k).and_then(|x| x.as_f64());
        if let Some(x) = num(o, "halfLifeHours") {
            c.half_life_hours = x;
        }
        if let Some(x) = num(o, "sinkPct") {
            c.sink_pct = x;
        }
        if let Some(x) = num(o, "hotPct") {
            c.hot_pct = x;
        }
        if let Some(x) = num(o, "coldPct") {
            c.cold_pct = x;
        }
        if let Some(x) = o.get("coldImportanceMax").and_then(|x| x.as_i64()) {
            c.cold_importance_max = x;
        }
        if let Some(x) = o.get("runCap").and_then(|x| x.as_u64()) {
            c.run_cap = x as usize;
        }
        if let Some(x) = num(o, "sameSessionMin") {
            c.same_session_min = x;
        }
        if let Some(x) = num(o, "initPct") {
            c.init_pct = x;
        }
        if let Some(x) = num(o, "basePct") {
            c.base_pct = x;
        }
        if let Some(x) = num(o, "maxPct") {
            c.max_pct = x;
        }
        if let Some(x) = o.get("refineNoteCount").and_then(|x| x.as_u64()) {
            c.refine_note_count = x as usize;
        }
        if let Some(x) = o.get("paused").and_then(|x| x.as_bool()) {
            c.paused = x;
        }
        c.sink_pct = c.sink_pct.clamp(5.0, 80.0);
        c.refine_note_count = c.refine_note_count.clamp(10, 500);
        c
    }

    pub fn to_json(&self) -> Value {
        json!({
            "halfLifeHours": self.half_life_hours,
            "sinkPct": self.sink_pct,
            "hotPct": self.hot_pct,
            "coldPct": self.cold_pct,
            "coldImportanceMax": self.cold_importance_max,
            "runCap": self.run_cap,
            "sameSessionMin": self.same_session_min,
            "initPct": self.init_pct,
            "basePct": self.base_pct,
            "maxPct": self.max_pct,
            "refineNoteCount": self.refine_note_count,
            "paused": self.paused,
        })
    }

    pub fn load_from_dir(dir: &std::path::Path) -> Self {
        let path = dir.join("lifecycle-config.json");
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            return Self::default();
        };
        Self::from_value(&v)
    }

    pub fn save_to_dir(dir: &std::path::Path, patch: &Value) -> Result<Self, String> {
        let mut merged = Self::load_from_dir(dir).to_json();
        if let (Some(dst), Some(src)) = (merged.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let next = Self::from_value(&merged);
        let _ = std::fs::create_dir_all(dir);
        let path = dir.join("lifecycle-config.json");
        let serialized = serde_json::to_string_pretty(&next.to_json()).map_err(|e| e.to_string())?;
        std::fs::write(&path, serialized).map_err(|e| format!("写入 lifecycle-config.json 失败：{e}"))?;
        Ok(next)
    }
}

/// 写一条活动流水（旧 Node `logEvent` / `logEventAs` 的等价物）。
///
/// ⚠️ Rust 重构把旧版散在 find/recall/read/save/edit/pool_hit/pool_write 等处的
///    `logEventAs(...)` 丢了，只剩 `/multi` 一处 ⇒ `events` 停在 2026-12-06，
///    `active_hour_marks()` 不再增长、`effective_hours_between` 恒 0 ⇒ 热度只升不降、
///    竞争档永不变凉、digest 任务永远攒不够 `refineNoteCount`。2026-12-14 补回。
///
/// 语义同旧版：`events(ts, type, payload)`，payload 是 JSON 文本（可为 null）；
/// 写失败**不影响主流程**（表被锁、磁盘满都可能）。
pub fn log_activity(db: &Connection, kind: &str, payload: Value) {
    let now = chrono::Utc::now().timestamp_millis();
    let _ = db.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?1, ?2, ?3)",
        params![now, kind, payload.to_string()],
    );
}

/// 所有「有效小时」的零点（毫秒），升序。
///
/// 判据＝`events` 里那一小时有记录。
/// ⚠️ 用 `localtime` 分组：用户是在本地时间作息的，按 UTC 分小时会把
///    同一个晚上切成两天，有效小时数会算错。
pub fn active_hour_marks(db: &Connection) -> Vec<i64> {
    let Ok(mut stmt) = db.prepare(
        "SELECT DISTINCT strftime('%Y-%m-%d %H', ts / 1000, 'unixepoch', 'localtime') AS h
         FROM events ORDER BY h",
    ) else {
        return Vec::new();
    };
    let rows: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    rows.iter()
        .filter_map(|h| {
            // `2026-12-06 14` → 那一小时的零点（本地时区）
            let naive = chrono::NaiveDateTime::parse_from_str(&format!("{h}:00:00"), "%Y-%m-%d %H:%M:%S").ok()?;
            use chrono::TimeZone;
            chrono::Local
                .from_local_datetime(&naive)
                .single()
                .map(|d| d.timestamp_millis())
        })
        .collect()
}

/// 从 `from_ms` 到 `to_ms` 之间过了几个「有效小时」（二分；marks 已升序）。
///
/// ⚠️ 边界是 `<=`（左闭右开）：同一小时里发生的事不算"过了一小时"，
///    否则短时间内连续读会被当成过了很多个小时、热度瞬间掉光。
pub fn effective_hours_between(marks: &[i64], from_ms: i64, to_ms: i64) -> i64 {
    if marks.is_empty() || to_ms <= from_ms {
        return 0;
    }
    let upper = |x: i64| -> usize {
        let (mut lo, mut hi) = (0usize, marks.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if marks[mid] <= x {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    };
    (upper(to_ms) as i64 - upper(from_ms) as i64).max(0)
}

/// 热度衰减：`h0` 是上次结算时的热度，过了 `hours` 个有效小时之后还剩多少。
pub fn decayed_pct(h0: Option<f64>, hours: i64, half_life_hours: f64) -> f64 {
    let v = h0.unwrap_or(100.0);
    let h = hours.max(0) as f64;
    if half_life_hours <= 0.0 {
        return v;
    }
    v * 0.5_f64.powf(h / half_life_hours)
}

/// 「这条现在算不算凉了」。
///
/// ⚠️⚠️ 这个函数存在的原因是**一个真 bug**：
///    `heat.heat_pct` 存的是上次结算时的热度，是个静态值，不会自己掉；
///    而"在不在缓冲区"看的是 `decayed_pct(heat_pct, 距上次结算过了几个有效小时)`
///    算出来的**实时值**。这两个量天差地别 —— 实测全库 `heat_pct` 最小 40
///    （一条 <30 都没有），而同一时刻实时值 <30 的有 291 条。
///    ⇒ 凡是直接写 `COALESCE(h.heat_pct,0) < sinkPct` 的地方，**恒回 0 条**。
#[derive(Debug, Clone)]
pub struct SunkRow {
    pub id: i64,
    pub workspace: String,
    pub kind: String,
    pub title: String,
    pub body: Option<String>,
    pub category: String,
    pub event_at: Option<i64>,
    pub indexed_at: Option<i64>,
    pub status: String,
    pub tier: String,
    pub heat: f64,
    pub hours: i64,
}

/// 按实时热度筛出"已经凉了"的条目。
///
/// `pool_only`：true ⇒ 只要竞争档（`event_kind` 非空＝还没消化）。
/// `active_only`：true ⇒ 只要 `status='active'`。
///
/// ⚠️ `superseded` 的意思是「已被消化取代」，**不能再回到缓冲区** ——
///    否则消化完的原料会立刻"沉回来"，提炼纸条永远撤不掉
///    （旧 Node 2026-11-09 实测：291 条刚消化完标了 superseded，又被全捞回来）。
pub fn realtime_sunk(
    db: &Connection,
    now: i64,
    sink_pct: f64,
    half_life_hours: f64,
    pool_only: bool,
    active_only: bool,
) -> Vec<SunkRow> {
    let marks = active_hour_marks(db);
    let mut stmt = match db.prepare(
        "SELECT i.id, i.status, i.pinned, i.tier, i.importance, i.title, i.body, i.category, i.event_at,
                i.indexed_at,
                COALESCE(i.workspace_key,'') AS workspace, COALESCE(i.event_kind,'') AS kind,
                h.heat_pct AS pct, h.last_review AS lr
           FROM items i LEFT JOIN heat h ON h.item_id = i.id
          WHERE i.status != 'archived'
            AND COALESCE(i.pinned,0) <> 1
            AND COALESCE(i.domain,'memory') = 'memory'",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };

    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(3).unwrap_or_else(|_| "dynamic".into()),
            r.get::<_, String>(5).unwrap_or_default(),
            r.get::<_, Option<String>>(6)?,
            r.get::<_, String>(7).unwrap_or_default(),
            r.get::<_, Option<i64>>(8)?,
            r.get::<_, Option<i64>>(9)?,
            r.get::<_, String>(10)?,
            r.get::<_, String>(11)?,
            r.get::<_, Option<f64>>(12)?,
            r.get::<_, Option<i64>>(13)?,
        ))
    });

    let Ok(rows) = rows else { return Vec::new() };
    let mut out = Vec::new();
    for r in rows.flatten() {
        let (id, status, tier, title, body, category, event_at, indexed_at, workspace, kind, pct, lr) = r;
        if active_only && status != "active" {
            continue;
        }
        // ⚠️ pool_only 必须在 SQL 外判：`event_kind` 为空是"静态层"（已消化），
        //    把它当待消化原料就是"吃下去又吐出来"（用户 2026-11-03 原话）。
        if pool_only && kind.is_empty() {
            continue;
        }
        let hours = effective_hours_between(&marks, lr.or(indexed_at).or(event_at).unwrap_or(now), now);
        let heat = decayed_pct(pct, hours, half_life_hours);
        if heat >= sink_pct {
            continue;
        }
        out.push(SunkRow {
            id,
            workspace,
            kind,
            title,
            body,
            category,
            event_at,
            indexed_at,
            status,
            tier,
            heat: (heat * 10.0).round() / 10.0,
            hours,
        });
    }
    // 最凉的在前
    out.sort_by(|a, b| a.heat.partial_cmp(&b.heat).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// 竞争档全量条目 + **实时热度**（不按阈值过滤）。
///
/// ⚠️ 2026-12-09 新增：给 `/pool` 用。原先 `/pool` 的 SQL 硬写
///    `COALESCE(h.heat_pct,60.0) >= 30.0` —— 既**写死阈值**（老大在设置里调
///    沉降红线对 /pool 无效），又用静态 `heat_pct`（本文件头 SunkRow 注释说了：
///    直接写 `heat_pct < sinkPct` 恒回 0 条，实测全库 heat_pct 最小 40 而实时值
///    <30 的有几百条）⇒ 前端「红线警示区」一条都列不出来。
///    这里跟 `realtime_sunk` 用**同一套** `decayed_pct` + `effective_hours_between`，
///    只是不做 `heat >= sink_pct` 的过滤，返回全量，阈值切分交给前端。
///
/// 返回 `(id, workspace, kind, event_at, body, mtime, author_id, author_name, 实时热度, 来源空间)`。
///
/// ⚠️ 2026-12-13 尾部加 `source_space`（可空）：`/pool` 读出来的每条要能带出
///    "来自 VR 空间"这类来源标记。老库老行是 NULL ⇒ 调用方（`pool::attach_space`）
///    不插字段，返回形状与改动前一致。
///    这里没有新开一次查询去单独捞标记：`pool_rows_realtime` 本来就是 `/pool` 的
///    唯一数据源，多查一列只多一次内存读，比起再扫一遍 items 表干净得多。
pub fn pool_rows_realtime(
    db: &Connection,
    now: i64,
    half_life_hours: f64,
) -> Vec<(i64, String, String, Option<i64>, String, String, Option<String>, Option<String>, f64, Option<String>)> {
    let marks = active_hour_marks(db);
    let mut stmt = match db.prepare(
        "SELECT i.id, COALESCE(i.workspace_key,''), COALESCE(i.event_kind,''),
                COALESCE(i.event_at, i.indexed_at), COALESCE(i.body,''), COALESCE(i.mtime,''),
                i.author_id, i.author_name, h.heat_pct AS pct, h.last_review AS lr,
                i.source_space
           FROM items i LEFT JOIN heat h ON h.item_id = i.id
          WHERE i.status = 'active' AND i.event_kind IS NOT NULL
          ORDER BY COALESCE(i.event_at, i.indexed_at) DESC, i.id DESC",
    ) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, Option<f64>>(8)?,
            r.get::<_, Option<i64>>(9)?,
            r.get::<_, Option<String>>(10)?,
        ))
    });
    let Ok(rows) = rows else { return Vec::new() };
    let mut out = Vec::new();
    for r in rows.flatten() {
        let (id, ws, kind, event_at, body, mtime, aid, aname, pct, lr, space) = r;
        let hours = effective_hours_between(&marks, lr.unwrap_or(0), now);
        let heat = decayed_pct(pct, hours, half_life_hours);
        out.push((
            id,
            ws,
            kind,
            event_at,
            body,
            mtime,
            aid,
            aname,
            (heat * 10.0).round() / 10.0,
            space,
        ));
    }
    out
}

/// 补 heat 行；给还没有热度的条目设初值。
/// 返回 `(inserted, seeded)`。
pub fn init_seen(db: &Connection, now: i64, cfg: &LifecycleCfg) -> (usize, usize) {
    let inserted = db
        .execute(
            "INSERT INTO heat (item_id, heat_pct, last_review, review_cnt, hits)
             SELECT i.id, ?1, COALESCE(i.indexed_at, ?2), 0, 0
             FROM items i LEFT JOIN heat h ON h.item_id = i.id
             WHERE h.item_id IS NULL",
            params![cfg.init_pct, now],
        )
        .unwrap_or(0);

    let seeded = db
        .execute(
            "UPDATE heat SET heat_pct = ?1, last_review = COALESCE(last_review, ?2)
             WHERE heat_pct IS NULL
               AND item_id IN (SELECT id FROM items WHERE status != 'archived')",
            params![cfg.init_pct, now],
        )
        .unwrap_or(0);

    (inserted, seeded)
}

/// 全部重置成满热度（一次性维护操作）
pub fn reseed(db: &Connection, now: i64, cfg: &LifecycleCfg) -> Value {
    let cleared = db
        .execute(
            "UPDATE heat SET heat_pct = ?1, last_review = (SELECT indexed_at FROM items WHERE items.id = heat.item_id),
                            review_cnt = 0, hits = 0
             WHERE item_id IN (SELECT id FROM items WHERE status != 'archived')",
            params![cfg.init_pct],
        )
        .unwrap_or(0);
    let (inserted, seeded) = init_seen(db, now, cfg);
    json!({ "cleared": cleared, "inserted": inserted, "seeded": seeded })
}

/// 一条"该移动"的记录
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveItem {
    pub id: i64,
    pub title: String,
    pub pct: f64,
    pub from: String,
    pub to: String,
    pub hours: i64,
}

/// 扫描结果（**不改库**）
#[derive(Debug, Clone, Default)]
pub struct ScanPlan {
    pub to_dynamic: Vec<MoveItem>,
    pub to_buffer: Vec<MoveItem>,
    pub to_hot: Vec<MoveItem>,
    pub to_cold: Vec<MoveItem>,
    /// 全量热度（算分布散度用）
    pub pcts: Vec<f64>,
    /// 每种目标的**应有条数**（不是被 runCap 截断后的）
    pub pending_total: [usize; 4],
    pub total: usize,
    pub min_pct: f64,
    pub max_hours: i64,
    pub below_sink: usize,
    pub active_hours: usize,
    /// 当前各 tier 的实际条数
    pub tier_counts: [usize; 4],
}

/// 扫描：按当前热度算出该往哪一档走，**不改库**。
///
/// ⚠️ 两个方向都要算。旧 Node 修过一个真 bug（2026-11-03 实测）：
///    原来只在 `pct < sinkPct` 时给 target，于是**热度 100% 却顶着
///    `tier='buffer'` 的 76 条永远出不去**（全是 2.0 迁移带来的旧标签），
///    缓冲区里装的净是已经消化完的东西。现在两个方向都算，旧标签会被自动纠正。
pub fn scan(db: &Connection, now: i64, cfg: &LifecycleCfg) -> ScanPlan {
    let marks = active_hour_marks(db);
    let mut plan = ScanPlan {
        min_pct: 100.0,
        ..Default::default()
    };

    let Ok(mut stmt) = db.prepare(
        "SELECT i.id, i.title, i.pinned, i.importance, i.tier, i.status, i.event_kind,
                COALESCE(i.domain,'memory') AS domain,
                h.heat_pct AS pct, h.last_review AS lr
         FROM items i LEFT JOIN heat h ON h.item_id = i.id
         WHERE i.status != 'archived'",
    ) else {
        return plan;
    };

    let rows: Vec<_> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                r.get::<_, Option<i64>>(3)?.unwrap_or(3),
                r.get::<_, Option<String>>(4)?.unwrap_or_else(|| "dynamic".into()),
                r.get::<_, String>(5).unwrap_or_else(|_| "active".into()),
                r.get::<_, Option<String>>(6)?,
                r.get::<_, String>(7).unwrap_or_else(|_| "memory".into()),
                r.get::<_, Option<f64>>(8)?,
                r.get::<_, Option<i64>>(9)?,
            ))
        })
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    let mut want_dynamic = Vec::new();
    let mut want_buffer = Vec::new();
    let mut want_hot = Vec::new();
    let mut want_cold = Vec::new();
    let mut tier_counts = [0usize; 4];

    for (id, title, pinned, importance, tier, status, event_kind, domain, pct, lr) in rows {
        plan.total += 1;
        let hours = effective_hours_between(&marks, lr.unwrap_or(0), now);
        let p = decayed_pct(pct, hours, cfg.half_life_hours);
        if p < plan.min_pct {
            plan.min_pct = p;
        }
        plan.pcts.push(p);
        if hours > plan.max_hours {
            plan.max_hours = hours;
        }
        match tier.as_str() {
            "buffer" => tier_counts[1] += 1,
            "hot" => tier_counts[2] += 1,
            "cold" => tier_counts[3] += 1,
            _ => tier_counts[0] += 1,
        }

        let is_pool = event_kind.as_deref().map(|s| !s.is_empty()).unwrap_or(false);

        // ⭐ 提炼纸条的分子：**实时**热度已掉到 sinkPct 以下、还在架上、还没消化过、且不是永久层。
        //    ⚠️ 必须带 event_kind 过滤 —— 静态层永远不进缓冲区，
        //       算进 belowSink 会让纸条**永远报警**但取料口一条也取不到。
        //    ⚠️ 同时带 domain 过滤：`realtime_sunk` 认 `domain='memory'`，
        //       两边不加同一个过滤就会差一条（库里确实躺着一条 domain='handover' 的历史遗留）。
        if p < cfg.sink_pct
            && pinned != 1
            && status == "active"
            && is_pool
            && domain == "memory"
        {
            plan.below_sink += 1;
        }

        // ⭐⭐ 缓冲区定义：**实时热度 < sinkPct 的条目**。
        //    同一条判据下有两种条目，走向不同，别混：
        //      · 竞争档（`event_kind` 有值＝还没消化）：热度掉了才进 buffer；回血了回 dynamic。
        //      · 静态层（`event_kind` 为空＝已经消化完）：它**永远不进 buffer** ——
        //        静态层是"放消化好的东西的地方"，再拿它当待消化原料就是"吃下去又吐出来"。
        //        它只在 hot / cold 之间按热度与重要度走。
        let target = if is_pool {
            if p < cfg.sink_pct {
                "buffer"
            } else {
                "dynamic"
            }
        } else if p < cfg.cold_pct && importance <= cfg.cold_importance_max {
            "cold"
        } else {
            "hot"
        };

        if target != tier && pinned != 1 {
            let item = MoveItem {
                id,
                title,
                pct: (p * 10.0).round() / 10.0,
                from: tier.clone(),
                to: target.to_string(),
                hours,
            };
            match target {
                "dynamic" => want_dynamic.push(item),
                "buffer" => want_buffer.push(item),
                "hot" => want_hot.push(item),
                "cold" => want_cold.push(item),
                _ => {}
            }
        }
    }

    plan.pending_total = [
        want_dynamic.len(),
        want_buffer.len(),
        want_hot.len(),
        want_cold.len(),
    ];
    plan.tier_counts = tier_counts;
    plan.active_hours = marks.len();

    // runCap：每档最多改几条，挑**最凉的**先沉
    let cap = |mut v: Vec<MoveItem>| {
        v.sort_by(|a, b| a.pct.partial_cmp(&b.pct).unwrap_or(std::cmp::Ordering::Equal));
        v.truncate(cfg.run_cap);
        v
    };
    plan.to_dynamic = cap(want_dynamic);
    plan.to_buffer = cap(want_buffer);
    plan.to_hot = cap(want_hot);
    plan.to_cold = cap(want_cold);
    plan
}

/// 执行扫描结果（幂等）。
///
/// ⚠️ `AND tier = ?` 那个条件是幂等性的来源：并发跑两次时，
///    第二次因为 tier 已经变了而影响 0 行，不会重复计数。
pub fn apply_plan(db: &Connection, plan: &ScanPlan) -> (usize, usize, usize, usize) {
    let mut out = (0usize, 0usize, 0usize, 0usize);
    let Ok(mut set_tier) = db.prepare("UPDATE items SET tier = ?1 WHERE id = ?2 AND tier = ?3") else {
        return out;
    };
    if db.execute_batch("BEGIN IMMEDIATE").is_err() {
        return out;
    }
    let run = |stmt: &mut rusqlite::Statement, target: &str, list: &[MoveItem]| -> Result<usize, rusqlite::Error> {
        let mut n = 0;
        for x in list {
            n += stmt.execute(params![target, x.id, x.from])?;
        }
        Ok(n)
    };
    let step = (|| -> Result<(usize, usize, usize, usize), rusqlite::Error> {
        let a = run(&mut set_tier, "dynamic", &plan.to_dynamic)?;
        let b = run(&mut set_tier, "buffer", &plan.to_buffer)?;
        let c = run(&mut set_tier, "hot", &plan.to_hot)?;
        let d = run(&mut set_tier, "cold", &plan.to_cold)?;
        Ok((a, b, c, d))
    })();
    match step {
        Ok(counts) => {
            if db.execute_batch("COMMIT").is_ok() {
                out = counts;
            } else {
                let _ = db.execute_batch("ROLLBACK");
            }
        }
        Err(_) => {
            let _ = db.execute_batch("ROLLBACK");
        }
    }
    out
}

/// 被看见 ⇒ 回血。
///
/// `depth`：1＝扫到标题（一眼）／2＝看摘要／3＝读正文。
/// 回血＝补回缺口的 80% / 100% / 100%＋10 点，**封顶 110**。
/// 同一场会话（距上次不足 `same_session_min` 分钟）只刷新时间，不重复回血。
///
/// ⭐ `heal_delta`：**固定加点式回血**，给竞争档用。
///    为什么需要：池子条目初值就是 40~90（按工作区差异化给的），
///    而 depth=2 的默认回血是"补满到 100"—— 池子里任何一条被搜到一次就跳到 100，
///    组内区分度当天就没了，等于把刚做好的初值清零。
pub fn reinforce(
    db: &Connection,
    item_id: i64,
    depth: i64,
    now: i64,
    cfg: &LifecycleCfg,
    heal_delta: Option<f64>,
    bump_hits: bool,
    session: Option<&str>,
) -> Value {
    let d = depth.clamp(0, 3);
    if d == 0 {
        return json!({ "skipped": "no-depth" });
    }

    let it: Option<(String, i64, Option<String>)> = db
        .query_row(
            "SELECT COALESCE(tier,'dynamic'), COALESCE(pinned,0), event_kind FROM items WHERE id = ?1",
            params![item_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    let Some((tier, pinned, event_kind)) = it else {
        return json!({ "skipped": "no-item" });
    };

    // heat 行不存在就补一条（主键，必须 IGNORE）
    let _ = db.execute(
        "INSERT OR IGNORE INTO heat (item_id, heat_pct, last_review, review_cnt, hits) VALUES (?1,?2,?3,0,0)",
        params![item_id, cfg.init_pct, now],
    );

    let h: Option<(Option<f64>, Option<i64>)> = db
        .query_row(
            "SELECT heat_pct, last_review FROM heat WHERE item_id = ?1",
            params![item_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    let (pct_raw, lr) = h.unwrap_or((None, None));

    // 同会话保护：30 分钟内反复看只算一次
    let gap_min = lr
        .map(|x| (now - x) as f64 / MIN_MS as f64)
        .unwrap_or(f64::INFINITY);
    if gap_min < cfg.same_session_min {
        let _ = db.execute(
            "UPDATE heat SET last_review = ?1, last_seen_session = COALESCE(?2, last_seen_session) WHERE item_id = ?3",
            params![now, session, item_id],
        );
        return json!({ "sameSession": true, "gapMin": gap_min.round() as i64 });
    }

    let marks = active_hour_marks(db);
    let hours = effective_hours_between(&marks, lr.unwrap_or(0), now);
    let cur = decayed_pct(pct_raw, hours, cfg.half_life_hours);

    let cap = cfg.max_pct;
    let base = cfg.base_pct;
    let next = match heal_delta {
        // 竞争档专用：固定加一点，不补满。封顶仍是 max_pct。
        Some(delta) => cap.min(cur.max(cur + delta)),
        None if d == 1 => cur + (base - cur).max(0.0) * 0.8_f64.min(1.0),
        None if d == 2 => cur.max(base),
        None => cur.max(cap),
    };
    let next = cap.min(next);

    // ⚠️ `bump_hits=false` 时只改热度与时间，**不动 review_cnt / hits**：
    //    竞争档的 hits 由 pool 自己记（pool_hit 的分子），两处都加会一次搜记两次。
    if bump_hits {
        let _ = db.execute(
            "UPDATE heat SET heat_pct = ?1, last_review = ?2, last_seen_depth = ?3,
                            review_cnt = COALESCE(review_cnt,0) + 1, hits = COALESCE(hits,0) + 1,
                            last_seen_session = COALESCE(?5, last_seen_session)
             WHERE item_id = ?4",
            params![next, now, d, item_id, session],
        );
    } else {
        let _ = db.execute(
            "UPDATE heat SET heat_pct = ?1, last_review = ?2, last_seen_depth = ?3,
                            last_seen_session = COALESCE(?5, last_seen_session)
             WHERE item_id = ?4",
            params![next, now, d, item_id, session],
        );
    }

    // 升一层（永久档不动）。
    // ⭐ 静态层（event_kind 为空）是"消化完的成品"，只看不升级别 ——
    //    它只有 hot / cold 两档，由 scan 按热度判；被看见了就把热度补回来即可。
    //    竞争档（event_kind 有值）才走这条"回血→往活跃方向升"的阶梯。
    let mut promoted = false;
    let is_pool = event_kind.as_deref().map(|s| !s.is_empty()).unwrap_or(false);
    if pinned != 1 && is_pool {
        let up = match tier.as_str() {
            "cold" => Some("hot"),
            "hot" => Some("buffer"),
            "buffer" => Some("dynamic"),
            _ => None,
        };
        if let Some(up) = up {
            if matches!(
                db.execute(
                    "UPDATE items SET tier = ?1 WHERE id = ?2 AND tier = ?3",
                    params![up, item_id, tier],
                ),
                Ok(n) if n > 0
            ) {
                promoted = true;
            }
        }
    }

    json!({
        "depth": d,
        "pctBefore": (cur * 10.0).round() / 10.0,
        "pctAfter": (next * 10.0).round() / 10.0,
        "elapsedHours": hours,
        "promoted": promoted,
    })
}

/// 定时入口：`init_seen` → `scan` → `apply`。热度自己随时间掉，这里只负责把标签跟上。
pub fn tick(db: &Connection, now: i64, cfg: &LifecycleCfg) -> Value {
    let (inserted, seeded) = init_seen(db, now, cfg);
    let plan = scan(db, now, cfg);
    let has_work = !plan.to_dynamic.is_empty()
        || !plan.to_buffer.is_empty()
        || !plan.to_hot.is_empty()
        || !plan.to_cold.is_empty();

    // ⭐ paused 时只算不落：plan 照出，tier 一条都不动。
    //    用途＝先让分层在真实使用里拉开，别拿旧热度把人往错的地方推。
    let moved = if !has_work || cfg.paused {
        (0, 0, 0, 0)
    } else {
        apply_plan(db, &plan)
    };

    // 热度分布：判断「分层拉开了没有」的判据。散度 = p90 − p10。
    let dist = {
        let mut arr = plan.pcts.clone();
        arr.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        if arr.is_empty() {
            Value::Null
        } else {
            let at = |q: f64| {
                let i = ((q * (arr.len() - 1) as f64).floor() as usize).min(arr.len() - 1);
                (arr[i] * 10.0).round() / 10.0
            };
            let (p90, p50, p10) = (at(0.9), at(0.5), at(0.1));
            json!({ "p90": p90, "p50": p50, "p10": p10, "spread": ((p90 - p10) * 10.0).round() / 10.0 })
        }
    };

    json!({
        "seeded": { "inserted": inserted, "seeded": seeded },
        "paused": cfg.paused,
        "plan": {
            "toDynamic": plan.to_dynamic.len(),
            "toBuffer": plan.to_buffer.len(),
            "toHot": plan.to_hot.len(),
            "toCold": plan.to_cold.len(),
            "pending": {
                "dynamic": plan.pending_total[0],
                "buffer": plan.pending_total[1],
                "hot": plan.pending_total[2],
                "cold": plan.pending_total[3],
            },
            "minPct": (plan.min_pct * 10.0).round() / 10.0,
            "activeHours": plan.active_hours,
            "maxHours": plan.max_hours,
            "belowSink": plan.below_sink,
            "sinkPct": cfg.sink_pct,
            "refineNoteCount": cfg.refine_note_count,
            "refineDue": plan.below_sink >= cfg.refine_note_count,
        },
        "dist": dist,
        "moved": {
            "toDynamic": moved.0,
            "toBuffer": moved.1,
            "toHot": moved.2,
            "toCold": moved.3,
        },
    })
}

/// 「看见了什么」⇒ 按深度记一次回血。
///
/// ⚠️⚠️ 2026-12-06 新增。**这是生命周期能起作用的前提**：
///    只有 `scan/apply` 而没有回血，热度就只降不升 —— 所有条目迟早沉底，
///    再也不会因为"刚被用过"而回来。那是单向漏斗，不是记忆。
///
/// 正本＝旧 Node `index.mjs` 的 `recordSightings`（2855 行附近）。三条规则：
///
///   ① **depth 由调用接口决定，不按名次**：
///       1 = 只扫到标题（一眼）／2 = 看了摘要（`/find`、`/recall`）／3 = 读了正文（`/get`）；
///   ② **只记前 10 条**：一次检索回来几十条，全记等于把整库刷一遍热度；
///   ③ **失败不影响检索本身**：回血是加成，不是主路，不能因为它把检索带崩。
pub fn record_sightings(
    db: &Connection,
    ids: &[i64],
    depth: i64,
    now: i64,
    cfg: &LifecycleCfg,
    session: Option<&str>,
) {
    for &id in ids.iter().take(10) {
        // 单条失败不影响其余（与旧 Node 的 try/catch 同义，只是范围更细）
        let _ = reinforce(db, id, depth, now, cfg, None, true, session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, body TEXT, category TEXT DEFAULT '通用',
                status TEXT DEFAULT 'active', tier TEXT DEFAULT 'dynamic',
                pinned INTEGER DEFAULT 0, importance INTEGER DEFAULT 3,
                event_kind TEXT, event_at INTEGER, indexed_at INTEGER,
                workspace_key TEXT, domain TEXT DEFAULT 'memory'
            );
            CREATE TABLE heat (
                item_id INTEGER PRIMARY KEY, heat_pct REAL, last_review INTEGER,
                review_cnt INTEGER DEFAULT 0, hits INTEGER DEFAULT 0, last_seen_depth INTEGER,
                last_seen_session TEXT
            );
            CREATE TABLE events (id INTEGER PRIMARY KEY, ts INTEGER);",
        )
        .unwrap();
        c
    }

    /// 造 n 个"有效小时"的 events（每小时的某刻一条）
    fn seed_hours(db: &Connection, base_ms: i64, n: i64) {
        for i in 0..n {
            db.execute(
                "INSERT INTO events (ts) VALUES (?1)",
                params![base_ms + i * 3600 * 1000],
            )
            .unwrap();
        }
    }

    #[test]
    fn 热度按有效小时衰减() {
        let cfg = LifecycleCfg::default();
        // 半衰期 90 小时 ⇒ 过 90 小时剩一半
        let half = decayed_pct(Some(100.0), 90, cfg.half_life_hours);
        assert!((half - 50.0).abs() < 0.01, "过 90 有效小时应当剩 50%，实际 {half}");

        // 0 小时不衰减
        assert_eq!(decayed_pct(Some(100.0), 0, 90.0), 100.0);

        // 没有热度记录时按初值算（不是 0）——
        // ⚠️ 若当 0 处理，所有新条目一入库就等于"已经凉透"，立刻被沉。
        assert_eq!(decayed_pct(None, 0, 90.0), 100.0);
    }

    #[test]
    fn 有效小时只算有记录的那些() {
        let db = memdb();
        let base = chrono::Local::now().timestamp_millis() - 10 * 3600 * 1000;
        // 只造 3 个有效小时，但墙钟过了 10 小时
        seed_hours(&db, base, 3);
        let marks = active_hour_marks(&db);
        assert_eq!(marks.len(), 3, "应当只有 3 个有效小时");

        // ⚠️ `from` 必须**早于**第一个 mark，否则第一小时不算数 ——
        //    判据是 `mark <= from` 的不计。第一版把 from 设成 `base - 1000`，
        //    而 mark 是那一小时的**整点零点**（可能早于 base），
        //    于是第一个 mark 落在 from 之前、被正确地排除了，我却断言它该算。
        //    这是测试写错，不是实现错。
        let from = *marks.first().unwrap() - 1;
        let to = base + 10 * 3600 * 1000;
        let h = effective_hours_between(&marks, from, to);
        assert_eq!(h, 3, "墙钟 10 小时、有效 3 小时，应当算 3（实际 {h}）");
    }

    #[test]
    fn 有效小时边界是左闭右开() {
        let db = memdb();
        let base = chrono::Local::now().timestamp_millis();
        seed_hours(&db, base, 2);
        let marks = active_hour_marks(&db);
        // 同一时刻起止 ⇒ 0
        assert_eq!(effective_hours_between(&marks, base, base), 0);
        // 倒着算 ⇒ 0（不能出负数）
        assert_eq!(effective_hours_between(&marks, base + 9999, base), 0);
    }

    #[test]
    fn 竞争档凉了才进缓冲() {
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        // 热度 100，刚结算过 ⇒ 不掉 ⇒ 该留 dynamic
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at) VALUES (1,'热的','pool',?1)",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO heat (item_id,heat_pct,last_review) VALUES (1,100,?1)",
            params![now],
        )
        .unwrap();

        let cfg = LifecycleCfg::default();
        let plan = scan(&db, now, &cfg);
        assert!(
            plan.to_buffer.is_empty(),
            "热度满的条目不该被沉：{:?}",
            plan.to_buffer
        );

        // 把 last_review 挪到很久以前，并造出足够的有效小时
        //
        // ⚠️ 顺序很重要：`last_review` 必须落在那些事件**之前**，
        //    这样"从上次结算到现在"这段区间才覆盖到它们。
        //    第一版先设了 last_review=now（当前时刻），事件却在 now 之前 500 小时，
        //    于是区间是 [now, now] ⇒ 过 0 小时 ⇒ 永远不衰减 ⇒ 测试红在一个假前提上。
        db.execute(
            "UPDATE heat SET last_review = ?1 WHERE item_id = 1",
            params![now - 600 * 3600 * 1000],
        )
        .unwrap();
        seed_hours(&db, now - 500 * 3600 * 1000, 500);
        let marks = active_hour_marks(&db);
        let lr: i64 = db
            .query_row("SELECT last_review FROM heat WHERE item_id=1", [], |r| r.get(0))
            .unwrap();
        let hours = effective_hours_between(&marks, lr, now);
        eprintln!("诊断：marks={} 条，hours={hours}", marks.len());
        assert!(
            hours > 0,
            "造了 500 个有效小时，却算出 {hours} —— 有效小时没生效，后面的断言没意义"
        );

        let plan2 = scan(&db, now, &cfg);
        eprintln!("诊断：plan2.to_buffer={:?}", plan2.to_buffer);
        assert_eq!(plan2.to_buffer.len(), 1, "凉透了应当沉进 buffer：{:?}", plan2.to_buffer);
    }

    #[test]
    fn 静态层永不进缓冲() {
        // ⚠️ 这条是"吃下去又吐出来"那个 bug 的判据：
        //    静态层（event_kind 为空）是已消化的成品，只能在 hot/cold 之间走。
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        seed_hours(&db, now - 500 * 3600 * 1000, 500);
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at,importance) VALUES (1,'静态的',NULL,?1,5)",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO heat (item_id,heat_pct,last_review) VALUES (1,100,?1)",
            params![now - 500 * 3600 * 1000],
        )
        .unwrap();

        let plan = scan(&db, now, &LifecycleCfg::default());
        assert!(plan.to_buffer.is_empty(), "静态层进了缓冲区：{:?}", plan.to_buffer);
    }

    #[test]
    fn 重要度高的不许进冷() {
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        seed_hours(&db, now - 2000 * 3600 * 1000, 2000);

        // 重要度 5 的静态条目，热度掉到底
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at,importance,tier) VALUES (1,'重要的',NULL,?1,5,'hot')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO heat (item_id,heat_pct,last_review) VALUES (1,100,?1)",
            params![now - 2000 * 3600 * 1000],
        )
        .unwrap();

        let plan = scan(&db, now, &LifecycleCfg::default());
        assert!(
            plan.to_cold.is_empty(),
            "重要度 5 的进了冷宫：{:?}",
            plan.to_cold
        );
    }

    #[test]
    fn 同会话不重复回血() {
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at) VALUES (1,'t','pool',?1)",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO heat (item_id,heat_pct,last_review,review_cnt) VALUES (1,50,?1,5)",
            params![now - 1000],
        )
        .unwrap();

        let r = reinforce(&db, 1, 3, now, &LifecycleCfg::default(), None, true, None);
        assert_eq!(r["sameSession"], true, "同一会话内应当只刷新时间：{r}");

        // review_cnt 不该被加
        let cnt: i64 = db
            .query_row("SELECT review_cnt FROM heat WHERE item_id=1", [], |x| x.get(0))
            .unwrap();
        assert_eq!(cnt, 5, "同会话却把计数加了：{cnt}");
    }

    #[test]
    fn 回血封顶一百一() {
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        seed_hours(&db, now - 50 * 3600 * 1000, 50);
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at,tier) VALUES (1,'t','pool',?1,'hot')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO heat (item_id,heat_pct,last_review) VALUES (1,100,?1)",
            params![now - 50 * 3600 * 1000],
        )
        .unwrap();

        // depth=3 读正文 ⇒ 回满到上限 110
        let r = reinforce(&db, 1, 3, now, &LifecycleCfg::default(), None, true, None);
        let after = r["pctAfter"].as_f64().unwrap_or(0.0);
        assert!(after <= 110.0, "热度超过上限了：{after}");
        assert!(after >= 100.0, "读正文应当回血：{after}");
    }

    #[test]
    fn 竞争档固定加点不补满() {
        // ⚠️ 这条防的是"池子条目被搜一次就跳到 100、组内区分度清零"。
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        seed_hours(&db, now - 20 * 3600 * 1000, 20);
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at) VALUES (1,'t','pool',?1)",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO heat (item_id,heat_pct,last_review) VALUES (1,60,?1)",
            params![now - 20 * 3600 * 1000],
        )
        .unwrap();

        let before: f64 = db
            .query_row("SELECT heat_pct FROM heat WHERE item_id=1", [], |r| r.get(0))
            .unwrap();
        let r = reinforce(&db, 1, 2, now, &LifecycleCfg::default(), Some(5.0), false, None);
        let after = r["pctAfter"].as_f64().unwrap_or(0.0);
        assert!(
            after < 100.0,
            "竞争档用 healDelta 时不该补满到 100（before={before}, after={after}）"
        );
    }

    #[test]
    fn 沉下去可以回血升回来() {
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        seed_hours(&db, now - 20 * 3600 * 1000, 20);
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at,tier) VALUES (1,'t','pool',?1,'buffer')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO heat (item_id,heat_pct,last_review) VALUES (1,30,?1)",
            params![now - 20 * 3600 * 1000],
        )
        .unwrap();

        let r = reinforce(&db, 1, 3, now, &LifecycleCfg::default(), None, true, None);
        assert_eq!(r["promoted"], true, "回血后应当升级：{r}");
        let tier: String = db
            .query_row("SELECT tier FROM items WHERE id=1", [], |x| x.get(0))
            .unwrap();
        assert_eq!(tier, "dynamic", "buffer 应当升到 dynamic，实际 {tier}");
    }

    #[test]
    fn 记住最后一次看见的会话() {
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        seed_hours(&db, now - 20 * 3600 * 1000, 20);
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at) VALUES (1,'t','pool',?1)",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO heat (item_id,heat_pct,last_review) VALUES (1,40,?1)",
            params![now - 20 * 3600 * 1000],
        )
        .unwrap();

        // 首次看见：写入会话标识
        reinforce(&db, 1, 2, now, &LifecycleCfg::default(), None, true, Some("sess-A"));
        let got: Option<String> = db
            .query_row("SELECT last_seen_session FROM heat WHERE item_id=1", [], |x| x.get(0))
            .unwrap();
        assert_eq!(got.as_deref(), Some("sess-A"));

        // 带 session 的同会话重复看见：仍然记下最后的会话（同会话分支也要写）
        reinforce(&db, 1, 2, now + 1000, &LifecycleCfg::default(), None, true, Some("sess-B"));
        let got: Option<String> = db
            .query_row("SELECT last_seen_session FROM heat WHERE item_id=1", [], |x| x.get(0))
            .unwrap();
        assert_eq!(got.as_deref(), Some("sess-B"), "同会话分支也要更新 last_seen_session");

        // session=None 不覆盖：没传会话的调用（旧调用方）不能把已知会话抹掉
        seed_hours(&db, now + 30 * 3600 * 1000, 20);
        reinforce(&db, 1, 2, now + 31 * 3600 * 1000, &LifecycleCfg::default(), None, true, None);
        let got: Option<String> = db
            .query_row("SELECT last_seen_session FROM heat WHERE item_id=1", [], |x| x.get(0))
            .unwrap();
        assert_eq!(got.as_deref(), Some("sess-B"), "session=None 不应覆盖已记录的会话");
    }

    #[test]
    fn 提炼纸条的分子只数竞争档() {
        // ⚠️⚠️ `belowSink` 是"该提炼了"的判据，它的分子有三个必须的过滤，
        //    每一个都对应旧 Node 修过的一个真 bug：
        //
        //    ① 必须排除永久层（pinned）—— 永久层钉死的，永远不会"该被提炼"，
        //       算进去会把红线条目混进提炼任务包（实测 pinned 的都在 low 区，一沉就误判）；
        //    ② 必须排除静态层（event_kind 为空）—— 静态层永远不进缓冲区，
        //       算进去会让纸条**永远报警**，但取料口一条也取不到；
        //    ③ 必须只数 domain='memory' —— `realtime_sunk` 认这个域，
        //       两边不加同一个过滤就会差一条（库里确实躺着 domain='handover' 的历史遗留）。
        //
        //    少了任何一个，数字就会偏大，而"偏大"的表现是"老提醒该提炼但没料"。
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        seed_hours(&db, now - 2000 * 3600 * 1000, 2000);

        // 四条都掉到 5% 以下，但只有第 1 条该被数进去
        // 1) 竞争档、未钉、memory ⇒ 应当数
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at,domain) VALUES (1,'该数的','pool',?1,'memory')",
            params![now],
        )
        .unwrap();
        // 2) 钉死的
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at,domain,pinned) VALUES (2,'钉死的','pool',?1,'memory',1)",
            params![now],
        )
        .unwrap();
        // 3) 静态层（event_kind 为空）
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at,domain) VALUES (3,'静态的',NULL,?1,'memory')",
            params![now],
        )
        .unwrap();
        // 4) 交接域的历史遗留
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at,domain) VALUES (4,'交接的','pool',?1,'handover')",
            params![now],
        )
        .unwrap();

        for id in 1..=4 {
            db.execute(
                "INSERT INTO heat (item_id,heat_pct,last_review) VALUES (?1,100,?2)",
                params![id, now - 2000 * 3600 * 1000],
            )
            .unwrap();
        }

        let plan = scan(&db, now, &LifecycleCfg::default());
        assert_eq!(
            plan.below_sink, 1,
            "belowSink 只该数第 1 条（竞争档+未钉+memory），实际数了 {}",
            plan.below_sink
        );
    }

    #[test]
    fn 永久层不动() {
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        seed_hours(&db, now - 2000 * 3600 * 1000, 2000);
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at,pinned) VALUES (1,'钉死的','pool',?1,1)",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO heat (item_id,heat_pct,last_review) VALUES (1,5,?1)",
            params![now - 2000 * 3600 * 1000],
        )
        .unwrap();

        let plan = scan(&db, now, &LifecycleCfg::default());
        let all: Vec<i64> = plan
            .to_dynamic
            .iter()
            .chain(&plan.to_buffer)
            .chain(&plan.to_hot)
            .chain(&plan.to_cold)
            .map(|x| x.id)
            .collect();
        assert!(all.is_empty(), "钉死的条目被移动了：{all:?}");
    }

    #[test]
    fn 暂停时只算不落库() {
        let db = memdb();
        let now = chrono::Local::now().timestamp_millis();
        seed_hours(&db, now - 500 * 3600 * 1000, 500);
        db.execute(
            "INSERT INTO items (id,title,event_kind,indexed_at,tier) VALUES (1,'t','pool',?1,'dynamic')",
            params![now],
        )
        .unwrap();
        db.execute(
            "INSERT INTO heat (item_id,heat_pct,last_review) VALUES (1,100,?1)",
            params![now - 500 * 3600 * 1000],
        )
        .unwrap();

        let mut cfg = LifecycleCfg::default();
        cfg.paused = true;
        let r = tick(&db, now, &cfg);
        // plan 照出（说明"本该移动"）
        assert!(
            r["plan"]["pending"]["buffer"].as_u64().unwrap_or(0) > 0,
            "暂停时也该报出待移动数：{r}"
        );
        // 但一条都不该动
        let tier: String = db
            .query_row("SELECT tier FROM items WHERE id=1", [], |x| x.get(0))
            .unwrap();
        assert_eq!(tier, "dynamic", "暂停时不该落库，实际变成了 {tier}");
        assert_eq!(r["moved"]["toBuffer"].as_u64(), Some(0));
    }
}
