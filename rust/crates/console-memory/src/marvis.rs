//! `/marvis/pack` `/marvis/status` `/marvis/result` —— Marvis 任务队列。
//!
//! 正本＝`index.mjs:2386-2404`（路由）＋ `lib/marvis.mjs`（全部逻辑）。
//!
//! 为什么这么设计（用户 2026-11-03 定，照抄正本文件头）：
//!   · 派活全自动：我写文件进 inbox 不需要人工审批，不用用户复制粘贴。
//!   · 出活有提醒：后端写完任务 → 注入块里出现一条纸条，我下次开机就知道该验收。
//!   · 执行方只做机械动作（去重/拆段/归类），抽象提炼仍归我 ——
//!     它「信文档不信事实」，不能让它写结论。
//!
//! ⚠️ 这不是"顺手能省掉"的一条：三条路由全部**读写真实文件系统**
//!    （`<MARVIS_ROOT>/{inbox,outbox,done,verify,sent}`），执行方是**另一个进程**。
//!    ⇒ 测试必须落在临时目录（`root` 可注入），否则一跑就往生产队列里塞假任务。
//!
//! ⚠️ 正本两处"怪行为"，照抄并说明：
//!   ① `outbox` / `done` 的 `count` 是**目录里所有文件数**（`.task.md`、`.jsonl`、
//!      甚至无关文件都算），而 `unverified` 是**去重后的批次名**集合。
//!      所以 `outbox.count` 可能是 `unverifiedCount` 的两倍 —— 不是 bug。
//!   ② `readResult` 只找 `<batch>.jsonl`，**不认 `<batch>.task.md`**；
//!      outbox 里那批结果如果写成了 md 就读不回来。
//!
//! ⚠️ `chars` 用的是 `String.length`（**UTF-16 码元**），不是字符数 —— 见 `js_len`。

use crate::jscompat::js_len;
use console_shared::address::address_template;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const DIRS: [&str; 5] = ["inbox", "outbox", "done", "verify", "sent"];

/// `MARVIS_ROOT`：环境变量优先，默认 `<DSH_DATA_HOME>/marvis`
///
/// ⚠️ 数据根走 `DSH_DATA_HOME`（正本 `marvis.mjs:16`），**不是** `MEM3_DATA_DIR`。
///    这是后端与执行方**共享**的目录约定，两边都按同一个变量推导 ——
///    改成 memory_dir 会让执行方找不到 inbox。
pub fn marvis_root() -> PathBuf {
    if let Ok(v) = std::env::var("MARVIS_ROOT") {
        let v = v.trim();
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    PathBuf::from(crate::remind::dsh_data_home()).join("marvis")
}

fn ensure_root(root: &Path) {
    for d in DIRS {
        let _ = std::fs::create_dir_all(root.join(d));
    }
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// `nextSeq(dir)` —— 扫 `-NNN.task.md` / `-NNN.jsonl` 里的最大序号 +1
fn next_seq(dir: &Path) -> i64 {
    let Ok(rd) = std::fs::read_dir(dir) else { return 1 };
    let mut max = 0i64;
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        // `/-(\d{3})\.(task\.md|jsonl)$/`
        let stripped = name
            .strip_suffix(".task.md")
            .or_else(|| name.strip_suffix(".jsonl"));
        if let Some(head) = stripped {
            if let Some(pos) = head.rfind('-') {
                let digits = &head[pos + 1..];
                if digits.len() == 3 && digits.chars().all(|c| c.is_ascii_digit()) {
                    if let Ok(n) = digits.parse::<i64>() {
                        max = max.max(n);
                    }
                }
            }
        }
    }
    max + 1
}

/// 任务说明书的正文（正本 `marvis.mjs:80-149` 那个大数组）
///
/// ⚠️ 逐行照抄，**包括那个 `{user}` 占位**（正本用 `addressTemplate` 换掉）。
///    所以这里也是先 `format` 三个占位、再用 `address_template` 处理 `{user}`。
fn task_markdown(data_root: &Path, name: &str, count: i64, cats: &str) -> String {
    let lines: Vec<String> = vec![
        format!("# 任务 {name}"),
        String::new(),
        format!("- 条数：**{count}**"),
        format!("- 类目：{cats}"),
        format!("- 数据：同目录 `{name}.jsonl`（一行一条，字段 srcId / category / chars / body）"),
        String::new(),
        "## 你在处理什么".to_string(),
        String::new(),
        "这些是我的**长期记忆条目**，从旧库迁移过来的，很多是\"整页文档被塞成一条\"的样子：".to_string(),
        "带 `## 标题`、带 `- **字段**：` 的 markdown 壳、或者一条里塞了三五件事。".to_string(),
        "我要把它们变成**一条只说一件事**的短条目，将来靠「工作区＋类别」两个键就能捞出来用。".to_string(),
        String::new(),
        "## 每条要做的事".to_string(),
        String::new(),
        "判断这条该怎么处理，四选一：".to_string(),
        String::new(),
        "| action | 什么时候用 | 要不要 body |".to_string(),
        "|---|---|---|".to_string(),
        "| `keep` | 这条本来就只讲一件事，格式也还行 | **要**，正文原样抄一遍（可去多余空行） |".to_string(),
        "| `split` | 一条里装了**两件以上**独立的事 | **要**，每段一行，**按原文顺序** |".to_string(),
        "| `drop` | 纯占位（`待补`／`TODO` 空壳）／与另一条完全重复 | **不给** |".to_string(),
        "| `review` | 拿不准 | 不给，另写说明 |".to_string(),
        String::new(),
        "## 拆段的具体要求".to_string(),
        String::new(),
        "1. **按\"一件事\"切**，不是按段落长度切。一段讲 A 的坑、一段讲 A 的修法 —— 这是两件事，拆。".to_string(),
        "2. 每段**必须能独立看懂**：保留它需要的上下文（比如\"这个服务\"要先说清是哪个服务）。".to_string(),
        "3. 拆完各段**按原文顺序**拼接起来，**去掉空白后必须等于原正文**。这是硬校验，我会逐字比对。".to_string(),
        "4. 每个段的 `kind` 可以不同（原来一条里既有 fact 又有 pitfall 是正常的）。".to_string(),
        "5. 段数别贪多：超过 8 段基本说明你在按小节机械切，那还不如 keep。".to_string(),
        String::new(),
        "## kind 怎么判（六选一，受控枚举）".to_string(),
        String::new(),
        "- `rule` 规则 —— 「下次照着做」：做法、纪律、口径、参数取值".to_string(),
        "- `pitfall` 坑 —— 「下次别这么做」：症状、踩到的错、错误做法".to_string(),
        "- `fact` 事实 —— 「下次要去查」：环境事实、路径、版本、端口、别人的身份".to_string(),
        "- `todo` 待办 —— 「下次接着做」：还没做完的事".to_string(),
        "- `work` 干活 —— 只留个痕：某天做了什么".to_string(),
        address_template(
            data_root,
            "- `said` 他说过的话 —— {user}确实说过的原话（**必须能在正文里找到引号内容**，别自己编）",
        ),
        String::new(),
        "⚠️ 最容易判错的两个：**做法/判据**别写成 `fact`（那是 `rule`）；**\"我踩了个坑\"**别写成 `rule`（那是 `pitfall`）。".to_string(),
        String::new(),
        "## workspace 怎么填".to_string(),
        String::new(),
        "**只能从正文里明确出现的路径推**（如 `d:/projects/xxx`、`~/work/yyy`）。".to_string(),
        "推不出、或者这条明显是跨项目通用的经验 ⇒ 填 `通用`。".to_string(),
        "**不许猜**：正文里一个路径都没有、又看不出属于哪个项目 ⇒ `review`。".to_string(),
        String::new(),
        "## 交回格式（一行一条 JSON，别加任何解释文字）".to_string(),
        String::new(),
        "```json".to_string(),
        "{\"srcId\": 123, \"action\": \"keep\",  \"kind\": \"pitfall\", \"workspace\": \"d:/workspace\", \"body\": \"……\"}".to_string(),
        "{\"srcId\": 456, \"action\": \"split\", \"kind\": \"fact\",    \"workspace\": \"通用\",         \"body\": \"第一段……\"}".to_string(),
        "{\"srcId\": 456, \"action\": \"split\", \"kind\": \"rule\",    \"workspace\": \"通用\",         \"body\": \"第二段……\"}".to_string(),
        "{\"srcId\": 789, \"action\": \"drop\"}".to_string(),
        "{\"srcId\": 999, \"action\": \"review\", \"reason\": \"正文没有任何路径，判不出属于哪个项目\"}".to_string(),
        "```".to_string(),
        String::new(),
        format!("写到 `../outbox/{name}.jsonl`（或 `../done/` 下同名）。review 的另写 `{name}.review.md`。"),
        "**同一个 srcId 只许一种 action**（混着来我会整批拒收）。".to_string(),
        String::new(),
        "## 四条红线（违反任一条整批作废）".to_string(),
        String::new(),
        "1. **不许改原文**：结论、数字、路径、命令、报错原文，一个字都不能动。删掉多余的 `## 标题`／`- **字段**：` 这类 markdown 壳可以。".to_string(),
        "2. **不许补写**：原文没说的话不要替我说。宁可不拆，也不许\"我觉得这里应该还有一句\"。".to_string(),
        "3. **拿不准就 `review`** —— 判错一条的代价，比留十个人工复查的大。".to_string(),
        "4. **不要动 `drop` 之外的东西**：这是只读输入＋写结果的活，别改 inbox 里的文件。".to_string(),
        String::new(),
    ];
    lines.join("\n")
}

/// `packQueued(db, opts)` 的干跑与真跑
///
/// ⚠️ 选料口径**不是**「待提炼（buffer/hot 静态层）」，而是
///    **竞争档里格式没统一的条目** —— 带 markdown 壳、超长、多段
///    （用户 2026-11-03 纠正过；粗口径实测 2459 条里 1711 条命中）。
pub fn pack_queued(
    db: &Connection,
    data_root: &Path,
    root: &Path,
    limit: Option<f64>,
    category: Option<&str>,
    dry_run: bool,
) -> Value {
    // `Math.max(1, Math.min(Number(opts.limit || 200), 400))`
    // ⚠️ `limit` 显式传 0 时 JS 的 `||` 会走 200（0 是假值）——照抄。
    let raw = match limit {
        Some(n) if n != 0.0 => n,
        _ => 200.0,
    };
    let lim = {
        let m = raw.min(400.0);
        if m.is_nan() {
            f64::NAN
        } else if m < 1.0 {
            1.0
        } else {
            m
        }
    };

    let mut where_parts = vec![
        "i.status = 'active'".to_string(),
        "i.event_kind IS NOT NULL".to_string(),
        "(i.body LIKE '%- **%' OR i.body LIKE '%## %' OR length(i.body) > 400 OR instr(i.body, char(10)) > 0)"
            .to_string(),
    ];
    let mut args: Vec<String> = Vec::new();
    if let Some(c) = category.filter(|s| !s.is_empty()) {
        where_parts.push("i.category = ?".to_string());
        args.push(c.to_string());
    }
    let sql = format!(
        "SELECT i.id, i.category, COALESCE(i.body,'') AS body
         FROM items i
         WHERE {}
         ORDER BY i.category, i.id
         LIMIT ?",
        where_parts.join(" AND ")
    );

    // ⚠️ `limit` 是 NaN / 小数时绑进 SQLite 会 `datatype mismatch`（实测），
    //    正本这里没有 try/catch 包住（`/marvis/pack` 的 catch 在路由层）⇒ 500。
    if !lim.is_finite() || lim.fract() != 0.0 {
        return json!({ "ok": false, "error": "datatype mismatch", "__sqlError": true });
    }
    let lim_i = lim as i64;

    let Ok(mut stmt) = db.prepare(&sql) else {
        return json!({ "ok": false, "error": "prepare failed", "__sqlError": true });
    };
    let rows: Vec<(i64, String, String)> = {
        let param_refs: Vec<&dyn rusqlite::ToSql> =
            args.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let mapped = stmt.query_map(
            rusqlite::params_from_iter(
                param_refs
                    .into_iter()
                    .chain(std::iter::once(&lim_i as &dyn rusqlite::ToSql)),
            ),
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1).unwrap_or(None).unwrap_or_default(),
                    r.get::<_, String>(2).unwrap_or_default(),
                ))
            },
        );
        match mapped {
            Ok(it) => it.flatten().collect(),
            Err(e) => {
                return json!({ "ok": false, "error": e.to_string(), "__sqlError": true });
            }
        }
    };

    if rows.is_empty() {
        return json!({
            "ok": false,
            "count": 0,
            "error": match category.filter(|s| !s.is_empty()) {
                Some(c) => format!("「{c}」没有待提炼的条目"),
                None => "没有待提炼的条目".to_string(),
            },
        });
    }

    let name = format!("{}-{:03}", today(), next_seq(&root.join("inbox")));

    // 每行一条 JSON，字段顺序 srcId / category / chars / body
    let mut jsonl = String::new();
    for (id, cat, body) in rows.iter() {
        // ⚠️ `chars: r.body.length` 是 **UTF-16 码元数**
        let line = json!({
            "srcId": id,
            "category": cat,
            "chars": js_len(body) as i64,
            "body": body,
        });
        jsonl.push_str(&serde_json::to_string(&line).unwrap_or_default());
        jsonl.push('\n');
    }

    // `[...new Set(rows.map(r => r.category))]` —— 按首次出现顺序去重
    let mut cats: Vec<String> = Vec::new();
    for (_, cat, _) in rows.iter() {
        if !cats.contains(cat) {
            cats.push(cat.clone());
        }
    }
    let cats_joined = cats.join("、");

    let md = task_markdown(data_root, &name, rows.len() as i64, &cats_joined);

    if dry_run {
        return json!({
            "ok": true,
            "dryRun": true,
            "count": rows.len() as i64,
            "chars": js_len(&jsonl) as i64,
            "wouldName": name,
            "categories": cats,
        });
    }

    ensure_root(root);
    // 写文件失败在正本里会抛 ⇒ 路由层 catch ⇒ 500
    let writes: [(PathBuf, &str, &String); 4] = [
        (root.join("inbox").join(format!("{name}.jsonl")), "jsonl", &jsonl),
        (root.join("inbox").join(format!("{name}.task.md")), "md", &md),
        (root.join("sent").join(format!("{name}.jsonl")), "jsonl", &jsonl),
        (root.join("sent").join(format!("{name}.task.md")), "md", &md),
    ];
    let done_cats: Vec<String> = Vec::new();
    for (path, _kind, content) in writes.iter() {
        if let Err(e) = std::fs::write(path, content.as_str()) {
            return json!({ "ok": false, "error": e.to_string(), "__fsError": true });
        }
        let _ = done_cats.capacity();
    }

    json!({
        "ok": true,
        "batch": name,
        "count": rows.len() as i64,
        "chars": js_len(&jsonl) as i64,
        "categories": cats,
        "root": root.to_string_lossy(),
    })
}

/// 目录里的文件清单（`list(d)`）：**跳过以 `.` 开头的**
///
/// ⚠️ 返回顺序必须与 `fs.readdirSync` 一致：Node 在 Windows 上是**按文件名序**
///    （实测 `000.txt < aaa.txt < BBB.txt < mmm.txt < zzz.txt`，即大小写不敏感的字典序）。
///    Rust 的 `read_dir` 是文件系统顺序（NTFS 也是名字序，但不保证）。
///    ⇒ 这里显式排序成 NTFS 的那种序（大小写不敏感，比较时按大写折叠）。
///    不排会让 `outbox.items.slice(-5)` 取到"最后五个"这件事变得不可复现。
fn list_dir(root: &Path, sub: &str) -> Vec<(String, f64, u64)> {
    let p = root.join(sub);
    let Ok(rd) = std::fs::read_dir(&p) else { return Vec::new() };
    let mut out: Vec<(String, f64, u64)> = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let Ok(md) = ent.metadata() else { continue };
        // ⚠️ `st.mtimeMs` 是**带小数**的毫秒（浮点）。JSON 里就是 `1796551874793.9658`
        //    这种形态 —— 取整会让它跟 Node 报的不是一个数。
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        out.push((name, mtime, md.len()));
    }
    // 按名字序（大小写不敏感）—— 与 Node 在 NTFS 上的 readdirSync 一致
    out.sort_by(|a, b| {
        let ka = a.0.to_uppercase();
        let kb = b.0.to_uppercase();
        ka.cmp(&kb).then_with(|| a.0.cmp(&b.0))
    });
    out
}

/// `queueStatus(root)` —— inbox 几个待处理、outbox/done 几批没过验收
pub fn queue_status(root: &Path) -> Value {
    let inbox = list_dir(root, "inbox");
    let outbox = list_dir(root, "outbox");
    let done = list_dir(root, "done");
    let verify = list_dir(root, "verify");

    let pending_batches: Vec<String> = inbox
        .iter()
        .filter(|(f, _, _)| f.ends_with(".task.md"))
        .map(|(f, _, _)| f.trim_end_matches(".task.md").to_string())
        .collect();

    // `outbox` 与 `done` 的批次名都 `.replace(/\.(jsonl|md)$/, '')` 之后并成一个 Set
    let mut done_batches: Vec<String> = Vec::new();
    for (f, _, _) in outbox.iter().chain(done.iter()) {
        let b = f
            .strip_suffix(".jsonl")
            .or_else(|| f.strip_suffix(".md"))
            .unwrap_or(f);
        if !done_batches.iter().any(|x| x == b) {
            done_batches.push(b.to_string());
        }
    }
    // `verify` 里 `.replace(/\.(md|json)$/, '')`
    let mut verified: Vec<String> = Vec::new();
    for (f, _, _) in verify.iter() {
        let b = f
            .strip_suffix(".md")
            .or_else(|| f.strip_suffix(".json"))
            .unwrap_or(f);
        if !verified.iter().any(|x| x == b) {
            verified.push(b.to_string());
        }
    }
    let unverified: Vec<String> = done_batches
        .iter()
        .filter(|b| !verified.iter().any(|v| v == *b))
        .cloned()
        .collect();

    // ⚠️ `outbox.count` 是**文件数**（不是批次数）—— 正本 `list('outbox').length`
    let outbox_items: Vec<Value> = outbox
        .iter()
        .skip(outbox.len().saturating_sub(5))
        .map(|(f, mtime, size)| {
            json!({
                "file": f,
                // ⚠️ mtime 是**浮点毫秒**（JS 的 `st.mtimeMs`），取整会让它跟 Node 不等
                "mtime": mtime,
                "size": size,
            })
        })
        .collect();

    json!({
        "ok": true,
        "root": root.to_string_lossy(),
        "inbox": {
            "batches": pending_batches,
            "count": pending_batches.len() as i64,
        },
        "outbox": {
            "count": outbox.len() as i64,
            "items": outbox_items,
        },
        "done": { "count": done.len() as i64 },
        "unverified": unverified,
        "unverifiedCount": unverified.len() as i64,
    })
}

/// `readResult(batch, root)` —— 读回一批结果
///
/// ⚠️ 只认 `<batch>.jsonl`，按顺序试 `outbox` 然后 `done`。
///    空行过滤掉（`filter(l => l.trim())`），解析失败的行**丢掉**保留其余（`filter(Boolean)`）。
pub fn read_result(root: &Path, batch: &str) -> Value {
    let valid_batch = !batch.is_empty()
        && batch != "."
        && batch != ".."
        && !batch.contains("..")
        && batch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !valid_batch {
        return json!({
            "ok": false,
            "batch": batch,
            "error": "batch 名不合法",
        });
    }
    for d in ["outbox", "done"] {
        let p = root.join(d).join(format!("{batch}.jsonl"));
        if !p.exists() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&p) else { continue };
        let rows: Vec<Value> = raw
            .split('\n')
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        return json!({ "ok": true, "batch": batch, "dir": d, "rows": rows });
    }
    json!({
        "ok": false,
        "batch": batch,
        "error": "这批结果还没交回（outbox 和 done 都没有）",
    })
}

/// 只给测试用的辅助：把 `[js_slice_utf16]` 的码元还原成字符串（截断点落在代理对中间时用 U+FFFD）
pub fn utf16_units_to_string(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_sqlite;
    use rusqlite::params;
    use tempfile::TempDir;

    #[test]
    fn 读结果拒绝路径穿越() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("secret.jsonl"), "{\"k\":1}\n").unwrap();
        for bad in ["../secret", "..\\secret", "a/b", "..", "."] {
            let r = read_result(tmp.path(), bad);
            assert_eq!(r["ok"], false, "应拒绝非法 batch={bad}: {r}");
        }
    }

    fn seed(db: &Connection) {
        // 命中：带 markdown 壳
        db.execute(
            "INSERT INTO items (id, rel, title, category, body, status, event_kind, event_at, indexed_at)
             VALUES (1,'p1','','坑',?1,'active','pitfall',1,1)",
            params!["- **字段**：值\n正文"],
        )
        .unwrap();
        // 命中：超 400 字
        db.execute(
            "INSERT INTO items (id, rel, title, category, body, status, event_kind, event_at, indexed_at)
             VALUES (2,'p2','','坑',?1,'active','rule',2,2)",
            params!["字".repeat(500)],
        )
        .unwrap();
        // 不命中：短且没壳没换行
        db.execute(
            "INSERT INTO items (id, rel, title, category, body, status, event_kind, event_at, indexed_at)
             VALUES (3,'p3','','坑','短正文','active','fact',3,3)",
            [],
        )
        .unwrap();
        // 不命中：没有 event_kind（存量）
        db.execute(
            "INSERT INTO items (id, rel, title, category, body, status, event_at, indexed_at)
             VALUES (4,'p4','','方法论','没有 event_kind 的存量','active',4,4)",
            [],
        )
        .unwrap();
        // 不命中：archived
        db.execute(
            "INSERT INTO items (id, rel, title, category, body, status, event_kind, event_at, indexed_at)
             VALUES (5,'p5','','坑',?1,'archived','rule',5,5)",
            params!["- **字段**：值\n归档的"],
        )
        .unwrap();
    }

    fn fresh() -> (TempDir, TempDir, Connection) {
        let data = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let db = open_sqlite(&data.path().join("mem.db")).unwrap();
        seed(&db);
        (data, root, db)
    }

    #[test]
    fn 派活只挑带_event_kind_且格式没统一的() {
        let (data, root, db) = fresh();
        let r = pack_queued(&db, data.path(), root.path(), None, None, true);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["count"], 2, "只该挑 1 和 2：{r}");
        assert_eq!(r["dryRun"], true);
        // 干跑不落盘
        assert!(!root.path().join("inbox").join(format!("{}.jsonl", r["wouldName"].as_str().unwrap())).exists(),
            "dryRun 不许写文件");
        // 类目去重后只有一个
        assert_eq!(r["categories"], json!(["坑"]));
    }

    #[test]
    fn 没有料时回_ok_false_并说清是哪个类目() {
        let (data, root, db) = fresh();
        let r = pack_queued(&db, data.path(), root.path(), None, Some("不存在的类目"), true);
        assert_eq!(r["ok"], false);
        assert_eq!(r["count"], 0);
        assert_eq!(r["error"], "「不存在的类目」没有待提炼的条目");
        let r2 = pack_queued(&db, data.path(), root.path(), None, None, true);
        assert_eq!(r2["ok"], true);
        // 把选中两条都改成 archived ⇒ 再派就该说"没有待提炼的条目"
        db.execute("UPDATE items SET status='archived' WHERE id IN (1,2)", []).unwrap();
        let r3 = pack_queued(&db, data.path(), root.path(), None, None, true);
        assert_eq!(r3["ok"], false);
        assert_eq!(r3["error"], "没有待提炼的条目");
    }

    #[test]
    fn 真跑要落四个文件且批次名带日期与三位序号() {
        let (data, root, db) = fresh();
        let r = pack_queued(&db, data.path(), root.path(), None, None, false);
        assert_eq!(r["ok"], true, "{r}");
        let batch = r["batch"].as_str().unwrap().to_string();
        assert_eq!(batch.len(), "2026-12-06-001".len(), "批次名形状不对：{batch}");
        assert!(batch.ends_with("-001"), "首个批次序号是 001：{batch}");
        // inbox 两个、sent 两个
        assert!(root.path().join("inbox").join(format!("{batch}.jsonl")).exists());
        assert!(root.path().join("inbox").join(format!("{batch}.task.md")).exists());
        assert!(root.path().join("sent").join(format!("{batch}.jsonl")).exists());
        assert!(root.path().join("sent").join(format!("{batch}.task.md")).exists());
        // 第二次派活序号要 +1（同一个 inbox 里已有一个 task.md）
        let r2 = pack_queued(&db, data.path(), root.path(), None, None, false);
        assert!(r2["batch"].as_str().unwrap().ends_with("-002"), "{r2}");
        // jsonl 每行字段齐且 chars 是 UTF-16 长度
        let raw = std::fs::read_to_string(root.path().join("inbox").join(format!("{batch}.jsonl"))).unwrap();
        let first: Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
        assert!(first.get("srcId").is_some());
        assert!(first.get("category").is_some());
        assert!(first.get("chars").is_some());
        assert!(first.get("body").is_some());
        assert_eq!(raw.lines().count(), 2, "两行结果：{raw}");
    }

    #[test]
    fn 选料不许把没有event_kind的静态层打进去() {
        // ⚠️ 这条是给 M8 那类改法设的护栏：选料口径里的
        //    `i.event_kind IS NOT NULL` 删掉以后，**静态层里带 markdown 壳的条目**
        //    会被一起打进任务包（那批不是"待提炼"，是已经整理好的知识）。
        //    ⚠️ 光靠"count 应该是 2"测不出来 —— 得专门造一条**同样带壳、
        //    只差没有 event_kind** 的条目，看它会不会被误收。
        let data = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let db = open_sqlite(&data.path().join("mem.db")).unwrap();
        // 有 event_kind、带壳 ⇒ 命中
        db.execute(
            "INSERT INTO items (id, rel, title, category, body, status, event_kind, event_at, indexed_at)
             VALUES (1,'p1','','坑',?1,'active','pitfall',1,1)",
            params!["- **字段**：值\n正文"],
        )
        .unwrap();
        // **同样带壳、同样 active，只差没有 event_kind** ⇒ 不许命中
        db.execute(
            "INSERT INTO items (id, rel, title, category, body, status, indexed_at)
             VALUES (2,'p2','','坑',?1,'active',2)",
            params!["- **字段**：值\n静态层正文"],
        )
        .unwrap();
        let r = pack_queued(&db, data.path(), root.path(), None, None, true);
        assert_eq!(r["count"], 1, "没有 event_kind 的存量不许进任务包：{r}");
        // 直接看名字确认是哪一条被挑走了
        assert_eq!(r["wouldName"].as_str().unwrap().len() > 0, true);
        let batch = r["wouldName"].as_str().unwrap().to_string();
        let _ = batch;
        // 真跑一次看 jsonl 里到底有谁
        let real = pack_queued(&db, data.path(), root.path(), None, None, false);
        let name = real["batch"].as_str().unwrap();
        let raw = std::fs::read_to_string(root.path().join("inbox").join(format!("{name}.jsonl"))).unwrap();
        assert!(raw.contains("\"srcId\":1"), "该收 id=1：{raw}");
        assert!(!raw.contains("\"srcId\":2"), "不许收静态层 id=2：{raw}");
    }

    #[test]
    fn 队列状态的计数与批次名口径() {
        let (_data, root, _db) = fresh();
        ensure_root(root.path());
        std::fs::write(root.path().join("inbox").join("2026-12-06-001.task.md"), "x").unwrap();
        std::fs::write(root.path().join("inbox").join("2026-12-06-001.jsonl"), "x").unwrap();
        // outbox 一批交回（jsonl + task.md 两个文件）
        std::fs::write(root.path().join("outbox").join("2026-12-06-001.jsonl"), "x").unwrap();
        std::fs::write(root.path().join("outbox").join("2026-12-06-001.task.md"), "x").unwrap();
        // done 里另一批
        std::fs::write(root.path().join("done").join("2026-12-05-003.jsonl"), "x").unwrap();
        // verify 里验收了第一批
        std::fs::write(root.path().join("verify").join("2026-12-06-001.md"), "x").unwrap();
        // 点开头的文件要跳过
        std::fs::write(root.path().join("inbox").join(".hidden"), "x").unwrap();

        let s = queue_status(root.path());
        assert_eq!(s["ok"], true);
        assert_eq!(s["inbox"]["count"], 1, "只算 .task.md：{s}");
        assert_eq!(s["inbox"]["batches"], json!(["2026-12-06-001"]));
        assert_eq!(s["outbox"]["count"], 2, "文件数不是批次数：{s}");
        assert_eq!(s["done"]["count"], 1);
        // ⚠️ 照抄正本的怪行为：`replace(/\.(jsonl|md)$/, '')` 对 `xxx.task.md` 只剥掉 `.md`
        //    ⇒ 批次名变成 `xxx.task`，跟 `xxx`（来自 xxx.jsonl）**对不上**，
        //    于是"已验收"的批次仍然算没验收。Node 实测就是这个结果，不是这里写错。
        assert_eq!(
            s["unverified"],
            json!(["2026-12-06-001.task", "2026-12-05-003"]),
            "{s}"
        );
        assert_eq!(s["unverifiedCount"], 2);
        assert_eq!(s["outbox"]["items"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn 读结果优先_outbox_再_done_并丢掉坏行() {
        let (_data, root, _db) = fresh();
        ensure_root(root.path());
        std::fs::write(
            root.path().join("outbox").join("b1.jsonl"),
            "{\"srcId\":1,\"action\":\"keep\"}\n\n坏行\n{\"srcId\":2,\"action\":\"drop\"}\n",
        )
        .unwrap();
        let r = read_result(root.path(), "b1");
        assert_eq!(r["ok"], true);
        assert_eq!(r["dir"], "outbox");
        assert_eq!(r["rows"].as_array().unwrap().len(), 2, "坏行要丢掉、空行要跳过：{r}");

        std::fs::write(root.path().join("done").join("b2.jsonl"), "{\"srcId\":3}\n").unwrap();
        let r2 = read_result(root.path(), "b2");
        assert_eq!(r2["ok"], true);
        assert_eq!(r2["dir"], "done");

        let r3 = read_result(root.path(), "nope");
        assert_eq!(r3["ok"], false);
        assert_eq!(r3["error"], "这批结果还没交回（outbox 和 done 都没有）");
        assert_eq!(r3["batch"], "nope");
    }

    #[test]
    fn 任务说明书的_user_占位会被换成称呼() {
        let tmp = TempDir::new().unwrap();
        let md = task_markdown(tmp.path(), "2026-12-06-001", 2, "坑");
        assert!(!md.contains("{user}"), "占位必须换掉：{md}");
        assert!(md.contains("# 任务 2026-12-06-001"));
        assert!(md.contains("- 条数：**2**"));
        assert!(md.contains("- 类目：坑"));
    }
}





