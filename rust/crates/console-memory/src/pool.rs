use chrono::{Local, Utc};
use rand::Rng;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub const POOL_CATEGORY: &str = "竞争档";
pub const WS_ANY: &str = "通用";
pub const POOL_HEAL_DELTA: f64 = 3.0;
pub const POOL_INIT_ANY: f64 = 70.0;
pub const POOL_INIT_FALLBACK: f64 = 60.0;

// ── 来源空间（sourceSpace）──────────────────────────────────────────────
//
// 蓝图 §一.6：花园会话记忆时，后端**自动**打「来自 VR 空间」标签，AI 不用自己填。
//
// 契约（console-mcp 那边按这个发请求）：
//   · HTTP 字段名：`sourceSpace`（POST /pool 的 JSON body 里，可选）
//   · 取值：`"vr-garden"` ＝ 当前会话在 VR 花园专用工作区（大小写、首尾空格不敏感）
//   · 不传 / 传 null ⇒ 完全等于改动前的普通写入（返回形状一个字节都不变）
//
// 为什么取值是英文小写短横线：它是**机器判据**（统计、筛选、将来多空间扩展），
// 跟 `event_kind`（rule/pitfall/...）同一种风格；给人看的中文只出现在
// `spaceLabel` 这个派生字段里，不落库 —— 中文落库将来改文案就得批量迁移。
pub const SPACE_VR_GARDEN: &str = "vr-garden";

/// 空间 → 中文标签（给人看的派生字段，**不落库**）。
///
/// 纯查表：`norm_source_space` 已经把未登记的取值挡在写入口外，
/// 所以这里落不到 `_` 分支；留着 `_ => None` 是为了将来扩展空间时
/// 不因为漏登记而 panic。
pub fn space_label(space: &str) -> Option<&'static str> {
    match space {
        SPACE_VR_GARDEN => Some("来自 VR 空间"),
        _ => None,
    }
}

/// 规范化 + 校验来源空间。返回 `Ok(None)` ＝ 没标记（普通写入）。
///
/// ⚠️ 认不出的取值**直接报错**，不静默丢弃：调用方（console-mcp）拼错成
///    `vr_garden` / `VRGarden` 时，如果后端悄悄按"没标记"处理，
///    结果是「标签丢了但接口 ok:true」—— 那种假成功比 400 更难查。
///    这条校验只在**传了** `sourceSpace` 时才生效，不带标记的老调用方一点不受影响。
pub fn norm_source_space(raw: Option<&str>) -> Result<Option<&'static str>, String> {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let low = v.to_lowercase();
    match low.as_str() {
        SPACE_VR_GARDEN => Ok(Some(SPACE_VR_GARDEN)),
        _ => Err(format!(
            "sourceSpace 只认已知空间：vr-garden＝VR 花园专用工作区。收到「{v}」"
        )),
    }
}

/// 把来源标记写进一个 item 的 JSON。
///
/// ⚠️⚠️ **只在真有标记时才插入字段** —— 老条目（`source_space` 为 NULL）的返回
///    必须与改动前逐字段一致。加一个恒存在的 `"sourceSpace": null`
///    看着无害，但前端如果按 `'sourceSpace' in obj` 判断就会把所有老条目当成
///    "有来源但空值"，导出/分栏逻辑会跟着变。
pub fn attach_space(obj: &mut Value, space: Option<&str>) {
    let Some(raw) = space.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let Some(map) = obj.as_object_mut() else { return };
    map.insert("sourceSpace".into(), json!(raw));
    if let Some(label) = space_label(raw) {
        map.insert("spaceLabel".into(), json!(label));
    }
}

/// 从库行里读 `source_space`（老库/老行是 NULL ⇒ None）。
/// 写成小工具是为了避免各处 `r.get::<_, Option<String>>(n)` 的索引错位。
pub fn space_of_row(space: Option<String>) -> Option<String> {
    space.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// 这个库里 `items` 到底有没有 `source_space` 列。
///
/// ⚠️ 为什么需要这一问：正常路径下 `open_sqlite` 的迁移一定会补上这一列，
///    但本仓库有若干单元测试/工具是拿"极简 items 表"（手搓 `CREATE TABLE items
///    (id,title,...)`）跑的，直接 `SELECT source_space` 会让那些库整条接口
///    报 `no such column` —— 那等于把一个可选功能做成了硬依赖。
///    读接口不该因为"这个库还没迁移"就整条挂掉，所以缺列时退化成查 `NULL`
///    （语义正好是"没有来源标记"）。
pub fn has_source_space(db: &Connection) -> bool {
    db.prepare("PRAGMA table_info(items)")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| r.get::<_, String>(1))
                .ok()
                .map(|it| it.flatten().any(|c| c == "source_space"))
        })
        .unwrap_or(false)
}

/// 直接拼进 SELECT 的列表达式：有列就查列，没列就给 `NULL`。
///
/// 四个读路径（`/pool`、`/recall`+`/find`、`/get`、`/list`）共用这一个判据，
/// 免得哪天再补一条读路径时忘了兜底、只在极简库上炸。
pub fn space_col(db: &Connection) -> &'static str {
    if has_source_space(db) {
        "source_space"
    } else {
        "NULL"
    }
}

pub fn norm_workspace(raw: &str) -> String {
    let v = raw.trim();
    if v.is_empty() {
        return String::new();
    }
    if matches!(v, "通用" | "全球" | "global" | "*") {
        return WS_ANY.to_string();
    }
    let mut s = v.replace('\\', "/");
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    s.to_lowercase()
}

pub fn norm_kind(raw: &str) -> Option<&'static str> {
    match raw.trim().to_lowercase().as_str() {
        "rule" | "规则" => Some("rule"),
        "pitfall" | "坑" => Some("pitfall"),
        "fact" | "事实" => Some("fact"),
        "todo" | "待办" => Some("todo"),
        "work" | "干活" => Some("work"),
        "said" | "他说过的话" => Some("said"),
        _ => None,
    }
}

pub fn pool_init_pct(ws: &str) -> f64 {
    if ws == WS_ANY {
        POOL_INIT_ANY
    } else {
        POOL_INIT_FALLBACK
    }
}

fn ensure_pool_category(db: &Connection) {
    let has: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM categories WHERE name = ?",
            params![POOL_CATEGORY],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has == 0 {
        let _ = db.execute(
            "INSERT INTO categories (name, description, created_at) VALUES (?,?,?)",
            params![
                POOL_CATEGORY,
                "竞争档：短期记忆池（工作区＋事件类别＋正文，无标题）",
                Utc::now().timestamp_millis()
            ],
        );
    }
}

/// Write a short-term competing pool entry.
/// CRITICAL: `author_id` and `author_name` MUST come ONLY from HTTP identity headers, NEVER from body!
///
/// ⚠️ 2026-12-13 加 `source_space`：可选来源标记（`Some("vr-garden")` ＝ 来自 VR 花园）。
///    为 None 时**行为与改动前完全一致**：不写 `source_space` 列（保持 NULL）、
///    回执 JSON 不多一个字段。带标记时才在回执里多给 `sourceSpace` / `spaceLabel`，
///    并且**仍然**按原来那套写 items + heat，`kind`、`scope`、读取权限一律不动
///    —— 蓝图要求花园条目「依然能被普通查询读到」，所以这里不做任何隔离。
#[allow(clippy::too_many_arguments)]
pub fn pool_write(
    db: &Connection,
    workspace: &str,
    kind: &str,
    body: &str,
    by: &str,
    dry_run: bool,
    author_id: Option<&str>,
    author_name: Option<&str>,
    source_space: Option<&str>,
) -> Value {
    let ws = norm_workspace(workspace);
    let Some(k) = norm_kind(kind) else {
        return json!({
            "ok": false,
            "error": "事件类别必填且必须是六种之一。可选：rule=规则、pitfall=坑、fact=事实、todo=待办、work=干活、said=他说过的话"
        });
    };
    if ws.is_empty() {
        return json!({ "ok": false, "error": "工作区来源必填（跨工作区通用的写「通用」）" });
    }
    let text = body.trim();
    if text.is_empty() {
        return json!({ "ok": false, "error": "正文必填：竞争档没有标题，正文就是这条记忆的全部内容" });
    }

    let now_ms = Utc::now().timestamp_millis();
    let today = Local::now().format("%Y-%m-%d").to_string();
    let rnd: u32 = rand::thread_rng().gen();
    let rel = format!("pool://{ws}/{k}/{now_ms}-{rnd:08x}");
    let summary_head: String = text.chars().take(60).collect();
    let scope = if ws == WS_ANY { "user-global" } else { "workspace" };
    let aid = author_id.filter(|s| !s.is_empty());
    let aname = author_name.filter(|s| !s.is_empty());
    // 来源空间：None ⇒ 照旧写 NULL（老行为）；Some(vr-garden) ⇒ 这一列带上值。
    // ⚠️ 认不出的取值在这里**如实报错**而不是悄悄降级成"没标记"：
    //    pool_write 是公开函数（http_api 和测试都直接调），
    //    HTTP 层虽然也校验一次，但这一层再拦一次才不会被别的调用方绕过。
    let space = match norm_source_space(source_space) {
        Ok(v) => v,
        Err(e) => return json!({ "ok": false, "error": e }),
    };

    if dry_run {
        let mut out = json!({
            "ok": true,
            "dryRun": true,
            "workspace": ws,
            "kind": k,
            "body": text,
            "authorId": aid,
            "authorName": aname,
        });
        // ⚠️ dryRun 也要如实回显标记：试跑的意义就是让调用方先看"真写下去会是什么"。
        //    不带标记时这里不插字段，回执与改动前一致。
        attach_space(&mut out, space);
        return out;
    }

    ensure_pool_category(db);
    // ⚠️ 带标记写但库里还没这一列 ⇒ 如实报错，**不许**静默降级成普通写入。
    //    正常路径碰不到（`open_sqlite` 的迁移一定补列），但 `pool_write` 是公开函数，
    //    被拿去过"极简 items 表"时如果不拦，SQLite 会回一句 `no such column`，
    //    调用方看到的是数据库报错而不是"你的库需要迁移"，排查方向就偏了。
    if space.is_some() && !has_source_space(db) {
        return json!({
            "ok": false,
            "error": "这个库的 items 表还没有 source_space 列（需要用新版 open_sqlite 打开一次完成迁移）"
        });
    }
    // ⚠️ 两条 INSERT 分开写，不用同一条 SQL 里 `COALESCE(?,'')` 糊过去：
    //    `source_space` 的语义是「NULL ＝ 没标记」，如果普通写入也显式写空串，
    //    库里就会混进 '' 与 NULL 两种"空"，将来 `WHERE source_space IS NULL` 会漏行。
    let tx_res: Result<(i64, f64), rusqlite::Error> = (|| {
        db.execute_batch("BEGIN IMMEDIATE")?;
        if let Some(sp) = space {
            db.execute(
                "INSERT INTO items (rel, title, category, tag, mtime, body, indexed_at, summary_head, status, version, source, track, scope, workspace_key, domain, importance, tier, inject_kind, origin, event_kind, event_at, author_id, author_name, source_space)
                 VALUES (?,'',?,'常规',?,?,?,?,'active',1,?,'agent',?,?,'memory',3,'dynamic','none','pool',?,?,?,?,?)",
                params![
                    rel, POOL_CATEGORY, today, text, now_ms, summary_head, by, scope, ws, k, now_ms, aid, aname, sp
                ],
            )?;
        } else {
            db.execute(
                "INSERT INTO items (rel, title, category, tag, mtime, body, indexed_at, summary_head, status, version, source, track, scope, workspace_key, domain, importance, tier, inject_kind, origin, event_kind, event_at, author_id, author_name)
                 VALUES (?,'',?,'常规',?,?,?,?,'active',1,?,'agent',?,?,'memory',3,'dynamic','none','pool',?,?,?,?)",
                params![
                    rel, POOL_CATEGORY, today, text, now_ms, summary_head, by, scope, ws, k, now_ms, aid, aname
                ],
            )?;
        }
        let id = db.last_insert_rowid();
        let init_heat = pool_init_pct(&ws);
        db.execute(
            "INSERT OR REPLACE INTO heat (item_id, stability, difficulty, heat_pct, last_review, review_cnt, hits)
             VALUES (?, 1.0, 5.0, ?, ?, 0, 0)",
            params![id, init_heat, now_ms],
        )?;
        db.execute_batch("COMMIT")?;
        Ok((id, init_heat))
    })();
    match tx_res {
        Ok((id, init_heat)) => {
            let mut out = json!({
                "ok": true,
                "id": id,
                "workspace": ws,
                "kind": k,
                "heatPct": init_heat,
                "authorId": aid,
                "authorName": aname,
            });
            // 只在带标记时补 sourceSpace / spaceLabel；普通写入的字段集合与原来逐字一致。
            attach_space(&mut out, space);
            out
        }
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            json!({ "ok": false, "error": e.to_string() })
        }
    }
}

pub fn pool_search(
    db: &Connection,
    workspace: Option<&str>,
    kind: Option<&str>,
    q: Option<&str>,
    limit: usize,
    half_life_hours: f64,
) -> Value {
    let ws = workspace.map(norm_workspace).filter(|s| !s.is_empty());
    let k = kind.and_then(norm_kind);
    let q_low = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    // ⚠️ 2026-12-09 放开：原先 clamp(1,200) 把竞争档截到 200 条，而库里实测有 447 条
    //    ⇒ 有 247 条前端根本拿不到、页面上看不到。老大要求「后端有多少前端就显示多少，
    //    不要假数据或没显示全」，所以这里不再截断：limit 只作为「至少 1 条」的下限，
    //    上限交给调用方（前端不传就全给）。
    let lim = limit.max(1);

    // ⚠️ 2026-12-09 改：原先的 SQL 硬写 `COALESCE(h.heat_pct,60.0) >= 30.0` ——
    //    ① 阈值写死 30，老大在设置里调「沉降红线」对 /pool 完全无效；
    //    ② 用的是静态 heat_pct，而「凉没凉」要看实时衰减值（lifecycle.rs 的 SunkRow
    //       注释：直接写 heat_pct < sinkPct 恒回 0 条，实测全库 heat_pct 最小 40）。
    //    结果就是前端「红线警示区」一条都列不出来。
    //    现在改用 pool_rows_realtime：全量返回 + 实时热度，阈值切分交给前端
    //    （前端本来就按 runtimeMetrics.sinkPct 自己分 highHeatPool / lowHeatPool）。
    let now = Utc::now().timestamp_millis();
    let rows = crate::lifecycle::pool_rows_realtime(db, now, half_life_hours);

    let mut out = Vec::new();
    for (id, r_ws, r_kind, event_at, body, mtime, aid, aname, heat, space) in rows {
        if let Some(ref want_ws) = ws {
            if &r_ws != want_ws && r_ws != WS_ANY {
                continue;
            }
        }
        if let Some(want_k) = k {
            if r_kind != want_k {
                continue;
            }
        }
        if let Some(ref needle) = q_low {
            if !body.to_lowercase().contains(needle) {
                continue;
            }
        }
        let _ = db.execute(
            "UPDATE heat SET heat_pct = MIN(100.0, COALESCE(heat_pct, 60.0) + ?) WHERE item_id = ?",
            params![POOL_HEAL_DELTA, id],
        );
        let mut item = json!({
            "id": id,
            "workspace": r_ws,
            "kind": r_kind,
            "eventAt": event_at,
            "body": body,
            "mtime": mtime,
            "authorId": aid,
            "authorName": aname,
            "heatPct": heat,
        });
        // ⚠️ 只有真有来源标记时才补 `sourceSpace` / `spaceLabel` 两个字段。
        //    老条目（改动前写的）读出来还是原来那 9 个字段 —— 前端/CLI 的
        //    字段遍历、导出模板都不用跟着改。这也是"两种条目双向可读"的落地方式：
        //    VR 条目在同一个 /pool 列表里、同一个过滤条件下出现，只是多带一个标签，
        //    **没有任何按来源的过滤或隔离**（蓝图：不改读取权限）。
        let sp = space_of_row(space);
        attach_space(&mut item, sp.as_deref());
        out.push(item);
        if out.len() >= lim {
            break;
        }
    }
    json!({ "ok": true, "count": out.len(), "items": out })
}

pub fn pool_stats(db: &Connection) -> Value {
    let total: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM items WHERE status='active' AND event_kind IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    json!({ "ok": true, "total": total })
}
