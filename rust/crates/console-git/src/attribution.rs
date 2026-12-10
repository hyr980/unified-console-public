//! 归因记录（**只存在 UC 本地**，不进 Git、不改 GitHub 署名）。
//!
//! 2026-12-09 定案的口径，三条都必须照做：
//!   1. **谁提交的、谁推送的分开记** —— Git 历史里没有「谁推的」这件事，
//!      只能来自 UC 自己的记录；没有记录就显示「操作者未知」，不拿 GitHub 署名硬猜。
//!   2. **存名字快照** —— 记录里同时存 `agentId` 和**操作当时**的 `agentName`。
//!      成员卡后来删了/改名了，历史记录仍保留当时的名字，所以不能只存 id。
//!   3. **一次推送关联多笔提交** —— push 记录带 `shas` 数组，不是一条记录一个节点。
//!
//! 存储（2026-12-10 定案 #4694/#4695）：
//!   · **每个仓库一个 JSON**，统一放在 `<data_root>/git/attribution/` 这个专用文件夹里；
//!   · 旧的共用 `<data_root>/git/attribution.jsonl` **不删、历史不改**，读的时候按仓库合并进来。
//!
//! ⚠️ 每库文件的内容仍是**一行一条 JSON**（JSON Lines），不是 JSON 数组：
//!    「一个 JSON 文件」和「只追加、不读-改-写」必须同时成立 ——
//!    这个文件是唯一能回答「谁在何时推送」的地方，读-改-写一次损坏就是永久丢记录。
//!    整份文件不是标准 JSON 数组，但每一行都是合法 JSON 对象。

use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// 没有 UC 记录时的操作者显示名。
///
/// ⚠️ 这是**固定文案**：外面直接用 Git 提交/推送的操作，我们不知道是谁，
/// 就不猜。用 GitHub 提交署名顶替是错的（那把机器 / CI / 别人的账号也算成操作者）。
pub const UNKNOWN_OPERATOR: &str = "操作者未知";

/// 旧的共用归因文件名（和 `repos.json` 同目录）。
///
/// ⚠️ 2026-12-10 起**只读不写**：新记录进每库文件，旧记录留着当历史。
pub const FILE_NAME: &str = "attribution.jsonl";

/// 每库归因文件的专用文件夹名（`repos.json` 同级）。
pub const DIR_NAME: &str = "attribution";

pub fn file_in(git_dir: &Path) -> PathBuf {
    git_dir.join(FILE_NAME)
}

/// 给记录补上「当时的 GitHub 账号标识」（定案 #4698）。
///
/// ⚠️ 只存**账号标识**，不存令牌；账号为空（未登录/查不到）就不加这个字段，不编。
/// 这只进 UC 的署名运行数据，**不改 Git 的 author/committer**，也不随推送上传。
pub fn attach_account(mut rec: Value, account: &str) -> Value {
    let acct = account.trim();
    if !acct.is_empty() {
        if let Some(o) = rec.as_object_mut() {
            o.insert("account".to_string(), json!(acct));
        }
    }
    rec
}

/// 专用文件夹路径。
pub fn dir_in(git_dir: &Path) -> PathBuf {
    git_dir.join(DIR_NAME)
}

/// 仓库标识归一化：去首尾空白、反斜杠统一成 `/`、去掉结尾 `/`、小写。
///
/// Windows 路径大小写不敏感，所以这里直接小写 —— `D:\work\repo` 与 `d:/work/repo/`
/// 必须落到**同一个**每库文件。
fn norm_repo_key(repo: &str) -> String {
    repo.trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

/// FNV-1a 64 位：只用来给每库文件名做个稳定短哈希（防撞名），不是密码学用途。
fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// 某个仓库的归因文件路径。
///
/// 文件名 = `目录名-稳定哈希.json`：目录名给人看（可读），哈希防撞名（两个不同路径
/// 末段同名也不会互相覆盖）。盘符冒号、斜杠等非法字符一律换成 `_`。
pub fn repo_file_in(git_dir: &Path, repo: &str) -> PathBuf {
    dir_in(git_dir).join(format!("{}.json", repo_slug(repo)))
}

/// 仓库标识的稳定短名：`<目录名>-<16 位哈希>`。
///
/// 别的「每库一份」的运行文件（如合并恢复信息）也用它，保证同一个仓库
/// 永远落到同一个文件名、不同仓库不互相覆盖。
pub fn repo_slug(repo: &str) -> String {
    let key = norm_repo_key(repo);
    let last = key.rsplit('/').next().unwrap_or("");
    let safe: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    let safe = if safe.is_empty() { "repo".to_string() } else { safe };
    format!("{safe}-{:016x}", fnv1a64(&key))
}

/// 往**某个仓库**的归因文件追加一条（只追加，不读-改-写）。
pub fn append_for_repo(git_dir: &Path, repo: &str, rec: &Value) -> Result<(), String> {
    append(&repo_file_in(git_dir, repo), rec)
}

/// 某个仓库的全部记录 = 它自己的每库文件 + 旧共用 jsonl 里属于它的记录（合并）。
///
/// ⚠️ 两边都按记录里的 `repo` 字段过滤，不因为「文件名对上了」就跳过校验。
/// 坏行数是两边之和，如实报。
pub fn read_for_repo_merged(git_dir: &Path, repo: &str) -> (Vec<Value>, usize) {
    let (mine, s1) = read_for_repo(&repo_file_in(git_dir, repo), repo);
    let (old, s2) = read_for_repo(&file_in(git_dir), repo);
    let mut all = old;
    all.extend(mine);
    // 按时间排（RFC3339 带时区，字典序可比）；没有 ts 的排最后，不丢。
    all.sort_by(|a, b| {
        let ta = a.get("ts").and_then(|v| v.as_str()).unwrap_or("~");
        let tb = b.get("ts").and_then(|v| v.as_str()).unwrap_or("~");
        ta.cmp(tb)
    });
    (all, s1 + s2)
}

fn now_iso() -> String {
    // 存带时区的本地时间：人要读的是「几点几分谁干的」，跟机器时区一致最不容易读错
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn actor_fields(agent_id: &str, agent_name: &str) -> (Value, Value, &'static str) {
    let id = agent_id.trim();
    let name = agent_name.trim();
    if name.is_empty() && id.is_empty() {
        (Value::Null, json!(UNKNOWN_OPERATOR), "unknown")
    } else if name.is_empty() {
        // 只有 id：名字按 id 顶着，但**记 source=uc-id-only**，别假装那是显示名
        (json!(id), json!(id), "uc-id-only")
    } else {
        (
            if id.is_empty() { Value::Null } else { json!(id) },
            json!(name),
            "uc",
        )
    }
}

/// 一条提交归因。
pub fn commit_record(
    repo: &str,
    agent_id: &str,
    agent_name: &str,
    sha: &str,
    branch: &str,
    message: &str,
) -> Value {
    let (id, name, source) = actor_fields(agent_id, agent_name);
    json!({
        "ts": now_iso(),
        "kind": "commit",
        "repo": repo,
        "agentId": id,
        "agentName": name,
        "source": source,
        "branch": branch,
        "shas": [sha],
        "message": message,
    })
}

/// 一条推送归因：**一次推送带多个节点**，所以 `shas` 是数组。
pub fn push_record(
    repo: &str,
    agent_id: &str,
    agent_name: &str,
    remote: &str,
    branch: &str,
    shas: &[String],
) -> Value {
    let (id, name, source) = actor_fields(agent_id, agent_name);
    json!({
        "ts": now_iso(),
        "kind": "push",
        "repo": repo,
        "agentId": id,
        "agentName": name,
        "source": source,
        "remote": remote,
        "branch": branch,
        "shas": shas,
    })
}

/// 分支操作 / 合并的归因（不建议省略，但不阻塞操作）。
pub fn op_record(
    kind: &str,
    repo: &str,
    agent_id: &str,
    agent_name: &str,
    branch: &str,
    extra: Value,
) -> Value {
    let (id, name, source) = actor_fields(agent_id, agent_name);
    let mut rec = json!({
        "ts": now_iso(),
        "kind": kind,
        "repo": repo,
        "agentId": id,
        "agentName": name,
        "source": source,
        "branch": branch,
        "shas": [],
    });
    if let (Some(obj), Some(e)) = (rec.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            obj.insert(k.clone(), v.clone());
        }
    }
    rec
}

/// 追加一行。父目录不存在就建。
///
/// ⚠️ 只追加、不重写：这个文件是**唯一**能回答「谁在何时推送」的地方，
/// 读-改-写一次损坏就是永久丢记录。
pub fn append(path: &Path, rec: &Value) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("建归因目录失败：{e}"))?;
    }
    let mut line = serde_json::to_string(rec).map_err(|e| format!("归因序列化失败：{e}"))?;
    line.push('\n');
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("开归因文件失败（{}）：{e}", path.display()))?;
    f.write_all(line.as_bytes())
        .map_err(|e| format!("写归因文件失败：{e}"))?;
    f.flush().map_err(|e| format!("刷归因文件失败：{e}"))?;
    Ok(())
}

/// 读全部记录（坏行跳过并计数，不假装读完了）。
pub fn read_all(path: &Path) -> (Vec<Value>, usize) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        // 文件不存在 = 还没记过，不是错误
        return (Vec::new(), 0);
    };
    let mut out = Vec::new();
    let mut skipped = 0usize;
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(t) {
            Ok(v) if v.is_object() => out.push(v),
            _ => skipped += 1,
        }
    }
    (out, skipped)
}

/// 只留这个仓库的记录。
///
/// ⚠️ Windows 路径大小写不敏感，比较按 `eq_ignore_ascii_case`；
/// 分隔符统一成 `/` 再比（同一台机器上 `D:\a` 和 `D:/a` 是一个目录）。
pub fn same_repo(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> String {
        s.trim().replace('\\', "/").trim_end_matches('/').to_string()
    }
    norm(a).eq_ignore_ascii_case(&norm(b))
}

pub fn read_for_repo(path: &Path, repo: &str) -> (Vec<Value>, usize) {
    let (all, skipped) = read_all(path);
    let mine = all
        .into_iter()
        .filter(|r| r.get("repo").and_then(|v| v.as_str()).map(|s| same_repo(s, repo)).unwrap_or(false))
        .collect();
    (mine, skipped)
}

fn operator_name(rec: &Option<Value>) -> String {
    rec.as_ref()
        .and_then(|r| r.get("agentName"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| UNKNOWN_OPERATOR.to_string())
}

/// 一条记录的**结构化署名**（给前端查成员卡用）。
///
/// ⚠️ 为什么不能只给名字字符串：定案 #4696/#4698 要求「画布按稳定身份显示办公室
/// **当前**称呼，改名后新旧记录一起更新」—— 那就必须把 `agentId` 交出去；
/// 同时 `agentName` 仍留名字快照（成员卡删了也不让旧记录变空）。
/// 时间用记录的 `ts`（UC 操作时间，不是 Git 提交时间）。
fn actor_object(rec: &Option<Value>) -> Value {
    let Some(r) = rec.as_ref() else {
        return Value::Null;
    };
    json!({
        "agentId": r.get("agentId").cloned().unwrap_or(Value::Null),
        "agentName": r
            .get("agentName")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| UNKNOWN_OPERATOR.to_string()),
        "at": r.get("ts").and_then(|v| v.as_str()).unwrap_or(""),
        "source": r.get("source").and_then(|v| v.as_str()).unwrap_or(""),
    })
}

/// 某个节点的归因：提交者、推送者分开给，都没有就是「操作者未知」。
///
/// 判据（改坏就会红的点）：
///   · 有 commit 记录 → `committedBy` 是记录里的名字快照，不是 GitHub 署名
///   · 没有记录 → `committedBy`/`pushedBy` 都是「操作者未知」，`known` 为 false
///   · 一次推送带多笔 → 每一笔都能查到同一个推送者
pub fn operator_for(records: &[Value], sha: &str) -> Value {
    let mut commit: Option<Value> = None;
    let mut push: Option<Value> = None;
    for r in records {
        let hit = r
            .get("shas")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s.as_str())
                    .any(|s| s.eq_ignore_ascii_case(sha))
            })
            .unwrap_or(false);
        if !hit {
            continue;
        }
        match r.get("kind").and_then(|k| k.as_str()) {
            Some("commit") => commit = Some(r.clone()),
            Some("push") => push = Some(r.clone()),
            _ => {}
        }
    }
    let committed_by = operator_name(&commit);
    let pushed_by = operator_name(&push);
    json!({
        "sha": sha,
        // 名字快照（字符串）：旧消费方与既有测试用它，保留不动
        "committedBy": committed_by,
        "pushedBy": pushed_by,
        // 结构化署名：前端拿 agentId 查成员卡显示「当前称呼」，再取 at 显示时间
        "committed": actor_object(&commit),
        "pushed": actor_object(&push),
        "commit": commit,
        "push": push,
        "known": commit.is_some() || push.is_some(),
    })
}

/// 记录里出现过的所有 SHA → 归因（给 `/api/attribution` 用）。
///
/// `limit` 卡上限：一个仓推过几千笔就不必把整张表塞给前端。
pub fn by_sha(records: &[Value], limit: usize) -> Value {
    let mut order: Vec<String> = Vec::new();
    for r in records {
        if let Some(arr) = r.get("shas").and_then(|v| v.as_array()) {
            for s in arr.iter().filter_map(|v| v.as_str()) {
                if !order.iter().any(|x| x.eq_ignore_ascii_case(s)) {
                    order.push(s.to_string());
                }
            }
        }
    }
    if order.len() > limit {
        order.truncate(limit);
    }
    let mut map = serde_json::Map::new();
    for sha in &order {
        map.insert(sha.clone(), operator_for(records, sha));
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_file() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("git").join(FILE_NAME);
        (d, p)
    }

    /// 归因追加：写两条、读回来能对上，且**名字是当时的快照**。
    ///
    /// 反判据要能红：如果 append 改成覆盖写（丢掉第一条），或者只存 id 不存名字，
    /// 这条就挂。
    #[test]
    fn append_keeps_each_line_and_name_snapshot() {
        let (_d, path) = tmp_file();
        let r1 = commit_record("/repo/a", "fish", "蓝色大肥鱼", "aaaa1111", "main", "第一笔");
        append(&path, &r1).unwrap();
        // 同一个 agentId，但**显示名改了** —— 历史必须保留旧名
        let r2 = commit_record("/repo/a", "fish", "改名后的鱼", "bbbb2222", "main", "第二笔");
        append(&path, &r2).unwrap();

        let (recs, skipped) = read_all(&path);
        assert_eq!(skipped, 0);
        assert_eq!(recs.len(), 2, "追加式不能只剩最后一条");
        assert_eq!(recs[0]["agentName"], "蓝色大肥鱼");
        assert_eq!(recs[1]["agentName"], "改名后的鱼");
        assert_eq!(recs[0]["kind"], "commit");
        assert!(recs[0]["ts"].as_str().unwrap().len() >= 19, "要带时间戳");
    }

    /// 坏行只跳过、不整体失败（读-改-写一旦损坏就是永久丢记录）。
    #[test]
    fn read_all_skips_bad_lines() {
        let (_d, path) = tmp_file();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n不是 JSON\n\n{}\n",
                serde_json::to_string(&commit_record("/r", "a", "甲", "1111", "main", "x")).unwrap(),
                serde_json::to_string(&commit_record("/r", "a", "甲", "2222", "main", "y")).unwrap()
            ),
        )
        .unwrap();
        let (recs, skipped) = read_all(&path);
        assert_eq!(recs.len(), 2);
        assert_eq!(skipped, 1);
    }

    /// 「操作者未知」：没记录就是未知，不许拿别的东西顶。
    ///
    /// 正反两侧都要能区分：
    ///   · 有记录 → 名字快照
    ///   · 没记录 → UNKNOWN_OPERATOR，且 known=false
    #[test]
    fn unknown_operator_when_no_record() {
        let recs = vec![commit_record("/repo/a", "fish", "蓝色大肥鱼", "aaaa1111", "main", "x")];
        let hit = operator_for(&recs, "aaaa1111");
        assert_eq!(hit["committedBy"], "蓝色大肥鱼");
        assert_eq!(hit["known"], true);

        // 别的仓/没记过的提交 → 未知
        let miss = operator_for(&recs, "ffff9999");
        assert_eq!(miss["committedBy"], UNKNOWN_OPERATOR);
        assert_eq!(miss["pushedBy"], UNKNOWN_OPERATOR);
        assert_eq!(miss["known"], false);

        // 短 SHA 大小写也要认（前端存的是全 SHA，命令行里常是短的 —— 这里只认全等，不许模糊匹配）
        let other = operator_for(&recs, "AAAA1111");
        assert_eq!(other["committedBy"], "蓝色大肥鱼", "SHA 比较要大小写不敏感");
    }

    /// 一次推送关联多个节点：每个 sha 都能查到同一个推送者，且提交者仍是提交者。
    #[test]
    fn push_record_covers_multiple_shas() {
        let recs = vec![
            commit_record("/repo/a", "fish", "蓝色大肥鱼", "aaaa1111", "main", "一"),
            commit_record("/repo/a", "codex", "GPT", "bbbb2222", "main", "二"),
            push_record(
                "/repo/a",
                "fish",
                "蓝色大肥鱼",
                "origin",
                "main",
                &["aaaa1111".to_string(), "bbbb2222".to_string()],
            ),
        ];
        let a = operator_for(&recs, "aaaa1111");
        assert_eq!(a["pushedBy"], "蓝色大肥鱼");
        let b = operator_for(&recs, "bbbb2222");
        assert_eq!(b["committedBy"], "GPT", "提交者不能被推送者覆盖");
        assert_eq!(b["pushedBy"], "蓝色大肥鱼", "一笔推送要覆盖它带的每个节点");

        let map = by_sha(&recs, 100);
        assert_eq!(map["bbbb2222"]["pushedBy"], "蓝色大肥鱼");
        assert!(map.get("cccc3333").is_none(), "没记过的 SHA 不出现在表里");
    }

    /// 只有 id、没有显示名时不假装知道名字。
    #[test]
    fn id_only_does_not_invent_display_name() {
        let recs = vec![commit_record("/repo/a", "fish", "", "aaaa1111", "main", "x")];
        let hit = operator_for(&recs, "aaaa1111");
        assert_eq!(hit["commit"]["source"], "uc-id-only");
        assert_eq!(hit["committedBy"], "fish");
    }

    /// 结构化署名：要带 agentId 和操作时间（前端靠 id 查成员卡当前称呼）。
    ///
    /// 反判据：如果实现只给名字字符串（原来就是），前端拿不到 id，改名后新旧记录
    /// 不会一起更新 —— 这条会红。
    #[test]
    fn operator_for_exposes_id_and_time() {
        let recs = vec![
            commit_record("/repo/a", "fish", "蓝色大肥鱼", "aaaa1111", "main", "x"),
            push_record("/repo/a", "codex", "GPT", "origin", "main", &["aaaa1111".to_string()]),
        ];
        let hit = operator_for(&recs, "aaaa1111");
        assert_eq!(hit["committed"]["agentId"], "fish");
        assert_eq!(hit["committed"]["agentName"], "蓝色大肥鱼");
        assert!(
            hit["committed"]["at"].as_str().unwrap().len() >= 19,
            "要带操作时间：{hit}"
        );
        assert_eq!(hit["pushed"]["agentId"], "codex");
        assert_eq!(hit["pushed"]["agentName"], "GPT");

        // 没有记录时是 null，不是空对象（前端据此走「操作者未知」）
        let miss = operator_for(&recs, "ffff9999");
        assert!(miss["committed"].is_null());
        assert!(miss["pushed"].is_null());
        assert_eq!(miss["known"], false);
        // 兼容字段仍是字符串名字
        assert_eq!(hit["committedBy"], "蓝色大肥鱼");
    }

    /// 仓库过滤：Windows 路径大小写不敏感、分隔符两种写法要认成一个。
    #[test]
    fn repo_filter_is_case_and_separator_insensitive() {
        let (_d, path) = tmp_file();
        append(&path, &commit_record("D:\\work\\repo", "a", "甲", "1111", "main", "x")).unwrap();
        append(&path, &commit_record("D:\\other", "a", "甲", "2222", "main", "y")).unwrap();

        let (mine, _) = read_for_repo(&path, "d:/work/repo/");
        assert_eq!(mine.len(), 1, "同一路径的两种写法要认成一个");
        assert_eq!(mine[0]["shas"][0], "1111");
    }

    // ============================================================ 每库一份（#4695）

    /// 两个仓库各写各的文件，互不串。
    ///
    /// 反判据：如果实现退化成「所有仓库还写同一个文件」，读 A 就会拿到 B 的记录。
    #[test]
    fn per_repo_files_do_not_mix() {
        let d = tempfile::tempdir().unwrap();
        let git_dir = d.path().join("git");
        append_for_repo(&git_dir, "D:\\work\\a", &commit_record("D:\\work\\a", "fish", "鱼", "aaaa", "main", "甲仓")).unwrap();
        append_for_repo(&git_dir, "D:\\work\\b", &commit_record("D:\\work\\b", "codex", "GPT", "bbbb", "main", "乙仓")).unwrap();

        let (a, _) = read_for_repo_merged(&git_dir, "D:\\work\\a");
        let (b, _) = read_for_repo_merged(&git_dir, "D:\\work\\b");
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        assert_eq!(a[0]["shas"][0], "aaaa", "A 仓读不到 B 仓的记录");
        assert_eq!(b[0]["shas"][0], "bbbb");
    }

    /// 同一个仓库的两种路径写法落到**同一个**文件。
    #[test]
    fn per_repo_file_is_path_spelling_insensitive() {
        let d = tempfile::tempdir().unwrap();
        let git_dir = d.path().join("git");
        append_for_repo(&git_dir, "D:\\work\\repo", &commit_record("D:\\work\\repo", "fish", "鱼", "1111", "main", "x")).unwrap();
        append_for_repo(&git_dir, "d:/work/repo/", &commit_record("d:/work/repo/", "fish", "鱼", "2222", "main", "y")).unwrap();

        let (recs, _) = read_for_repo_merged(&git_dir, "D:/WORK/REPO");
        assert_eq!(recs.len(), 2, "两种写法要落同一个文件、读得到两条");
    }

    /// 旧共用 jsonl 的历史不丢，但**别的仓库**的旧记录不会被误读进来。
    #[test]
    fn merged_read_keeps_legacy_and_excludes_other_repos() {
        let d = tempfile::tempdir().unwrap();
        let git_dir = d.path().join("git");
        // 旧共用文件：一条本仓的、一条别仓的
        let legacy = file_in(&git_dir);
        append(&legacy, &commit_record("D:\\work\\a", "fish", "旧鱼", "old1", "main", "旧记录")).unwrap();
        append(&legacy, &commit_record("D:\\work\\b", "codex", "旧GPT", "old2", "main", "别仓旧记录")).unwrap();
        // 新的每库文件
        append_for_repo(&git_dir, "D:\\work\\a", &commit_record("D:\\work\\a", "fish", "新鱼", "new1", "main", "新记录")).unwrap();

        let (recs, skipped) = read_for_repo_merged(&git_dir, "D:\\work\\a");
        assert_eq!(skipped, 0);
        assert_eq!(recs.len(), 2, "旧记录不能丢");
        let shas: Vec<&str> = recs.iter().filter_map(|r| r["shas"][0].as_str()).collect();
        assert!(shas.contains(&"old1"), "旧共用文件里本仓的记录要读得到");
        assert!(shas.contains(&"new1"), "新的每库记录要读得到");
        assert!(!shas.contains(&"old2"), "别仓的旧记录不许混进来");
    }

    /// 坏行只跳过并计数，两边都算。
    #[test]
    fn merged_read_counts_bad_lines() {
        let d = tempfile::tempdir().unwrap();
        let git_dir = d.path().join("git");
        let mine = repo_file_in(&git_dir, "D:\\work\\a");
        std::fs::create_dir_all(mine.parent().unwrap()).unwrap();
        std::fs::write(
            &mine,
            format!(
                "{}\n坏行不是 JSON\n",
                serde_json::to_string(&commit_record("D:\\work\\a", "fish", "鱼", "1111", "main", "x")).unwrap()
            ),
        )
        .unwrap();

        let (recs, skipped) = read_for_repo_merged(&git_dir, "D:\\work\\a");
        assert_eq!(recs.len(), 1);
        assert_eq!(skipped, 1, "坏行要计数，不能静默");
    }

    /// 账号标识：只有真登录了才写，未登录不加字段（也不编）。
    ///
    /// 反判据：把空串也写进去会变成 `"account": ""`，前端把它当成"有账号"。
    #[test]
    fn attach_account_only_when_logged_in() {
        let rec = commit_record("/repo/a", "fish", "鱼", "aaaa", "main", "x");
        let empty = attach_account(rec.clone(), "");
        assert!(empty.get("account").is_none(), "未登录不写账号字段");

        let with = attach_account(rec.clone(), "tester");
        assert_eq!(with["account"], "tester", "登录了要带账号标识");
        // 原有字段不动
        assert_eq!(with["agentName"], "鱼");
        assert_eq!(with["kind"], "commit");
        // 不塞令牌类字段
        assert!(with.get("token").is_none() && with.get("password").is_none());
    }

    /// 每库文件名安全：不含盘符冒号/斜杠，且不同仓库不撞名。
    #[test]
    fn per_repo_file_name_is_safe_and_unique() {
        let d = tempfile::tempdir().unwrap();
        let git_dir = d.path().join("git");
        let a = repo_file_in(&git_dir, "D:\\work\\repo");
        let b = repo_file_in(&git_dir, "E:\\other\\repo");
        let name = a.file_name().unwrap().to_string_lossy().to_string();
        assert!(!name.contains(':'), "盘符冒号不能进文件名：{name}");
        assert!(!name.contains('\\') && !name.contains('/'), "分隔符不能进文件名：{name}");
        assert!(name.ends_with(".json"), "每库一个 JSON：{name}");
        assert_ne!(a, b, "末段同名但路径不同，不能撞名");
        assert_eq!(a.parent().unwrap(), dir_in(&git_dir), "统一放在专用文件夹");
    }
}
