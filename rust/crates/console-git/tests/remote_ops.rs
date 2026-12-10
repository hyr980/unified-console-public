//! 远端链路（fetch / pull / push / diverged）的验收。
//!
//! ⚠️ 用**本地 bare 仓库**当 origin，不碰网络：既不用 GitHub 凭据，
//! 也不会因为断网/代理让测试假红。验的是「我们怎么调 git、怎么解结果」，
//! 不是 GitHub 的行为。
//!
//! 判据重点全在「不替用户乱来」那几条：
//!   · fetch 只动远端引用，不碰工作区
//!   · pull 分叉时**不改历史**，返回 diverged + 两侧信息
//!   · push 被拒时**不自动强推**，如实报原因
//!   · push 成功要记归因，且一笔推送覆盖它带的每个节点

use console_git::attribution;
use console_git::ops;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Remote {
    _tmp: tempfile::TempDir,
    /// 本地工作仓库
    work: PathBuf,
    /// bare 仓库（当 origin）
    bare: PathBuf,
    attr: PathBuf,
}

fn git_at(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=测试",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "credential.helper=",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "core.quotepath=false",
            // push 到本地 bare 用 file 传输，显式允许（新版 git 默认禁 file://）
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} 跑不起来：{e}"));
    assert!(
        out.status.success(),
        "git {args:?} 失败：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// 按预览结果组一份「确认基线」（#4777①：真推必须带这个）。
fn expect_for(work: &Path, remote: &str, branch: Option<&str>) -> ops::PushExpectation {
    let pv = ops::push_preview(work, remote, branch).expect("预览该成功");
    ops::PushExpectation {
        head: pv["head"].as_str().unwrap_or("").to_string(),
        branch: pv["branch"].as_str().unwrap_or("").to_string(),
        remote: pv["remote"].as_str().unwrap_or("").to_string(),
        target_branch: pv["targetBranch"].as_str().unwrap_or("").to_string(),
    }
}

/// 只用来「让别的校验先报错」的基线（故意不对）。
fn dummy_expect() -> ops::PushExpectation {
    ops::PushExpectation {
        head: "0000000000000000000000000000000000000000".to_string(),
        ..Default::default()
    }
}
/// 造好：bare origin + 一个已推过一笔的本地仓库。
fn setup() -> Remote {
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("origin.git");
    std::fs::create_dir_all(&bare).unwrap();
    git_at(&bare, &["init", "--bare"]);

    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    git_at(&work, &["init"]);
    git_at(
        &work,
        &["remote", "add", "origin", &bare.to_string_lossy()],
    );
    std::fs::write(work.join("a.txt"), "1\n").unwrap();
    git_at(&work, &["add", "-A"]);
    git_at(&work, &["commit", "-m", "初始化"]);
    git_at(&work, &["push", "-u", "origin", "main"]);

    let attr = tmp.path().join("gitdata");
    Remote {
        _tmp: tmp,
        work,
        bare,
        attr,
    }
}

/// 另一个克隆，用来模拟「别人推了新东西」。
fn other_clone(r: &Remote) -> PathBuf {
    let other = r._tmp.path().join("other");
    git_at(
        r._tmp.path(),
        &["clone", &r.bare.to_string_lossy(), &other.to_string_lossy()],
    );
    other
}

// ================================================================ fetch

/// fetch 只更新远端引用，**不碰工作区**。
#[tokio::test]
async fn fetch_updates_refs_without_touching_worktree() {
    let r = setup();
    // 别人推了一笔上去
    let other = other_clone(&r);
    std::fs::write(other.join("b.txt"), "别人的改动\n").unwrap();
    git_at(&other, &["add", "-A"]);
    git_at(&other, &["commit", "-m", "别人的提交"]);
    git_at(&other, &["push", "origin", "main"]);

    let had_b = r.work.join("b.txt").exists();
    assert!(!had_b, "本地一开始没有 b.txt");

    let v = ops::fetch(&r.work, "origin").expect("fetch 应该成功");
    assert_eq!(v["remote"], "origin");
    assert_eq!(v["updated"], true, "远端引用该更新了：{v}");

    // 真判据：远端引用前进了，工作区没被碰
    assert!(
        !r.work.join("b.txt").exists(),
        "fetch 不能改工作区（b.txt 不该出现）"
    );
    let remote_sha = git_at(&r.work, &["rev-parse", "refs/remotes/origin/main"]);
    let other_sha = git_at(&other, &["rev-parse", "HEAD"]);
    assert_eq!(remote_sha, other_sha, "远端引用要指向别人的提交");
    // 本地 HEAD 没动
    assert_ne!(git_at(&r.work, &["rev-parse", "HEAD"]), other_sha);
}

// ================================================================ pull

/// 本地落后、无独有提交 → 快进拉回。
#[tokio::test]
async fn pull_fast_forwards_when_behind_only() {
    let r = setup();
    let other = other_clone(&r);
    std::fs::write(other.join("b.txt"), "别人的改动\n").unwrap();
    git_at(&other, &["add", "-A"]);
    git_at(&other, &["commit", "-m", "别人的提交"]);
    git_at(&other, &["push", "origin", "main"]);

    let out = ops::pull(&r.work, "origin", "fish", "鱼", &r.attr).expect("pull 应该成功");
    let v = match out {
        ops::PullOutcome::Done(v) => v,
        other => panic!("这该是快进拉取，不是 {other:?}"),
    };
    assert_eq!(v["fastForward"], true, "本地没独有提交，就是快进：{v}");
    assert_eq!(v["changed"], true);
    assert!(r.work.join("b.txt").exists(), "工作区要拿到别人的文件");
    // 拉取记了归因
    let recs = attribution::read_for_repo_merged(&r.attr, &r.work.to_string_lossy()).0;
    assert!(
        recs.iter().any(|x| x["kind"] == "pull"),
        "pull 要记归因：{recs:?}"
    );
}

#[tokio::test]
async fn pull_uses_the_configured_upstream_branch() {
    let r = setup();
    let other = other_clone(&r);
    std::fs::write(other.join("hotfix.txt"), "hotfix").unwrap();
    git_at(&other, &["add", "-A"]);
    git_at(&other, &["commit", "-m", "hotfix"]);
    git_at(&other, &["push", "origin", "HEAD:refs/heads/hotfix"]);
    git_at(&r.work, &["fetch", "origin"]);
    git_at(&r.work, &["branch", "--set-upstream-to=origin/hotfix", "main"]);

    let out = ops::pull(&r.work, "origin", "fish", "fish", &r.attr).unwrap();
    assert!(matches!(out, ops::PullOutcome::Done(v) if v["fastForward"] == true));
    assert_eq!(git_at(&r.work, &["rev-parse", "HEAD"]), git_at(&other, &["rev-parse", "HEAD"]));
}

/// ⚠️ 核心判据：分叉时**不偷偷改历史**，返回 diverged 且两侧信息都给。
///
/// 反判据：如果实现偷偷 merge / rebase / reset，本地历史就变了（SHA 变了、
/// 多出提交），这条会红。
#[tokio::test]
async fn pull_reports_diverged_without_rewriting_history() {
    let r = setup();
    // 远端有人推一笔
    let other = other_clone(&r);
    std::fs::write(other.join("remote.txt"), "远端\n").unwrap();
    git_at(&other, &["add", "-A"]);
    git_at(&other, &["commit", "-m", "远端的一笔"]);
    git_at(&other, &["push", "origin", "main"]);

    // 本地也提交一笔（形成分叉）
    std::fs::write(r.work.join("local.txt"), "本地\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "本地的一笔"]);
    let local_head_before = git_at(&r.work, &["rev-parse", "HEAD"]);

    let out = ops::pull(&r.work, "origin", "fish", "鱼", &r.attr).expect("pull 不该报错，要返回 diverged");
    let v = match out {
        ops::PullOutcome::Diverged(v) => v,
        ops::PullOutcome::Done(v) => panic!("这是分叉，不该当普通拉取处理：{v}"),
        ops::PullOutcome::NoUpstream(v) => panic!("不该没 upstream：{v}"),
    };
    assert_eq!(v["ahead"], 1, "本地领先 1 笔");
    assert_eq!(v["behind"], 1, "落后 1 笔");
    assert!(
        !v["localOnly"].as_array().unwrap().is_empty(),
        "要给本地独有提交：{v}"
    );
    assert!(
        !v["remoteOnly"].as_array().unwrap().is_empty(),
        "要给远端独有提交：{v}"
    );

    // 真判据：本地历史没被改写，也没多出合并提交
    assert_eq!(
        git_at(&r.work, &["rev-parse", "HEAD"]),
        local_head_before,
        "分叉时本地 HEAD 不能动"
    );
    assert!(
        !r.work.join("remote.txt").exists(),
        "分叉时不能偷偷把远端文件拉进工作区"
    );
    assert!(!ops::is_merging(&r.work), "不能偷偷开一次合并");
}

/// 脏工作区挡拉取 → dirty-worktree，改动不丢。
#[tokio::test]
async fn pull_refuses_dirty_worktree() {
    let r = setup();
    std::fs::write(r.work.join("a.txt"), "我还没提交\n").unwrap();
    let e = ops::pull(&r.work, "origin", "fish", "鱼", &r.attr).unwrap_err();
    assert!(e.starts_with("dirty-worktree"), "{e:?}");
    assert_eq!(
        std::fs::read_to_string(r.work.join("a.txt")).unwrap(),
        "我还没提交\n",
        "改动不能被丢"
    );
    assert!(attribution::read_for_repo_merged(&r.attr, &r.work.to_string_lossy()).0.is_empty(), "失败的拉取不该记归因");
}

// ================================================================ push

/// push 成功要记归因，且**一笔推送覆盖它带的每个节点**。
#[tokio::test]
async fn push_records_attribution_for_all_shas() {
    let r = setup();
    // 本地两笔要一起推上去
    std::fs::write(r.work.join("x.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "第一笔"]);
    std::fs::write(r.work.join("y.txt"), "2\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "第二笔"]);

    let out = ops::push(&r.work, "origin", None, "fish", "蓝色大肥鱼", &r.attr, &expect_for(&r.work, "origin", None)).expect("push 该成功");
    let v = match out {
        ops::PushOutcome::Done(v) => v,
        ops::PushOutcome::Rejected(v) => panic!("不该被拒：{v}"),
    };
    assert_eq!(v["remote"], "origin");
    assert_eq!(v["branch"], "main");

    let shas: Vec<String> = v["shas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect();
    assert_eq!(shas.len(), 2, "这次推了两笔，要记两条 SHA：{v}");

    // 归因：一条 push 记录带两个 sha，两个都能查到推送者
    let recs = attribution::read_for_repo_merged(&r.attr, &r.work.to_string_lossy()).0;
    let push_rec = recs
        .iter()
        .find(|x| x["kind"] == "push")
        .expect("必须有 push 记录");
    assert_eq!(push_rec["shas"].as_array().unwrap().len(), 2);
    assert_eq!(push_rec["agentName"], "蓝色大肥鱼");
    for sha in &shas {
        let who = attribution::operator_for(&recs, sha);
        assert_eq!(who["pushedBy"], "蓝色大肥鱼", "每笔都要查到推送者");
    }

    // 真判据：远端真拿到了
    let remote_head = git_at(&r.bare, &["rev-parse", "refs/heads/main"]);
    assert_eq!(remote_head, git_at(&r.work, &["rev-parse", "HEAD"]));
}

/// ⚠️ 指定分支推送：归因与 head 必须按**被推的那条分支**算，不能按 HEAD。
///
/// 反判据（2026-12-10 复审）：实现若还拿 `HEAD` 算范围，当前在 main 时推 feature，
/// 记进归因的会是 main 的新提交 —— 推的内容和记的署名人/提交对不上，这条会红。
#[tokio::test]
async fn push_named_branch_uses_that_branch_not_head() {
    let r = setup();
    // feature 上两笔（远端没有这条分支 → 整条链）
    git_at(&r.work, &["checkout", "-b", "feature"]);
    std::fs::write(r.work.join("f1.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "feature 一笔"]);
    let feature_tip = git_at(&r.work, &["rev-parse", "HEAD"]);

    // 回到 main 再加一笔（HEAD 变成 main 的提交）
    git_at(&r.work, &["checkout", "main"]);
    std::fs::write(r.work.join("m1.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "main 一笔"]);
    let main_tip = git_at(&r.work, &["rev-parse", "HEAD"]);
    assert_ne!(feature_tip, main_tip);

    // 当前在 main，但显式推 feature
    let out = ops::push(&r.work, "origin", Some("feature"), "fish", "鱼", &r.attr, &expect_for(&r.work, "origin", Some("feature")))
        .expect("推指定分支该成功");
    let v = match out {
        ops::PushOutcome::Done(v) => v,
        ops::PushOutcome::Rejected(v) => panic!("不该被拒：{v}"),
    };
    assert_eq!(v["branch"], "feature");
    assert_eq!(v["head"], feature_tip, "head 必须是 feature 的末端，不是 main 的");

    // 归因里不能出现 main 那笔
    let shas: Vec<String> = v["shas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect();
    assert!(!shas.contains(&main_tip), "main 的提交不该记进推 feature 的归因：{v}");

    // 远端真拿到了 feature
    let remote_feature = git_at(&r.bare, &["rev-parse", "refs/heads/feature"]);
    assert_eq!(remote_feature, feature_tip);
}

/// 推送预览：只算要推什么，**一个字节都不写到远端**（定案 #4759 两段式的第一步）。
#[tokio::test]
async fn push_preview_does_not_touch_remote() {
    let r = setup();
    std::fs::write(r.work.join("x.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "待推的一笔"]);

    let before = git_at(&r.bare, &["rev-parse", "refs/heads/main"]);
    let v = ops::push_preview(&r.work, "origin", None).expect("预览该成功");
    let after = git_at(&r.bare, &["rev-parse", "refs/heads/main"]);

    assert_eq!(before, after, "预览不能动远端");
    assert_eq!(v["branch"], "main");
    assert_eq!(v["firstPush"], false, "已有上游");
    assert_eq!(v["shas"].as_array().unwrap().len(), 1, "要推的是一笔：{v}");
    // 预览不改工作区
    assert_eq!(ops::current_branch(&r.work).unwrap(), "main");
}

/// 首次推送要**建立上游**：否则推完仍是「无上游」，下次又被当成首次推。
///
/// 反判据：不带 --set-upstream 时 `@{u}` 解析失败 —— 这条会红。
#[tokio::test]
async fn push_sets_upstream_for_new_branch() {
    let r = setup();
    // 新分支：远端还没有，也没有上游
    git_at(&r.work, &["checkout", "-b", "feat-new"]);
    std::fs::write(r.work.join("n.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "新分支一笔"]);

    let up_before = std::process::Command::new("git")
        .args(["-c", "credential.helper=", "rev-parse", "--abbrev-ref", "@{u}"])
        .current_dir(&r.work)
        .output()
        .unwrap();
    assert!(!up_before.status.success(), "推之前本来没有上游");

    let out = ops::push(&r.work, "origin", Some("feat-new"), "fish", "鱼", &r.attr, &expect_for(&r.work, "origin", Some("feat-new")))
        .expect("首次推送该成功");
    assert!(matches!(out, ops::PushOutcome::Done(_)));

    let up_after = std::process::Command::new("git")
        .args(["-c", "credential.helper=", "rev-parse", "--abbrev-ref", "@{u}"])
        .current_dir(&r.work)
        .output()
        .expect("跑 git 失败");
    assert!(
        up_after.status.success(),
        "推完要有上游：{}",
        String::from_utf8_lossy(&up_after.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&up_after.stdout).trim(),
        "origin/feat-new"
    );
}

/// 分支上游查询：按**指定分支**取，不看当前分支（推送远端名靠它）。
#[tokio::test]
async fn branch_upstream_reads_the_named_branch() {
    let r = setup();
    // main 有上游 origin/main；新建的 feat 没有上游
    assert_eq!(
        ops::branch_upstream(&r.work, "main").as_deref(),
        Some("origin/main")
    );
    git_at(&r.work, &["checkout", "-b", "feat"]);
    assert_eq!(ops::branch_upstream(&r.work, "feat"), None);
    // 当前在 feat，但查 main 仍要给 origin/main
    assert_eq!(
        ops::branch_upstream(&r.work, "main").as_deref(),
        Some("origin/main")
    );
}

/// ⚠️ 核心判据：push 被拒时不**自动强推**，远端内容不变。
///
/// 反判据：如果实现加了 `--force` 或 `+` 前缀，远端别人的提交就被冲掉了，
/// 这条会红（remote_head 变了）。
#[tokio::test]
async fn push_rejection_does_not_force() {
    let r = setup();
    // 别人先推一笔
    let other = other_clone(&r);
    std::fs::write(other.join("remote.txt"), "别人的\n").unwrap();
    git_at(&other, &["add", "-A"]);
    git_at(&other, &["commit", "-m", "别人先推的"]);
    git_at(&other, &["push", "origin", "main"]);
    let remote_head_before = git_at(&r.bare, &["rev-parse", "refs/heads/main"]);

    // 本地基于旧提交再提交一笔 → 推不上去
    std::fs::write(r.work.join("local.txt"), "我的\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "我本地的一笔"]);

    let out = ops::push(&r.work, "origin", None, "fish", "鱼", &r.attr, &expect_for(&r.work, "origin", None)).expect("被拒不算程序错误");
    let v = match out {
        ops::PushOutcome::Rejected(v) => v,
        ops::PushOutcome::Done(v) => panic!("这必须被拒：{v}"),
    };
    assert!(
        v["hint"].as_str().unwrap().contains("不自动强推"),
        "要说清不强推：{v}"
    );

    // 真判据：远端一点没动（没被强推覆盖）
    let remote_head_after = git_at(&r.bare, &["rev-parse", "refs/heads/main"]);
    assert_eq!(
        remote_head_after, remote_head_before,
        "被拒时远端必须原样不动 —— 不许强推"
    );
    // 别人的提交还在
    assert_eq!(
        git_at(&other, &["rev-parse", "HEAD"]),
        remote_head_before,
        "别人的提交不能被冲掉"
    );
    assert!(
        attribution::read_for_repo_merged(&r.attr, &r.work.to_string_lossy()).0.iter().all(|x| x["kind"] != "push"),
        "失败的推送不该记归因"
    );
}

/// 没有远端仓库时 push 要报 git-failed，不是 panic。
#[tokio::test]
async fn push_to_missing_remote_fails_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("noremote");
    std::fs::create_dir_all(&work).unwrap();
    git_at(&work, &["init"]);
    std::fs::write(work.join("a.txt"), "1\n").unwrap();
    git_at(&work, &["add", "-A"]);
    git_at(&work, &["commit", "-m", "x"]);
    let attr = tmp.path().join("attr.jsonl");

    let e = ops::push(&work, "origin", None, "fish", "鱼", &attr, &dummy_expect()).unwrap_err();
    assert!(!e.is_empty(), "要报错");
    let _: Value = serde_json::json!({}); // 保持 Value 导入在用
}

// ================================================================ 上游异名 / 预览绑定（#4767①）

/// 本地分支跟踪**异名**远端分支时，推送目标必须是上游那个名字。
///
/// 反判据（Gemini 复审）：实现若按「本地名 = 远端名」推，会推到 `origin/fix`，
/// 而真正该更新的是 `origin/hotfix` —— 上面这条会红（origin/hotfix 没动、多出 origin/fix）。
#[tokio::test]
async fn push_targets_renamed_upstream_branch() {
    let r = setup();
    // 先在远端建 hotfix 并让本地跟踪它
    git_at(&r.work, &["checkout", "-b", "hotfix"]);
    std::fs::write(r.work.join("h.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "hotfix 一笔"]);
    git_at(&r.work, &["push", "-u", "origin", "hotfix"]);
    // 本地改名成 fix（上游仍然指向 origin/hotfix）
    git_at(&r.work, &["branch", "-m", "hotfix", "fix"]);
    std::fs::write(r.work.join("h2.txt"), "2\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "fix 又一笔"]);
    let fix_tip = git_at(&r.work, &["rev-parse", "HEAD"]);
    assert_eq!(
        ops::branch_upstream(&r.work, "fix").as_deref(),
        Some("origin/hotfix"),
        "前提：本地 fix 跟踪 origin/hotfix"
    );

    // 预览就要说清目标分支是 hotfix
    let pv = ops::push_preview(&r.work, "origin", Some("fix")).expect("预览该成功");
    assert_eq!(pv["targetBranch"], "hotfix", "预览的目标要按上游算：{pv}");
    assert_eq!(pv["firstPush"], false);
    assert_eq!(pv["shas"].as_array().unwrap().len(), 1, "只有一笔要推：{pv}");

    let out = ops::push(&r.work, "origin", Some("fix"), "fish", "鱼", &r.attr, &expect_for(&r.work, "origin", Some("fix")))
        .expect("推异名上游该成功");
    let v = match out {
        ops::PushOutcome::Done(v) => v,
        ops::PushOutcome::Rejected(v) => panic!("不该被拒：{v}"),
    };
    assert_eq!(v["branch"], "fix");
    assert_eq!(v["targetBranch"], "hotfix");

    // 真判据：远端的 hotfix 前进到 fix 的末端，而且没有凭空多出 origin/fix
    assert_eq!(git_at(&r.bare, &["rev-parse", "refs/heads/hotfix"]), fix_tip);
    let heads = git_at(&r.bare, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
    assert!(
        !heads.lines().any(|l| l == "fix"),
        "不该推到 origin/fix：{heads}"
    );
}

/// 要推的远端跟分支上游所在的远端不是一个 → 停下报错，不猜。
#[tokio::test]
async fn push_refuses_when_remote_differs_from_upstream() {
    let r = setup();
    let other = r._tmp.path().join("other.git");
    std::fs::create_dir_all(&other).unwrap();
    git_at(&other, &["init", "--bare"]);
    git_at(&r.work, &["remote", "add", "backup", &other.to_string_lossy()]);
    std::fs::write(r.work.join("x.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "待推"]);

    let e = ops::push(&r.work, "backup", None, "fish", "鱼", &r.attr, &dummy_expect()).unwrap_err();
    assert!(
        e.contains("跟踪的上游") && e.contains("origin"),
        "要指出上游在哪个远端：{e}"
    );
    // 真判据：两个远端都没动
    assert_eq!(git_at(&r.bare, &["rev-parse", "refs/heads/main"]), git_at(&r.work, &["rev-parse", "origin/main"]));
    assert!(
        git_at(&other, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).trim().is_empty(),
        "拒绝时不 push 任何分支到 backup"
    );
}

/// 确认必须**绑定预览到的提交**：预览之后有人提交了，就报过期、不推。
#[tokio::test]
async fn push_rejects_stale_preview() {
    let r = setup();
    std::fs::write(r.work.join("x.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "第一笔"]);
    let pv = ops::push_preview(&r.work, "origin", None).expect("预览该成功");
    let seen_head = pv["head"].as_str().unwrap().to_string();
    let seen_target = pv["targetBranch"].as_str().unwrap().to_string();
    let remote_before = git_at(&r.bare, &["rev-parse", "refs/heads/main"]);

    // 预览之后本地又多了一笔 —— 用户确认的不再是现在这个 head
    std::fs::write(r.work.join("y.txt"), "2\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "预览之后又提交"]);

    let expect = ops::PushExpectation {
        head: seen_head.clone(),
        branch: "main".to_string(),
        remote: "origin".to_string(),
        target_branch: seen_target.clone(),
    };
    let e = ops::push(&r.work, "origin", None, "fish", "鱼", &r.attr, &expect).unwrap_err();
    assert!(e.contains("预览已过期"), "要报过期：{e}");
    assert_eq!(
        git_at(&r.bare, &["rev-parse", "refs/heads/main"]),
        remote_before,
        "过期时一个字节都不许推到远端"
    );

    // 重新预览拿新的 head，再确认就能推
    let pv2 = ops::push_preview(&r.work, "origin", None).expect("再预览该成功");
    let expect2 = ops::PushExpectation {
        head: pv2["head"].as_str().unwrap().to_string(),
        branch: pv2["branch"].as_str().unwrap().to_string(),
        remote: "origin".to_string(),
        target_branch: pv2["targetBranch"].as_str().unwrap().to_string(),
    };
    let out = ops::push(&r.work, "origin", None, "fish", "鱼", &r.attr, &expect2)
        .expect("重新确认后该成功");
    assert!(matches!(out, ops::PushOutcome::Done(_)));
    assert_eq!(git_at(&r.bare, &["rev-parse", "refs/heads/main"]), git_at(&r.work, &["rev-parse", "HEAD"]));
}

/// 分支状态按**指定分支**算：非当前分支的真实 ahead/behind/上游。
#[tokio::test]
async fn branch_status_reads_named_branch() {
    let r = setup();
    // feature 推一次建立上游，之后本地再追一笔 → ahead = 1
    git_at(&r.work, &["checkout", "-b", "feature"]);
    std::fs::write(r.work.join("f1.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "feature 第一笔"]);
    git_at(&r.work, &["push", "-u", "origin", "feature"]);
    std::fs::write(r.work.join("f2.txt"), "2\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "feature 第二笔（没推）"]);

    // 当前还在 feature；切回 main 再查 feature，判据是「按名字算，不看 HEAD」
    git_at(&r.work, &["checkout", "main"]);
    let st = ops::branch_status(&r.work, "feature").expect("要能读到 feature 的状态");
    assert_eq!(st["branch"], "feature");
    assert_eq!(st["current"], false, "它不是当前分支：{st}");
    assert_eq!(st["upstream"], "origin/feature");
    assert_eq!(st["upstreamRemote"], "origin");
    assert_eq!(st["upstreamBranch"], "feature");
    assert_eq!(st["ahead"], 1, "多出没推的那一笔：{st}");
    assert_eq!(st["behind"], 0);
    // 提交总数 = feature 这条链的真实长度（含从 main 继承的那笔）
    let expect_count: u64 = git_at(&r.work, &["rev-list", "--count", "feature"]).parse().unwrap();
    assert_eq!(st["commitCount"], expect_count, "feature 的提交总数要按它自己算：{st}");

    let main_st = ops::branch_status(&r.work, "main").unwrap();
    assert_eq!(main_st["current"], true);
    assert_eq!(main_st["ahead"], 0);

    // 没有上游的本地分支：如实给 null，不编一个 origin/<同名>
    git_at(&r.work, &["checkout", "-b", "local-only"]);
    let st2 = ops::branch_status(&r.work, "local-only").unwrap();
    assert!(st2["upstream"].is_null(), "没上游就是 null：{st2}");
    assert_eq!(st2["ahead"], 0);
}

// ================================================================ 预览基线与首推判据（#4777①）

/// 没有预览基线就不许真推：`need-preview`，远端一个字节都不动。
#[tokio::test]
async fn push_without_preview_basis_is_rejected() {
    let r = setup();
    std::fs::write(r.work.join("x.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "待推"]);
    let before = git_at(&r.bare, &["rev-parse", "refs/heads/main"]);

    let e = ops::push(&r.work, "origin", None, "fish", "鱼", &r.attr, &ops::PushExpectation::default())
        .unwrap_err();
    assert!(e.contains("need-preview"), "没基线要报 need-preview：{e}");
    assert_eq!(
        git_at(&r.bare, &["rev-parse", "refs/heads/main"]),
        before,
        "拒绝时远端必须原样不动"
    );
}

/// 状态里的「首推」与推送计划必须同源：配了上游但远端还没有那条引用时，两边都算首推。
#[tokio::test]
async fn branch_status_first_push_matches_plan() {
    let r = setup();
    git_at(&r.work, &["checkout", "-b", "feat"]);
    std::fs::write(r.work.join("f.txt"), "1\n").unwrap();
    git_at(&r.work, &["add", "-A"]);
    git_at(&r.work, &["commit", "-m", "feat 一笔"]);
    // 人为配上上游，但**不推**：refs/remotes/origin/feat 不存在
    git_at(&r.work, &["config", "branch.feat.remote", "origin"]);
    git_at(&r.work, &["config", "branch.feat.merge", "refs/heads/feat"]);

    // 配了上游但远端引用不存在：git 解析不出 @{upstream}，两边都应判首推
    let st = ops::branch_status(&r.work, "feat").unwrap();
    let pv = ops::push_preview(&r.work, "origin", Some("feat")).unwrap();
    assert!(st["upstream"].is_null(), "远端引用还没拉下来，解析不出上游：{st}");
    assert_eq!(st["firstPush"], true, "远端还没有这条引用，算首推：{st}");
    assert_eq!(pv["firstPush"], true, "预览也要判首推：{pv}");
    assert_eq!(
        st["firstPush"], pv["firstPush"],
        "状态与计划的首推判据必须一致：{st} vs {pv}"
    );

    // 真推一次之后：上游能解析了，两边都不再算首推
    ops::push(&r.work, "origin", Some("feat"), "fish", "鱼", &r.attr, &expect_for(&r.work, "origin", Some("feat")))
        .expect("首推该成功");
    let st2 = ops::branch_status(&r.work, "feat").unwrap();
    let pv2 = ops::push_preview(&r.work, "origin", Some("feat")).unwrap();
    assert_eq!(st2["upstream"], "origin/feat", "推完能解析上游：{st2}");
    assert_eq!(st2["firstPush"], false, "已经推过了：{st2}");
    assert_eq!(pv2["firstPush"], false, "预览同步更新：{pv2}");
    assert_eq!(st2["firstPush"], pv2["firstPush"]);
}
