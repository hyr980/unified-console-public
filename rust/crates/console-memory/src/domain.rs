pub const HANDOVER_ROOT: &str = "交接";
pub const HANDOVER_UNKNOWN: &str = "未分类";

pub fn domain_of_category(category: &str) -> &'static str {
    let c = category.trim();
    if c == HANDOVER_ROOT
        || c.starts_with(&format!("{HANDOVER_ROOT}\\"))
        || c.starts_with(&format!("{HANDOVER_ROOT}/"))
    {
        "handover"
    } else {
        "memory"
    }
}

pub fn handover_workspace_label(ws: &str) -> String {
    let s = ws.trim();
    if s.is_empty() {
        return HANDOVER_UNKNOWN.to_string();
    }
    let norm = s.replace('\\', "/");
    norm.split('/')
        .filter(|p| !p.is_empty())
        .next_back()
        .unwrap_or(HANDOVER_UNKNOWN)
        .to_string()
}

pub fn handover_category(workspace: Option<&str>) -> String {
    let w = workspace.unwrap_or("").trim();
    if w.is_empty() {
        format!("{HANDOVER_ROOT}\\{HANDOVER_UNKNOWN}")
    } else {
        format!("{HANDOVER_ROOT}\\{}", handover_workspace_label(w))
    }
}

pub fn handover_workspace_from_row(workspace_key: Option<&str>, category: &str) -> String {
    if let Some(wk) = workspace_key.filter(|s| !s.trim().is_empty()) {
        return wk.trim().to_string();
    }
    if let Some(rest) = category
        .strip_prefix(&format!("{HANDOVER_ROOT}\\"))
        .or_else(|| category.strip_prefix(&format!("{HANDOVER_ROOT}/")))
    {
        if !rest.trim().is_empty() {
            return rest.trim().to_string();
        }
    }
    HANDOVER_UNKNOWN.to_string()
}

const FLOW_WORDS: &[&str] = &[
    "本轮", "这轮", "上一轮", "下一轮", "今天", "这次会话", "已完成", "已做完", "做完", "跑完",
    "处理了", "已推", "已交付", "推到", "提交", "待办", "下一步", "明天", "未做", "未闭环", "计划", "刚",
];

pub fn classify_domain(text: &str) -> (&'static str, Vec<&'static str>) {
    let hits: Vec<&'static str> = FLOW_WORDS
        .iter()
        .copied()
        .filter(|w| text.contains(w))
        .collect();
    if hits.len() >= 2 {
        ("handover", hits)
    } else {
        ("memory", hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handover_category_uses_workspace_basename() {
        assert_eq!(handover_category(Some(r"D:\work\unified-console")), "交接\\unified-console");
        assert_eq!(handover_category(Some("/home/user/vr-aichat/")), "交接\\vr-aichat");
        assert_eq!(handover_category(None), "交接\\未分类");
        assert_eq!(domain_of_category("交接\\unified-console"), "handover");
        assert_eq!(domain_of_category("方法论"), "memory");
    }
}
