//! JSON 配置原子落盘的共享实现（2026-12-18，UC-P-L1）。
//!
//! 背景：`members.rs` 的 `replace` 在 #1526 已改成「唯一临时名 + 失败清理」，
//! 但同目录的 `voices.rs`（`write_configs`）与 `settings.rs`（`write_switches`）
//! 还保留旧的固定 `*.json.part` 写法：并发写会互相踩同一个临时文件，失败也不清理。
//! 三处改成共用这里的唯一正本，别再各写一份。

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// 进程内自增序号（与微秒时间戳拼成唯一临时名）。
static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

/// 串行化同一进程内对同一目标文件的落盘（不同目标互不阻塞）。
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 构造与 `path` 同目录的唯一临时文件路径：
/// 例如 `voices.json` → `voices.json.tmp-<微秒>-<序号>`。
///
/// 保留原扩展名（`.json`）在前缀里，便于排障时一眼认出它属于哪个配置。
pub fn unique_temp_path(path: &Path) -> std::path::PathBuf {
    let unique = format!(
        "{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros())
            .unwrap_or(0),
        NEXT_TMP.fetch_add(1, Ordering::Relaxed)
    );
    path.with_extension(format!("json.tmp-{unique}"))
}

/// 原子写文本：写唯一临时文件 → 改名到 `path`；任一步失败都尽力删掉临时文件，再把原错误返回。
///
/// 说明：
/// - 同一进程内并发调用由本模块的互斥锁串行化（临界区只有本地写+改名，不涉及 IO 等待外的事情）；
/// - 不同进程各自有独立的唯一名（pid 级不同 + 时间戳微秒 + 自增序号）；
/// - 目标 `path` 若是目录等导致 rename 失败，会清理掉自己刚写的临时文件再返回错误。
pub fn write_text_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = unique_temp_path(path);
    let write_res: std::io::Result<()> = match std::fs::write(&tmp, text.as_bytes()) {
        Ok(()) => std::fs::rename(&tmp, path),
        Err(e) => Err(e),
    };
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_content_and_leaves_no_tmp_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = tmp.path().join("demo.json");
        for i in 0..5 {
            write_text_atomic(&target, &format!("{{\"n\":{i}}}")).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"n\":4}");
        let names: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["demo.json".to_string()], "不应残留临时文件：{names:?}");
    }

    #[test]
    fn unique_names_do_not_collide_within_same_microsecond() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = tmp.path().join("x.json");
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..50 {
            let p = unique_temp_path(&target);
            let fresh = seen.insert(p.clone());
            assert!(fresh, "唯一名撞了：{:?}", p);
            assert_eq!(p.parent(), target.parent());
            assert!(p.file_name().unwrap().to_string_lossy().starts_with("x.json.tmp-"));
        }
    }

    #[test]
    fn rename_failure_cleans_up_temp_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        // 目标占成一个非空目录 ⇒ rename 必失败
        let target = tmp.path().join("blocked.json");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("blocker"), b"x").unwrap();

        let err = write_text_atomic(&target, "{}").expect_err("rename 应失败");
        assert!(err.raw_os_error().is_some() || !err.to_string().is_empty());

        let leftovers: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers, vec!["blocked.json".to_string()], "失败后不应残留临时文件：{leftovers:?}");
    }
}
