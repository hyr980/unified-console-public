// SPDX-License-Identifier: GPL-3.0-only
//! 工作区路径规范化与文件系统身份。只读取路径元数据，不创建或修改用户目录。
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::{MemoryError, MemoryStore, Result};

fn invalid(s: impl Into<String>) -> MemoryError {
    MemoryError::InvalidArgument(s.into())
}

#[derive(Debug, Clone)]
struct Parsed {
    root: String,
    parts: Vec<String>,
    windows: bool,
}

impl Parsed {
    fn render(&self) -> String {
        if self.parts.is_empty() {
            self.root.clone()
        } else {
            format!("{}{}", self.root, self.parts.join(if self.windows { "\\" } else { "/" }))
        }
    }
    fn native(&self) -> bool {
        if cfg!(windows) { self.windows } else { !self.windows }
    }
}

fn is_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn split_root(raw: &str) -> Result<(String, String, bool)> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(invalid("workspace path must not be empty"));
    }
    if t.contains('\0') {
        return Err(invalid("workspace path must not contain NUL"));
    }

    // Windows 扩展路径（canonicalize 返回的形式）。
    let mut s = t.to_string();
    let mixed = t.replace('/', "\\");
    if let Some(rest) = mixed.strip_prefix("\\\\?\\UNC\\") {
        s = format!("\\\\{rest}");
    } else if let Some(rest) = mixed.strip_prefix("\\\\?\\") {
        if is_drive(rest) {
            s = rest.to_string();
        } else if rest.starts_with("Volume{") {
            let (volume, tail) = rest.split_once('\\').unwrap_or((rest, ""));
            return Ok((format!("\\\\?\\{volume}\\"), tail.to_string(), true));
        } else {
            return Err(invalid(format!("unsupported Windows workspace path: {t}")));
        }
    } else if mixed.starts_with("\\\\.\\") && (cfg!(windows) || t.starts_with("\\\\")) {
        return Err(invalid(format!("unsupported Windows device path: {t}")));
    }

    if is_drive(&s) {
        let drive = (s.as_bytes()[0] as char).to_ascii_uppercase();
        return Ok((format!("{drive}:\\"), s[2..].replace('/', "\\"), true));
    }
    let w = s.replace('/', "\\");
    if w.starts_with("\\\\") && (cfg!(windows) || s.starts_with("\\\\")) {
        let mut it = w[2..].split('\\');
        let server = it.next().unwrap_or("");
        let share = it.next().unwrap_or("");
        if server.is_empty() || share.is_empty() || matches!(server, "." | "..") || matches!(share, "." | "..") {
            return Err(invalid(format!("UNC workspace path requires server and share: {t}")));
        }
        // UNC 根去掉尾分隔符时无法统一拼接，单独在渲染前处理。
        return Ok((format!("\\\\{server}\\{share}\\"), it.collect::<Vec<_>>().join("\\"), true));
    }
    if s.starts_with('/') {
        return Ok(("/".to_string(), s, false));
    }
    Err(invalid(format!("workspace path must be an absolute path: {t}")))
}

fn parse(raw: &str, allow_parent: bool) -> Result<Parsed> {
    let (mut root, rest, windows) = split_root(raw)?;
    let mut parts: Vec<String> = Vec::new();
    for part in rest.split(if windows { '\\' } else { '/' }) {
        match part {
            "" | "." => {}
            ".." if !allow_parent => parts.push("..".into()),
            ".." => {
                if parts.pop().is_none() {
                    return Err(invalid(format!("workspace path escapes its root: {}", raw.trim())));
                }
            }
            _ => parts.push(part.to_string()),
        }
    }
    if windows && root.starts_with("\\\\") && !root.starts_with("\\\\?\\") && parts.is_empty() {
        root.pop();
    }
    Ok(Parsed { root, parts, windows })
}

/// 校验并规范化绝对路径（Windows 盘符/UNC 与 POSIX），消除重复分隔符和点段。
/// 保留首次登记的大小写；文件系统别名由注册与解析接口进一步核对。
pub fn normalize_abs_path(raw: &str) -> Result<String> {
    Ok(parse(raw, true)?.render())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathIdentity {
    pub canonical: String,
    windows: bool,
    fs_id: Option<(u64, u64)>,
    suffix: Vec<String>,
}

#[cfg(windows)]
fn fs_id(path: &Path) -> Result<Option<(u64, u64)>> {
    use std::ffi::c_void;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct ByHandleFileInformation {
        attributes: u32,
        creation: [u32; 2],
        access: [u32; 2],
        write: [u32; 2],
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(handle: *mut c_void, info: *mut ByHandleFileInformation) -> i32;
    }
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let mut info = ByHandleFileInformation::default();
    // Safety: file 持有有效句柄，info 是对应的可写结构。
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as *mut c_void, &mut info) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let index = ((info.index_high as u64) << 32) | info.index_low as u64;
    if index == 0 {
        Ok(None)
    } else {
        Ok(Some((info.volume_serial as u64, index)))
    }
}

#[cfg(unix)]
fn fs_id(path: &Path) -> Result<Option<(u64, u64)>> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(path)?;
    Ok(Some((m.dev(), m.ino())))
}

#[cfg(not(any(windows, unix)))]
fn fs_id(_path: &Path) -> Result<Option<(u64, u64)>> {
    Ok(None)
}

fn missing(e: &std::io::Error) -> bool {
    e.kind() == ErrorKind::NotFound
}

fn utf8(path: PathBuf) -> Result<String> {
    path.into_os_string()
        .into_string()
        .map_err(|_| invalid("resolved workspace path is not valid UTF-8"))
}

/// POSIX 中 .. 必须在解析符号链接之后处理；Windows 普通路径由系统先做词法规范化。
fn posix_actual_order(raw: &str) -> Result<String> {
    let p = parse(raw, false)?;
    let mut current = PathBuf::from("/");
    for part in p.parts {
        if part == ".." {
            match fs::canonicalize(&current) {
                Ok(c) => current = c,
                Err(e) if missing(&e) => {
                    return Err(invalid(format!(
                        "cannot resolve '..' through a missing workspace path: {}",
                        raw.trim()
                    )));
                }
                Err(e) => return Err(e.into()),
            }
            if !current.pop() {
                return Err(invalid(format!("workspace path escapes its root: {}", raw.trim())));
            }
        } else {
            current.push(part);
        }
    }
    utf8(current)
}

fn fold(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            let first = u.next().unwrap();
            if u.next().is_none() { first } else { c }
        })
        .collect::<String>()
        .to_lowercase()
}

impl PathIdentity {
    pub(crate) fn same(&self, other: &Self) -> bool {
        if self.windows != other.windows {
            return false;
        }
        if let (Some(a), Some(b)) = (self.fs_id, other.fs_id) {
            if self.suffix.is_empty() && other.suffix.is_empty() {
                // 两个真实存在的对象以文件系统身份为准，兼容 Windows 区分大小写的目录。
                return a == b;
            }
            if a == b && self.suffix.len() == other.suffix.len() {
                let same_suffix = self.suffix.iter().zip(&other.suffix).all(|(x, y)| {
                    if self.windows { fold(x) == fold(y) } else { x == y }
                });
                if same_suffix {
                    return true;
                }
            }
        }
        if self.windows {
            fold(&self.canonical) == fold(&other.canonical)
        } else {
            self.canonical == other.canonical
        }
    }
}

/// POSIX 的 .. 可能跨过符号链接；登记时保存实际解析结果。
pub(crate) fn registration_path(raw: &str) -> Result<String> {
    let lexical = normalize_abs_path(raw)?;
    let p = parse(raw, false)?;
    if p.native() && !p.windows && p.parts.iter().any(|part| part == "..") {
        return Ok(identity(raw)?.canonical);
    }
    Ok(lexical)
}

pub(crate) fn key(raw: &str) -> Result<String> {
    let id = identity(raw)?;
    Ok(if id.windows { fold(&id.canonical) } else { id.canonical })
}

pub(crate) fn identity(raw: &str) -> Result<PathIdentity> {
    let parsed = parse(raw, true)?;
    let lexical = parsed.render();
    if !parsed.native() {
        return Ok(PathIdentity {
            canonical: lexical,
            windows: parsed.windows,
            fs_id: None,
            suffix: Vec::new(),
        });
    }
    let raw_parts = parse(raw, false)?;
    let start = if !parsed.windows && raw_parts.parts.iter().any(|p| p == "..") {
        posix_actual_order(raw)?
    } else {
        lexical.clone()
    };

    let mut current = PathBuf::from(&start);
    let mut suffix: Vec<String> = Vec::new();
    loop {
        match fs::canonicalize(&current) {
            Ok(actual) => {
                let id = fs_id(&actual)?;
                let actual_s = utf8(actual)?;
                let mut p = parse(&actual_s, true)?;
                // UNC 共享根在渲染时空后缀会去掉尾分隔符；重新解析可恢复。
                p.parts.extend(suffix.iter().rev().cloned());
                if p.windows && p.root.starts_with("\\\\") && !p.root.starts_with("\\\\?\\") {
                    if !p.parts.is_empty() && !p.root.ends_with('\\') {
                        p.root.push('\\');
                    } else if p.parts.is_empty() && p.root.ends_with('\\') {
                        p.root.pop();
                    }
                }
                if id.is_none() {
                    return Ok(PathIdentity {
                        canonical: p.render(),
                        windows: p.windows,
                        fs_id: None,
                        suffix: Vec::new(),
                    });
                }
                suffix.reverse();
                return Ok(PathIdentity {
                    canonical: p.render(),
                    windows: p.windows,
                    fs_id: id,
                    suffix,
                });
            }
            Err(e) if missing(&e) => {
                match fs::symlink_metadata(&current) {
                    Ok(_) => {
                        return Err(invalid(format!(
                            "workspace path contains an unresolved link: {}",
                            current.display()
                        )));
                    }
                    Err(meta) if missing(&meta) => {}
                    Err(meta) => return Err(meta.into()),
                }
                let Some(name) = current.file_name() else {
                    // 整个驱动器或共享尚不存在：只能使用词法结果。
                    return Ok(PathIdentity {
                        canonical: lexical,
                        windows: parsed.windows,
                        fs_id: None,
                        suffix: Vec::new(),
                    });
                };
                suffix.push(
                    name.to_str()
                        .ok_or_else(|| invalid("workspace path is not valid UTF-8"))?
                        .to_string(),
                );
                if !current.pop() {
                    return Err(invalid("cannot resolve workspace path"));
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn looks_absolute(s: &str) -> bool {
    let t = s.trim();
    is_drive(t) || t.starts_with('/') || t.starts_with("\\\\")
}

/// 比较登记范围；稳定 WS 编号和非路径范围保持精确匹配。
pub(crate) fn same_scope(a: &str, b: &str) -> Result<bool> {
    if !looks_absolute(a) || !looks_absolute(b) {
        return Ok(a == b);
    }
    let ai = identity(a)?;
    let bi = identity(b)?;
    Ok(ai.same(&bi))
}

#[derive(Debug, Clone)]
pub(crate) struct WorkspaceRow {
    pub id: i64,
    pub scope_key: String,
    pub abs_path: String,
    pub archived: bool,
}

pub(crate) fn workspace_rows(conn: &Connection) -> Result<Vec<WorkspaceRow>> {
    let mut stmt = conn.prepare(
        "SELECT workspace_id,scope_key,abs_path,archived FROM phase4_workspaces ORDER BY workspace_id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(WorkspaceRow {
                id: r.get(0)?,
                scope_key: r.get(1)?,
                abs_path: r.get(2)?,
                archived: r.get::<_, i64>(3)? != 0,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn stored_matches(requested: &PathIdentity, stored: &str, raw: &str) -> Result<bool> {
    if !looks_absolute(stored) {
        return Ok(stored == raw);
    }
    Ok(requested.same(&identity(stored)?))
}

pub(crate) fn find_matches(conn: &Connection, raw: &str) -> Result<Vec<WorkspaceRow>> {
    let requested = identity(raw)?;
    let mut out = Vec::new();
    for row in workspace_rows(conn)? {
        if stored_matches(&requested, &row.abs_path, raw)? {
            out.push(row);
        }
    }
    Ok(out)
}

/// 在创建对象的同一核心事务中复核，避免并发注册等价路径。
pub(crate) fn check_new_workspaces(conn: &Connection, object_ids: &[i64]) -> Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='phase4_workspaces')",
        [], |r| r.get(0),
    )?;
    if !exists {
        return Ok(());
    }
    let rows = workspace_rows(conn)?;
    for id in object_ids {
        if let Some(new) = rows.iter().find(|w| w.id == *id) {
            for old in &rows {
                if old.id != new.id && same_scope(&old.abs_path, &new.abs_path)? {
                    return Err(MemoryError::Conflict(format!(
                        "workspace already registered at equivalent absolute path: {}",
                        new.abs_path
                    )));
                }
            }
        }
    }
    Ok(())
}

impl MemoryStore {
    pub(crate) fn p4_find_workspace_path(&self, raw: &str) -> Result<Option<WorkspaceRow>> {
        let mut matches = find_matches(&self.core, raw)?;
        if matches.len() > 1 {
            return Err(MemoryError::Conflict(format!(
                "ambiguous workspace path: existing workspaces {:?} refer to the same path; none were changed",
                matches.iter().map(|w| w.scope_key.clone()).collect::<Vec<_>>()
            )));
        }
        Ok(matches.pop())
    }
}
