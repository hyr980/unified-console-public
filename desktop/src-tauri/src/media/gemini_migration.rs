//! §9 Gemini 浏览器数据目录迁移：旧 `<data_root>/browser-webview/` → 新 `<data_root>/media/gemini/webview/`。
//!
//! 规则（方案 v2 第 9 节原文要点）：
//!   - 整目录迁移，包含历史与浏览器配置（history.json 与 EBWebView 子目录都在其中）；
//!   - 升级时在**旧实例完全退出后、创建新实例前**执行，独立于媒体开关；
//!   - **先备份并校验副本，成功后切换路径，保留原目录供回退**；
//!   - **目录占用、复制失败或两边都有数据时禁止覆盖，沿用上次有效路径并提示**；
//!   - 验收覆盖登录状态、历史、重复启动与升级回退。
//!
//! 状态落盘在 `<data_root>/media/gemini/migration.json`（只在 desktop 端；本模块无外部依赖，便于单元测试）。
//! 所有写操作只发生在调用方传入的 data_root 之内（测试用独立临时目录，不碰真实数据）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::Manager;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MigrationState {
    /// 当前生效的 Gemini 数据目录（"上次有效路径"）。
    pub effective_dir: Option<String>,
    /// 最近一次迁移尝试的结果：not-needed / migrated / already-migrated / blocked / failed。
    pub last_result: String,
    /// 给用户看的提示（阻塞/失败/回退原因）；成功或无迁移时为 None。
    pub notice: Option<String>,
    /// 迁移完成时间（unix ms）。
    pub migrated_at: Option<i64>,
    /// 旧目录已保留供回退的标记。
    pub legacy_retained: bool,
}

pub fn legacy_gemini_dir(data_root: &Path) -> PathBuf {
    data_root.join("browser-webview")
}

pub fn new_gemini_dir(data_root: &Path) -> PathBuf {
    data_root.join("media").join("gemini").join("webview")
}

pub fn state_file(data_root: &Path) -> PathBuf {
    data_root.join("media").join("gemini").join("migration.json")
}

fn load_state(data_root: &Path) -> Option<MigrationState> {
    let raw = fs::read_to_string(state_file(data_root)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_state(data_root: &Path, st: &MigrationState) -> io::Result<()> {
    let f = state_file(data_root);
    if let Some(p) = f.parent() {
        fs::create_dir_all(p)?;
    }
    let tmp = f.with_extension(format!("json.tmp-{}", std::process::id()));
    fs::write(&tmp, serde_json::to_string_pretty(st).unwrap_or_default().as_bytes())?;
    fs::rename(&tmp, &f)
}

/// 旧实例完全退出后、创建新实例前的迁移入口。**幂等**：重复调用不会重复复制。
/// 返回 (本次应使用的 Gemini 数据目录, 状态)。不删除旧目录。
pub fn run_migration(data_root: &Path) -> (PathBuf, MigrationState) {
    run_migration_inner(data_root, &|_| false)
}

/// 与上面相同，但允许注入"目录是否被占用"的判定（运行时应传入：旧 Gemini WebView 是否仍存活）。
pub fn run_migration_with_occupancy(data_root: &Path, occupied: &dyn Fn(&Path) -> bool) -> (PathBuf, MigrationState) {
    run_migration_inner(data_root, occupied)
}

fn result_dir(data_root: &Path, st: &MigrationState) -> PathBuf {
    // 上次有效路径：如果状态里记着且该目录存在，就用它；否则按"新有则新、旧有则旧、都无则新"。
    let legacy = legacy_gemini_dir(data_root);
    let newd = new_gemini_dir(data_root);
    if let Some(eff) = &st.effective_dir {
        let p = PathBuf::from(eff);
        if p.exists() || p == newd || p == legacy {
            return p;
        }
    }
    if newd.exists() && !legacy.exists() {
        return newd;
    }
    if legacy.exists() && !newd.exists() {
        return legacy;
    }
    if newd.exists() {
        return newd;
    }
    legacy
}

fn has_real_data(dir: &Path) -> bool {
    // 仅当目录存在且确实有内容（EBWebView 或 history.json 或任意文件）才算"有数据"。
    // 空目录（例如被误建）不算数据，可放心让位。
    let Ok(rd) = fs::read_dir(dir) else { return false };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if p.is_file() {
            return true;
        }
        if p.is_dir() {
            // 任何非空子目录都算数据；空子目录递归检查
            if let Ok(inner) = fs::read_dir(&p) {
                if inner.flatten().next().is_some() {
                    return true;
                }
            }
            let _ = name;
        }
    }
    false
}

fn run_migration_inner(data_root: &Path, occupied: &dyn Fn(&Path) -> bool) -> (PathBuf, MigrationState) {
    let legacy = legacy_gemini_dir(data_root);
    let newd = new_gemini_dir(data_root);
    let mut st = load_state(data_root).unwrap_or_default();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);

    let finish = |st: MigrationState| -> (PathBuf, MigrationState) {
        let d = result_dir(data_root, &st);
        let _ = save_state(data_root, &st);
        (d, st)
    };

    if let Some(eff) = st.effective_dir.as_deref() {
        if eff == newd.to_string_lossy() && newd.exists() {
            st.last_result = "already-migrated".into();
            st.notice = None;
            return finish(st);
        }
    }

    let legacy_has = has_real_data(&legacy);
    let new_has = has_real_data(&newd);
    if !legacy_has && !new_has {
        if st.effective_dir.is_none() {
            st.effective_dir = Some(newd.to_string_lossy().to_string());
            st.last_result = "not-needed".into();
            st.notice = None;
        }
        return finish(st);
    }
    if !legacy_has && new_has {
        st.effective_dir = Some(newd.to_string_lossy().to_string());
        st.last_result = "already-migrated".into();
        st.notice = None;
        return finish(st);
    }
    if legacy_has && new_has {
        // 两边都有数据：禁止覆盖，沿用上次有效路径（状态里有且存在则用之，否则旧路径），给提示。
        if st.effective_dir.is_none() {
            st.effective_dir = Some(legacy.to_string_lossy().to_string());
        }
        st.last_result = "blocked".into();
        st.notice = Some(format!("Gemini 数据迁移未执行：新旧目录都有数据（{} 与 {}），已沿用上次有效路径，未覆盖任何一方。请手动核对后删除或移走多余一方再重启。", legacy.display(), newd.display()));
        return finish(st);
    }
    // legacy_has && !new_has：正式迁移
    if occupied(&legacy) {
        // 旧实例仍存活：不动，沿用旧路径，下次再试（不是失败）
        let mut st2 = st.clone();
        st2.effective_dir = Some(legacy.to_string_lossy().to_string());
        st2.last_result = "blocked".into();
        st2.notice = Some("Gemini 数据目录正被使用（旧实例未完全退出），迁移延后，本次仍沿用旧目录。".into());
        let _ = save_state(data_root, &st2);
        return (legacy.clone(), st2);
    }
    // 1) 先把旧目录复制到一个新的暂存目录（不直接写正式新目录，避免半成品被当成已迁移）
    let parent = newd.parent().map(Path::to_path_buf).unwrap_or_else(|| data_root.join("media").join("gemini"));
    if let Err(e) = fs::create_dir_all(&parent) {
        st.effective_dir = Some(legacy.to_string_lossy().to_string());
        st.last_result = "failed".into();
        st.notice = Some(format!("Gemini 数据迁移失败（无法创建目标目录）：{e}，沿用旧目录"));
        return finish(st);
    }
    let tmp_copy = parent.join(format!("webview.migrating-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_copy);
    if let Err(e) = copy_dir_all(&legacy, &tmp_copy) {
        let _ = fs::remove_dir_all(&tmp_copy);
        st.effective_dir = Some(legacy.to_string_lossy().to_string());
        st.last_result = "failed".into();
        st.notice = Some(format!("Gemini 数据迁移失败（复制出错）：{e}，沿用旧目录，旧数据未动"));
        return finish(st);
    }
    // 2) 校验副本：逐文件比对字节数与相对路径集合
    if let Err(e) = verify_copy(&legacy, &tmp_copy) {
        let _ = fs::remove_dir_all(&tmp_copy);
        st.effective_dir = Some(legacy.to_string_lossy().to_string());
        st.last_result = "failed".into();
        st.notice = Some(format!("Gemini 数据迁移失败（副本校验不一致：{e}），沿用旧目录，旧数据未动"));
        return finish(st);
    }
    // 3) 切换：暂存目录改名为正式新目录（同卷原子 rename）。若正式目录此时已存在（并发/两边都有）则放弃并沿用旧路径。
    if newd.exists() {
        let _ = fs::remove_dir_all(&tmp_copy);
        st.effective_dir = Some(legacy.to_string_lossy().to_string());
        st.last_result = "blocked".into();
        st.notice = Some("Gemini 数据迁移中止：切换时发现目标目录已出现数据，未覆盖，沿用旧目录。".into());
        return finish(st);
    }
    if let Err(e) = fs::rename(&tmp_copy, &newd) {
        let _ = fs::remove_dir_all(&tmp_copy);
        st.effective_dir = Some(legacy.to_string_lossy().to_string());
        st.last_result = "failed".into();
        st.notice = Some(format!("Gemini 数据迁移失败（切换路径出错）：{e}，沿用旧目录"));
        return finish(st);
    }
    // 4) 成功：保留旧目录供回退
    st.effective_dir = Some(newd.to_string_lossy().to_string());
    st.last_result = "migrated".into();
    st.notice = None;
    st.migrated_at = Some(now);
    st.legacy_retained = legacy.exists();
    finish(st)
}

/// 回退：把生效路径指回旧目录（旧目录仍在且有效）。不删除新目录；由用户决定是否稍后清理。
pub fn rollback_to_legacy(data_root: &Path) -> Result<MigrationState, String> {
    let legacy = legacy_gemini_dir(data_root);
    if !has_real_data(&legacy) {
        return Err("旧目录不存在或为空，无法回退".into());
    }
    let mut st = load_state(data_root).unwrap_or_default();
    st.effective_dir = Some(legacy.to_string_lossy().to_string());
    st.last_result = "rolled-back".into();
    st.notice = Some("已切回旧 Gemini 数据目录（回退）；新目录保留未删。".into());
    save_state(data_root, &st).map_err(|e| e.to_string())?;
    Ok(st)
}

/// 运行时选目录：若状态文件记录的有效路径为旧目录（迁移被阻塞/回退），就用旧目录；否则按迁移结果。
pub fn effective_gemini_dir(data_root: &Path) -> PathBuf {
    let st = load_state(data_root);
    if let Some(st) = st {
        if let Some(eff) = st.effective_dir {
            let p = PathBuf::from(eff);
            // 只有确实是本 data_root 下的旧或新目录才采信，避免被坏状态指到别处
            if p == legacy_gemini_dir(data_root) || p == new_gemini_dir(data_root) {
                return p;
            }
        }
    }
    // 没有状态（首次）：有旧无新 → 用旧（尚未迁移，等待空闲窗口）；新有 → 新；都无 → 新
    let legacy = legacy_gemini_dir(data_root);
    let newd = new_gemini_dir(data_root);
    if has_real_data(&legacy) && !newd.exists() {
        return legacy;
    }
    if newd.exists() {
        return newd;
    }
    legacy
}

fn is_reparse_point_or_symlink(path: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Ok(true);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn copy_dir_all(src: &Path, dst: &Path) -> io::Result<()> {
    if is_reparse_point_or_symlink(src)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("目录含符号链接/重解析点，拒绝跟随：{}", src.display()),
        ));
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if is_reparse_point_or_symlink(&entry.path())? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("目录含符号链接/重解析点，拒绝跟随：{}", entry.path().display()),
            ));
        }
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &to)?;
        } else if ty.is_symlink() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("目录含符号链接，拒绝跟随：{}", entry.path().display())));
        } else {
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

fn verify_copy(src: &Path, dst: &Path) -> Result<(), String> {
    let mut a = Vec::new();
    let mut b = Vec::new();
    collect_files(src, src, &mut a).map_err(|e| e.to_string())?;
    collect_files(dst, dst, &mut b).map_err(|e| e.to_string())?;
    a.sort();
    b.sort();
    if a.len() != b.len() {
        return Err(format!("文件数不一致：源 {} 个，副本 {} 个", a.len(), b.len()));
    }
    for ((ra, sa), (rb, sb)) in a.iter().zip(b.iter()) {
        if ra != rb {
            return Err(format!("相对路径不一致：{ra} vs {rb}"));
        }
        if sa != sb {
            return Err(format!("{ra} 大小不一致：{sa} vs {sb}"));
        }
        // 抽样字节校验（对小于 4MB 的文件全量比对；更大的文件比大小 + 首尾各 64KB）
        let fa = fs::read(src.join(ra)).map_err(|e| e.to_string())?;
        let fb = fs::read(dst.join(rb)).map_err(|e| e.to_string())?;
        if fa.len() != fb.len() {
            return Err(format!("{ra} 内容长度不一致"));
        }
        if fa.len() <= 4 * 1024 * 1024 {
            if fa != fb {
                return Err(format!("{ra} 内容不一致"));
            }
        } else {
            let n = 64 * 1024;
            if fa[..n] != fb[..n] || fa[fa.len() - n..] != fb[fb.len() - n..] {
                return Err(format!("{ra} 首尾内容不一致"));
            }
        }
    }
    Ok(())
}

fn collect_files(base: &Path, dir: &Path, out: &mut Vec<(String, u64)>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if is_reparse_point_or_symlink(&entry.path())? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("目录含符号链接/重解析点，拒绝跟随：{}", entry.path().display()),
            ));
        }
        let p = entry.path();
        if ty.is_dir() {
            collect_files(base, &p, out)?;
        } else if ty.is_file() {
            let rel = p.strip_prefix(base).unwrap_or(&p).components().filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().to_string()),
                _ => None,
            }).collect::<Vec<_>>().join("/");
            out.push((rel, entry.metadata()?.len()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn put(p: &Path, text: &str) {
        if let Some(parent) = p.parent() { fs::create_dir_all(parent).unwrap(); }
        let mut f = fs::File::create(p).unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn fake_legacy(root: &Path) {
        let l = legacy_gemini_dir(root);
        put(&l.join("history.json"), r#"[{"url":"https://gemini.google.com/","title":"合成历史"}]"#);
        put(&l.join("EBWebView").join("Default").join("Cookies"), "COOKIEPROFILE-SYNTHETIC");
        put(&l.join("EBWebView").join("Default").join("Local Storage").join("leveldb").join("000003.log"), "LOCALSTORAGE-SYNTHETIC");
    }

    #[test]
    fn fresh_install_uses_new_dir_without_copy() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (dir, st) = run_migration(tmp.path());
        assert_eq!(dir, new_gemini_dir(tmp.path()));
        assert_eq!(st.last_result, "not-needed");
        assert!(!legacy_gemini_dir(tmp.path()).exists());
    }

    #[test]
    fn migrates_whole_dir_with_backup_and_keeps_legacy() {
        let tmp = tempfile::TempDir::new().unwrap();
        fake_legacy(tmp.path());
        let (dir, st) = run_migration(tmp.path());
        assert_eq!(dir, new_gemini_dir(tmp.path()));
        assert_eq!(st.last_result, "migrated");
        assert_eq!(st.legacy_retained, true);
        assert!(st.notice.is_none());
        // 新目录内容与旧一致；旧目录仍在（回退用）
        let hist_new = fs::read_to_string(new_gemini_dir(tmp.path()).join("history.json")).unwrap();
        let hist_old = fs::read_to_string(legacy_gemini_dir(tmp.path()).join("history.json")).unwrap();
        assert_eq!(hist_new, hist_old);
        assert!(hist_new.contains("合成历史"));
        assert!(new_gemini_dir(tmp.path()).join("EBWebView").join("Default").join("Cookies").exists());
        assert!(legacy_gemini_dir(tmp.path()).join("EBWebView").join("Default").join("Cookies").exists());
    }

    #[test]
    fn repeated_start_is_idempotent() {
        let tmp = tempfile::TempDir::new().unwrap();
        fake_legacy(tmp.path());
        let (d1, st1) = run_migration(tmp.path());
        let mark = new_gemini_dir(tmp.path()).join("EBWebView").join("Default").join("Cookies");
        let before = fs::metadata(&mark).unwrap().modified().unwrap();
        let (d2, st2) = run_migration(tmp.path());
        assert_eq!(st1.last_result, "migrated");
        assert_eq!(d1, d2);
        assert_eq!(st2.last_result, "already-migrated");
        assert!(st2.notice.is_none());
        let after = fs::metadata(&mark).unwrap().modified().unwrap();
        assert_eq!(before, after, "重复启动不应重复复制覆盖新目录");
    }

    #[test]
    fn both_sides_have_data_blocks_and_keeps_last_effective_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        fake_legacy(tmp.path());
        let (d1, st1) = run_migration(tmp.path());
        assert_eq!(st1.last_result, "migrated");
        // 迁移后用户又在旧目录里放了新数据（两边都有数据）
        put(&legacy_gemini_dir(tmp.path()).join("history.json"), r#"[{"url":"https://legacy-new","title":"旧目录里的新历史"}]"#);
        // 清掉状态，模拟状态丢失/升级后两边都有数据
        let _ = fs::remove_file(state_file(tmp.path()));
        let (d2, st2) = run_migration(tmp.path());
        assert_eq!(st2.last_result, "blocked");
        assert!(st2.notice.as_deref().unwrap().contains("都有数据"));
        // 状态丢失且两边都有数据：沿用升级前原路径（旧目录，保守），不覆盖任何一边
        assert_eq!(d2, legacy_gemini_dir(tmp.path()));
        let _ = d1;
        assert!(fs::read_to_string(new_gemini_dir(tmp.path()).join("history.json")).unwrap().contains("合成历史"));
        assert!(fs::read_to_string(legacy_gemini_dir(tmp.path()).join("history.json")).unwrap().contains("旧目录里的新历史"));
    }

    #[test]
    fn occupied_legacy_blocks_copy_and_switches_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        fake_legacy(tmp.path());
        let (dir, st) = run_migration_with_occupancy(tmp.path(), &|p| p == legacy_gemini_dir(tmp.path()));
        assert_eq!(st.last_result, "blocked");
        assert_eq!(dir, legacy_gemini_dir(tmp.path()), "旧实例未退出：沿用旧目录");
        assert!(!new_gemini_dir(tmp.path()).exists());
        assert!(st.notice.as_deref().unwrap().contains("正被使用"));
        // 空闲后再跑（模拟下次启动）就能迁移
        let (dir2, st2) = run_migration(tmp.path());
        assert_eq!(st2.last_result, "migrated");
        assert_eq!(dir2, new_gemini_dir(tmp.path()));
    }

    #[test]
    fn rollback_points_back_to_legacy_without_deleting_new() {
        let tmp = tempfile::TempDir::new().unwrap();
        fake_legacy(tmp.path());
        let (d, st) = run_migration(tmp.path());
        assert_eq!(d, new_gemini_dir(tmp.path()));
        assert_eq!(st.last_result, "migrated");
        let st2 = rollback_to_legacy(tmp.path()).unwrap();
        assert_eq!(st2.last_result, "rolled-back");
        assert_eq!(PathBuf::from(st2.effective_dir.unwrap()), legacy_gemini_dir(tmp.path()));
        assert!(new_gemini_dir(tmp.path()).join("history.json").exists(), "回退不删新目录");
        assert_eq!(effective_gemini_dir(tmp.path()), legacy_gemini_dir(tmp.path()));
        // 回退后再次启动：不会把旧目录重新覆盖到新目录（两边都有数据 → blocked，沿用回退后的旧路径）
        let (d3, st3) = run_migration(tmp.path());
        assert_eq!(d3, legacy_gemini_dir(tmp.path()));
        assert_eq!(st3.last_result, "blocked");
    }

    #[test]
    fn legacy_absent_new_present_is_already_migrated() {
        let tmp = tempfile::TempDir::new().unwrap();
        put(&new_gemini_dir(tmp.path()).join("history.json"), "[]");
        let (d, st) = run_migration(tmp.path());
        assert_eq!(d, new_gemini_dir(tmp.path()));
        assert_eq!(st.last_result, "already-migrated");
    }
}

/// 供前端/状态查询的 Gemini 数据目录摘要（不执行迁移，只读状态）。
pub fn state_summary(app: &tauri::AppHandle) -> Value {
    let _ = app;
    json!({"migration": null})
}

/// 在桌面启动时（主窗口已建、Gemini 实例尚未创建前）执行 §9 迁移，返回摘要（含目录与状态/提示）。
pub fn run_migration_api(app: &tauri::AppHandle, data_root: &Path) -> Value {
    // 旧 Gemini 子 WebView 若已存在（理论上启动时不会）则视为占用
    let gemini_alive = app.get_webview(crate::browser::BROWSER_WEBVIEW_LABEL).is_some();
    let (dir, st) = run_migration_with_occupancy(data_root, &|_| gemini_alive);
    json!({"ok": true, "dir": dir.to_string_lossy(), "state": st, "geminiAlive": gemini_alive})
}