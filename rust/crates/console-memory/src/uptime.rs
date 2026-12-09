//! 里程：后端**真在跑**的时间（不是墙钟）。
//!
//! ⚠️ 2026-12-06 新增。正本＝旧 Node `lib/protocol/uptime.mjs`。
//!
//! 为什么要有它（用户 2026-11-03 定的）：「里程＝后端真在跑的时间；关了就停、
//! 再开接着涨。**墙钟不参与沉降**」。
//! 那条规矩是沉降机制的基础：热度按「有效小时」掉，而有效小时来自 events，
//! 所以「后端没跑的那段时间」不该让记忆变凉 —— 而里程就是那个"服务确实活过多久"的凭证
//! （可以拿来交叉核对：里程涨了 100 小时，就不可能有 500 个有效小时）。

use rusqlite::{params, Connection};
use serde_json::{json, Value};

/// 里程的起点（2026-09-26 00:00 UTC）。前端用它算"服务活了多久"。
pub const EPOCH_START_MS: i64 = 1_790_380_800_000;
/// 心跳间隔：60 秒
pub const BEAT_MS: i64 = 60 * 1000;
/// 单次心跳增量上限（2026-12-09）：正常间隔 60s，留 5 个间隔吸收调度抖动。
/// 超过这个值的空档视为「服务停了」，不计入里程。
pub const MAX_BEAT_DELTA_MS: i64 = BEAT_MS * 5;

/// 读 `service` 表那一行。
///
/// ⚠️ 真实表结构（生产库 `sqlite_master` 实测）：
///    `service(id, first_started_at, uptime_total_ms, started_at, last_beat_at)`
///    —— 起点那列叫 `first_started_at`，**不是** `epoch_start_ms`。
fn row(db: &Connection) -> Option<(i64, Option<i64>, Option<i64>)> {
    db.query_row(
        "SELECT COALESCE(uptime_total_ms,0), last_beat_at, started_at FROM service WHERE id = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .ok()
}

/// 确保 `service` 表里有那一行（**不动已有数据**）
pub fn ensure(db: &Connection, now: i64) -> Option<(i64, Option<i64>, Option<i64>)> {
    if let Some(r) = row(db) {
        return Some(r);
    }
    // ⚠️ `INSERT OR IGNORE` 而不是先查再插：并发下两个人同时查都会说"没有"，
    //    然后一个人插成功、另一个撞主键。IGNORE 让它静默跳过。
    //
    // ⚠️ 列名是 `first_started_at`（不是 `epoch_start_ms`）—— 生产库实测。
    let _ = db.execute(
        "INSERT OR IGNORE INTO service (id, first_started_at, uptime_total_ms, started_at, last_beat_at)
         VALUES (1, ?1, 0, ?2, ?2)",
        params![EPOCH_START_MS, now],
    );
    row(db)
}

/// 心跳：把「上次心跳到现在」的增量加进累计里程。
///
/// ⚠️ 增量用 `max(0, now - last)`：时钟回拨（NTP 校正、手动改时间）会得到负数，
///    加进去就是把里程减掉，那是错的。
pub fn beat(db: &Connection, now: i64) -> Value {
    let Some((total, last_beat, _)) = row(db) else {
        let _ = ensure(db, now);
        return json!({ "added": 0, "total": 0 });
    };
    let last = last_beat.unwrap_or(now);
    let raw_delta = (now - last).max(0);
    // 2026-12-09 补上限：超过 MAX_BEAT_DELTA_MS 的部分视为停机，不计入里程
    // （原先不封顶 ⇒ 停机 N 天后重启，第一次心跳把 N 天空档一次性算进里程，
    //   跟本文件头「里程＝后端真在跑的时间；关了就停」直接矛盾。
    //   实测 12-09 重启时 last_beat 还停在 12-06，会凭空多出 2.5 天。）
    let delta = raw_delta.min(MAX_BEAT_DELTA_MS);
    let _ = db.execute(
        "UPDATE service SET uptime_total_ms = COALESCE(uptime_total_ms,0) + ?1, last_beat_at = ?2 WHERE id = 1",
        params![delta, now],
    );
    json!({ "added": delta, "total": total + delta })
}

/// 读当前里程（ms）
pub fn uptime(db: &Connection) -> i64 {
    row(db).map(|(t, _, _)| t).unwrap_or(0)
}

/// `/uptime` 路由的完整回执。
pub fn uptime_payload(db: &Connection) -> Value {
    let u = uptime(db);
    let (_, last_beat, started) = row(db).unwrap_or((0, None, None));
    json!({
        "ok": true,
        "uptimeMs": u,
        "uptimeHours": ((u as f64 / 3_600_000.0) * 100.0).round() / 100.0,
        "epoch": EPOCH_START_MS,
        "startedAt": started,
        "lastBeatAt": last_beat,
        "note": "里程＝后端真在跑的时间；关了就停、再开接着涨。墙钟不参与沉降",
    })
}

/// 后台心跳任务：每 60 秒把增量记进里程。
///
/// ⚠️ 与旧 Node 的 `setInterval` 同义。心跳失败不该影响服务
///    （表被锁、磁盘满都可能），所以错误吞掉只记不抛。
pub async fn run_heartbeat(db: std::sync::Arc<std::sync::Mutex<Connection>>) {
    let mut ticker =
        tokio::time::interval(std::time::Duration::from_millis(BEAT_MS as u64));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let now = chrono::Utc::now().timestamp_millis();
        if let Ok(g) = db.lock() {
            let _ = ensure(&g, now);
            let _ = beat(&g, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        // ⚠️ 表结构照**生产库实测**的来（列名 `first_started_at`），
        //    不然测试过了、真库上跑却报 no such column。
        c.execute_batch(
            "CREATE TABLE service (
                id               INTEGER PRIMARY KEY CHECK (id = 1),
                first_started_at INTEGER NOT NULL,
                uptime_total_ms  INTEGER NOT NULL DEFAULT 0,
                started_at       INTEGER,
                last_beat_at     INTEGER
            );",
        )
        .unwrap();
        c
    }

    #[test]
    fn 首次心跳会建行() {
        let db = memdb();
        let now = 1_800_000_000_000i64;
        ensure(&db, now);
        let r = row(&db).expect("应当建出 service 行");
        assert_eq!(r.0, 0, "初始里程应当是 0");
        assert_eq!(r.2, Some(now), "started_at 应当记下来");
    }

    #[test]
    fn 心跳累加增量() {
        let db = memdb();
        let t0 = 1_800_000_000_000i64;
        ensure(&db, t0);
        // 过 10 秒再心跳 ⇒ 里程 +10000
        let r = beat(&db, t0 + 10_000);
        assert_eq!(r["added"].as_i64(), Some(10_000), "增量算错：{r}");
        assert_eq!(uptime(&db), 10_000);

        // 再过 5 秒
        beat(&db, t0 + 15_000);
        assert_eq!(uptime(&db), 15_000, "第二次心跳累加错了");
    }

    #[test]
    fn 时钟回拨不会把里程减掉() {
        // ⚠️ NTP 校正或手动改时间会让 now < last_beat。
        //    直接加负数等于把里程抹掉，那是错的。
        let db = memdb();
        let t0 = 1_800_000_000_000i64;
        ensure(&db, t0);
        beat(&db, t0 + 10_000);
        let before = uptime(&db);

        // 时间"倒回"到 5 秒前
        let r = beat(&db, t0 + 5_000);
        assert_eq!(r["added"].as_i64(), Some(0), "回拨时增量应当是 0：{r}");
        assert_eq!(uptime(&db), before, "里程被减掉了：{} -> {}", before, uptime(&db));
    }

    #[test]
    fn 停机后重启不把空档算进里程() {
        // ⚠️ 2026-12-09 实测的 bug：last_beat 停在 12-06，12-09 重启后第一次心跳
        //    会把 2.5 天空档一次性加进里程 —— 跟「里程＝后端真在跑的时间」矛盾。
        let db = memdb();
        let t0 = 1_800_000_000_000i64;
        ensure(&db, t0);
        beat(&db, t0 + 10_000);
        let before = uptime(&db);

        // 停机 2.5 天后重启
        let gap = 2 * 24 * 3_600_000i64 + 12 * 3_600_000i64;
        let r = beat(&db, t0 + 10_000 + gap);

        assert_eq!(
            r["added"].as_i64(),
            Some(MAX_BEAT_DELTA_MS),
            "停机空档必须被封顶：{r}"
        );
        assert_eq!(
            uptime(&db),
            before + MAX_BEAT_DELTA_MS,
            "里程凭空多了停机时间"
        );
    }

    #[test]
    fn 正常心跳间隔不受封顶影响() {
        // 反向判据：正常 60s 心跳必须全额累加，否则封顶就误伤了正常运行
        let db = memdb();
        let t0 = 1_800_000_000_000i64;
        ensure(&db, t0);
        let r = beat(&db, t0 + BEAT_MS);
        assert_eq!(r["added"].as_i64(), Some(BEAT_MS), "正常间隔被误封顶：{r}");
        assert_eq!(uptime(&db), BEAT_MS);
    }

    #[test]
    fn 重复_ensure_不动已有数据() {
        let db = memdb();
        let t0 = 1_800_000_000_000i64;
        ensure(&db, t0);
        beat(&db, t0 + 60_000);
        let before = uptime(&db);

        // 再 ensure 两次，里程不该被清零
        ensure(&db, t0 + 120_000);
        ensure(&db, t0 + 180_000);
        assert_eq!(uptime(&db), before, "ensure 把已有里程清了");
    }

    #[test]
    fn 回执字段名与正本一致() {
        // ⚠️ 字段名是契约：前端按名取值，改一个字就取不到
        let db = memdb();
        ensure(&db, 1_800_000_000_000);
        let p = uptime_payload(&db);
        for k in ["ok", "uptimeMs", "uptimeHours", "epoch", "startedAt", "lastBeatAt", "note"] {
            assert!(p.get(k).is_some(), "回执缺字段 {k}：{p}");
        }
    }
}
