use std::fmt;

#[derive(Debug)]
pub enum MemoryError {
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    /// 无法保证不撞号，已停止发号。
    AllocatorUnsafe(String),
    /// 无法验证外部遗忘墓碑来源或恢复代际，已封锁敏感读取（正文/版本/搜索/召回/导出）。
    ContentReadBlocked(String),
    InvalidArgument(String),
    NotFound(String),
    Forbidden(String),
    Conflict(String),
}

pub type Result<T> = std::result::Result<T, MemoryError>;

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MemoryError::Io(e) => write!(f, "io error: {e}"),
            MemoryError::Sqlite(e) => write!(f, "sqlite error: {e}"),
            MemoryError::AllocatorUnsafe(e) => write!(f, "allocator stopped: {e}"),
            MemoryError::ContentReadBlocked(e) => write!(f, "content read blocked: {e}"),
            MemoryError::InvalidArgument(e) => write!(f, "invalid argument: {e}"),
            MemoryError::NotFound(e) => write!(f, "not found: {e}"),
            MemoryError::Forbidden(e) => write!(f, "forbidden: {e}"),
            MemoryError::Conflict(e) => write!(f, "conflict: {e}"),
        }
    }
}

impl std::error::Error for MemoryError {}

impl From<std::io::Error> for MemoryError {
    fn from(value: std::io::Error) -> Self {
        MemoryError::Io(value)
    }
}

impl From<rusqlite::Error> for MemoryError {
    fn from(value: rusqlite::Error) -> Self {
        MemoryError::Sqlite(value)
    }
}
