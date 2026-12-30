//! 写操作的集成测试（真建仓库、真跑 git）。
//!
//! 为什么不是纯单测：commit / merge / branch 的行为本身就是 git 的行为，
//! 用假的 git 输出测「我解析得对不对」会漏掉「我参数传得对不对」——
//! 后者才是会真的改坏用户仓库的地方。
//!
//! ⚠️ 每个测试都用 `tempfile::tempdir()` 建独立仓库，互不影响；
//! 全部带 `-c user.name/-c user.email` 和 `-c commit.gpgsign=false`，
//! 不然在没配 git identity 的机器上会红。

use console_git::attribution::{self, UNKNOWN_OPERATOR};
use console_git::ops;
use console_git::validate::{branch_name_shape_ok, is_sha, safe_relpath};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

/// 在一个空目录里初始化仓库，返回 (临时目录, 仓库路径, 归因文件路径)。
struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    attr: PathBuf,
}

fn git_run(repo: &Path, args: &[&str]) -> String {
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
        ])
        .args(args)
        .current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap_or_else(|e| panic!("跑 git {args:?} 失败：{e}"));
    assert!(
        out.status.success(),
        "git {args:?} 失败：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_run(&repo, &["init"]);
    let attr = tmp.path().join("gitdata");
    Fixture {
        _tmp: tmp,
        repo,
        attr,
    }
}

impl Fixture {
    fn write(&self, rel: &str, body: &str) {
        let p = self.repo.join(rel);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(p, body).unwrap();
    }
    fn head(&self) -> String {
        git_run(&self.repo, &["rev-parse", "HEAD"])
    }
    fn commit_all(&self, msg: &str) -> String {
        git_run(&self.repo, &["add", "-A"]);
        git_run(&self.repo, &["commit", "-m", msg]);
        self.head()
    }
    fn records(&self) -> Vec<Value> {
        attribution::read_for_repo_merged(&self.attr, &self.repo.to_string_lossy()).0
    }
}

// ================================================================ 提交

/// 只提交勾选的路径：没勾的文件必须**留在工作区未提交**。
///
/// 反判据：如果实现退化成 `git commit -a` 或 `git add -A`，`other.txt` 会被一起提交，
/// 这条就红。这是「不默认全选」的核心判据。
#[test]
fn commit_only_includes_selected_paths() {
    let f = fixture();
    f.write("a.txt", "a1");
    f.write("b.txt", "b1");
    f.commit_all("初始化");
    f.write("a.txt", "a2");
    f.write("b.txt", "b2");

    let v = ops::commit_paths(
        &f.repo,
        &["a.txt".to_string()],
        "改 a",
        "fish",
        "蓝色大肥鱼",
        &f.attr,
    )
    .expect("提交应该成功");

    // 返回形状：sha / short / branch
    assert_eq!(v["sha"].as_str().unwrap().len(), 40, "要完整 SHA");
    assert!(!v["short"].as_str().unwrap().is_empty());
    assert_eq!(v["branch"], "main");

    // 真判据：b.txt 仍然是未提交改动
    let status = git_run(&f.repo, &["status", "--porcelain"]);
    assert!(status.contains("b.txt"), "没勾的 b.txt 不该被提交：{status}");
    assert!(!status.contains("a.txt"), "勾了的 a.txt 应该已经提交：{status}");

    // 提交内容里也不能有 b.txt
    let changed = git_run(&f.repo, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(changed.trim(), "a.txt", "提交里只能有勾选的文件");
}

/// 提交必须记归因，且记的是**当时的显示名快照**。
#[test]
fn commit_writes_attribution_with_name_snapshot() {
    let f = fixture();
    f.write("a.txt", "a1");
    f.commit_all("初始化");
    f.write("a.txt", "a2");

    let v = ops::commit_paths(
        &f.repo,
        &["a.txt".to_string()],
        "第二笔",
        "fish",
        "蓝色大肥鱼",
        &f.attr,
    )
    .unwrap();
    let sha = v["sha"].as_str().unwrap().to_string();

    let recs = f.records();
    let rec = recs
        .iter()
        .find(|r| r["kind"] == "commit" && r["shas"][0] == sha.as_str())
        .expect("必须有对应的 commit 记录");
    assert_eq!(rec["agentId"], "fish");
    assert_eq!(rec["agentName"], "蓝色大肥鱼", "要存名字快照，不只存 id");
    assert_eq!(rec["source"], "uc");
    assert!(rec["ts"].as_str().unwrap().len() >= 19, "要带时间戳");

    // 查得回来
    let who = attribution::operator_for(&recs, &sha);
    assert_eq!(who["committedBy"], "蓝色大肥鱼");
    assert_eq!(who["known"], true);
}

/// 空 paths 必须报错，不能退化成「全提交」。
#[test]
fn commit_rejects_empty_paths() {
    let f = fixture();
    f.write("a.txt", "a1");
    f.commit_all("初始化");
    f.write("a.txt", "a2");

    let e = ops::commit_paths(&f.repo, &[], "x", "fish", "鱼", &f.attr).unwrap_err();
    assert!(e.contains("不默认全选") || e.contains("paths"), "错误要说清：{e}");
    // 仓库没被动过
    assert_eq!(git_run(&f.repo, &["rev-list", "--count", "HEAD"]), "1");
}

/// 路径逃逸必须在提交层就被拦住，且**仓库不能被改动**。
#[test]
fn commit_rejects_path_escape() {
    let f = fixture();
    f.write("a.txt", "a1");
    f.commit_all("初始化");
    f.write("a.txt", "a2");

    let e = ops::commit_paths(
        &f.repo,
        &["../evil.txt".to_string()],
        "越界",
        "fish",
        "鱼",
        &f.attr,
    )
    .unwrap_err();
    assert!(e.contains("跳出仓库") || e.contains("相对路径"), "要报路径问题：{e}");
    assert_eq!(git_run(&f.repo, &["rev-list", "--count", "HEAD"]), "1", "不该产生提交");
    assert!(f.records().is_empty(), "失败的提交不该记归因");
}

/// 空提交信息要拒。
#[test]
fn commit_rejects_empty_message() {
    let f = fixture();
    f.write("a.txt", "a1");
    f.commit_all("初始化");
    f.write("a.txt", "a2");
    let e = ops::commit_paths(
        &f.repo,
        &["a.txt".to_string()],
        "   ",
        "fish",
        "鱼",
        &f.attr,
    )
    .unwrap_err();
    assert!(e.contains("提交信息"), "{e}");
}

/// 未跟踪的新文件能提交（`git commit -- <path>` 对未跟踪无效，得先 add）。
#[test]
fn commit_includes_untracked_file() {
    let f = fixture();
    f.write("a.txt", "a1");
    f.commit_all("初始化");
    f.write("brand-new.txt", "新内容\n");

    let v = ops::commit_paths(
        &f.repo,
        &["brand-new.txt".to_string()],
        "加新文件",
        "fish",
        "鱼",
        &f.attr,
    )
    .expect("未跟踪的新文件应该能提交");
    assert_eq!(v["sha"].as_str().unwrap().len(), 40);
    let changed = git_run(&f.repo, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(changed.trim(), "brand-new.txt");
}

/// ⚠️ 提交失败不能在索引里留痕：只加了未跟踪文件、结果没提交成，
/// 那个文件必须退回**未暂存**状态（「没做成」和「做成了一半」要能区分）。
///
/// 造法：挂一个必定失败的 `pre-commit` 钩子 —— 这是唯一能走到
/// 「add 已完成、commit 失败」这条路的方式（detached HEAD 在 add 之前就被拦了）。
#[test]
fn failed_commit_leaves_no_index_residue() {
    let f = fixture();
    f.write("a.txt", "a1");
    f.commit_all("初始化");
    f.write("brand-new.txt", "新内容\n");

    // 挂一个必定退出的 pre-commit 钩子
    let hooks = f.repo.join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    #[cfg(windows)]
    let hook = hooks.join("pre-commit");
    #[cfg(not(windows))]
    let hook = hooks.join("pre-commit");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = std::fs::metadata(&hook).unwrap().permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&hook, p).unwrap();
    }

    let r = ops::commit_paths(
        &f.repo,
        &["brand-new.txt".to_string()],
        "会被钩子拦住",
        "fish",
        "鱼",
        &f.attr,
    );
    // 钩子在 Windows 上不一定能执行，执行不了就跳过这条（不假装验过）
    if r.is_ok() {
        eprintln!("pre-commit 钩子在本机没生效，跳过索引残留断言");
        return;
    }

    // 真判据：索引里没有这个文件（还是未跟踪）
    let staged = git_run(&f.repo, &["diff", "--cached", "--name-only"]);
    assert!(
        staged.trim().is_empty(),
        "失败的提交不能在索引里留痕：{staged:?}"
    );
    let status = git_run(&f.repo, &["status", "--porcelain"]);
    assert!(status.contains("?? brand-new.txt"), "该文件应仍是未跟踪：{status}");
    assert!(f.records().is_empty(), "失败的提交不该记归因");
}

// ================================================================ 分支

/// 从任意已有提交建分支，不切（checkout=false）。
#[test]
fn branch_create_from_old_commit_without_checkout() {
    let f = fixture();
    f.write("a.txt", "a1");
    let first = f.commit_all("第一笔");
    f.write("a.txt", "a2");
    f.commit_all("第二笔");
    let current = ops::current_branch(&f.repo).unwrap();

    let v = ops::branch_create(&f.repo, &first, "from-old", false, "fish", "鱼", &f.attr)
        .expect("建分支应该成功");
    assert_eq!(v["fromSha"], first);
    assert_eq!(v["checkedOut"], false);

    // 分支真建了且指向 first，当前分支没变
    assert_eq!(git_run(&f.repo, &["rev-parse", "from-old"]), first);
    assert_eq!(ops::current_branch(&f.repo).unwrap(), current, "不该切分支");
}

/// checkout=true 时切过去。干净工作区才切得动。
#[test]
fn branch_create_with_checkout_switches() {
    let f = fixture();
    f.write("a.txt", "a1");
    let first = f.commit_all("第一笔");
    f.write("a.txt", "a2");
    f.commit_all("第二笔");

    ops::branch_create(&f.repo, &first, "old", true, "fish", "鱼", &f.attr).unwrap();
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "old");
    assert_eq!(f.head(), first);
}

/// 同名分支已存在要明确报错，不覆盖。
#[test]
fn branch_create_rejects_existing() {
    let f = fixture();
    f.write("a.txt", "a1");
    let first = f.commit_all("第一笔");
    ops::branch_create(&f.repo, &first, "dup", false, "fish", "鱼", &f.attr).unwrap();
    let e = ops::branch_create(&f.repo, &first, "dup", false, "fish", "鱼", &f.attr).unwrap_err();
    assert!(e.contains("已存在"), "{e}");
}

/// 非法分支名要拒，且不建出任何引用。
#[test]
fn branch_create_rejects_bad_name() {
    let f = fixture();
    f.write("a.txt", "a1");
    let first = f.commit_all("第一笔");
    for bad in ["a..b", "-x", "a b", "a~1", "end/"] {
        let e = ops::branch_create(&f.repo, &first, bad, false, "fish", "鱼", &f.attr)
            .unwrap_err();
        assert!(e.contains("不合法"), "分支名 {bad:?} 应该被拒：{e}");
    }
    // 一个分支都没多出来（只剩 main）
    let list = git_run(&f.repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
    assert_eq!(list.trim(), "main", "不该建出任何分支：{list}");
}

/// 非法 SHA（参数注入形态）要拒。
#[test]
fn branch_create_rejects_option_like_sha() {
    let f = fixture();
    f.write("a.txt", "a1");
    f.commit_all("第一笔");
    let e = ops::branch_create(
        &f.repo,
        "--upload-pack=calc",
        "evil",
        false,
        "fish",
        "鱼",
        &f.attr,
    )
    .unwrap_err();
    assert!(e.contains("不是合法的提交号"), "{e}");
}

// ================================================================ 切换分支

/// ⚠️ 核心判据：有未提交改动挡住切换 → dirty-worktree，**改动不能被丢掉**。
///
/// 反判据：如果实现改成 `checkout -f` 或先 `stash`，用户的本地改动就没了 / 变了，
/// 这条会红（内容对不上 / 文件被丢）。
#[test]
fn checkout_with_dirty_worktree_reports_dirty_and_keeps_changes() {
    let f = fixture();
    f.write("a.txt", "base");
    f.commit_all("初始化");
    // 建一个内容不同的分支，切换会覆盖 a.txt
    git_run(&f.repo, &["checkout", "-b", "other"]);
    f.write("a.txt", "other-version");
    f.commit_all("other 改了 a.txt");
    git_run(&f.repo, &["checkout", "main"]);

    // 工作区弄脏，且脏的正是会被覆盖的那个文件
    f.write("a.txt", "我还没提交的工作");

    let e = ops::branch_checkout(&f.repo, "other", "fish", "鱼", &f.attr)
        .unwrap_err();
    assert!(
        e.starts_with("dirty-worktree"),
        "要带 dirty-worktree 标记给路由层：{e:?}"
    );

    // 真判据：还在 main、改动还在
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "main", "不该切走");
    let body = std::fs::read_to_string(f.repo.join("a.txt")).unwrap();
    assert_eq!(body, "我还没提交的工作", "用户的改动不能被我丢掉");
    assert!(f.records().is_empty(), "失败的切换不该记归因");
}

/// 干净工作区能正常切。
#[test]
fn checkout_clean_worktree_works() {
    let f = fixture();
    f.write("a.txt", "base");
    f.commit_all("初始化");
    git_run(&f.repo, &["branch", "feature"]);

    let v = ops::branch_checkout(&f.repo, "feature", "fish", "鱼", &f.attr).unwrap();
    assert_eq!(v["branch"], "feature");
    assert_eq!(v["previous"], "main");
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "feature");
}

/// 不存在的分支要报清楚。
#[test]
fn checkout_missing_branch_reports() {
    let f = fixture();
    f.write("a.txt", "base");
    f.commit_all("初始化");
    let e = ops::branch_checkout(&f.repo, "nope", "fish", "鱼", &f.attr).unwrap_err();
    assert!(e.contains("不存在"), "{e}");
}

// ================================================================ 合并预览

/// 预览：能快进时 fastForward=true，且**不改任何东西**。
#[test]
fn merge_preview_reports_fast_forward_without_changing_repo() {
    let f = fixture();
    f.write("a.txt", "1");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("b.txt", "new");
    f.commit_all("feature 加文件");
    git_run(&f.repo, &["checkout", "main"]);
    let before = f.head();

    let v = ops::merge_preview(&f.repo, "feature", "main").unwrap();
    assert_eq!(v["alreadyUpToDate"], false);
    assert_eq!(v["fastForward"], true, "main 是 feature 的祖先，应该能快进");
    assert_eq!(v["commits"].as_array().unwrap().len(), 1, "有一笔要进来");
    assert!(
        v["files"].as_array().unwrap().iter().any(|x| x["path"] == "b.txt"),
        "受影响文件里要有 b.txt：{v}"
    );
    // 预览是只读的
    assert_eq!(f.head(), before, "预览不能改 HEAD");
    assert!(!f.repo.join("b.txt").exists(), "预览不能改工作区");
}

/// 已经包含时 alreadyUpToDate=true，commits/files 为空。
#[test]
fn merge_preview_detects_already_up_to_date() {
    let f = fixture();
    f.write("a.txt", "1");
    f.commit_all("基础");
    let v = ops::merge_preview(&f.repo, "main", "main").unwrap();
    assert_eq!(v["alreadyUpToDate"], true);
    assert_eq!(v["commits"].as_array().unwrap().len(), 0);
    assert_eq!(v["files"].as_array().unwrap().len(), 0);
}

// ================================================================ 合并

/// ⚠️ 核心判据：快进合并**只把 target 标签往前挪，不造 merge commit**。
///
/// 反判据：如果实现加了 `--no-ff`，会多出一个双亲提交，HEAD 不等于 source 的 SHA，
/// `rev-list --count` 也会多一 —— 这条就红。
#[test]
fn merge_fast_forwards_without_creating_commit() {
    let f = fixture();
    f.write("a.txt", "1");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("b.txt", "new");
    let feature_head = f.commit_all("feature 加文件");
    git_run(&f.repo, &["checkout", "main"]);
    let count_before: i64 = git_run(&f.repo, &["rev-list", "--count", "HEAD"]).parse().unwrap();

    let out = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();
    let v = match out {
        ops::MergeOutcome::Done(v) => v,
        ops::MergeOutcome::Conflict(_) => panic!("这不该冲突"),
    };
    assert_eq!(v["fastForward"], true);
    assert_eq!(v["after"], feature_head, "快进后 HEAD 就是 feature 的 SHA");

    // 真判据：没多出提交
    let count_after: i64 = git_run(&f.repo, &["rev-list", "--count", "HEAD"]).parse().unwrap();
    assert_eq!(count_after, count_before + 1, "只多了 feature 那一笔，不该多 merge commit");
    // HEAD 只有 1 个父提交（不是合并提交）
    let parents = git_run(&f.repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    assert_eq!(parents.split_whitespace().count(), 2, "不能是双亲（merge）提交：{parents}");
}

/// 冲突：返回 Conflict + 冲突文件列表，且**合并没被回滚**（工作区有冲突标记）。
#[test]
fn merge_conflict_reports_paths_and_keeps_conflict_state() {
    let f = fixture();
    f.write("a.txt", "line1\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("a.txt", "feature 改的\n");
    f.commit_all("feature 改");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("a.txt", "main 改的\n");
    f.commit_all("main 改");

    let out = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();
    let v = match out {
        ops::MergeOutcome::Conflict(v) => v,
        ops::MergeOutcome::Done(v) => panic!("这必须冲突：{v}"),
    };
    assert!(
        v["conflicted"].as_array().unwrap().iter().any(|p| p == "a.txt"),
        "冲突列表里要有 a.txt：{v}"
    );
    // 合并留在进行中状态，等用户逐个解（不自动回滚）
    assert!(ops::is_merging(&f.repo), "冲突后应处于合并中，等 resolve / abort");
    let body = std::fs::read_to_string(f.repo.join("a.txt")).unwrap();
    assert!(body.contains("<<<<<<<"), "工作区要留着冲突标记：{body}");
}

/// 脏工作区挡合并 → dirty-worktree，不硬合。
#[test]
fn merge_refuses_dirty_worktree() {
    let f = fixture();
    f.write("a.txt", "1");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("b.txt", "x");
    f.commit_all("feature");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("a.txt", "脏改动");

    let e = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap_err();
    assert!(e.starts_with("dirty-worktree"), "{e:?}");
    assert_eq!(std::fs::read_to_string(f.repo.join("a.txt")).unwrap(), "脏改动", "改动不能被丢");
}

/// 不在 target 分支上时拒绝（合并只更新接收方，不替人切分支）。
#[test]
fn merge_requires_being_on_target_branch() {
    let f = fixture();
    f.write("a.txt", "1");
    f.commit_all("基础");
    git_run(&f.repo, &["branch", "other"]);
    let e = ops::merge(&f.repo, "other", "feature", "fish", "鱼", &f.attr).unwrap_err();
    assert!(e.contains("先切过去") || e.contains("当前在"), "{e}");
}

// ================================================================ 解冲突

/// 逐文件解冲突：显式选 ours 才走 ours，解完冲突列表清空。
#[test]
fn resolve_conflict_ours_then_commit() {
    let f = fixture();
    f.write("a.txt", "line1\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("a.txt", "feature 改的\n");
    f.commit_all("feature 改");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("a.txt", "main 改的\n");
    f.commit_all("main 改");
    let _ = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();

    let v = ops::merge_resolve(&f.repo, "a.txt", "ours", None).unwrap();
    assert_eq!(v["resolved"], true);
    assert_eq!(v["remaining"].as_array().unwrap().len(), 0);
    // ours = main 那边的内容
    let body = std::fs::read_to_string(f.repo.join("a.txt")).unwrap();
    assert!(body.contains("main 改的"), "ours 应该是接收方内容：{body}");
    assert!(!body.contains("<<<<<<<"), "冲突标记要去掉：{body}");
}

/// `theirs` 取来源分支内容。
#[test]
fn resolve_conflict_theirs() {
    let f = fixture();
    f.write("a.txt", "line1\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("a.txt", "feature 改的\n");
    f.commit_all("feature 改");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("a.txt", "main 改的\n");
    f.commit_all("main 改");
    let _ = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();

    ops::merge_resolve(&f.repo, "a.txt", "theirs", None).unwrap();
    let body = std::fs::read_to_string(f.repo.join("a.txt")).unwrap();
    assert!(body.contains("feature 改的"), "theirs 应该是来源内容：{body}");
}

/// `manual` 用请求里的整份内容。
#[test]
fn resolve_conflict_manual_writes_content() {
    let f = fixture();
    f.write("a.txt", "line1\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("a.txt", "feature 改的\n");
    f.commit_all("feature 改");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("a.txt", "main 改的\n");
    f.commit_all("main 改");
    let _ = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();

    let mine = "我手工合成的内容\n";
    ops::merge_resolve(&f.repo, "a.txt", "manual", Some(mine)).unwrap();
    assert_eq!(std::fs::read_to_string(f.repo.join("a.txt")).unwrap(), mine);
}

// ================================================================ 合并提交的归因

/// 非快进合并真的生成了合并提交 ⇒ 要记「谁提交的」；快进不产生提交 ⇒ 不许冒记。
///
/// 反判据：只记 op 记录时，`operator_for(合并 sha)` 查不到提交者 —— 画布那颗节点显示「操作者未知」。
#[test]
fn merge_attribution_only_for_real_new_commit() {
    // 非快进：两边各有改动，git 自动合并成功、生成合并提交
    let f = fixture();
    f.write("a.txt", "shared\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("b.txt", "feature\n");
    f.commit_all("feature 加 b");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("c.txt", "main\n");
    f.commit_all("main 加 c");

    let out = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();
    let v = match out {
        ops::MergeOutcome::Done(v) => v,
        ops::MergeOutcome::Conflict(v) => panic!("这两个改动不该冲突：{v}"),
    };
    assert_eq!(v["fastForward"], false, "两边都有新提交，只能是真合并：{v}");
    assert_eq!(v["createdCommit"], true, "真长了合并提交：{v}");
    let merge_sha = v["after"].as_str().unwrap().to_string();

    let recs = attribution::read_for_repo_merged(&f.attr, &f.repo.to_string_lossy()).0;
    let who = attribution::operator_for(&recs, &merge_sha);
    assert_eq!(who["committedBy"], "鱼", "新合并提交要能查到提交者：{who}");
}

/// 快进合并：没有新提交，不许把已有提交冒记成操作者。
#[test]
fn fast_forward_merge_does_not_attribute_existing_commit() {
    let f = fixture();
    f.write("a.txt", "1\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("b.txt", "2\n");
    f.commit_all("feature 一笔");
    let feature_tip = f.head();
    git_run(&f.repo, &["checkout", "main"]);

    let out = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();
    let v = match out {
        ops::MergeOutcome::Done(v) => v,
        ops::MergeOutcome::Conflict(v) => panic!("不该冲突：{v}"),
    };
    assert_eq!(v["fastForward"], true, "这是快进：{v}");
    assert_eq!(v["createdCommit"], false);
    assert_eq!(v["after"], feature_tip, "快进后 HEAD 就是 feature 那笔");

    let recs = attribution::read_for_repo_merged(&f.attr, &f.repo.to_string_lossy()).0;
    let who = attribution::operator_for(&recs, &feature_tip);
    assert_eq!(
        who["committedBy"], attribution::UNKNOWN_OPERATOR,
        "快进不许给已有提交冒记作者：{who}"
    );
}

// ================================================================ 复制改动（真 cherry-pick，#4752）

#[test]
fn cherry_pick_targets_only_the_selected_branch_and_rejects_stale_targets() {
    let f = fixture();
    f.write("base.txt", "base\n");
    f.commit_all("base");
    let base = f.head();
    git_run(&f.repo, &["branch", "destination"]);
    git_run(&f.repo, &["checkout", "-b", "source"]);
    f.write("source-only.txt", "source\n");
    f.commit_all("source only");
    f.write("picked.txt", "picked\n");
    let picked = f.commit_all("copy this");

    let rejected = ops::cherry_pick(
        &f.repo, &picked, &picked, "fish", "fish", &f.attr, Some("destination"),
    );
    assert!(rejected.unwrap_err().contains("ambiguous-target"));
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "source");

    let result = ops::cherry_pick(
        &f.repo, &base, &picked, "fish", "fish", &f.attr, Some("destination"),
    ).unwrap();
    assert!(matches!(result, ops::MergeOutcome::Done(v) if v["createdBranch"] == false));
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "destination");
    assert_eq!(git_run(&f.repo, &["rev-parse", "main"]), base);
    assert_eq!(git_run(&f.repo, &["rev-parse", "source"]), picked);
    assert!(f.repo.join("picked.txt").exists());
    assert!(!f.repo.join("source-only.txt").exists());
    assert_eq!(git_run(&f.repo, &["branch", "--list", "uc-pick/*"]), "");
}

#[test]
fn aborting_copy_to_existing_branch_keeps_both_branch_refs() {
    let f = fixture();
    f.write("shared.txt", "base\n");
    let base = f.commit_all("base");
    f.write("shared.txt", "destination\n");
    let destination = f.commit_all("destination");
    git_run(&f.repo, &["checkout", "-b", "source", &base]);
    f.write("shared.txt", "source\n");
    let source = f.commit_all("source");

    let outcome = ops::cherry_pick(
        &f.repo, &destination, &source, "fish", "fish", &f.attr, Some("main"),
    ).unwrap();
    assert!(matches!(outcome, ops::MergeOutcome::Conflict(v) if v["createdBranch"] == false));
    assert!(ops::read_pending_merge(&f.attr, &f.repo).is_none());
    assert_eq!(ops::merge_abort_full(&f.repo, &f.attr).unwrap()["aborted"], true);
    assert_eq!(git_run(&f.repo, &["rev-parse", "main"]), destination);
    assert_eq!(git_run(&f.repo, &["rev-parse", "source"]), source);
    assert!(!ops::is_dirty(&f.repo).unwrap());
}

/// 只复制**选中的一个提交**到历史提交上：新建分支、原分支不动、只多出那一笔。
#[test]
fn cherry_pick_copies_single_commit_and_creates_branch() {
    let f = fixture();
    f.write("base.txt", "base\n");
    f.commit_all("base");
    let base = f.head();
    // C 上加两笔：第二笔才算「要复制的那个提交」
    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("c1.txt", "c1\n");
    f.commit_all("c1");
    f.write("c2.txt", "c2\n");
    f.commit_all("c2 要复制的这一笔");
    let picked = f.head();
    git_run(&f.repo, &["checkout", "main"]);
    let main_head = f.head();
    let main_count = git_run(&f.repo, &["rev-list", "--count", "main"]);

    let out = ops::cherry_pick_into_commit(&f.repo, &base, &picked, "fish", "鱼", &f.attr).unwrap();
    let v = match out {
        ops::MergeOutcome::Done(v) => v,
        ops::MergeOutcome::Conflict(v) => panic!("不该冲突：{v}"),
    };
    let new_branch = v["newBranch"].as_str().unwrap().to_string();
    assert!(new_branch.starts_with("uc-pick/"), "分支名要有前缀：{new_branch}");
    assert_eq!(v["cherryPicked"], true);
    assert_eq!(ops::current_branch(&f.repo).unwrap(), new_branch);

    // 只多出一笔（不是把 C 整条合进来）
    let new_count: usize = git_run(&f.repo, &["rev-list", "--count", "HEAD"]).parse().unwrap();
    let base_count: usize = git_run(&f.repo, &["rev-list", "--count", &base]).parse().unwrap();
    assert_eq!(new_count, base_count + 1, "只复制一个提交");
    // 那一笔的内容在（c2.txt），而 c1 不该被带进来
    assert!(f.repo.join("c2.txt").exists(), "被复制提交的内容要在");
    assert!(!f.repo.join("c1.txt").exists(), "前一笔不该被带进来：{new_branch}");
    // 提交说明保持不变
    assert_eq!(
        git_run(&f.repo, &["log", "-1", "--format=%s"]),
        "c2 要复制的这一笔"
    );
    // 复制出来的那一笔也记操作人
    let recs2 = attribution::read_for_repo_merged(&f.attr, &f.repo.to_string_lossy()).0;
    let picked_sha = git_run(&f.repo, &["rev-parse", "HEAD"]);
    let who2 = attribution::operator_for(&recs2, &picked_sha);
    assert_eq!(who2["committedBy"], "鱼", "复制出来的提交要能查到操作人：{who2}");

    // 原分支一动不动
    assert_eq!(git_run(&f.repo, &["rev-parse", "refs/heads/main"]), main_head);
    assert_eq!(git_run(&f.repo, &["rev-list", "--count", "main"]), main_count);
}

/// cherry-pick 冲突：停在 cherry-pick 中（CHERRY_PICK_HEAD），取消后无残留。
#[test]
fn cherry_pick_conflict_then_abort_leaves_no_residue() {
    let f = fixture();
    f.write("same.txt", "base\n");
    f.commit_all("base");
    let base = f.head();
    // C 改同一行（要复制的提交）
    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("same.txt", "C 改的\n");
    f.commit_all("C 改");
    let picked = f.head();
    // D 从 base 也改同一行，作为目标
    git_run(&f.repo, &["checkout", "-b", "D", &base]);
    f.write("same.txt", "D 改的\n");
    f.commit_all("D 改");
    let d_tip = f.head();
    let d_head = d_tip.clone();
    git_run(&f.repo, &["checkout", "main"]);

    let out = ops::cherry_pick_into_commit(&f.repo, &d_tip, &picked, "fish", "鱼", &f.attr).unwrap();
    let v = match out {
        ops::MergeOutcome::Conflict(v) => v,
        ops::MergeOutcome::Done(v) => panic!("这必须冲突：{v}"),
    };
    let new_branch = v["newBranch"].as_str().unwrap().to_string();     assert_eq!(ops::current_branch(&f.repo).unwrap(), new_branch, "冲突时停在新分支上");
    assert!(ops::is_conflict_operation(&f.repo), "cherry-pick 冲突也要算「冲突待处理」");
    assert_eq!(ops::conflict_operation_kind(&f.repo), "cherry-pick");
    let st = ops::merge_state(&f.repo);
    assert_eq!(st["kind"], "cherry-pick", "恢复时要能看出是 cherry-pick：{st}");
    assert!(st["conflicted"].as_array().unwrap().iter().any(|p| p == "same.txt"));

    let aborted = ops::merge_abort_full(&f.repo, &f.attr).unwrap();
    assert_eq!(aborted["restoredBranch"], "main");
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "main");
    assert!(!ops::is_conflict_operation(&f.repo), "取消后不该还停在冲突态");
    assert!(!ops::pending_merge_path(&f.attr, &f.repo).exists());
    // 目标分支 D 没被动过
    assert_eq!(git_run(&f.repo, &["rev-parse", "refs/heads/D"]), d_head);
    let body = std::fs::read_to_string(f.repo.join("same.txt")).unwrap();
    assert!(!body.contains("<<<<<<<"), "取消后工作区要干净：{body}");
}

/// cherry-pick 冲突解完后「完成」= `cherry-pick --continue`，新分支上有那一笔。
#[test]
fn cherry_pick_conflict_finish_continues() {
    let f = fixture();
    f.write("same.txt", "base\n");
    f.commit_all("base");
    let base = f.head();
    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("same.txt", "C 改的\n");
    f.commit_all("C 改");
    let picked = f.head();
    git_run(&f.repo, &["checkout", "-b", "D", &base]);
    f.write("same.txt", "D 改的\n");
    f.commit_all("D 改");
    let d_tip = f.head();
    git_run(&f.repo, &["checkout", "main"]);

    let out = ops::cherry_pick_into_commit(&f.repo, &d_tip, &picked, "fish", "鱼", &f.attr).unwrap();
    let new_branch = match out {
        ops::MergeOutcome::Conflict(v) => v["newBranch"].as_str().unwrap().to_string(),
        ops::MergeOutcome::Done(v) => panic!("这必须冲突：{v}"),
    };
    ops::merge_resolve(&f.repo, "same.txt", "manual", Some("合好的\n")).unwrap();
    ops::merge_finish(&f.repo, "fish", "鱼", &f.attr).unwrap();

    assert!(!ops::is_conflict_operation(&f.repo));
    assert!(!ops::pending_merge_path(&f.attr, &f.repo).exists());
    assert_eq!(ops::current_branch(&f.repo).unwrap(), new_branch);
    assert_eq!(git_run(&f.repo, &["log", "-1", "--format=%s"]), "C 改");
}

// ================================================================ 两提交对比（Shift 双选）

/// 两个提交之间的差异：文件列表 + patch 都给，方向是 from → to。
#[test]
fn diff_between_reports_files_and_direction() {
    let f = fixture();
    f.write("a.txt", "1\n");
    f.commit_all("第一笔");
    let first = f.head();
    f.write("a.txt", "2\n");
    f.write("b.txt", "new\n");
    f.commit_all("第二笔");
    let second = f.head();

    let v = ops::diff_between(&f.repo, &first, &second, 1024 * 1024).unwrap();
    assert_eq!(v["from"], first);
    assert_eq!(v["to"], second);
    let files = v["files"].as_array().unwrap();
    assert!(files.iter().any(|x| x["path"] == "a.txt"), "a.txt 要出现在差异里：{v}");
    assert!(files.iter().any(|x| x["path"] == "b.txt"), "b.txt 要出现在差异里：{v}");
    let patch = v["patch"].as_str().unwrap();
    assert!(patch.contains("-1") && patch.contains("+2"), "patch 要包含内容变化：{patch}");

    // 反向：同一个区间换方向，文件列表应变成空（second 到 first 是回退）
    let rev = ops::diff_between(&f.repo, &second, &first, 1024 * 1024).unwrap();
    assert_eq!(rev["from"], second);
}

// ================================================================ 历史中间点合并（#4750）

/// 在历史提交上合并 = **真建一条新本地分支**；原分支与其后续提交一动不动。
#[test]
fn merge_into_commit_creates_branch_and_leaves_original_alone() {
    let f = fixture();
    f.write("a.txt", "a1\n");
    f.commit_all("a1");
    f.write("b.txt", "a2\n");
    f.commit_all("a2");
    let a2 = f.head();
    git_run(&f.repo, &["checkout", "-b", "C", &a2]);
    f.write("c1.txt", "c1\n");
    f.commit_all("c1");
    f.write("c2.txt", "c2\n");
    f.commit_all("c2");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("d.txt", "a3\n");
    f.commit_all("a3");
    let main_head = f.head();
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "main");

    let out = ops::merge_into_commit(&f.repo, &a2, "C", "fish", "鱼", &f.attr, None).unwrap();
    let v = match out {
        ops::MergeOutcome::Done(v) => v,
        ops::MergeOutcome::Conflict(v) => panic!("不该冲突：{v}"),
    };
    let new_branch = v["newBranch"].as_str().unwrap().to_string();
    assert!(new_branch.starts_with("uc-merge/"), "新分支名要有前缀：{new_branch}");
    assert_eq!(v["originalBranch"], "main");
    assert_eq!(v["createdBranch"], true);

    // 新分支真的存在，且当前就在它上面
    assert_eq!(ops::current_branch(&f.repo).unwrap(), new_branch);
    // 新分支的 HEAD 是合并提交（两个父）
    let parents = git_run(&f.repo, &["log", "-1", "--format=%P", "HEAD"]);
    assert_eq!(parents.split_whitespace().count(), 2, "要产生合并提交：{parents}");

    // 新合并提交要记到操作人名下（定案 #4694）
    let recs = attribution::read_for_repo_merged(&f.attr, &f.repo.to_string_lossy()).0;
    let merge_sha = git_run(&f.repo, &["rev-parse", "HEAD"]);
    let who = attribution::operator_for(&recs, &merge_sha);
    assert_eq!(who["committedBy"], "鱼", "新合并提交要能查到操作人：{who}");

    // 原分支 main 一动不动
    assert_eq!(git_run(&f.repo, &["rev-parse", "refs/heads/main"]), main_head);
    // 原分支的后续提交仍在
    assert_eq!(git_run(&f.repo, &["log", "-1", "--format=%s", "refs/heads/main"]), "a3");
}

/// 冲突时保留 MERGING；**取消合并**要删掉临时分支并切回原分支，不留残留。
#[test]
fn merge_into_commit_conflict_then_abort_leaves_no_residue() {
    let f = fixture();
    f.write("same.txt", "base\n");
    f.commit_all("base");
    let base = f.head();
    // C 和 D 都从 base 拉出来改同一行 —— 兄弟分支改同一处才会冲突。
    // （在 base 上合 C 本身不冲突：base 是 C 的祖先，那是快进/强制合并提交）
    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("same.txt", "C 改的\n");
    f.commit_all("C 改");
    git_run(&f.repo, &["checkout", "-b", "D", &base]);
    f.write("same.txt", "D 改的\n");
    f.commit_all("D 改");
    let d_mid = f.head();
    // ⚠️ 目标必须是**历史提交**：D 后面还要有提交，否则按 #4767③ 会走普通合并（不建临时分支）
    f.write("d2.txt", "d2\n");
    f.commit_all("D 又补一笔");
    git_run(&f.repo, &["checkout", "main"]);

    // 以 D 的中间提交为目标，把 C 合进去 → 冲突
    let out = ops::merge_into_commit(&f.repo, &d_mid, "C", "fish", "鱼", &f.attr, None).unwrap();
    let v = match out {
        ops::MergeOutcome::Conflict(v) => v,
        ops::MergeOutcome::Done(v) => panic!("这必须冲突：{v}"),
    };
    let new_branch = v["newBranch"].as_str().unwrap().to_string();
    assert!(ops::is_merging(&f.repo), "冲突后要停在合并中");
    assert_eq!(ops::current_branch(&f.repo).unwrap(), new_branch);
    assert!(ops::pending_merge_path(&f.attr, &f.repo).exists(), "恢复信息要落盘");

    let aborted = ops::merge_abort_full(&f.repo, &f.attr).unwrap();
    assert_eq!(aborted["restoredBranch"], "main");
    assert_eq!(aborted["deletedBranch"], new_branch.as_str());

    // 关键：回到原分支、临时分支被删、不再合并中、状态文件清掉
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "main");
    assert!(!ops::is_merging(&f.repo));
    let still_there = std::process::Command::new("git")
        .args(["-c", "credential.helper=", "rev-parse", "--verify", "--quiet", &format!("refs/heads/{new_branch}")])
        .current_dir(&f.repo)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(!still_there, "临时分支要删掉");
    assert!(!ops::pending_merge_path(&f.attr, &f.repo).exists(), "状态文件要清掉");
    // 工作区不留冲突标记
    let body = std::fs::read_to_string(f.repo.join("same.txt")).unwrap();
    assert!(!body.contains("<<<<<<<"), "取消后工作区要干净：{body}");
}

/// 冲突解完 → 完成合并：**新分支保留**（定案要的持久引用），状态文件清掉，main 仍不动。
#[test]
fn merge_into_commit_conflict_finish_keeps_branch() {
    let f = fixture();
    f.write("same.txt", "base\n");
    f.commit_all("base");
    let base = f.head();
    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("same.txt", "C 改的\n");
    f.commit_all("C 改");
    git_run(&f.repo, &["checkout", "-b", "D", &base]);
    f.write("same.txt", "D 改的\n");
    f.commit_all("D 改");
    let d_mid = f.head();
    // 同上：留给 D 一笔后续提交，让目标落在历史中间点
    f.write("d2.txt", "d2\n");
    f.commit_all("D 又补一笔");
    git_run(&f.repo, &["checkout", "main"]);
    let main_head = f.head();

    let out = ops::merge_into_commit(&f.repo, &d_mid, "C", "fish", "鱼", &f.attr, None).unwrap();
    let new_branch = match out {
        ops::MergeOutcome::Conflict(v) => v["newBranch"].as_str().unwrap().to_string(),
        ops::MergeOutcome::Done(v) => panic!("这必须冲突：{v}"),
    };

    ops::merge_resolve(&f.repo, "same.txt", "manual", Some("合好的\n")).unwrap();
    ops::merge_finish(&f.repo, "fish", "鱼", &f.attr).unwrap();

    assert!(!ops::is_merging(&f.repo));
    assert!(!ops::pending_merge_path(&f.attr, &f.repo).exists(), "完成后状态文件要清掉");
    // 新分支还在（持久引用），main 仍不动
    assert_eq!(ops::current_branch(&f.repo).unwrap(), new_branch);
    assert_eq!(git_run(&f.repo, &["rev-parse", "refs/heads/main"]), main_head);
}

// ================================================================ 合到哪条分支（#4767③）

/// 目标是**某条分支的末端** → 走普通合并，不造 `uc-merge/*` 空壳分支。
///
/// 反判据（Gemini 复审原话）：哈希 / Shift 入口原来无条件「另建中间点分支」，
/// 于是在普通分支末端下手也会多出一条没人要的临时分支，画布上凭空多一条线。
#[test]
fn merge_onto_branch_tip_uses_normal_merge() {
    let f = fixture();
    f.write("a.txt", "a1\n");
    f.commit_all("a1");
    let base = f.head();
    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("c.txt", "c1\n");
    f.commit_all("c1");
    git_run(&f.repo, &["checkout", "-b", "D", &base]);
    f.write("d.txt", "d1\n");
    f.commit_all("d1");
    let d_tip = f.head();
    // 当前在 D 上（普通合并要求「合并进当前分支」）

    let out = ops::merge_into_commit(&f.repo, &d_tip, "C", "fish", "鱼", &f.attr, Some("D")).unwrap();
    let v = match out {
        ops::MergeOutcome::Done(v) => v,
        ops::MergeOutcome::Conflict(v) => panic!("不该冲突：{v}"),
    };
    assert_eq!(v["mode"], "branch", "分支末端要走普通合并：{v}");
    assert_eq!(v["targetBranch"], "D");
    assert_eq!(v["createdBranch"], false);
    assert!(v.get("newBranch").is_none(), "不许建 uc-merge/*：{v}");
    // 目标分支真的往前走了，而且长出合并提交
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "D");
    let parents = git_run(&f.repo, &["log", "-1", "--format=%P", "HEAD"]);
    assert_eq!(parents.split_whitespace().count(), 2, "普通合并不快进时要两个父：{parents}");
    // 没有任何临时分支残留
    let branches = git_run(&f.repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
    assert!(
        !branches.lines().any(|l| l.starts_with("uc-merge/")),
        "不该有临时分支：{branches}"
    );
}

/// 源已经包含在目标里 → 什么都不做，也不建空分支。
#[test]
fn merge_already_contained_creates_no_branch() {
    let f = fixture();
    f.write("a.txt", "a1\n");
    f.commit_all("a1");
    let old = f.head();
    git_run(&f.repo, &["branch", "old", &old]);
    f.write("a.txt", "a2\n");
    f.commit_all("a2");
    let tip = f.head();
    let before = git_run(&f.repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);

    let out = ops::merge_into_commit(&f.repo, &tip, "old", "fish", "鱼", &f.attr, None).unwrap();
    let v = match out {
        ops::MergeOutcome::Done(v) => v,
        ops::MergeOutcome::Conflict(v) => panic!("已包含不该冲突：{v}"),
    };
    assert_eq!(v["alreadyMerged"], true, "要说清「已包含」：{v}");
    assert_eq!(v["createdBranch"], false);
    let after = git_run(&f.repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
    assert_eq!(before, after, "分支一条都不许多：{before} → {after}");
}

/// 这一笔的改动已经在目标里 → 不建分支、不空 pick、不卡在半路。
#[test]
fn cherry_pick_already_applied_is_noop() {
    let f = fixture();
    f.write("x.txt", "1\n");
    f.commit_all("base");
    let base = f.head();
    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("x.txt", "2\n");
    f.commit_all("C 改 x");
    let picked = f.head();
    git_run(&f.repo, &["checkout", "main"]);
    f.write("x.txt", "2\n");
    f.commit_all("main 也改成一样");
    let tip = f.head();
    let before = git_run(&f.repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);

    let out = ops::cherry_pick_into_commit(&f.repo, &tip, &picked, "fish", "鱼", &f.attr).unwrap();
    let v = match out {
        ops::MergeOutcome::Done(v) => v,
        ops::MergeOutcome::Conflict(v) => panic!("已应用不该冲突：{v}"),
    };
    assert_eq!(v["alreadyApplied"], true, "要如实说已经在了：{v}");
    assert_eq!(v["createdBranch"], false);
    assert!(!ops::is_conflict_operation(&f.repo), "不许卡在 cherry-pick 中");
    // 半路残留的三种表现都要没有：没有 CHERRY_PICK_HEAD、没有冲突文件、索引干净
    let pick_head = std::process::Command::new("git")
        .args(["-c", "credential.helper=", "rev-parse", "--verify", "--quiet", "CHERRY_PICK_HEAD"])
        .current_dir(&f.repo)
        .output()
        .unwrap();
    assert!(!pick_head.status.success(), "不许留 CHERRY_PICK_HEAD");
    assert!(ops::conflicted_paths(&f.repo).unwrap().is_empty(), "不许留冲突文件");
    assert!(!ops::is_dirty(&f.repo).unwrap(), "工作区要干净，不能被空 pick 弄脏");
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "main", "人还在原分支上");
    let after = git_run(&f.repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
    assert_eq!(before, after, "一条分支都不许多：{before} → {after}");
}

// ================================================================ 恢复信息按库隔离（#4767②）

/// 两个仓库共用同一个数据目录：A 停在中间点合并时，B 提交一次**不能**抹掉 A 的恢复记录。
///
/// 反判据：老实现所有库共用 `<git_dir>/pending-merge.json`，B 的 commit_paths
/// 会把 A 的记录删掉 → A 取消合并时找不到临时分支，人被留在临时分支上。
#[test]
fn pending_merge_state_is_isolated_per_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let attr = tmp.path().join("gitdata");

    // A：停在中间点合并的冲突里
    let a = tmp.path().join("repoA");
    std::fs::create_dir_all(&a).unwrap();
    git_run(&a, &["init"]);
    std::fs::write(a.join("same.txt"), "base\n").unwrap();
    git_run(&a, &["add", "-A"]);
    git_run(&a, &["commit", "-m", "base"]);
    let base = git_run(&a, &["rev-parse", "HEAD"]);
    git_run(&a, &["checkout", "-b", "C", &base]);
    std::fs::write(a.join("same.txt"), "C 改\n").unwrap();
    git_run(&a, &["add", "-A"]);
    git_run(&a, &["commit", "-m", "C 改"]);
    git_run(&a, &["checkout", "-b", "D", &base]);
    std::fs::write(a.join("same.txt"), "D 改\n").unwrap();
    git_run(&a, &["add", "-A"]);
    git_run(&a, &["commit", "-m", "D 改"]);
    let d_mid = git_run(&a, &["rev-parse", "HEAD"]);
    std::fs::write(a.join("d2.txt"), "d2\n").unwrap();
    git_run(&a, &["add", "-A"]);
    git_run(&a, &["commit", "-m", "D 再补"]);
    git_run(&a, &["checkout", "main"]);

    let out = ops::merge_into_commit(&a, &d_mid, "C", "fish", "鱼", &attr, None).unwrap();
    assert!(
        matches!(out, ops::MergeOutcome::Conflict(_)),
        "这个布置必须冲突"
    );
    let a_state = ops::pending_merge_path(&attr, &a);
    assert!(a_state.exists(), "A 的恢复信息要落盘");

    // B：另一个库，正常提交一笔
    let b = tmp.path().join("repoB");
    std::fs::create_dir_all(&b).unwrap();
    git_run(&b, &["init"]);
    std::fs::write(b.join("b.txt"), "b1\n").unwrap();
    ops::commit_paths(&b, &["b.txt".to_string()], "B 提交", "fish", "鱼", &attr).unwrap();

    // A 的记录必须还在，而且两个库的路径不同
    assert!(a_state.exists(), "B 提交不许清掉 A 的恢复信息");
    assert_ne!(a_state, ops::pending_merge_path(&attr, &b), "两个库不能共用一个文件");

    // A 取消合并能正常收尾：回 main、删临时分支、清记录
    let aborted = ops::merge_abort_full(&a, &attr).unwrap();
    assert_eq!(aborted["restoredBranch"], "main");
    assert_eq!(ops::current_branch(&a).unwrap(), "main");
    assert!(!a_state.exists(), "取消成功后 A 的记录要清掉");
}


/// 合并态查询：关掉弹窗 / 重进页面要能看出「还在合并、还剩哪些文件、源和目标是谁」。
///
/// 反判据：不给这个接口时前端只能靠「刚才点开过」记状态，刷新一下就丢，
/// 用户会以为合并没有卡住（其实仓库停在 MERGING）。
#[test]
fn merge_state_reports_merging_and_remaining() {
    let f = fixture();
    f.write("a.txt", "line1\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("a.txt", "feature 改的\n");
    f.commit_all("feature 改");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("a.txt", "main 改的\n");
    f.commit_all("main 改");

    // 没合并时
    let idle = ops::merge_state(&f.repo);
    assert_eq!(idle["merging"], false);
    assert_eq!(idle["conflicted"].as_array().unwrap().len(), 0);

    let _ = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();
    let st = ops::merge_state(&f.repo);
    assert_eq!(st["merging"], true);
    assert_eq!(st["target"], "main", "目标是当前分支：{st}");
    assert_eq!(st["source"], "feature", "源分支名要反查出来：{st}");
    assert!(
        st["conflicted"].as_array().unwrap().iter().any(|p| p == "a.txt"),
        "剩余文件要列出来：{st}"
    );

    // 文件全解完但**还没点完成合并**：merging 仍为 true、conflicted 为空 ——
    // 前端恢复时要能直接给「完成合并 / 取消合并」（#4749：零剩余文件恢复也要能继续）
    let whole = "line1\nmain 改的\n";
    ops::merge_resolve(&f.repo, "a.txt", "manual", Some(whole)).unwrap();
    let resolved_state = ops::merge_state(&f.repo);
    assert_eq!(resolved_state["merging"], true, "还没完成合并，仍是合并中：{resolved_state}");
    assert_eq!(
        resolved_state["conflicted"].as_array().unwrap().len(),
        0,
        "文件都解完了：{resolved_state}"
    );
    ops::merge_finish(&f.repo, "fish", "鱼", &f.attr).unwrap();
    assert_eq!(ops::merge_state(&f.repo)["merging"], false);
}

// ================================================================ 空仓（unborn HEAD）

/// 新建仓库到首笔提交：分支名要能认出来，**不能当成 detached**。
///
/// 实测背景（2026-12-10）：空仓里 `git rev-parse --abbrev-ref HEAD` 退出码 128，
/// 而 `git status --porcelain --branch` 给的是 `## No commits yet on main`。
/// 反判据：current_branch 不改就看不出分支（或拿空串被当 detached）；
/// status 不特判就会把 "No" 当分支名。
#[test]
fn newborn_repo_reports_branch_and_reaches_first_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("fresh");
    std::fs::create_dir_all(&repo).unwrap();
    git_run(&repo, &["init"]);

    // 空仓：认得出分支，不是 detached
    assert_eq!(ops::current_branch(&repo).unwrap(), "main", "空仓也要认得出 main");
    let st = console_git::git::status(&repo).unwrap();
    assert_eq!(st["branch"], "main", "空仓的分支名不能是 'No'：{st}");
    assert_eq!(st["dirty"], false, "空仓没有改动");

    // 有个未跟踪文件 ⇒ dirty（空态入口要能看见「有东西可提交」）
    std::fs::write(repo.join("a.txt"), "1\n").unwrap();
    let st2 = console_git::git::status(&repo).unwrap();
    assert_eq!(st2["branch"], "main");
    assert_eq!(st2["dirty"], true);
    assert_eq!(st2["untracked"].as_array().unwrap().len(), 1);

    // 首笔提交能成
    let attr_dir = tmp.path().join("gitdata");
    let sha = ops::commit_paths(&repo, &["a.txt".to_string()], "首笔", "fish", "鱼", &attr_dir).unwrap();
    let sha = sha["sha"].as_str().unwrap().to_string();
    assert!(sha.len() >= 7);
    assert_eq!(ops::current_branch(&repo).unwrap(), "main");
    // 提交后 HEAD 真的存在了
    assert_eq!(ops::resolve_commit(&repo, "HEAD").unwrap(), sha);
}

// ================================================================ 读工作区文件（冲突「自己改」的底稿）

/// 读全文：普通文件读得对；二进制只标 binary；截断如实标；路径逃逸和 .git 一律拒。
#[test]
fn read_working_file_basics() {
    let f = fixture();
    f.write("a.txt", "第一行\n第二行\n");
    let v = ops::read_working_file(&f.repo, "a.txt", 1024).unwrap();
    assert_eq!(v["content"], "第一行\n第二行\n");
    assert_eq!(v["binary"], false);
    assert_eq!(v["truncated"], false);
    assert_eq!(v["totalBytes"], v["content"].as_str().unwrap().len());

    // 截断：内容不完整，判据是 truncated=true（前端据此禁止写回）
    let t = ops::read_working_file(&f.repo, "a.txt", 4).unwrap();
    assert_eq!(t["truncated"], true, "超上限要标截断：{t}");
    assert!(t["content"].as_str().unwrap().len() <= 4);

    // 二进制（含 NUL）不回内容
    std::fs::write(f.repo.join("bin.dat"), [0u8, 1, 2, 0, 3]).unwrap();
    let b = ops::read_working_file(&f.repo, "bin.dat", 1024).unwrap();
    assert_eq!(b["binary"], true);
    assert_eq!(b["content"], "");

    // 逃逸与 .git 一律拒
    assert!(ops::read_working_file(&f.repo, "../outside.txt", 1024).is_err());
    assert!(ops::read_working_file(&f.repo, ".git/config", 1024).is_err());
}

/// 冲突期间读全文：**未冲突行必须在底稿里**。
///
/// 反判据：这是前端「按范围替换」的前提 —— 底稿里要没有 line1/line3，
/// 前端拼出来的整份文件就会丢这两行（2026-12-10 复审抓到的真问题）。
#[test]
fn read_working_file_during_conflict_keeps_unconflicted_lines() {
    let f = fixture();
    f.write("a.txt", "line1\nline2\nline3\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("a.txt", "line1\nfeature 改的\nline3\n");
    f.commit_all("feature 改");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("a.txt", "line1\nmain 改的\nline3\n");
    f.commit_all("main 改");
    let _ = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();

    let v = ops::read_working_file(&f.repo, "a.txt", 4096).unwrap();
    let body = v["content"].as_str().unwrap();
    assert!(body.contains("<<<<<<<"), "冲突期间工作区有标记：{body}");
    assert!(body.contains(">>>>>>>"), "冲突期间工作区有标记：{body}");
    assert!(body.contains("line1"), "未冲突行（文件头）必须在底稿里：{body}");
    assert!(body.contains("line3"), "未冲突行（文件尾）必须在底稿里：{body}");
    assert!(body.contains("main 改的") && body.contains("feature 改的"), "两边内容都要看得到：{body}");
}

/// 整份写回：把冲突段换成选中的一边、其余行原样保留 —— 合并能完成且不丢行。
#[test]
fn resolve_conflict_manual_full_document_keeps_other_lines() {
    let f = fixture();
    f.write("a.txt", "line1\nline2\nline3\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("a.txt", "line1\nfeature 改的\nline3\n");
    f.commit_all("feature 改");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("a.txt", "line1\nmain 改的\nline3\n");
    f.commit_all("main 改");
    let _ = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();
    assert!(ops::is_merging(&f.repo));

    // 前端做的事：拿全文 → 只把冲突段换成选中的内容（这里选 ours = main 那边）→ 整份交回
    let whole = "line1\nmain 改的\nline3\n";
    let v = ops::merge_resolve(&f.repo, "a.txt", "manual", Some(whole)).unwrap();
    assert_eq!(v["resolved"], true);

    let after = std::fs::read_to_string(f.repo.join("a.txt")).unwrap();
    assert_eq!(after, whole, "整份写回要一字不差（未冲突行不能丢）");
    assert!(!after.contains("<<<<<<<") && !after.contains("=======") && !after.contains(">>>>>>>"));

    // 合并能真的完成
    let done = ops::merge_finish(&f.repo, "fish", "鱼", &f.attr).unwrap();
    assert!(done["sha"].as_str().unwrap().len() >= 7, "要生成合并提交：{done}");
    assert!(!ops::is_merging(&f.repo));
}

/// 不给 choice 不能解 —— 不默认整份文件选一边。
#[test]
fn resolve_requires_explicit_choice() {
    let f = fixture();
    f.write("a.txt", "line1\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("a.txt", "feature 改的\n");
    f.commit_all("feature 改");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("a.txt", "main 改的\n");
    f.commit_all("main 改");
    let _ = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();

    let e = ops::merge_resolve(&f.repo, "a.txt", "whatever", None).unwrap_err();
    assert!(e.contains("ours / theirs / manual"), "{e}");
    // 冲突还没解
    assert_eq!(ops::conflicted_paths(&f.repo).unwrap(), vec!["a.txt".to_string()]);
}

/// abort：回到合并前，工作区不留冲突标记。
#[test]
fn merge_abort_restores_pre_merge_state() {
    let f = fixture();
    f.write("a.txt", "line1\n");
    f.commit_all("基础");
    git_run(&f.repo, &["checkout", "-b", "feature"]);
    f.write("a.txt", "feature 改的\n");
    f.commit_all("feature 改");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("a.txt", "main 改的\n");
    let main_head = f.commit_all("main 改");
    let _ = ops::merge(&f.repo, "feature", "main", "fish", "鱼", &f.attr).unwrap();
    assert!(ops::is_merging(&f.repo));

    ops::merge_abort(&f.repo).unwrap();
    assert!(!ops::is_merging(&f.repo), "abort 后不该还在合并中");
    assert_eq!(f.head(), main_head, "要回到合并前的 HEAD");
    let body = std::fs::read_to_string(f.repo.join("a.txt")).unwrap();
    // ⚠️ Windows 上 core.autocrlf 会把检出的换行变成 CRLF，比较前统一掉，
    //    这条测的是「内容回到合并前」，不是换行风格。
    assert_eq!(
        body.replace("\r\n", "\n"),
        "main 改的\n",
        "工作区要回到合并前的内容：{body:?}"
    );
    assert!(!body.contains("<<<<<<<"));
}

/// 没在合并时 abort 要报清楚，不是静默成功。
#[test]
fn merge_abort_without_merge_reports() {
    let f = fixture();
    f.write("a.txt", "1");
    f.commit_all("基础");
    let e = ops::merge_abort(&f.repo).unwrap_err();
    assert!(e.contains("没有正在进行的合并"), "{e}");
}

// ================================================================ 工作区 diff

/// 未跟踪文件：返回 untracked + 文件内容。
#[test]
fn worktree_diff_for_untracked_file() {
    let f = fixture();
    f.write("a.txt", "base");
    f.commit_all("初始化");
    f.write("new.txt", "我是新文件\n");

    let v = ops::worktree_diff(&f.repo, "new.txt", 1024, false).unwrap();
    assert_eq!(v["untracked"], true);
    assert!(v["patch"].as_str().unwrap().contains("我是新文件"));
    assert_eq!(v["truncated"], false);
}

/// 已跟踪文件的改动：返回真 patch（含 +/- 行）。
#[test]
fn worktree_diff_for_tracked_file() {
    let f = fixture();
    f.write("a.txt", "old\n");
    f.commit_all("初始化");
    f.write("a.txt", "new\n");

    let v = ops::worktree_diff(&f.repo, "a.txt", 8192, false).unwrap();
    assert_eq!(v["untracked"], false);
    let patch = v["patch"].as_str().unwrap();
    assert!(patch.contains("-old"), "patch 要有删除行：{patch}");
    assert!(patch.contains("+new"), "patch 要有新增行：{patch}");
    assert!(v["totalBytes"].as_u64().unwrap() > 0);
}

/// 超限要如实标 truncated，且不劈开 UTF-8。
#[test]
fn worktree_diff_truncates_honestly() {
    let f = fixture();
    f.write("a.txt", "base\n");
    f.commit_all("初始化");
    f.write("a.txt", &"中文内容".repeat(500));

    let v = ops::worktree_diff(&f.repo, "a.txt", 64, false).unwrap();
    assert_eq!(v["truncated"], true, "超限必须标 truncated");
    assert!(v["totalBytes"].as_u64().unwrap() > 64);
    // 截出来的内容必须是合法 UTF-8（String 本身就是，这里验没劈坏）
    let s = v["patch"].as_str().unwrap();
    assert!(s.chars().count() > 0);
}

/// 暂存预览（staged_only=true）：只看索引改动，不混入工作区后续修改。
#[test]
fn worktree_diff_staged_only_preview() {
    let f = fixture();
    f.write("a.txt", "base\n");
    f.commit_all("初始化");
    f.write("a.txt", "base\nstaged_line\n");
    let status = std::process::Command::new("git")
        .args(["add", "a.txt"])
        .current_dir(&f.repo)
        .status()
        .unwrap();
    assert!(status.success());
    f.write("a.txt", "base\nstaged_line\nworktree_only_line\n");

    let v = ops::worktree_diff(&f.repo, "a.txt", 8192, true).unwrap();
    assert_eq!(v["stagedOnly"], true);
    let patch = v["patch"].as_str().unwrap();
    assert!(patch.contains("+staged_line"), "暂存预览应包含已暂存行：{patch}");
    assert!(!patch.contains("+worktree_only_line"), "暂存预览不应混入工作区行：{patch}");
}

// ================================================================ 归因

/// 「操作者未知」：没记录就是未知。这是老大明确定的口径（不靠 GitHub 署名硬猜）。
#[test]
fn attribution_unknown_when_no_record() {
    let f = fixture();
    f.write("a.txt", "1");
    // 直接在仓库里用 git 提交 —— 模拟「外面直接跑 Git」
    let sha = f.commit_all("外部提交");

    let (recs, _) = attribution::read_for_repo_merged(&f.attr, &f.repo.to_string_lossy());
    assert!(recs.is_empty(), "外部提交不该有任何 UC 记录");
    let who = attribution::operator_for(&recs, &sha);
    assert_eq!(who["committedBy"], UNKNOWN_OPERATOR);
    assert_eq!(who["pushedBy"], UNKNOWN_OPERATOR);
    assert_eq!(who["known"], false);
}

/// 归因是追加的：两次操作两条记录，旧记录不能被覆盖。
#[test]
fn attribution_appends_across_operations() {
    let f = fixture();
    f.write("a.txt", "1");
    f.commit_all("初始化");
    f.write("a.txt", "2");
    let v1 = ops::commit_paths(&f.repo, &["a.txt".to_string()], "一", "fish", "鱼", &f.attr).unwrap();
    f.write("a.txt", "3");
    let v2 = ops::commit_paths(&f.repo, &["a.txt".to_string()], "二", "codex", "GPT", &f.attr).unwrap();

    let recs = f.records();
    assert_eq!(recs.len(), 2, "两次提交记两条，不能只剩最后一条");
    let s1 = v1["sha"].as_str().unwrap();
    let s2 = v2["sha"].as_str().unwrap();
    assert_eq!(attribution::operator_for(&recs, s1)["committedBy"], "鱼");
    assert_eq!(attribution::operator_for(&recs, s2)["committedBy"], "GPT");
}

// ================================================================ 参数校验（纯函数）

#[test]
fn sha_guard_rejects_injection_forms() {
    assert!(is_sha(&"0123456789abcdef0123456789abcdef01234567"));
    assert!(!is_sha("--upload-pack=calc"));
    assert!(!is_sha("main"));
    assert!(!is_sha(""));
    assert!(!is_sha(&"0".repeat(41)));
    assert!(!is_sha("ab"));
}

#[test]
fn branch_shape_guard() {
    for good in ["main", "feature/x", "fix-1", "中文"] {
        assert!(branch_name_shape_ok(good), "{good}");
    }
    for bad in ["", "-x", "a..b", "a b", "a:b", "a?b", "a*b", "end.", "a@{1}"] {
        assert!(!branch_name_shape_ok(bad), "{bad:?}");
    }
}

/// 路径逃逸（复用 validate 的判据，这里再钉一遍从 ops 侧的可见行为）。
#[test]
fn relpath_guard() {
    let f = fixture();
    f.write("src/a.rs", "x");
    assert_eq!(safe_relpath(&f.repo, "src/a.rs").unwrap(), "src/a.rs");
    assert!(safe_relpath(&f.repo, "../out.txt").is_err());
    assert!(safe_relpath(&f.repo, "/etc/passwd").is_err());
    assert!(safe_relpath(&f.repo, "src/../../out.txt").is_err());
}

// ================================================================ 远端状态

/// ⚠️ 核心判据：**没查过远端时不能标「仅本地」**。
///
/// 一个只 init 过的仓库，`refs/remotes` 是空的。这时所有提交的 state 都该是 `local`，
/// 而且 `hasRemoteRefs=false` —— 前端据此不显示「仅本地」图例。
#[test]
fn no_remote_refs_means_no_remote_claim() {
    let f = fixture();
    f.write("a.txt", "1");
    f.commit_all("一");
    f.write("a.txt", "2");
    f.commit_all("二");

    let mut commits: Vec<Value> = git_log_values(&f.repo);
    let has_remote = ops::augment_commit_states(&f.repo, &mut commits);
    assert!(!has_remote, "只 init 的仓库没有远端引用");
    for c in &commits {
        assert_eq!(c["state"], "local", "没查过远端时统一 local：{c}");
    }
}

/// 有远端引用时：仅本地提交标 local，两边都有标 both。
///
/// 这里手工造 `refs/remotes/origin/main` 指向第一笔提交来模拟「fetch 过」。
#[test]
fn commit_state_distinguishes_local_and_both() {
    let f = fixture();
    f.write("a.txt", "1");
    let first = f.commit_all("一");
    f.write("a.txt", "2");
    f.commit_all("二");
    // 模拟 fetch 过的状态：远端 main 停在第一笔
    git_run(
        &f.repo,
        &["update-ref", "refs/remotes/origin/main", &first],
    );

    let mut commits: Vec<Value> = git_log_values(&f.repo);
    let has_remote = ops::augment_commit_states(&f.repo, &mut commits);
    assert!(has_remote, "有 refs/remotes 就该是 true");
    let state_of = |sha: &str| -> String {
        commits
            .iter()
            .find(|c| c["sha"] == sha)
            .map(|c| c["state"].as_str().unwrap().to_string())
            .unwrap_or_default()
    };
    assert_eq!(state_of(&first), "both", "远端也有的提交是 both");
    let second = f.head();
    assert_eq!(state_of(&second), "local", "只在本地的是 local");
}

/// 分支的 ahead/behind/diverged：有对应远端分支时才算数，没有就是 null（不是 0）。
#[test]
fn branch_ahead_behind_null_without_remote() {
    let f = fixture();
    f.write("a.txt", "1");
    f.commit_all("一");
    let mut branches = vec![serde_json::json!({
        "ref": "refs/heads/main", "name": "main", "head": f.head(), "remote": false,
    })];
    ops::augment_branches(&f.repo, &mut branches);
    assert_eq!(branches[0]["diverged"], false);
    assert!(
        branches[0]["ahead"].is_null() && branches[0]["behind"].is_null(),
        "没有远端分支时 ahead/behind 该是 null 而不是 0：{}",
        branches[0]
    );
}

/// 分叉：本地和远端各有独有提交 → diverged=true，ahead/behind 都有数。
#[test]
fn branch_diverged_is_detected() {
    let f = fixture();
    f.write("a.txt", "1");
    let base = f.commit_all("基础");
    // 本地再走一笔
    f.write("a.txt", "2");
    f.commit_all("本地一笔");
    // 远端 main 指到 base，再造一笔只在远端的（用临时分支模拟）
    git_run(&f.repo, &["update-ref", "refs/remotes/origin/main", &base]);

    let mut branches = vec![serde_json::json!({
        "ref": "refs/heads/main", "name": "main", "head": f.head(), "remote": false,
    })];
    ops::augment_branches(&f.repo, &mut branches);
    assert_eq!(branches[0]["ahead"], 1, "本地领先远端 1 笔");
    assert_eq!(branches[0]["behind"], 0);
    assert_eq!(branches[0]["diverged"], false, "只领先不落后，不算分叉");

    // 现在让远端也往前走一笔（用真实提交再指过去），形成分叉
    git_run(&f.repo, &["checkout", "-b", "tmp-remote", &base]);
    f.write("other.txt", "remote side");
    let remote_side = f.commit_all("远端一笔");
    git_run(&f.repo, &["checkout", "main"]);
    git_run(&f.repo, &["update-ref", "refs/remotes/origin/main", &remote_side]);

    let mut branches2 = vec![serde_json::json!({
        "ref": "refs/heads/main", "name": "main", "head": f.head(), "remote": false,
    })];
    ops::augment_branches(&f.repo, &mut branches2);
    assert_eq!(branches2[0]["diverged"], true, "两边各有独有提交就是分叉");
    assert_eq!(branches2[0]["ahead"], 1);
    assert_eq!(branches2[0]["behind"], 1);
}

/// 把 `git log --all` 的结果拿成 Value 列表（跟 log_graph 同样的解析）。
fn git_log_values(repo: &Path) -> Vec<Value> {
    let raw = Command::new("git")
        .args([
            "-c",
            "core.quotepath=false",
            "log",
            "--all",
            "--pretty=format:%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%aI%x1f%s",
        ])
        .current_dir(repo)
        .output()
        .unwrap();
    String::from_utf8_lossy(&raw.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\u{1f}').collect();
            if f.len() < 7 {
                return None;
            }
            Some(serde_json::json!({
                "sha": f[0], "short": f[1], "parents": f[2], "author": f[3],
                "authorEmail": f[4], "date": f[5], "subject": f[6],
            }))
        })
        .collect()
}

// ================================================================ 空复制（#4777④ 追加）

/// 「重放后为空」的 cherry-pick：git 会留 CHERRY_PICK_HEAD，人不能卡住、记录不能偷偷删。
///
/// 构造要点（必须让 pre-check 的 `git cherry` **认不出来**，才真的跑一次 pick）：
///   · C 只改 x.txt 一行（单独一笔）；
///   · 目标把**同一处改动 + 另一处**放进同一笔提交（patch-id 与 C 不同）；
///   · 于是 pick 的 3-way 合并结果跟目标一致 → git 报 `is now empty` 并留下 CHERRY_PICK_HEAD。
#[test]
fn empty_cherry_pick_clears_state_and_reports_applied() {
    let f = fixture();
    f.write("x.txt", "0\n");
    f.commit_all("base");
    let base = f.head();

    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("x.txt", "1\n");
    f.commit_all("C 改 x");
    let picked = f.head();

    git_run(&f.repo, &["checkout", "main"]);
    f.write("x.txt", "1\n");
    f.write("y.txt", "2\n");
    f.commit_all("main 同时改 x 和加 y");
    let target = f.head();
    // 前提：picked 不是 target 祖先（用 git 自己验，不碰 ops 内部私有函数）
    let anc = std::process::Command::new("git")
        .args(["-c", "credential.helper=", "merge-base", "--is-ancestor", &picked, &target])
        .current_dir(&f.repo)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(!anc, "前提：picked 不是 target 祖先");

    let out = ops::cherry_pick_into_commit(&f.repo, &target, &picked, "fish", "鱼", &f.attr).unwrap();
    let v = match out {
        ops::MergeOutcome::Conflict(v) => panic!("重放为空不该当冲突卡住：{v}"),
        ops::MergeOutcome::Done(v) => v,
    };
    assert_eq!(v["alreadyApplied"], true, "要如实说是空复制：{v}");
    assert_eq!(v["createdBranch"], false);
    assert!(
        v["message"].as_str().unwrap_or("").contains("没有改动"),
        "说明里要写清「重放后没有改动」：{v}"
    );

    assert!(!ops::is_conflict_operation(&f.repo), "不许卡在 cherry-pick 中：{v}");
    assert!(ops::conflicted_paths(&f.repo).unwrap().is_empty());
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "main");
    let still_picking = std::process::Command::new("git")
        .args(["-c", "credential.helper=", "rev-parse", "--verify", "--quiet", "CHERRY_PICK_HEAD"])
        .current_dir(&f.repo)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(!still_picking, "CHERRY_PICK_HEAD 必须清掉");
    assert!(
        !ops::pending_merge_path(&f.attr, &f.repo).exists(),
        "收拾干净后不许留下恢复信息（更不许悄悄删一半）"
    );
    assert_eq!(git_run(&f.repo, &["rev-parse", "refs/heads/main"]), target);
}

// ================================================================ 歧义与状态判定（#4777③④）


/// 多条分支指向同一提交时**必须明确选一条**，不许猜。
#[test]
fn ambiguous_target_requires_explicit_branch() {
    let f = fixture();
    f.write("a.txt", "a1\n");
    f.commit_all("a1");
    let base = f.head();
    // 从同一个提交拉两条分支（都停在同一处）
    git_run(&f.repo, &["branch", "D", &base]);
    git_run(&f.repo, &["branch", "E", &base]);
    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("c.txt", "c1\n");
    f.commit_all("c1");
    git_run(&f.repo, &["checkout", "D"]);

    let e = ops::merge_into_commit(&f.repo, &base, "C", "fish", "鱼", &f.attr, None).unwrap_err();
    assert!(e.contains("ambiguous-target"), "歧义要拦：{e}");
    assert!(e.contains('D') && e.contains('E'), "候选要列出来：{e}");

    // 明确给了 D：走普通合并
    let out = ops::merge_into_commit(&f.repo, &base, "C", "fish", "鱼", &f.attr, Some("D")).unwrap();
    let v = match out {
        ops::MergeOutcome::Done(v) => v,
        ops::MergeOutcome::Conflict(v) => panic!("不该冲突：{v}"),
    };
    assert_eq!(v["mode"], "branch");
    assert_eq!(v["targetBranch"], "D");
    // 另一条分支 E 一动不动
    assert_eq!(git_run(&f.repo, &["rev-parse", "refs/heads/E"]), base);
}

/// 合并提交不能当普通提交复制（要先选主线），明确拒绝而不是乱 pick。
#[test]
fn cherry_pick_rejects_merge_commit() {
    let f = fixture();
    f.write("a.txt", "a1\n");
    f.commit_all("a1");
    let base = f.head();
    git_run(&f.repo, &["checkout", "-b", "side", &base]);
    f.write("s.txt", "s\n");
    f.commit_all("side 一笔");
    git_run(&f.repo, &["checkout", "main"]);
    f.write("m.txt", "m\n");
    f.commit_all("main 一笔");
    git_run(&f.repo, &["merge", "--no-ff", "-m", "合并侧枝", "side"]);
    let merge_sha = f.head();
    let parents = git_run(&f.repo, &["rev-list", "--parents", "-n", "1", &merge_sha]);
    assert_eq!(parents.split_whitespace().count(), 3, "前提：这是一笔合并提交：{parents}");

    let e = ops::cherry_pick_into_commit(&f.repo, &base, &merge_sha, "fish", "鱼", &f.attr).unwrap_err();
    assert!(e.contains("merge-commit"), "合并提交要拒绝：{e}");
    assert!(!ops::is_conflict_operation(&f.repo), "拒绝后不能留下 cherry-pick 状态");
    assert!(!ops::pending_merge_path(&f.attr, &f.repo).exists(), "不许写恢复信息");
}

/// 已经停在一笔没解完的 cherry-pick 里，不许再起一笔。
#[test]
fn cherry_pick_rejects_when_conflict_pending() {
    let f = fixture();
    f.write("same.txt", "base\n");
    f.commit_all("base");
    let base = f.head();
    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("same.txt", "C 改\n");
    f.commit_all("C 改");
    let picked = f.head();
    git_run(&f.repo, &["checkout", "-b", "D", &base]);
    f.write("same.txt", "D 改\n");
    f.commit_all("D 改");
    let d_mid = f.head();
    f.write("d2.txt", "d2\n");
    f.commit_all("D 再补");
    git_run(&f.repo, &["checkout", "main"]);

    let out = ops::cherry_pick_into_commit(&f.repo, &d_mid, &picked, "fish", "鱼", &f.attr).unwrap();
    assert!(matches!(out, ops::MergeOutcome::Conflict(_)), "这布置必须冲突");
    assert_eq!(ops::conflict_operation_kind(&f.repo), "cherry-pick");

    let e = ops::cherry_pick_into_commit(&f.repo, &d_mid, &picked, "fish", "鱼", &f.attr).unwrap_err();
    assert!(e.contains("conflict-pending"), "冲突没解完要拦：{e}");

    // 收尾
    ops::merge_abort_full(&f.repo, &f.attr).unwrap();
    assert_eq!(ops::current_branch(&f.repo).unwrap(), "main");
}

/// 恢复信息在、但人已经不在临时分支上：**不冒险删分支**，记录保留并如实说明。
#[test]
fn abort_keeps_record_when_not_on_temp_branch() {
    let f = fixture();
    f.write("same.txt", "base\n");
    f.commit_all("base");
    let base = f.head();
    git_run(&f.repo, &["checkout", "-b", "C", &base]);
    f.write("same.txt", "C 改\n");
    f.commit_all("C 改");
    git_run(&f.repo, &["checkout", "-b", "D", &base]);
    f.write("same.txt", "D 改\n");
    f.commit_all("D 改");
    let d_mid = f.head();
    f.write("d2.txt", "d2\n");
    f.commit_all("D 再补");
    git_run(&f.repo, &["checkout", "main"]);

    let out = ops::merge_into_commit(&f.repo, &d_mid, "C", "fish", "鱼", &f.attr, None).unwrap();
    let temp_branch = match out {
        ops::MergeOutcome::Conflict(v) => v["newBranch"].as_str().unwrap().to_string(),
        ops::MergeOutcome::Done(v) => panic!("这布置必须冲突：{v}"),
    };

    // 模拟「状态看不清」：人工切走（工作区还脏，所以先 abort 再演）
    git_run(&f.repo, &["merge", "--abort"]);
    git_run(&f.repo, &["checkout", "main"]);
    assert!(ops::pending_merge_path(&f.attr, &f.repo).exists(), "前提：恢复信息在");

    let v = ops::merge_abort_full(&f.repo, &f.attr).unwrap();
    assert_eq!(v["aborted"], false, "不在临时分支上不该当成取消成功：{v}");
    assert_eq!(v["pendingBranch"], temp_branch.as_str());
    assert!(
        ops::pending_merge_path(&f.attr, &f.repo).exists(),
        "状态看不清时恢复信息必须留着"
    );
    // 临时分支还在（没被冒险删）
    let exists = std::process::Command::new("git")
        .args(["-c", "credential.helper=", "rev-parse", "--verify", "--quiet", &format!("refs/heads/{temp_branch}")])
        .current_dir(&f.repo)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(exists, "不许冒险删临时分支");

    // 回到临时分支再取消一次：这次能收拾干净
    git_run(&f.repo, &["checkout", &temp_branch]);
    let v2 = ops::merge_abort_full(&f.repo, &f.attr).unwrap();
    assert_eq!(v2["aborted"], true, "{v2}");
    assert_eq!(v2["restoredBranch"], "main");
    assert!(!ops::pending_merge_path(&f.attr, &f.repo).exists(), "收拾干净后记录要清");
}
