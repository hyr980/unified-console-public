// 旧库回填的集成测试：一份**没有 `owner_agent` 列**的最老结构 `user.db`，
// 让 Rust 打开，看存量条目能不能归回使用者本人、别人是不是读不到。
//
// ⚠️ 为什么必须有（复审阻断 A2）：
//    旧 Node 有 `UPDATE memos SET owner_agent='fish' WHERE owner_agent=''`
//    （`buckets.mjs:137` 的 `LEGACY_USER_OWNER`），Rust 原来只有 ALTER 补列、**没有这条回填**。
//    而 `visible_in_user_bucket` 对「空 owner + 不共享」的判据是「谁都不给」
//    ⇒ 两个各自正确的实现叠在一起：**存量条目对所有人物静默消失，包括写它的那个人**。
//    丢的是身份、专业、偏好、关系那批 —— 最要命的一块。
//
// 判据必须两边都验：
//   ① 正面：fish 读得到（回填生效）
//   ② 反面：codex 读不到（回填不能顺手把私有隔离破坏掉）
// 只验一边的话，"谁都能读"和"谁都读不到"都可能被当成成功。
//
// ⚠️ 不依赖真实 `data/memory/user.db`：那份库会变，而且不该被测试随手读。
//    这里现场造一份同样形状（无 owner_agent 列）的库。

use console_memory::buckets::{list_memos, open_bucket};
use console_memory::db::MemoryPaths;
use rusqlite::Connection;
use std::path::PathBuf;
use tempfile::TempDir;

/// 造一份"最老结构"的 user.db：`memos` 表**没有** owner_agent / shared 两列。
///
/// ⚠️ 列名必须照真实结构（`buckets.rs:26-39`）：是 `content` / `detail`，
///    不是 `title` / `body`。第一版按想当然写了 title/body，测试红在
///    "no such column: content" 上 —— 那是我的测试错，不是代码错。
fn make_legacy_userdb(path: &PathBuf, rows: &[(&str, &str)]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE memos (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            topic      TEXT NOT NULL,
            content    TEXT NOT NULL,
            detail     TEXT,
            keywords   TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER,
            status     TEXT NOT NULL DEFAULT 'active',
            version    INTEGER NOT NULL DEFAULT 1
        );",
    )
    .unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    for (content, detail) in rows {
        conn.execute(
            "INSERT INTO memos (topic, content, detail, created_at, status, version)
             VALUES ('general', ?1, ?2, ?3, 'active', 1)",
            rusqlite::params![content, detail, now],
        )
        .unwrap();
    }
    // 确认前提：这一步就是"确认原库确实没有归属信息"
    let has_col: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('memos') WHERE name='owner_agent'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has_col, 0, "造出来的库不该有 owner_agent 列");
}

#[test]
fn 旧库回填后本人读得到别人读不到() {
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();
    let mem_dir = root.join("memory");
    let user_db = mem_dir.join("user.db");

    let rows = [
        ("身份", "我是一名学生"),
        ("专业", "产品设计（虚拟空间设计）"),
        ("偏好", "不要过程报账，只要结论"),
        ("关系", "我们是平等的独立个体"),
    ];
    make_legacy_userdb(&user_db, &rows);

    let paths = MemoryPaths::new(mem_dir.clone(), root.clone());

    // 打开（会 ALTER 补列 + 触发回填）
    {
        let _conn = open_bucket(&paths, "user", "fish").expect("打开 user 桶失败");
    }

    // ① 正面：fish 读得到自己那批
    let mine = list_memos(&paths, "user", "fish", false).expect("list fish 失败");
    assert!(
        !mine.is_empty(),
        "回填没生效：fish 读到 0 条（这正是复审抓到的那个阻断）"
    );

    // ② 反面：别人仍然读不到（私有隔离不能被回填破坏）
    let other = list_memos(&paths, "user", "codex", false).expect("list codex 失败");
    assert_eq!(
        other.len(),
        0,
        "回填把私有条目泄露给别人了：codex 读到 {} 条",
        other.len()
    );
}

#[test]
fn 回填只碰用户桶不碰_agent_桶() {
    // ⚠️ 旧 Node 的回填**只对 user 桶**做（`buckets.mjs` 里那段在那个分支内）。
    //    给 agent 桶也回填的话，会把别人的私有条目一律改写成 fish 的。
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();
    let paths = MemoryPaths::new(root.join("memory"), root.clone());

    // agent 桶里放一条 owner 为空的（模拟历史脏数据）
    {
        let conn = open_bucket(&paths, "agent", "codex").expect("打开 codex 桶失败");
        conn.execute(
            "INSERT INTO memos (topic, title, body, status, owner_agent, shared)
             VALUES ('general', 'codex 的东西', '正文', 'active', '', 0)",
            [],
        )
        .ok();
    }
    // 再打开一次（不该被回填成 fish）
    {
        let _ = open_bucket(&paths, "agent", "codex").expect("再开 codex 桶失败");
    }

    let conn = Connection::open(paths.agent_db("codex")).unwrap();
    let owners: Vec<String> = conn
        .prepare("SELECT COALESCE(owner_agent,'') FROM memos")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .filter_map(|r| r.ok())
        .collect();
    assert!(
        !owners.iter().any(|o| o == "fish"),
        "agent 桶被回填成 fish 了（那些是别人的私有条目）：{owners:?}"
    );
}
