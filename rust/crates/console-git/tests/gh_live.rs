//! 真 gh 的**一次性只读冒烟**（依赖网络，默认忽略）。
//!
//! 跑法：`cargo test -p console-git --test gh_live -- --ignored --nocapture`
//!
//! ⚠️ 只用公开仓库（cli/cli）做只读查询：不碰别人的库、不发生任何写操作。
//! 写操作（Star / Fork / 推送）不在这里验 —— 按 #4720 只能用模拟响应验。

/// `/commits` 只回默认分支的历史，非默认分支的 head 必须靠补拉进来。
///
/// 反判据：不做补拉时，`branches` 里每个 head 都不在 `commits` 里 —— 这条会红。
#[test]
#[ignore]
fn repo_graph_covers_non_default_branch_heads() {
    // limit=8：分支最多 8 个，补拉上限也是 8，能全覆盖
    let g = console_git::gh::repo_graph("cli", "cli", 8).expect("只读查询该成功");
    let shas: Vec<String> = g["commits"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["sha"].as_str().map(|s| s.to_string()))
        .collect();
    let branches = g["branches"].as_array().unwrap().clone();
    assert!(!branches.is_empty(), "该拿得到分支：{g}");

    let missing: Vec<String> = branches
        .iter()
        .filter_map(|b| {
            let head = b["head"].as_str()?;
            let name = b["name"].as_str().unwrap_or("").to_string();
            if shas.iter().any(|s| s == head) {
                None
            } else {
                Some(name)
            }
        })
        .filter(|n| !n.is_empty())
        .collect();

    println!(
        "branches={} commits={} missing_heads={missing:?}",
        branches.len(),
        shas.len()
    );
    assert!(
        missing.is_empty(),
        "非默认分支的 head 也要在提交集里（否则画不出分支实体）：{missing:?}"
    );
}
