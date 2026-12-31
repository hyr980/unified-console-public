//! Git 写操作（提交 / 分支 / 合并 / 拉取 / 推送）与远端视图。
//!
//! 口径（2026-12-08/09 老大定案）：
//!   · **保留 Git 默认行为**，不为画图效果硬造提交：快进合并只挪标签，不造 merge commit；
//!   · **不自动 push、不自动强推**：push 只在被显式调用时跑，被拒就报原因；
//!   · **不替用户丢改动**：有未提交改动挡住切换/合并时返回 `dirty-worktree`，不 stash、不 checkout -f。
//!
//! 所有函数都假设 `repo` 已经过 `resolve_registered` 校验（HTTP 层做），
//! 这里只管「参数合法 + git 怎么调 + 输出怎么解」。

use crate::validate::{check_branch_name, is_sha, safe_relpath};
use crate::{attribution, gh, git};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

/// 一条 git 命令的超时（秒）。
///
/// ⚠️ 写操作和联网操作都可能卡住等人点（2026-11-04 实撞的 GCM 弹窗）。
/// `git()` 已经带 `-c credential.helper=` 和 `GIT_TERMINAL_PROMPT=0`，
/// 但网络慢/远端不响应时仍会挂很久，所以这边额外加一层硬超时。
pub const WRITE_TIMEOUT_SECS: u64 = 120;
pub const NET_TIMEOUT_SECS: u64 = 180;

// Git 通过 shell 调用 ! 开头的 helper，路径用带引号的变量传入，
// 让带空格、单引号或 $ 的安装目录也只作为一个参数解析。
fn github_credentials(cmd: &mut std::process::Command, gh: &str) {
    #[cfg(windows)]
    let gh = gh.replace('\\', "/");
    cmd.arg("-c")
        .arg(r#"credential.https://github.com.helper=!"$UC_GIT_GH" auth git-credential"#)
        .env("UC_GIT_GH", gh)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_ASKPASS", "")
        .env_remove("MEM3_TOKEN");
}

/// 跑 git，超时就杀掉进程。
///
/// ⚠️ 并发排空 stdout / stderr 的实现在 `git::run_capture` 里 —— 这里只是把
/// 环境（凭据、引号、提示）配好再交给它。**不要再自己写「先等进程退出再读管道」**：
/// 输出超 64KB 时会互相卡死，把「输出大」误报成超时（2026-12-10 复审抓到的真问题）。
fn run_with_timeout(cwd: &Path, args: &[String], timeout_secs: u64) -> Result<String, String> {
    use std::time::Duration;

    let bin = git::resolve_git_bin();
    let mut cmd = std::process::Command::new(&bin);
    cmd.arg("-c").arg("credential.helper=");
    // 跟 git::git 保持一致：不转义中文/空格文件名
    cmd.arg("-c").arg("core.quotepath=false");
    cmd.current_dir(cwd);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if matches!(
        args.first().map(|s| s.as_str()),
        Some("fetch" | "pull" | "push" | "clone" | "ls-remote")
    ) {
        if let Some(askpass) = std::env::var("CONSOLE_GIT_ASKPASS")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            // 兼容部署者显式配置的旧脚本，默认路径不预取令牌。
            cmd.env("GIT_ASKPASS", askpass)
                .env("MEM3_TOKEN", git::gh_token());
        } else {
            github_credentials(&mut cmd, &git::resolve_gh_bin());
        }
    }

    // -c 是 git 的全局选项，必须放在 push、fetch 等子命令之前。
    if git::literal_file_pathspec(args) { cmd.arg("--literal-pathspecs"); }
    cmd.args(args);
    match git::run_capture(&mut cmd, Duration::from_secs(timeout_secs)) {
        Ok((code, out, err)) => {
            if code == Some(0) {
                Ok(out.trim_end().to_string())
            } else {
                let e = err.trim();
                Err(if e.is_empty() {
                    format!("git {:?} 退出码 {:?}", args.first(), code)
                } else {
                    e.to_string()
                })
            }
        }
        Err(git::RunFail::Spawn(e)) => Err(format!("跑 {bin} 失败：{e}")),
        Err(git::RunFail::Timeout) => Err(format!("git 超时（{timeout_secs}s）：{:?}", args.first())),
        Err(git::RunFail::Wait(e)) => Err(format!("等 {bin} 结束失败：{e}")),
    }
}

fn a(s: &str) -> String {
    s.to_string()
}

/// 当前分支名（真空 detached HEAD 返回空串）。
///
/// ⚠️ 2026-12-10 实测：**空仓（unborn HEAD，刚 `git init` 还没首笔提交）**时
/// `rev-parse --abbrev-ref HEAD` 直接退出码 128（`ambiguous argument 'HEAD'`），
/// 于是「新建仓库」会被误判成认不出分支。这种情况要退到
/// `symbolic-ref --short HEAD`（空仓照样返回 `main`）—— 那不是 detached。
/// 只有两种都拿不到时才是真 detached（返回空串，由调用方决定报错）。
pub fn current_branch(repo: &Path) -> Result<String, String> {
    if let Ok(raw) = git::git(repo, &[a("rev-parse"), a("--abbrev-ref"), a("HEAD")]) {
        let t = raw.trim().to_string();
        if !t.is_empty() && t != "HEAD" {
            return Ok(t);
        }
    }
    match git::git(repo, &[a("symbolic-ref"), a("--short"), a("HEAD")]) {
        Ok(raw) => Ok(raw.trim().to_string()),
        // 真 detached：两层都拿不到，如实返回空串，不编一个名字出来
        Err(_) => Ok(String::new()),
    }
}

/// `git rev-parse --verify <rev>^{commit}` —— 把「引用/短 SHA/分支名」解析成完整 SHA。
///
/// ⚠️ 结尾的 `^{commit}` 是必要的：不加的话 `rev-parse main` 对 tag 会返回 tag 对象 SHA，
/// 后面的 `git commit` / `branch` 就指着个非提交对象。
pub fn resolve_commit(repo: &Path, rev: &str) -> Result<String, String> {
    let out = git::git(
        repo,
        &[
            a("rev-parse"),
            a("--verify"),
            a("--quiet"),
            format!("{rev}^{{commit}}"),
        ],
    )?;
    let sha = out.trim().to_string();
    if !is_sha(&sha) {
        return Err(format!("认不出这个引用指向的提交：{rev}"));
    }
    Ok(sha)
}

/// Map lightweight and annotated tags to the commit shown on the graph.
pub fn commit_tags(repo: &Path) -> Result<std::collections::BTreeMap<String, Vec<String>>, String> {
    let refs = git::git(
        repo,
        &[
            a("for-each-ref"),
            a("--format=%(refname:strip=2)%09%(objecttype)%09%(objectname)%09%(*objecttype)%09%(*objectname)"),
            a("refs/tags"),
        ],
    )?;
    let mut tags = std::collections::BTreeMap::<String, Vec<String>>::new();
    for line in refs.lines() {
        let fields: Vec<_> = line.split('\t').collect();
        let [name, kind, object, rest @ ..] = fields.as_slice() else {
            continue;
        };
        let sha = match (*kind, rest) {
            ("commit", _) => *object,
            ("tag", ["commit", peeled, ..]) => *peeled,
            _ => continue,
        };
        tags.entry(sha.to_string()).or_default().push(name.to_string());
    }
    Ok(tags)
}

pub fn create_tag(repo: &Path, name: &str, commit: &str) -> Result<Value, String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 255 || name.starts_with('-') || !is_sha(commit) {
        return Err("bad-args\u{1f}请填写有效的标签名和提交哈希".to_string());
    }
    git::git(repo, &[a("check-ref-format"), format!("refs/tags/{name}")])
        .map_err(|_| "bad-args\u{1f}标签名不符合 Git 规则".to_string())?;
    let sha = resolve_commit(repo, commit.trim())?;
    git::git(repo, &[a("tag"), a("--"), name.to_string(), sha.clone()])?;
    Ok(json!({ "name": name, "sha": sha }))
}

/// `git status --porcelain` 里有没有未提交改动。
pub fn is_dirty(repo: &Path) -> Result<bool, String> {
    let raw = git::git(
        repo,
        &[
            a("status"),
            a("--porcelain=v1"),
            a("-uall"),
            a("--untracked-files=all"),
        ],
    )?;
    Ok(!raw.trim().is_empty())
}

// ---------------------------------------------------------------- 新建仓库

/// 从 `dir` 往上找，落在哪个 git 仓库里（任意一层有 `.git` 就是）。
///
/// 只认 `.git` 存在，不调 git —— 新建前要判「这个目录是不是已经在某个仓库里」，
/// 调 git 反而会因为目录里还没仓库而报一堆无关的错。
fn enclosing_repo(dir: &Path) -> Option<std::path::PathBuf> {
    let mut cur = Some(dir);
    while let Some(p) = cur {
        if p.join(".git").exists() {
            return Some(p.to_path_buf());
        }
        cur = p.parent();
    }
    None
}

/// 在**用户选定的空目录**里建一个新仓库（`git init`）。
///
/// dot #4712 口径，一条都不能松：
///   · 只在**已存在且为空**的目录里执行 —— 不替用户建目录、不覆盖任何文件；
///   · 目录非空就拒（已有仓库请走「添加已有仓库」，`/api/repos/add`）；
///   · 落在任何 git 仓库里的路径一律拒（含宿主自己的检出），不给仓库里塞嵌套库；
///   · 盘符根 / 没有父目录的路径拒；
///   · **不做首提、不接远端** —— 只 `git init`，不改全局配置、不写任何提交。
pub fn init_repo(dest: &Path) -> Result<Value, String> {
    if dest.as_os_str().is_empty() {
        return Err("要 path（新建到哪个目录）".to_string());
    }
    if !dest.is_absolute() {
        return Err("path 要是绝对路径".to_string());
    }
    if !dest.exists() {
        return Err(format!(
            "目录不存在，请先选一个空目录（不替你建目录）：{}",
            dest.display()
        ));
    }
    if !dest.is_dir() {
        return Err(format!("这不是目录：{}", dest.display()));
    }
    // 不覆盖：必须是空目录。已有仓库的目录里一定有 .git，也会被这条拦住。
    {
        let mut it = std::fs::read_dir(dest).map_err(|e| format!("读目录失败：{e}"))?;
        if it.next().is_some() {
            return Err(format!(
                "目录不是空的，不往里建：{}（已有仓库请用「添加已有仓库」）",
                dest.display()
            ));
        }
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "不能建在盘符根目录".to_string())?;
    if !parent.exists() {
        return Err(format!("父目录不存在：{}", parent.display()));
    }
    if let Some(top) = enclosing_repo(dest) {
        return Err(format!(
            "这个目录已经在 Git 仓库里（{}），不在仓库内新建 —— 用「添加已有仓库」",
            top.display()
        ));
    }

    run_with_timeout(dest, &[a("init")], WRITE_TIMEOUT_SECS)?;

    // 空仓库没有提交，`rev-parse --abbrev-ref HEAD` 会报错；用 symbolic-ref 读 unborn 分支名。
    let branch = git::git(
        dest,
        &[a("symbolic-ref"), a("--short"), a("HEAD")],
    )
    .unwrap_or_default();

    Ok(json!({
        "path": dest.to_string_lossy(),
        "branch": branch,
        "initialized": true,
    }))
}

/// 空树对象 SHA（Git 规范常量）：空仓无 HEAD 时用于安全 diff --cached。
const EMPTY_TREE_SHA: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// 当前是否处于合并 / 变基 / cherry-pick / revert / 未解决冲突流程中。
///
/// 这些状态下不能做普通部分提交，应走对应的专用解决/完成流程。
pub fn in_progress_operation(repo: &Path) -> Option<&'static str> {
    if is_merging(repo) {
        return Some("merge");
    }
    if git::git(
        repo,
        &[a("rev-parse"), a("--verify"), a("--quiet"), a("REBASE_HEAD")],
    )
    .is_ok()
    {
        return Some("rebase");
    }
    if let Ok(gd_raw) = git::git(repo, &[a("rev-parse"), a("--git-dir")]) {
        let gd = Path::new(gd_raw.trim());
        let git_dir = if gd.is_absolute() {
            gd.to_path_buf()
        } else {
            repo.join(gd)
        };
        if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
            return Some("rebase");
        }
    }
    if git::git(
        repo,
        &[a("rev-parse"), a("--verify"), a("--quiet"), a("CHERRY_PICK_HEAD")],
    )
    .is_ok()
    {
        return Some("cherry-pick");
    }
    if git::git(
        repo,
        &[a("rev-parse"), a("--verify"), a("--quiet"), a("REVERT_HEAD")],
    )
    .is_ok()
    {
        return Some("revert");
    }
    if conflicted_paths(repo).map(|v| !v.is_empty()).unwrap_or(false) {
        return Some("conflict");
    }
    None
}

fn in_progress_label(kind: &str) -> &'static str {
    match kind {
        "merge" => "合并",
        "rebase" => "变基（rebase）",
        "cherry-pick" => "cherry-pick",
        "revert" => "revert",
        _ => "冲突解决",
    }
}

/// 暂存区相对 HEAD（或空树）的单条结构化变化，由后端从 `-z` 快照权威识别。
#[derive(Debug, Clone, PartialEq, Eq)]
struct StagedChange {
    status: char,
    path: String,
    old_path: Option<String>,
}

/// 同一份索引快照：包含相对 HEAD 的 `diff --cached --name-status -z -M -C` 变化，
/// 以及真实索引里每个路径的 `(mode, blob_oid)`。
struct StagedIndexSnapshot {
    changes: std::collections::BTreeMap<String, StagedChange>,
    index_entries: std::collections::BTreeMap<String, (String, String)>,
}

/// 解析 `git diff --cached --name-status -z -M -C` 输出。
/// 格式：普通条目 `<status>\0<path>\0`；重命名/复制条目 `<R|C><score>\0<old_path>\0<new_path>\0`。
fn parse_name_status_z(raw: &str) -> std::collections::BTreeMap<String, StagedChange> {
    let mut out = std::collections::BTreeMap::new();
    let mut iter = raw.split('\0');
    while let Some(code) = iter.next() {
        if code.is_empty() {
            continue;
        }
        let st = code.chars().next().unwrap_or('?');
        if st == 'R' || st == 'C' {
            let Some(old_p) = iter.next() else { break };
            let Some(new_p) = iter.next() else { break };
            let old_norm = old_p.replace('\\', "/");
            let new_norm = new_p.replace('\\', "/");
            out.insert(
                new_norm.clone(),
                StagedChange {
                    status: st,
                    path: new_norm,
                    old_path: Some(old_norm),
                },
            );
        } else {
            let Some(p) = iter.next() else { break };
            let norm = p.replace('\\', "/");
            out.insert(
                norm.clone(),
                StagedChange {
                    status: st,
                    path: norm,
                    old_path: None,
                },
            );
        }
    }
    out
}

/// 从真实索引读取同一份暂存变化快照与索引条目元数据。
fn read_staged_index_snapshot(repo: &Path) -> Result<StagedIndexSnapshot, String> {
    let head_base = resolve_commit(repo, "HEAD").unwrap_or_else(|_| EMPTY_TREE_SHA.to_string());
    let diff_raw = git::git(
        repo,
        &[
            a("diff"),
            a("--cached"),
            a("--name-status"),
            a("-z"),
            a("-M"),
            a("-C"),
            head_base,
        ],
    )?;
    let changes = parse_name_status_z(&diff_raw);

    let ls_raw = git::git(repo, &[a("ls-files"), a("--stage"), a("-z")])?;
    let mut index_entries = std::collections::BTreeMap::new();
    for rec in ls_raw.split('\0') {
        if rec.is_empty() {
            continue;
        }
        let Some((meta, path_part)) = rec.split_once('\t') else {
            continue;
        };
        let parts: Vec<&str> = meta.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let norm = path_part.replace('\\', "/");
        if parts[2] != "0" {
            return Err(format!(
                "conflict-pending\u{1f}文件 {norm} 处于合并冲突未解决状态，请先完成冲突解决流程"
            ));
        }
        index_entries.insert(norm, (parts[0].to_string(), parts[1].to_string()));
    }
    Ok(StagedIndexSnapshot {
        changes,
        index_entries,
    })
}

/// 预览时记录的单个暂存条目期望，用于提交前一致性校验。
#[derive(Debug, Default, Clone)]
pub struct StagedEntryExpectation {
    pub path: String,
    pub status: String,
    pub old_path: Option<String>,
    pub mode: String,
    pub blob: String,
}

/// 预览时记录的分支 / HEAD / 所选暂存条目快照。
#[derive(Debug, Default, Clone)]
pub struct StagedCommitSnapshot {
    pub branch: String,
    pub head: String,
    pub entries: Vec<StagedEntryExpectation>,
}

// ---------------------------------------------------------------- 提交

/// 只提交勾选的路径。
///
/// ⚠️ 三条硬约束：
///   1. **不默认全选**：`paths` 为空直接报错，绝不退化成 `git commit -a`。
///   2. 每个路径都要过 `safe_relpath`（防 `../` 逃逸把仓外文件塞进提交）。
///   3. 用 `git commit -- <paths>` 而不是 `git add`：只提交这些路径的**已跟踪改动**，
///      不顺手把同目录的其它改动带进去。未被跟踪的新文件要先 `add` 才会进提交，
///      这是 git 的语义，不是我们藏起来的行为。
///   4. 后端从同一份索引快照识别 `R`（重命名）的旧路径，一并纳入提交避免旧名残留；
///      `C`（复制）绝不删除原件。
pub fn commit_paths(
    repo: &Path,
    paths: &[String],
    message: &str,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<Value, String> {
    if let Some(op) = in_progress_operation(repo) {
        return Err(format!(
            "conflict-pending\u{1f}当前正在进行{}，请先完成或取消该流程，不能执行普通部分提交",
            in_progress_label(op)
        ));
    }
    if message.trim().is_empty() {
        return Err("提交信息不能为空".to_string());
    }
    if paths.is_empty() {
        return Err("要 paths（至少要勾一个文件）—— 不默认全选".to_string());
    }
    let mut rel: Vec<String> = Vec::new();
    for p in paths {
        let r = safe_relpath(repo, p)?;
        if !rel.contains(&r) {
            rel.push(r);
        }
    }

    // ⚠️ detached HEAD 的检查必须**排在 `git add` 之前**：先 add 再报错，
    // 就把用户的索引改了一半又什么都没做成（2026-12-09 自查发现）。
    let branch = current_branch(repo).unwrap_or_default();
    if branch.is_empty() {
        return Err("当前是 detached HEAD，先切到分支再提交".to_string());
    }

    // 从后端同一份索引快照识别重命名 `R` 的旧路径：一并提交以移除旧名，不靠前端传 oldPath。
    // `C`（复制）不加旧路径，绝不删原件。
    let mut commit_rel = rel.clone();
    if let Ok(snap) = read_staged_index_snapshot(repo) {
        for p in &rel {
            if let Some(chg) = snap.changes.get(p) {
                if chg.status == 'R' {
                    if let Some(ref old_p) = chg.old_path {
                        if !commit_rel.contains(old_p) {
                            commit_rel.push(old_p.clone());
                        }
                    }
                }
            }
        }
    }

    // 未跟踪的新文件：`git commit -- <path>` 对它们无效，必须先 add。
    // ⚠️ 只 add 勾选的、且只 add 确实未跟踪的；已跟踪文件不动索引，
    //    否则会把暂存区里别人的改动一起提交进去。
    let untracked = untracked_among(repo, &rel)?;
    if !untracked.is_empty() {
        let mut args = vec![a("add"), a("--")];
        args.extend(untracked.iter().cloned());
        git::git(repo, &args)?;
    }

    let mut args = vec![a("commit"), a("-m"), message.to_string()];
    args.push(a("--"));
    args.extend(commit_rel.iter().cloned());
    if let Err(e) = run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS) {
        // ⚠️ 提交失败就把自己 add 过的未跟踪文件退回未暂存状态：
        // 失败的调用不该在用户索引里留痕（「没做成」和「做成了一半」要能区分）。
        if !untracked.is_empty() {
            let mut undo = vec![a("reset"), a("--quiet"), a("--")];
            undo.extend(untracked.iter().cloned());
            let _ = git::git(repo, &undo);
        }
        // git 在「这些路径没有改动」时退出码 1，报错文案是 "nothing to commit"
        return Err(if e.contains("nothing to commit") || e.contains("no changes added") {
            format!("勾选的文件没有可提交的改动：{e}")
        } else {
            e
        });
    }

    let sha = resolve_commit(repo, "HEAD")?;
    let short = git::git(repo, &[a("rev-parse"), a("--short"), a("HEAD")])
        .unwrap_or_else(|_| sha.chars().take(7).collect());
    // 合并真的完成了：**本仓库**的恢复信息留着没用了（分支本身保留，这是定案要的）
    // ⚠️ 只清自己这一份：别的仓库可能正停在中间点合并里（定案 #4767②）
    let _ = clear_pending_merge(attr_dir, repo);

    // 归因：提交必须先记，记不进去就当失败处理（宁可报错也不要「悄悄没记上」）
    let rec = attribution::commit_record(
        &repo.to_string_lossy(),
        agent_id,
        agent_name,
        &sha,
        &branch,
        message,
    );
    attribution::append_for_repo(attr_dir, &repo.to_string_lossy(), &attribution::attach_account(rec.clone(), &gh::current_login_cached()))?;

    Ok(json!({
        "sha": sha,
        "short": short,
        "branch": branch,
        "paths": commit_rel,
        "stagedOnly": false,
        "attribution": rec,
    }))
}

/// 仅按索引（staged）提交勾选的路径（兼容无快照校验的直接调用）。
pub fn commit_staged_paths(
    repo: &Path,
    paths: &[String],
    message: &str,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<Value, String> {
    commit_staged_paths_checked(repo, paths, message, agent_id, agent_name, attr_dir, None)
}

/// 仅按索引（staged）提交勾选的路径（支持预览-提交快照一致性校验）：
/// - 合并/变基/cherry-pick/revert/冲突进行中直接阻止；
/// - 从同一份索引快照权威识别 `R`（重命名）与 `C`（复制）：`R` 移除旧路径并写入新路径，`C` 绝不删原件；
/// - 在隔离临时 `GIT_INDEX_FILE` 上从 `HEAD` 起步构造只含所选暂存变化的索引，再执行常规 `git commit -m`（不传路径），
///   完整经过项目 hooks 与签名设置，失败不改真实索引与工作区；
/// - 同一文件在工作区的后续修改（`MM` 里的未暂存部分）保留在工作区，未勾选文件的原暂存纹丝不动。
pub fn commit_staged_paths_checked(
    repo: &Path,
    paths: &[String],
    message: &str,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
    expected: Option<&StagedCommitSnapshot>,
) -> Result<Value, String> {
    if let Some(op) = in_progress_operation(repo) {
        return Err(format!(
            "conflict-pending\u{1f}当前正在进行{}，请先完成或取消该流程，不能执行部分暂存提交",
            in_progress_label(op)
        ));
    }
    if message.trim().is_empty() {
        return Err("提交信息不能为空".to_string());
    }
    if paths.is_empty() {
        return Err("要 paths（至少要勾一个已暂存文件）—— 不默认全选".to_string());
    }
    let mut rel: Vec<String> = Vec::new();
    for p in paths {
        let r = safe_relpath(repo, p)?;
        if !rel.contains(&r) {
            rel.push(r);
        }
    }

    let branch = current_branch(repo).unwrap_or_default();
    if branch.is_empty() {
        return Err("当前是 detached HEAD，先切到分支再提交".to_string());
    }

    let head_sha = resolve_commit(repo, "HEAD").ok();
    let head_now = head_sha.as_deref().unwrap_or("");
    let snap = read_staged_index_snapshot(repo)?;

    // 若调用方传入了预览时快照，严格核对分支、HEAD 与所选索引条目
    if let Some(exp) = expected {
        if exp.branch != branch {
            return Err(format!(
                "stale-snapshot\u{1f}当前分支已从 {} 变为 {}，请刷新列表后重新选择再提交",
                exp.branch, branch
            ));
        }
        if exp.head != head_now {
            return Err(
                "stale-snapshot\u{1f}仓库 HEAD 已发生变化，请刷新列表并重新确认后再提交"
                    .to_string(),
            );
        }
        for p in &rel {
            let Some(exp_entry) = exp.entries.iter().find(|e| e.path == *p) else {
                return Err(format!(
                    "stale-snapshot\u{1f}缺少文件 {p} 的预览快照，请刷新列表后重新选择再提交"
                ));
            };
            let Some(cur_chg) = snap.changes.get(p) else {
                return Err(format!(
                    "stale-snapshot\u{1f}文件 {p} 的暂存状态已变化（不再处于已暂存列表中），请刷新列表后重新确认"
                ));
            };
            let (cur_mode, cur_blob) = if cur_chg.status == 'D' {
                (String::new(), String::new())
            } else {
                snap.index_entries.get(p).cloned().unwrap_or_default()
            };
            if cur_chg.status.to_string() != exp_entry.status
                || cur_chg.old_path != exp_entry.old_path
                || cur_mode != exp_entry.mode
                || cur_blob != exp_entry.blob
            {
                return Err(format!(
                    "stale-snapshot\u{1f}文件 {p} 的暂存内容在预览后已变化，请刷新列表重新查看差异后再提交"
                ));
            }
        }
    }

    // 确认每个勾选路径都在当前暂存变化中
    let mut selected_changes: Vec<StagedChange> = Vec::new();
    for p in &rel {
        if let Some(chg) = snap.changes.get(p) {
            selected_changes.push(chg.clone());
        } else {
            return Err(format!("文件 {p} 当前没有可提交的已暂存改动，请刷新后重试"));
        }
    }
    if selected_changes.is_empty() {
        return Err("勾选的文件没有可提交的已暂存改动".to_string());
    }

    // 创建隔离临时索引文件（Drop 自动清理；不预建空文件，由 git 自行生成合法索引）
    struct TempIndexGuard(std::path::PathBuf);
    impl Drop for TempIndexGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_index = std::env::temp_dir().join(format!(
        "uc-git-staged-idx-{}-{stamp}.index",
        std::process::id()
    ));
    let _guard = TempIndexGuard(tmp_index.clone());

    let run_with_tmp_index = |args: &[String]| -> Result<String, String> {
        let bin = git::resolve_git_bin();
        let mut cmd = std::process::Command::new(&bin);
        cmd.arg("-c").arg("credential.helper=");
        cmd.arg("-c").arg("core.quotepath=false");
        cmd.current_dir(repo);
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        cmd.env("GIT_INDEX_FILE", &tmp_index);
        if git::literal_file_pathspec(args) { cmd.arg("--literal-pathspecs"); }
        cmd.args(args);
        match git::run_capture(&mut cmd, std::time::Duration::from_secs(WRITE_TIMEOUT_SECS)) {
            Ok((code, out, err)) => {
                if code == Some(0) {
                    Ok(out.trim_end().to_string())
                } else {
                    let e = err.trim();
                    Err(if e.is_empty() {
                        format!("git {:?} 退出码 {:?}", args.first(), code)
                    } else {
                        e.to_string()
                    })
                }
            }
            Err(git::RunFail::Spawn(e)) => Err(format!("跑 {bin} 失败：{e}")),
            Err(git::RunFail::Timeout) => Err(format!("git 超时（{WRITE_TIMEOUT_SECS}s）")),
            Err(git::RunFail::Wait(e)) => Err(format!("等 {bin} 结束失败：{e}")),
        }
    };

    if let Some(ref h) = head_sha {
        run_with_tmp_index(&[a("read-tree"), h.clone()])?;
    }

    let mut committed_paths: Vec<String> = Vec::new();
    for chg in &selected_changes {
        match chg.status {
            'D' => {
                run_with_tmp_index(&[
                    a("update-index"),
                    a("--force-remove"),
                    a("--"),
                    chg.path.clone(),
                ])?;
                committed_paths.push(chg.path.clone());
            }
            'R' => {
                // 重命名：后端快照确认旧路径，先从临时索引移除旧名，再写入新名
                if let Some(ref old_p) = chg.old_path {
                    run_with_tmp_index(&[
                        a("update-index"),
                        a("--force-remove"),
                        a("--"),
                        old_p.clone(),
                    ])?;
                }
                let Some((mode, blob)) = snap.index_entries.get(&chg.path) else {
                    return Err(format!("索引里找不到重命名目标文件：{}", chg.path));
                };
                run_with_tmp_index(&[
                    a("update-index"),
                    a("--add"),
                    a("--cacheinfo"),
                    format!("{mode},{blob},{}", chg.path),
                ])?;
                committed_paths.push(chg.path.clone());
            }
            'C' => {
                // 复制：绝不删除原件，只写入新路径的索引条目
                let Some((mode, blob)) = snap.index_entries.get(&chg.path) else {
                    return Err(format!("索引里找不到复制目标文件：{}", chg.path));
                };
                run_with_tmp_index(&[
                    a("update-index"),
                    a("--add"),
                    a("--cacheinfo"),
                    format!("{mode},{blob},{}", chg.path),
                ])?;
                committed_paths.push(chg.path.clone());
            }
            _ => {
                let Some((mode, blob)) = snap.index_entries.get(&chg.path) else {
                    return Err(format!("索引里找不到已暂存文件：{}", chg.path));
                };
                run_with_tmp_index(&[
                    a("update-index"),
                    a("--add"),
                    a("--cacheinfo"),
                    format!("{mode},{blob},{}", chg.path),
                ])?;
                committed_paths.push(chg.path.clone());
            }
        }
    }

    // 在临时索引上走常规 `git commit -m`（不传路径）：
    // 兼顾项目 hooks（pre-commit / commit-msg 等）与签名设置；失败时真实索引和工作区均不受影响。
    run_with_tmp_index(&[a("commit"), a("-m"), message.to_string()])?;

    let new_sha = resolve_commit(repo, "HEAD")?;
    let short = git::git(repo, &[a("rev-parse"), a("--short"), a("HEAD")])
        .unwrap_or_else(|_| new_sha.chars().take(7).collect());
    let _ = clear_pending_merge(attr_dir, repo);

    let rec = attribution::commit_record(
        &repo.to_string_lossy(),
        agent_id,
        agent_name,
        &new_sha,
        &branch,
        message,
    );
    attribution::append_for_repo(
        attr_dir,
        &repo.to_string_lossy(),
        &attribution::attach_account(rec.clone(), &gh::current_login_cached()),
    )?;

    Ok(json!({
        "sha": new_sha,
        "short": short,
        "branch": branch,
        "paths": committed_paths,
        "stagedOnly": true,
        "attribution": rec,
    }))
}

/// 勾选的路径里哪些是**未跟踪**的（`git ls-files --others --exclude-standard`）。
fn untracked_among(repo: &Path, rel: &[String]) -> Result<Vec<String>, String> {
    let raw = git::git(
        repo,
        &[
            a("ls-files"),
            a("--others"),
            a("--exclude-standard"),
            a("-z"),
        ],
    )?;
    let set: HashSet<String> = raw
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\\', "/"))
        .collect();
    Ok(rel
        .iter()
        .filter(|r| set.contains(r.as_str()))
        .cloned()
        .collect())
}

// ---------------------------------------------------------------- 分支

/// 从任意已有提交建分支。
///
/// `checkout=false` 时只建引用不切（`git branch name <sha>`），
/// `checkout=true` 时切过去（`git checkout -b name <sha>`，改动被挡就报 dirty-worktree）。
pub fn branch_create(
    repo: &Path,
    from_sha: &str,
    name: &str,
    checkout: bool,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<Value, String> {
    if !is_sha(from_sha) {
        return Err(format!("fromSha 不是合法的提交号：{from_sha}"));
    }
    check_branch_name(repo, name)?;
    let base = resolve_commit(repo, from_sha)?;

    // 同名分支已存在：明确报出来，不偷偷覆盖（`git branch` 本身也会拒，但错误码要清楚）
    if ref_exists(repo, &format!("refs/heads/{name}"))? {
        return Err(format!("分支已存在：{name}"));
    }

    if checkout {
        let args = vec![a("checkout"), a("-b"), name.trim().to_string(), base.clone()];
        run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS).map_err(classify_checkout_err)?;
    } else {
        let args = vec![a("branch"), name.trim().to_string(), base.clone()];
        run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS)?;
    }

    let rec = attribution::op_record(
        if checkout { "branch-create-checkout" } else { "branch-create" },
        &repo.to_string_lossy(),
        agent_id,
        agent_name,
        name.trim(),
        json!({ "fromSha": base }),
    );
    // 分支建都建了，归因记失败不该让操作显示失败；但要如实回执
    let attr_error = attribution::append_for_repo(attr_dir, &repo.to_string_lossy(), &attribution::attach_account(rec.clone(), &gh::current_login_cached())).err();

    Ok(json!({
        "branch": name.trim(),
        "fromSha": base,
        "checkedOut": checkout,
        "attribution": rec,
        "attributionError": attr_error,
    }))
}

/// 切分支。
///
/// ⚠️ **不替用户丢改动**：有未提交改动挡住切换时返回以 `dirty-worktree` 开头的错误，
/// 不 `stash`、不 `-f`、不 `checkout -- .`。用户可以自己处理完再来切。
pub fn branch_checkout(
    repo: &Path,
    name: &str,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<Value, String> {
    check_branch_name(repo, name)?;
    if !ref_exists(repo, &format!("refs/heads/{name}"))? {
        return Err(format!("分支不存在：{name}"));
    }
    let prev = current_branch(repo).unwrap_or_default();
    let args = vec![a("checkout"), name.trim().to_string()];
    run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS).map_err(classify_checkout_err)?;

    let head = resolve_commit(repo, "HEAD").unwrap_or_default();
    let rec = attribution::op_record(
        "branch-checkout",
        &repo.to_string_lossy(),
        agent_id,
        agent_name,
        name.trim(),
        json!({ "from": prev, "head": head }),
    );
    let attr_error = attribution::append_for_repo(attr_dir, &repo.to_string_lossy(), &attribution::attach_account(rec.clone(), &gh::current_login_cached())).err();
    Ok(json!({
        "branch": name.trim(),
        "previous": prev,
        "head": head,
        "attribution": rec,
        "attributionError": attr_error,
    }))
}

/// 把 git checkout 的失败分类。
///
/// ⚠️ 文案判据是 git 的稳定输出（`error: Your local changes to the following files
/// would be overwritten by checkout`），所以这里**只做前缀标记**，路由层再翻成
/// `dirty-worktree` 错误码；认不出来就原样往上抛，不硬套分类。
fn classify_checkout_err(e: String) -> String {
    let low = e.to_lowercase();
    if low.contains("would be overwritten by checkout")
        || low.contains("local changes to the following files")
        || low.contains("please commit your changes or stash them")
    {
        format!("dirty-worktree\u{1f}{e}")
    } else {
        e
    }
}

fn ref_exists(repo: &Path, full_ref: &str) -> Result<bool, String> {
    git::git(
        repo,
        &[a("rev-parse"), a("--verify"), a("--quiet"), full_ref.to_string()],
    )
    .map(|_| true)
    .or_else(|_| Ok::<bool, String>(false))
}

// ---------------------------------------------------------------- 合并

/// 合并预览（**只读**，不改任何东西）。
///
/// 用 `git log target..source` 拿要进来的提交、`git diff --name-status target...source`
/// 拿受影响文件（三点：从共同祖先算起，跟真实合并会改的东西一致）。
pub fn merge_preview(repo: &Path, source: &str, target: &str) -> Result<Value, String> {
    check_branch_name(repo, source)?;
    check_branch_name(repo, target)?;
    let src = resolve_commit(repo, source.trim())?;
    let dst = resolve_commit(repo, target.trim())?;

    // 已经包含：source 是 target 的祖先 → 无事可做
    let already = git::git(
        repo,
        &[a("merge-base"), a("--is-ancestor"), src.clone(), dst.clone()],
    )
    .is_ok();

    // 快进判据：target 是 source 的祖先（且不是同一提交），git 会直接挪标签
    let fast_forward = !already
        && src != dst
        && git::git(
            repo,
            &[a("merge-base"), a("--is-ancestor"), dst.clone(), src.clone()],
        )
        .is_ok();

    let commits = if already {
        Vec::new()
    } else {
        let raw = git::git(
            repo,
            &[
                a("log"),
                "--pretty=format:%H%x1f%h%x1f%an%x1f%aI%x1f%s".to_string(),
                format!("{dst}..{src}"),
            ],
        )
        .unwrap_or_default();
        parse_commit_lines(&raw)
    };

    let files = if already {
        Vec::new()
    } else {
        let raw = git::git(
            repo,
            &[
                a("diff"),
                a("--name-status"),
                format!("{dst}...{src}"),
            ],
        )
        .unwrap_or_default();
        parse_name_status(&raw)
    };

    Ok(json!({
        "source": source.trim(),
        "target": target.trim(),
        "sourceSha": src,
        "targetSha": dst,
        "commits": commits,
        "files": files,
        "alreadyUpToDate": already,
        "fastForward": fast_forward,
    }))
}

fn parse_commit_lines(raw: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\u{1f}').collect();
        if f.len() < 5 {
            continue;
        }
        out.push(json!({
            "sha": f[0], "short": f[1], "author": f[2], "date": f[3], "subject": f[4],
        }));
    }
    out
}

fn parse_name_status(raw: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.split('\t');
        let Some(code) = parts.next() else { continue };
        let Some(first_path) = parts.next() else { continue };
        // ⚠️ 改名/复制是 `R100\told\tnew` / `C100\told\tnew`：**旧路径在前、新路径在后**。
        //    2026-12-10 复审抓到的真问题：原来把第一个路径当 new、第二个当 old，
        //    结果 path 和 oldPath 整个颠倒（画布上会把旧文件当成新文件、新文件当成删除源）。
        let (old_path, new_path) = if code.starts_with('R') || code.starts_with('C') {
            (
                Some(first_path.replace('\\', "/")),
                parts
                    .next()
                    .map(|s| s.replace('\\', "/"))
                    .unwrap_or_else(|| first_path.replace('\\', "/")),
            )
        } else {
            (None, first_path.replace('\\', "/"))
        };
        out.push(json!({
            "status": code.chars().next().unwrap_or('?').to_string(),
            "path": new_path,
            "oldPath": old_path,
        }));
    }
    out
}

/// 合并的三种结局。
#[derive(Debug)]
pub enum MergeOutcome {
    /// 合并成功（含快进 / 已是最新）
    Done(Value),
    /// 冲突，工作区里留了冲突标记，等 `/api/merge/resolve`
    Conflict(Value),
}

/// 把 source 合进 target。
///
/// ⚠️ 保留 Git 默认行为：能快进就快进（只挪 target 标签，**不造 merge commit**），
/// 不能快进才产生合并提交。这里不传 `--no-ff`、不传 `--ff-only`。
///
/// 前置条件：当前必须在 `target` 分支上（合并是「更新接收方」，source 不动）。
pub fn merge(
    repo: &Path,
    source: &str,
    target: &str,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<MergeOutcome, String> {
    check_branch_name(repo, source)?;
    check_branch_name(repo, target)?;
    let cur = current_branch(repo)?;
    if cur.is_empty() {
        return Err(format!(
            "当前是 detached HEAD，先切到 {target} 再合并（不替你切）"
        ));
    }
    if !cur.eq_ignore_ascii_case(target.trim()) {
        return Err(format!("当前在 {cur}，要合并进来的目标分支是 {target}，先切过去"));
    }
    // ⚠️ 不替用户丢改动：工作区脏就不合（合并会写文件，冲突时更难收拾）
    if is_dirty(repo)? {
        return Err("dirty-worktree\u{1f}工作区有未提交改动，先提交或自己处理好再合并".to_string());
    }
    let src = resolve_commit(repo, source.trim())?;
    let before = resolve_commit(repo, "HEAD")?;

    let args = vec![
        a("merge"),
        a("--no-edit"),
        source.trim().to_string(),
    ];
    match run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS) {
        Ok(_) => {
            let after = resolve_commit(repo, "HEAD").unwrap_or_default();
            // 快进：提交号变了但没产生新提交（合并后 HEAD 就是 source 的 SHA）
            let ff = after == src && before != src;
            let rec = attribution::op_record(
                "merge",
                &repo.to_string_lossy(),
                agent_id,
                agent_name,
                target.trim(),
                json!({ "source": source.trim(), "from": before, "to": after, "fastForward": ff }),
            );
            let attr_error = attribution::append_for_repo(attr_dir, &repo.to_string_lossy(), &attribution::attach_account(rec.clone(), &gh::current_login_cached())).err();
            // ⚠️ 2026-12-10 R3 复审：**非快进**合并会真的生成一个合并提交（after != before），
            //    原来只记了 op 记录 —— 画布上那颗新合并节点按 commit 记录查，会显示「操作者未知」。
            //    只在真长出提交时补一条 commit 记录；快进没有新提交，绝不冒记。
            let created_merge_commit = !ff && before != after && !after.is_empty();
            let mut attr_error = attr_error;
            if created_merge_commit {
                let crec = attribution::commit_record(
                    &repo.to_string_lossy(),
                    agent_id,
                    agent_name,
                    &after,
                    target.trim(),
                    "合并提交",
                );
                if let Err(e) = attribution::append_for_repo(attr_dir, &repo.to_string_lossy(), &attribution::attach_account(crec.clone(), &gh::current_login_cached())) {
                    attr_error = Some(match attr_error {
                        Some(prev) => format!("{prev}; {e}"),
                        None => e,
                    });
                }
            }
            Ok(MergeOutcome::Done(json!({
                "target": target.trim(),
                "source": source.trim(),
                "before": before,
                "after": after,
                "fastForward": ff,
                "createdCommit": created_merge_commit,
                "alreadyUpToDate": before == after,
                "attribution": rec,
                "attributionError": attr_error,
            })))
        }
        Err(e) => {
            let conflicted = conflicted_paths(repo).unwrap_or_default();
            if !conflicted.is_empty() || e.to_lowercase().contains("conflict") {
                // 冲突：合并**没有回滚**，留在 MERGING 状态等用户逐个解
                Ok(MergeOutcome::Conflict(json!({
                    "target": target.trim(),
                    "source": source.trim(),
                    "before": before,
                    "conflicted": conflicted,
                    "message": e,
                })))
            } else {
                Err(e)
            }
        }
    }
}

/// 「历史中间点合并」：以 `target_sha` 为起点**另建一条新的本地分支**并合并（定案 #4750）。
///
/// 为什么必须新建分支：在历史提交上直接合并只会得到**游离**提交（不在任何 ref 上），
/// 图接口看不到它，刷新就消失。定案因此定为「真建本地分支」——新分支持久存在、
/// 原分支及其后续提交一动不动、也不碰远端。
///
/// 冲突时保留 MERGING 等用户逐处解；恢复信息写进 `<git_dir>/pending-merge.json`，
/// 这样「取消合并」能把临时分支删掉并切回原分支，不留残留。
pub fn merge_into_commit(
    repo: &Path,
    target_sha: &str,
    source: &str,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
    target_branch: Option<&str>,
) -> Result<MergeOutcome, String> {
    // 同 cherry-pick：先看有没有没解完的操作，再看工作区脏不脏（#4777④）
    let in_progress = conflict_operation_kind(repo);
    if !in_progress.is_empty() {
        return Err(format!(
            "conflict-pending\u{1f}现在停在一笔没解完的{op}里，先完成或取消它，再合到别处",
            op = if in_progress == "cherry-pick" { " cherry-pick" } else { " 合并" }
        ));
    }
    check_branch_name(repo, source)?;
    if is_dirty(repo)? {
        return Err("dirty-worktree\u{1f}工作区有未提交改动，先提交或自己处理好再合并".to_string());
    }
    let original = current_branch(repo)?;
    if original.is_empty() {
        return Err("当前是 detached HEAD，先切到一条分支上；中间点合并要能切回来".to_string());
    }
    let target = resolve_commit(repo, target_sha.trim())?;
    let short = target.chars().take(7).collect::<String>();

    // ⚠️ 定案 #4767③：**不能无条件建临时分支**。两种情形要先分出去：
    //   1. source 已经是 target 的祖先 → 合了也不会产生任何提交，建分支只会留一条空壳；
    //   2. target 正好是某条正经本地分支的末端 → 那是「普通合并」，走 merge()
    //      （能快进就快进），不该在它旁边再造一条 uc-merge/* 分支。
    let src_sha = resolve_commit(repo, source.trim())?;
    if is_ancestor(repo, &src_sha, &target) {
        return Ok(MergeOutcome::Done(json!({
            "alreadyMerged": true,
            "mode": "noop",
            "target": target,
            "source": source.trim(),
            "createdBranch": false,
            "message": format!("{} 已经在目标提交里了，不需要再合并", source.trim()),
        })));
    }
    if let Some(tip) = resolve_target_branch(repo, &target, target_branch)? {
        let outcome = merge(repo, source.trim(), &tip, agent_id, agent_name, attr_dir)?;
        // 打上「这是普通合并」的标记：前端据此说「合进了哪条分支」，
        // 而不是「新建了哪条临时分支」。
        let tag = |mut v: Value| -> Value {
            if let Some(o) = v.as_object_mut() {
                o.insert("mode".to_string(), json!("branch"));
                o.insert("targetBranch".to_string(), json!(tip));
                o.insert("createdBranch".to_string(), json!(false));
            }
            v
        };
        return Ok(match outcome {
            MergeOutcome::Done(v) => MergeOutcome::Done(tag(v)),
            MergeOutcome::Conflict(v) => MergeOutcome::Conflict(tag(v)),
        });
    }

    // 新分支名：`uc-merge/<source>-into-<短 sha>`，重名加序号（不覆盖已有分支）
    let src_tag = source
        .trim()
        .replace(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'), "-");
    let base = format!("uc-merge/{src_tag}-into-{short}");
    let mut branch = base.clone();
    let mut n = 2;
    while git::git(repo, &[a("rev-parse"), a("--verify"), a("--quiet"), format!("refs/heads/{branch}")]).is_ok() {
        branch = format!("{base}-{n}");
        n += 1;
        if n > 200 {
            return Err("新分支名撞太多次，先自己清理一下 uc-merge/* 分支".to_string());
        }
    }

    // 从目标提交建分支并切过去
    git::git(repo, &[a("branch"), branch.clone(), target.clone()])?;
    if let Err(e) = git::git(repo, &[a("checkout"), branch.clone()]) {
        let _ = git::git(repo, &[a("branch"), a("-D"), branch.clone()]);
        return Err(format!("切到新分支 {branch} 失败：{e}"));
    }

    // 先把恢复信息落盘（冲突/意外失败时才能回原状）
    // ⚠️ 写不进去就当真失败处理：切到临时分支了却没记住怎么回去，就是把用户困在里面。
    let state = json!({
        "repo": repo.to_string_lossy(),
        "newBranch": branch,
        "originalBranch": original,
        "target": target,
        "source": source.trim(),
    });
    if let Err(e) = write_pending_merge(attr_dir, repo, &state) {
        let _ = git::git(repo, &[a("checkout"), original.clone()]);
        let _ = git::git(repo, &[a("branch"), a("-D"), branch.clone()]);
        return Err(e);
    }

    let before = resolve_commit(repo, "HEAD").unwrap_or_default();
    // ⚠️ 必须 `--no-ff`：新分支是从 target 这个历史点拉出来的，target 本身就是 source 的祖先，
    // 默认会**快进**（新分支直接指到 source 的末端），既没有合并提交、也看不到「汇入中间点」这件事。
    // 「普通分支末端合并规则不变（能快进就快进）」只约束原来的 merge()，这条新路径另算。
    match run_with_timeout(
        repo,
        &[
            a("merge"),
            a("--no-ff"),
            a("--no-edit"),
            source.trim().to_string(),
        ],
        WRITE_TIMEOUT_SECS,
    ) {
        Ok(_) => {
            let after = resolve_commit(repo, "HEAD").unwrap_or_default();
            let src = resolve_commit(repo, source.trim()).unwrap_or_default();
            let ff = !src.is_empty() && after == src && before != src;
            // 真实新提交要记操作人（定案 #4694）；快进没有新提交就不记
            let mut attr_error: Option<String> = None;
            if !after.is_empty() && after != before {
                let crec = attribution::commit_record(
                    &repo.to_string_lossy(),
                    agent_id,
                    agent_name,
                    &after,
                    &branch,
                    "合并提交",
                );
                if let Err(e) = attribution::append_for_repo(
                    attr_dir,
                    &repo.to_string_lossy(),
                    &attribution::attach_account(crec, &gh::current_login_cached()),
                ) {
                    attr_error = Some(e);
                }
            }
            // 合并成了：本仓库的恢复信息可以清了。
            // 清不掉不能一声不响（#4777④）：带上 cleanupWarning，让人知道还留着旧状态
            let cleanup_warning = clear_pending_merge(attr_dir, repo).err();
            Ok(MergeOutcome::Done(json!({
                "newBranch": branch,
                "originalBranch": original,
                "target": target,
                "source": source.trim(),
                "before": before,
                "after": after,
                "fastForward": ff,
                "createdBranch": true,
                "attributionError": attr_error,
                "cleanupWarning": cleanup_warning,
            })))
        }
        Err(e) => {
            let conflicted = conflicted_paths(repo).unwrap_or_default();
            if !conflicted.is_empty() || e.to_lowercase().contains("conflict") {
                // 留 MERGING 等用户逐处解；pending 文件保留，取消时据此回原状
                Ok(MergeOutcome::Conflict(json!({
                    "newBranch": branch,
                    "originalBranch": original,
                    "target": target,
                    "source": source.trim(),
                    "conflicted": conflicted,
                    "message": e,
                    "createdBranch": true,
                })))
            } else {
                // 真失败：回原分支、删新分支，不留残留
                let _ = git::git(repo, &[a("merge"), a("--abort")]);
                let _ = git::git(repo, &[a("checkout"), original.clone()]);
                let _ = git::git(repo, &[a("branch"), a("-D"), branch.clone()]);
                let _ = clear_pending_merge(attr_dir, repo);
                Err(e)
            }
        }
    }
}

/// 取消合并（带「临时分支」感知）：回到原分支、删掉 `uc-merge/*` 临时分支。
///
/// ⚠️ 普通合并时行为不变（只 `merge --abort`）；只有存在本库的恢复信息
/// 且当前就在那条临时分支上，才额外切回原分支并删分支。
///
/// ⚠️ 取消失败必须**保留恢复信息并如实报错**（定案 #4767②）：
/// 回不去原分支还清掉记录，等于把用户和临时分支一起丢在那儿 —— 那种「成功」是假的。
///
/// ⚠️ 定案 #4777②：删临时分支失败时**不能说删掉了**。处理方式：
/// 已经回到原分支就算取消成功，但 `deletedBranch` 留空、`pendingBranch` 带出没删掉的那条、
/// 恢复信息**保留**，下次再点取消可以重试清理；状态看不清（不在临时分支上）就不冒险删。
pub fn merge_abort_full(repo: &Path, attr_dir: &Path) -> Result<Value, String> {
    if !is_conflict_operation(repo) {
        // 没在合并也可能有待收拾的临时分支（比如上次异常退出、或删分支失败过）
        let Some(st) = read_pending_merge(attr_dir, repo) else {
            return Err("现在没有正在进行的合并".to_string());
        };
        let cur = current_branch(repo).unwrap_or_default();
        let newb = st.get("newBranch").and_then(|v| v.as_str()).unwrap_or("");
        let orig = st.get("originalBranch").and_then(|v| v.as_str()).unwrap_or("");
        if newb.is_empty() || orig.is_empty() {
            return Err("恢复信息不完整（缺 newBranch / originalBranch），不自动删任何分支".to_string());
        }
        if !cur.eq_ignore_ascii_case(newb) {
            // 状态看不清：不在临时分支上，删分支可能删错东西，保留记录
            return Ok(json!({
                "aborted": false,
                "pendingBranch": newb,
                "restoredBranch": cur,
                "warning": format!(
                    "当前在 {cur} 而不是临时分支 {newb}，没删任何分支；恢复信息保留，确认后再处理"
                ),
            }));
        }
        // 回不去就报错，恢复信息留着（下次还能再试）
        git::git(repo, &[a("checkout"), orig.to_string()])?;
        return match git::git(repo, &[a("branch"), a("-D"), newb.to_string()]) {
            Ok(_) => {
                clear_pending_merge(attr_dir, repo)?;
                Ok(json!({
                    "aborted": true,
                    "restoredBranch": orig,
                    "deletedBranch": newb,
                }))
            }
            Err(e) => Ok(json!({
                "aborted": true,
                "restoredBranch": orig,
                "deletedBranch": "",
                "pendingBranch": newb,
                "warning": format!("已回到 {orig}，但临时分支 {newb} 没删掉（{e}）；记录已保留，可再点一次取消重试"),
            })),
        };
    }
    // 冲突可能是普通合并，也可能是 cherry-pick —— 用对应的 --abort
    let kind = conflict_operation_kind(repo);
    if kind == "cherry-pick" {
        run_with_timeout(repo, &[a("cherry-pick"), a("--abort")], WRITE_TIMEOUT_SECS)?;
    } else {
        run_with_timeout(repo, &[a("merge"), a("--abort")], WRITE_TIMEOUT_SECS)?;
    }
    let mut restored = String::new();
    let mut deleted = String::new();
    let mut pending_branch = String::new();
    let mut warning: Option<String> = None;
    if let Some(st) = read_pending_merge(attr_dir, repo) {
        let newb = st.get("newBranch").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let orig = st.get("originalBranch").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let cur = current_branch(repo).unwrap_or_default();
        if !newb.is_empty() && cur.eq_ignore_ascii_case(&newb) && !orig.is_empty() {
            // 切不回原分支就**保留**恢复信息并报错（`?` 直接抛出）
            git::git(repo, &[a("checkout"), orig.clone()])?;
            match git::git(repo, &[a("branch"), a("-D"), newb.clone()]) {
                Ok(_) => {
                    restored = orig;
                    deleted = newb;
                }
                Err(e) => {
                    // 取消本身成了（已回原分支），但临时分支没删掉：如实报告，记录留着
                    restored = orig;
                    pending_branch = newb;
                    warning = Some(format!("已回到原分支，但临时分支没删掉：{e}；记录保留，可再点一次取消重试"));
                }
            }
        }
    }
    // 只有「该删的都删掉了」才清记录
    if pending_branch.is_empty() {
        clear_pending_merge(attr_dir, repo)?;
    }
    let head = resolve_commit(repo, "HEAD").unwrap_or_default();
    Ok(json!({
        "aborted": true,
        "head": head,
        "restoredBranch": restored,
        "deletedBranch": deleted,
        "pendingBranch": pending_branch,
        "warning": warning,
    }))
}

/// 「进行中合并」的恢复文件放哪个目录（与归因记录分开，别混在一起）。
const PENDING_DIR: &str = "pending-merge";

/// 某个仓库的合并恢复文件路径。
///
/// ⚠️ 定案 #4767②：原来是**所有仓库共用一个** `<git_dir>/pending-merge.json`。
/// 那意味着在 A 库做中间点合并、这时在 B 库提交一次，`commit_paths` 会把 A 库的
/// 恢复记录删掉 —— A 库取消合并时就找不到临时分支、切不回原分支了。
/// 现在按仓库（路径规范化 + 哈希）各存一份，互不干扰。
pub fn pending_merge_path(attr_dir: &Path, repo: &Path) -> std::path::PathBuf {
    attr_dir
        .join(PENDING_DIR)
        .join(format!("{}.json", attribution::repo_slug(&repo.to_string_lossy())))
}

/// 落盘恢复信息；失败要**真的报出来**（写不进去就别假装记住了）。
fn write_pending_merge(attr_dir: &Path, repo: &Path, state: &Value) -> Result<(), String> {
    let path = pending_merge_path(attr_dir, repo);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("建恢复信息目录失败：{e}"))?;
    }
    let body = serde_json::to_string_pretty(state).map_err(|e| format!("序列化恢复信息失败：{e}"))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_extension(format!("json.tmp.{}.{nanos}", std::process::id()));
    std::fs::write(&tmp, body).map_err(|e| format!("写恢复信息临时文件失败（{}）：{e}", tmp.display()))?;
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("替换恢复信息失败（{}）：{e}", path.display()));
    }
    Ok(())
}

/// 清掉某个仓库的恢复信息。
///
/// 文件本来就不存在算成功（没事可清）；但**删失败要报**，不能一声不响留着旧状态。
fn clear_pending_merge(attr_dir: &Path, repo: &Path) -> Result<(), String> {
    let path = pending_merge_path(attr_dir, repo);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("清恢复信息失败（{}）：{e}", path.display())),
    }
}

/// 读某个仓库的恢复信息（没有/坏掉/不是这个库都返回 None，不猜）。
///
/// 文件里带 `repo` 字段，再核一次：万一是旧版本共用文件留下的，不能拿来乱切分支。
pub fn read_pending_merge(attr_dir: &Path, repo: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(pending_merge_path(attr_dir, repo)).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let recorded = v.get("repo").and_then(|x| x.as_str()).unwrap_or("");
    if !recorded.is_empty() && !paths_same(recorded, repo) {
        return None;
    }
    Some(v)
}

/// 两条仓库路径是不是同一个（Windows 路径大小写不敏感、分隔符混用）。
fn paths_same(a: &str, b: &Path) -> bool {
    let na = a.trim().replace('\\', "/").trim_end_matches('/').to_lowercase();
    let nb = b.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_lowercase();
    na == nb
}

/// `ancestor` 是不是 `descendant` 的祖先（`git merge-base --is-ancestor`）。
///
/// 只用来回答「已经包含了吗」：是的话再做合并不会产生任何提交。
fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    git::git(
        repo,
        &[
            a("merge-base"),
            a("--is-ancestor"),
            ancestor.to_string(),
            descendant.to_string(),
        ],
    )
    .is_ok()
}

/// 指向这个提交的**正经**本地分支名（分支末端才算；没有就是空表）。
///
/// 操作完成后，UC 创建的分支与用户创建的分支一样可以继续接收提交。
///
/// ⚠️ 定案 #4777③：可能有多条分支同指一个提交 —— 这里**全部返回**，
/// 由调用方决定（有显式分支就用它，没有歧义就报错让用户选），绝不 `next()` 猜一条。
fn branch_tips_at(repo: &Path, sha: &str) -> Vec<String> {
    let Ok(raw) = git::git(
        repo,
        &[
            a("for-each-ref"),
            "--format=%(refname:short)".to_string(),
            format!("--points-at={sha}"),
            a("refs/heads"),
        ],
    ) else {
        return Vec::new();
    };
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect()
}

/// 这一笔有几个父提交（0 = 根提交，1 = 普通提交，2+ = 合并提交）。
fn parent_count(repo: &Path, sha: &str) -> Result<usize, String> {
    let raw = git::git(repo, &[a("rev-list"), a("--parents"), a("-n"), a("1"), sha.to_string()])?;
    Ok(raw.split_whitespace().count().saturating_sub(1))
}

/// **只看这一笔**：它的改动是否已经存在于目标里。
///
/// ⚠️ 定案 #4777④：原来拿整段 `git cherry <target> <picked>` 判断，
/// 只要历史里还有别的「+」就会把「这一笔其实已经复制过」误判成没复制。
/// 现在用 `<picked>^` 把范围限定到这一笔：输出里没有 `+` 才算已包含。
fn commit_already_present(repo: &Path, target: &str, picked: &str) -> bool {
    let limit = format!("{picked}^");
    match git::git(
        repo,
        &[a("cherry"), target.to_string(), picked.to_string(), limit],
    ) {
        Ok(out) => !out.lines().any(|l| l.trim_start().starts_with('+')),
        // 问不出来就返回 false，让正常的 cherry-pick 去试（不假装已包含）
        Err(_) => false,
    }
}

/// 有冲突的路径（`git diff --name-only --diff-filter=U`）。
pub fn conflicted_paths(repo: &Path) -> Result<Vec<String>, String> {
    let raw = git::git(
        repo,
        &[
            a("diff"),
            a("--name-only"),
            a("--diff-filter=U"),
            a("-z"),
        ],
    )?;
    Ok(raw
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\\', "/"))
        .collect())
}

/// 正在合并中（`MERGE_HEAD` 存在）。
///
/// ⚠️ 不能用 `rev-parse --git-path MERGE_HEAD` 再 `Path::exists()` 来判断 ——
/// 2026-12-09 实撞：那条命令输出的是**相对某次 git 进程序 cwd** 的路径
/// （通常是 `.git/MERGE_HEAD`），拿它去 `exists()` 是相对**本进程**的 cwd，
/// 两者不是一回事，于是冲突后永远判成「没在合并」。
/// 换成 `rev-parse --verify` 直接问 git 自己，跟 cwd 无关。
pub fn is_merging(repo: &Path) -> bool {
    git::git(
        repo,
        &[a("rev-parse"), a("--verify"), a("--quiet"), a("MERGE_HEAD")],
    )
    .is_ok()
}

/// 现在是否停在「冲突待处理」状态（普通合并或 cherry-pick 都算）。
///
/// ⚠️ cherry-pick 冲突留的是 `CHERRY_PICK_HEAD`，不是 `MERGE_HEAD` ——
/// 只看 MERGE_HEAD 会让 cherry-pick 冲突被当成「没在合并」，面板拉不起来。
pub fn is_conflict_operation(repo: &Path) -> bool {
    if is_merging(repo) {
        return true;
    }
    git::git(
        repo,
        &[a("rev-parse"), a("--verify"), a("--quiet"), a("CHERRY_PICK_HEAD")],
    )
    .is_ok()
}

/// 当前冲突操作的类型：`merge` / `cherry-pick` / 空（没有）。
pub fn conflict_operation_kind(repo: &Path) -> &'static str {
    if git::git(
        repo,
        &[a("rev-parse"), a("--verify"), a("--quiet"), a("CHERRY_PICK_HEAD")],
    )
    .is_ok()
    {
        return "cherry-pick";
    }
    if is_merging(repo) {
        return "merge";
    }
    ""
}

/// 复制**单个提交**到指定历史提交上（真 `git cherry-pick`，不是合并整条分支）。
///
/// 定案 #4752：
///   · 只复制选中的那一个提交；
///   · 以 `target_sha` 为起点**另建一条本地分支**再 cherry-pick（原分支一动不动）；
///   · 冲突时停在 cherry-pick 中，恢复信息写 `pending-merge.json`（kind=cherry-pick），
///     用户可以逐处解完「完成」或直接取消（取消会删掉临时分支并回原分支）。
pub fn cherry_pick_into_commit(
    repo: &Path,
    target_sha: &str,
    commit_sha: &str,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<MergeOutcome, String> {
    cherry_pick(repo, target_sha, commit_sha, agent_id, agent_name, attr_dir, None)
}

/// Pick onto an explicitly selected branch, or preserve the historical-point behavior
/// by creating a branch from the target commit.
pub fn cherry_pick(
    repo: &Path,
    target_sha: &str,
    commit_sha: &str,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
    target_branch: Option<&str>,
) -> Result<MergeOutcome, String> {
    // ⚠️ 顺序很重要（#4777④）：先看是不是正停在一笔没解完的 cherry-pick / 合并里。
    //    那种状态下工作区本来就是脏的，先报「有未提交改动」会把人误导成「去提交一下」。
    let in_progress = conflict_operation_kind(repo);
    if in_progress == "cherry-pick" {
        return Err(
            "conflict-pending\u{1f}现在停在一笔没解完的 cherry-pick 里，先把这一笔解完或取消，再复制下一笔"
                .to_string(),
        );
    }
    if in_progress == "merge" {
        return Err(
            "conflict-pending\u{1f}现在停在一笔没解完的合并里，先完成或取消那次合并，再复制改动"
                .to_string(),
        );
    }
    if is_dirty(repo)? {
        return Err("dirty-worktree\u{1f}工作区有未提交改动，先提交或自己处理好再复制".to_string());
    }
    let original = current_branch(repo)?;
    if original.is_empty() {
        return Err("当前是 detached HEAD，先切到一条分支上；复制改动要能切回来".to_string());
    }
    let target = resolve_commit(repo, target_sha.trim())?;
    let target_branch = match target_branch {
        Some(branch) => {
            check_branch_name(repo, branch)?;
            if resolve_commit(repo, &format!("refs/heads/{branch}"))? != target {
                return Err("ambiguous-target\u{1f}目标分支已移动，请刷新画布后重新选择".to_string());
            }
            Some(branch)
        }
        None => None,
    };
    let picked = resolve_commit(repo, commit_sha.trim())?;
    let target_short: String = target.chars().take(7).collect();
    let picked_short: String = picked.chars().take(7).collect();

    // ⚠️ 定案 #4777④：三种状态必须分开，不能一律当「空复制」：
    //   1. 现在还停在一笔 cherry-pick 里（冲突没解完）→ 不许再起一笔，如实说；
    //   2. 要复制的这一笔是**合并提交** → 必须指定主线才复制，UC 不支持，明确拒绝；
    //   3. 这一笔的改动已经在目标里（祖先，或 `git cherry` **限定到这一笔** 说已存在）→ 空操作。
    if conflict_operation_kind(repo) == "cherry-pick" {
        return Err(
            "conflict-pending\u{1f}现在停在一笔没解完的 cherry-pick 里，先把这一笔解完或取消，再复制下一笔"
                .to_string(),
        );
    }
    if parent_count(repo, &picked)? > 1 {
        return Err(
            "merge-commit\u{1f}这是一笔合并提交，复制它必须先指定主线；UC 现在不做这件事，请复制普通提交"
                .to_string(),
        );
    }
    if is_ancestor(repo, &picked, &target) || commit_already_present(repo, &target, &picked) {
        return Ok(MergeOutcome::Done(json!({
            "alreadyApplied": true,
            "mode": "noop",
            "target": target,
            "picked": picked,
            "createdBranch": false,
            "cherryPicked": false,
            "message": "这一笔的改动已经在目标里了，不需要再复制",
        })));
    }

    let created_branch = target_branch.is_none();
    let branch = if let Some(branch) = target_branch {
        if original != branch {
            git::git(repo, &[a("checkout"), branch.to_string()])?;
        }
        if resolve_commit(repo, "HEAD")? != target {
            return Err("ambiguous-target\u{1f}目标分支已移动，请刷新画布后重新选择".to_string());
        }
        branch.to_string()
    } else {
        let base = format!("uc-pick/{picked_short}-onto-{target_short}");
        let mut branch = base.clone();
        let mut n = 2;
        while git::git(repo, &[a("rev-parse"), a("--verify"), a("--quiet"), format!("refs/heads/{branch}")]).is_ok() {
            branch = format!("{base}-{n}");
            n += 1;
            if n > 200 {
                return Err("新分支名撞太多次，先自己清理一下 uc-pick/* 分支".to_string());
            }
        }

        git::git(repo, &[a("branch"), branch.clone(), target.clone()])?;
        if let Err(e) = git::git(repo, &[a("checkout"), branch.clone()]) {
            let _ = git::git(repo, &[a("branch"), a("-D"), branch.clone()]);
            return Err(format!("切到新分支 {branch} 失败：{e}"));
        }

        // 先把恢复信息落盘；写不进去就把刚建的临时分支撤掉，别把用户留在里面
        let state = json!({
            "repo": repo.to_string_lossy(),
            "kind": "cherry-pick",
            "newBranch": branch,
            "originalBranch": original,
            "target": target,
            "source": picked,
        });
        if let Err(e) = write_pending_merge(attr_dir, repo, &state) {
            let _ = git::git(repo, &[a("checkout"), original.clone()]);
            let _ = git::git(repo, &[a("branch"), a("-D"), branch.clone()]);
            return Err(e);
        }

        branch
    };

    let cleanup_empty = || -> Result<(), String> {
        if original != branch {
            git::git(repo, &[a("checkout"), original.clone()])?;
        }
        if created_branch {
            git::git(repo, &[a("branch"), a("-D"), branch.clone()])?;
            clear_pending_merge(attr_dir, repo)?;
        }
        Ok(())
    };

    // `-c core.editor=true`：冲突后 continue 不弹编辑器
    match run_with_timeout(
        repo,
        &[
            a("-c"),
            a("core.editor=true"),
            a("cherry-pick"),
            picked.clone(),
        ],
        WRITE_TIMEOUT_SECS,
    ) {
        Ok(_) => {
            let after = resolve_commit(repo, "HEAD").unwrap_or_default();
            // 复制出来的也是一笔真实新提交，记操作人
            let mut attr_error: Option<String> = None;
            if !after.is_empty() {
                let crec = attribution::commit_record(
                    &repo.to_string_lossy(),
                    agent_id,
                    agent_name,
                    &after,
                    &branch,
                    "复制的提交",
                );
                if let Err(e) = attribution::append_for_repo(
                    attr_dir,
                    &repo.to_string_lossy(),
                    &attribution::attach_account(crec, &gh::current_login_cached()),
                ) {
                    attr_error = Some(e);
                }
            }
            // 复制成了：清理恢复信息。清不掉不能当成功什么都不说（#4777④）
            let cleanup_warning = if created_branch { clear_pending_merge(attr_dir, repo).err() } else { None };
            Ok(MergeOutcome::Done(json!({
                "newBranch": created_branch.then_some(&branch),
                "targetBranch": branch,
                "originalBranch": original,
                "target": target,
                "picked": picked,
                "after": after,
                "createdBranch": created_branch,
                "cherryPicked": true,
                "attributionError": attr_error,
                "cleanupWarning": cleanup_warning,
            })))
        }
        Err(e) => {
            let conflicted = conflicted_paths(repo).unwrap_or_default();
            // Inspect the repository immediately after this pick fails. A pending pick
            // with a clean index and worktree has nothing to commit.
            if conflicted.is_empty()
                && conflict_operation_kind(repo) == "cherry-pick"
                && matches!(is_dirty(repo), Ok(false))
            {
                let skip = run_with_timeout(
                    repo,
                    &[a("cherry-pick"), a("--skip")],
                    WRITE_TIMEOUT_SECS,
                );
                let still_picking = conflict_operation_kind(repo) == "cherry-pick";
                if skip.is_err() && still_picking {
                    // 清不掉状态：保留恢复信息并如实报错，不偷偷删记录
                    return Err(format!(
                        "empty-pick\u{1f}这一笔重放后没有改动，但清理 CHERRY_PICK_HEAD 失败（{}）；恢复信息已保留，可手动取消",
                        skip.err().unwrap_or_default()
                    ));
                }
                let cleanup = cleanup_empty().err();
                return Ok(MergeOutcome::Done(json!({
                    "alreadyApplied": true,
                    "mode": "noop",
                    "target": target,
                    "picked": picked,
                    "createdBranch": false,
                    "cherryPicked": false,
                    "cleanupWarning": cleanup,
                    "message": "这一笔重放后没有改动（目标里已有等价改动），已清掉 cherry-pick 状态",
                })));
            }
            if !conflicted.is_empty() || conflict_operation_kind(repo) == "cherry-pick" {
                Ok(MergeOutcome::Conflict(json!({
                    "newBranch": created_branch.then_some(&branch),
                "targetBranch": branch,
                    "originalBranch": original,
                    "target": target,
                    "picked": picked,
                    "conflicted": conflicted,
                    "message": e,
                    "createdBranch": created_branch,
                    "cherryPicked": true,
                })))
            } else {
                if let Err(cleanup) = cleanup_empty() {
                    return Err(format!("{e}；恢复仓库状态失败：{cleanup}"));
                }
                Err(e)
            }
        }
    }
}
/// 逐文件解冲突。
///
/// ⚠️ **不默认整份文件全选**：`choice` 必须显式给。
///   · `ours`   → `git checkout --ours -- <file>` + `add`
///   · `theirs` → `git checkout --theirs -- <file>` + `add`
///   · `manual` → 用请求里的 `content` 整份写入（用户自己编好了），再 `add`
/// 每个文件都要过 `safe_relpath`，不许写仓外路径。
pub fn merge_resolve(
    repo: &Path,
    file: &str,
    choice: &str,
    content: Option<&str>,
) -> Result<Value, String> {
    let rel = safe_relpath(repo, file)?;
    // 普通合并和 cherry-pick 都会停在冲突态，这里两种都要放行
    if !is_conflict_operation(repo) {
        return Err("现在没有正在进行的合并".to_string());
    }
    let conflicted = conflicted_paths(repo)?;
    if !conflicted.iter().any(|p| p.eq_ignore_ascii_case(&rel)) {
        return Err(format!("这个文件不在冲突列表里：{rel}"));
    }
    match choice {
        "ours" | "theirs" => {
            let flag = if choice == "ours" { "--ours" } else { "--theirs" };
            git::git(repo, &[a("checkout"), a(flag), a("--"), rel.clone()])?;
        }
        "manual" => {
            let Some(body) = content else {
                return Err("choice=manual 要带 content（解好的整份文件内容）".to_string());
            };
            let abs = repo.join(&rel);
            if let Some(dir) = abs.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("建目录失败：{e}"))?;
            }
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp_name = format!(
                ".{}.tmp.{}.{nanos}",
                abs.file_name().and_then(|n| n.to_str()).unwrap_or("conflict"),
                std::process::id()
            );
            let tmp = abs.with_file_name(tmp_name);
            std::fs::write(&tmp, body).map_err(|e| format!("写临时文件失败（{rel}）：{e}"))?;
            if abs.exists() {
                let _ = std::fs::remove_file(&abs);
            }
            if let Err(e) = std::fs::rename(&tmp, &abs) {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("替换文件失败（{rel}）：{e}"));
            }
        }
        other => return Err(format!("choice 只能是 ours / theirs / manual，收到：{other}")),
    }
    git::git(repo, &[a("add"), a("--"), rel.clone()])?;
    let remaining = conflicted_paths(repo)?;
    Ok(json!({
        "file": rel,
        "choice": choice,
        "resolved": !remaining.iter().any(|p| p.eq_ignore_ascii_case(&rel)),
        "remaining": remaining,
    }))
}

/// 两个提交之间的差异（`git diff <from>..<to>`），给「Shift 双选 → 对比」用。
///
/// 只读；超 `max_bytes` 截断并如实标记，不假装完整。
pub fn diff_between(repo: &Path, from: &str, to: &str, max_bytes: usize) -> Result<Value, String> {
    // ⚠️ 别叫 a / b：ops.rs 里的 `a(...)` 是把 &str 转 String 的辅助函数，
    // 同名变量会把函数遮蔽掉，下面所有 a("diff") 全部编译不过。
    let sha_from = resolve_commit(repo, from.trim())?;
    let sha_to = resolve_commit(repo, to.trim())?;
    // 名字/状态摘要（谁变了哪些文件）单独给一份，前端不用解析 patch
    let stat = git::git(
        repo,
        &[
            a("diff"),
            a("--name-status"),
            a("--no-color"),
            format!("{sha_from}..{sha_to}"),
        ],
    )
    .unwrap_or_default();
    let patch = git::git(
        repo,
        &[a("diff"), a("--no-color"), format!("{sha_from}..{sha_to}")],
    )
    .unwrap_or_default();
    let total = patch.len();
    let truncated = total > max_bytes.min(MAX_WORKING_FILE_BYTES);
    let mut end = total.min(max_bytes);
    while end > 0 && !patch.is_char_boundary(end) {
        end -= 1;
    }
    Ok(json!({
        "from": sha_from,
        "to": sha_to,
        "files": parse_name_status(&stat),
        "patch": patch[..end].to_string(),
        "truncated": truncated,
        "totalBytes": total,
    }))
}
/// 某条本地分支的上游（`origin/main` 这种）；没有上游返回 None。
///
/// ⚠️ 2026-12-10 收口复审（#4751）：推送要按**所选分支**的上游取远端，
/// 不能看页面当前分支的 status —— 右键推 feature 时当前可能在 main 上。
pub fn branch_upstream(repo: &Path, branch: &str) -> Option<String> {
    let b = branch.trim();
    if b.is_empty() {
        return None;
    }
    let spec = format!("{b}@{{upstream}}");
    git::git(repo, &[a("rev-parse"), a("--abbrev-ref"), spec])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}
/// 当前仓库的合并态（给「关掉弹窗 / 重进页面」恢复用）。
///
/// ⚠️ 2026-12-10 R2 复审：关掉冲突弹窗不能把仓库静默留在「合并中」——
/// 重进页面要能看出还在合并、还剩哪些文件，并把弹窗重新打开。
/// 源分支名从 `MERGE_HEAD` 反查（拿不到就给短 SHA，不猜）。
pub fn merge_state(repo: &Path) -> Value {
    // ⚠️ cherry-pick 冲突留的是 CHERRY_PICK_HEAD，不算 MERGE_HEAD（#4752）
    let kind = conflict_operation_kind(repo);
    let merging = !kind.is_empty();
    if !merging {
        return json!({ "merging": false, "kind": "", "conflicted": [], "target": "", "source": "" });
    }
    let conflicted = conflicted_paths(repo).unwrap_or_default();
    let target = current_branch(repo).unwrap_or_default();
    let merge_head = {
        let rev = if kind == "cherry-pick" { "CHERRY_PICK_HEAD" } else { "MERGE_HEAD" };
        git::git(repo, &[a("rev-parse"), a("--verify"), a("--quiet"), a(rev)])
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let source = if merge_head.is_empty() {
        String::new()
    } else {
        // 反查：哪个本地分支指向被合入的那笔
        let raw = git::git(
            repo,
            &[
                a("for-each-ref"),
                "--format=%(refname:short)".to_string(),
                format!("--points-at={merge_head}"),
                a("refs/heads"),
            ],
        )
        .unwrap_or_default();
        raw.lines()
            .map(|l| l.trim().to_string())
            .find(|l| !l.is_empty())
            .unwrap_or_else(|| merge_head.chars().take(7).collect::<String>())
    };
    json!({
        "merging": true,
        "kind": kind,
        "conflicted": conflicted,
        "target": target,
        "source": source,
    })
}

/// 放弃合并，回到合并前（`git merge --abort`）。
pub fn merge_abort(repo: &Path) -> Result<Value, String> {
    // 普通合并和 cherry-pick 都会停在冲突态，这里两种都要放行
    if !is_conflict_operation(repo) {
        return Err("现在没有正在进行的合并".to_string());
    }
    // 冲突可能是普通合并，也可能是 cherry-pick —— 用对应的 --abort
    let kind = conflict_operation_kind(repo);
    if kind == "cherry-pick" {
        run_with_timeout(repo, &[a("cherry-pick"), a("--abort")], WRITE_TIMEOUT_SECS)?;
    } else {
        run_with_timeout(repo, &[a("merge"), a("--abort")], WRITE_TIMEOUT_SECS)?;
    }
    let head = resolve_commit(repo, "HEAD").unwrap_or_default();
    Ok(json!({ "aborted": true, "head": head }))
}

/// 冲突全部解完之后，真正完成合并（`git commit --no-edit`）。
///
/// ⚠️ 2026-12-09 补：`merge_resolve` 只把文件 `add` 进索引，仓库还停在 MERGING 状态；
/// 原先前端解完最后一个文件就当「完成合并」，其实没有合并提交，仓库卡在半路。
/// 只有走到这里才会长出那颗汇合节点（老大定案：都解决了再点「完成合并」才长实心节点）。
///
/// 前置：必须正在合并，且**没有未解决的冲突文件** —— 还剩就报出来，不替用户硬提交。
pub fn merge_finish(
    repo: &Path,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<Value, String> {
    // 普通合并和 cherry-pick 都会停在冲突态，这里两种都要放行
    if !is_conflict_operation(repo) {
        return Err("现在没有正在进行的合并".to_string());
    }
    let remaining = conflicted_paths(repo)?;
    if !remaining.is_empty() {
        return Err(format!(
            "还有 {} 个文件没解，解完才能完成合并：{}",
            remaining.len(),
            remaining.join(", ")
        ));
    }
    let before = resolve_commit(repo, "HEAD").unwrap_or_default();
    let branch = current_branch(repo).unwrap_or_default();
    // cherry-pick 的收尾是 `cherry-pick --continue`（普通合并才是 commit --no-edit）
    if conflict_operation_kind(repo) == "cherry-pick" {
        run_with_timeout(
            repo,
            &[a("-c"), a("core.editor=true"), a("cherry-pick"), a("--continue")],
            WRITE_TIMEOUT_SECS,
        )?;
    } else {
        run_with_timeout(repo, &[a("commit"), a("--no-edit")], WRITE_TIMEOUT_SECS)?;
    }
    let sha = resolve_commit(repo, "HEAD")?;
    let short = git::git(repo, &[a("rev-parse"), a("--short"), a("HEAD")])
        .unwrap_or_else(|_| sha.chars().take(7).collect());
    // 合并真的完成了：**本仓库**的恢复信息留着没用了（分支本身保留，这是定案要的）
    // ⚠️ 只清自己这一份：别的仓库可能正停在中间点合并里（定案 #4767②）
    let _ = clear_pending_merge(attr_dir, repo);

    // 归因：这颗**新生成的合并提交**也是「谁提交的」，要记成 commit 记录 ——
    // 画布节点的提交者归因是按 commit 记录查的，只记 op 记录会让这颗节点显示「操作者未知」。
    //
    // ⚠️ 只有这里真长出了新提交才记这一个 sha；快进合并（`ops::merge` 的 ff 分支）
    //   没有新提交，只记 op 记录，**不给已有提交冒记作者**，也不改 Git 原生 author。
    let rec = attribution::commit_record(
        &repo.to_string_lossy(),
        agent_id,
        agent_name,
        &sha,
        &branch,
        "合并提交",
    );
    attribution::append_for_repo(attr_dir, &repo.to_string_lossy(), &attribution::attach_account(rec.clone(), &gh::current_login_cached()))?;

    Ok(json!({
        "sha": sha,
        "short": short,
        "branch": branch,
        "from": before,
        "attribution": rec,
    }))
}

// ---------------------------------------------------------------- 远端

/// 克隆地址的协议白名单：只放行 `https://` / `http://` / `ssh://` / `git://`
/// 和 scp 写法 `user@host:owner/repo`。
///
/// 明确拒绝：UNC（`\\host\share`）、`file://`、`ext::`、盘符路径与普通本地路径。
/// 理由不是"本地路径用不了"，而是 clone 的入参是可被脚本直接喂进来的字符串，
/// 一旦允许 UNC，Windows 会先把 SMB 认证（NTLM）发给对方主机。
fn check_clone_url(url: &str) -> Result<(), String> {
    let low = url.to_ascii_lowercase();
    if low.starts_with("\\\\") || low.starts_with("//") {
        return Err(format!("不支持 UNC / 网络共享路径，请用 https 或 ssh 地址：{url}"));
    }
    for scheme in ["https://", "http://", "ssh://", "git://"] {
        if low.starts_with(scheme) {
            return if url.len() > scheme.len() {
                Ok(())
            } else {
                Err(format!("远端地址不完整：{url}"))
            };
        }
    }
    if let Some(colon) = url.find(':') {
        let head = &url[..colon];
        let rest = &url[colon + 1..];
        let maybe_scheme = head.len() >= 2
            && head
                .chars()
                .next()
                .map(|c| c.is_ascii_alphabetic())
                .unwrap_or(false)
            && head
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '@'))
            && !head.contains('@');
        if maybe_scheme {
            // `file:` / `ext::` / `ftp://` 之类：一律不认，别让 git 自己去解释协议
            return Err(format!("只支持 https / http / ssh / git 地址：{url}"));
        }
        // scp 写法 `user@host:owner/repo`
        if head.contains('@') && !head.starts_with('@') && !head.ends_with('@') && !rest.is_empty() {
            return Ok(());
        }
        return Err(format!("远端地址不完整：{url}"));
    }
    Err(format!(
        "只接受远端地址（https / http / ssh / git / user@host:repo）；本地目录请用「添加已有仓库」：{url}"
    ))
}

/// 克隆远端仓库到本机（`git clone <url> <dest>`）。
///
/// ⚠️ 目标目录必须**不存在或为空** —— 往已有内容的目录里 clone 会把别人的文件搅乱，
/// 所以这里直接拒，不替用户清理。
///
/// 与 fetch、pull、push 共用 run_with_timeout 的非交互凭据配置。
/// 不加 `--depth`：画布要完整历史才能连父子关系。
///
/// ⚠️ 2026-12-11 复审（H1）：原来只挡 `-` 开头和控制字符，本地路径 / UNC / `file://`
/// 都能塞进来。UNC（`\\host\share`）会让 Windows 先把 SMB 认证打出去，等于把 NTLM
/// 交给对方主机。这条闸门只管「远端」，本地目录请走「添加已有仓库」。
pub fn clone_repo(url: &str, dest: &Path) -> Result<Value, String> {
    let u = url.trim();
    if u.is_empty() {
        return Err("要 url（远端地址）".to_string());
    }
    if u.starts_with('-') || u.chars().any(|c| c.is_control()) {
        return Err(format!("远端地址不合法：{u}"));
    }
    if let Err(why) = check_clone_url(u) {
        return Err(why);
    }
    if dest.as_os_str().is_empty() {
        return Err("要 dest（克隆到哪个目录）".to_string());
    }
    if dest.exists() {
        let mut it = std::fs::read_dir(dest).map_err(|e| format!("读目标目录失败：{e}"))?;
        if it.next().is_some() {
            return Err(format!("目标目录不是空的，不往里克隆：{}", dest.display()));
        }
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "目标目录要有父目录".to_string())?;
    if !parent.exists() {
        return Err(format!("父目录不存在：{}", parent.display()));
    }

    run_with_timeout(
        parent,
        &[a("clone"), a("--"), u.to_string(), dest.to_string_lossy().to_string()],
        NET_TIMEOUT_SECS,
    )?;

    let head = resolve_commit(dest, "HEAD").unwrap_or_default();
    let branch = current_branch(dest).unwrap_or_default();
    Ok(json!({
        "url": u,
        "path": dest.to_string_lossy(),
        "head": head,
        "branch": branch,
    }))
}

/// `git fetch` —— 只更新远端引用，**不碰工作区**。
///
/// ⚠️ 不传 `--prune`：删远端已删的引用是另一种语义，得单独确认。
fn check_remote_arg(repo: &Path, remote: &str) -> Result<(), String> {
    if remote.is_empty()
        || remote.starts_with('-')
        || remote.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("远端名不合法：{remote}"));
    }
    let is_named = git::git(
        repo,
        &[a("remote"), a("get-url"), a("--"), remote.to_string()],
    )
    .is_ok();
    if !is_named {
        check_clone_url(remote)?;
    }
    Ok(())
}

pub fn fetch(repo: &Path, remote: &str) -> Result<Value, String> {
    let remote = remote.trim();
    if { check_remote_arg(repo, remote)?; false } {
        return Err("remote 不能为空".to_string());
    }
    check_remote_arg(repo, remote)?; if false {
        return Err(format!("远端名不合法：{remote}"));
    }
    let before = remote_head_sha(repo, remote, None)?;
    run_with_timeout(
        repo,
        &[a("fetch"), a("--"), remote.to_string()],
        NET_TIMEOUT_SECS,
    )?;
    let after = remote_head_sha(repo, remote, None)?;
    Ok(json!({
        "remote": remote,
        "before": before,
        "after": after,
        "updated": before != after,
    }))
}

fn remote_head_sha(repo: &Path, remote: &str, branch: Option<&str>) -> Result<Option<String>, String> {
    let full = match branch {
        Some(b) => format!("refs/remotes/{remote}/{b}"),
        None => format!("refs/remotes/{remote}/HEAD"),
    };
    Ok(git::git(
        repo,
        &[a("rev-parse"), a("--verify"), a("--quiet"), full],
    )
    .ok()
    .map(|s| s.trim().to_string()))
}

/// `git pull` —— 把远端改动带回本地。
///
/// ⚠️ **分叉不偷偷改历史**：本地和远端各有独有提交时，直接返回 `diverged` + 两侧信息，
/// 不跑 merge、不跑 rebase、不 reset。用户要自己决定合并还是变基。
pub fn pull(
    repo: &Path,
    remote: &str,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<PullOutcome, String> {
    if is_dirty(repo)? {
        return Err("dirty-worktree\u{1f}工作区有未提交改动，先提交或自己处理好再拉取".to_string());
    }
    let branch = current_branch(repo)?;
    if branch.is_empty() {
        return Err("当前是 detached HEAD，没有可拉取的分支".to_string());
    }
    if is_merging(repo) {
        return Err("正在合并中，先把合并处理完（或 abort）再拉取".to_string());
    }

    let remote = remote.trim();
    if { check_remote_arg(repo, remote)?; false }
        || remote.starts_with('-')
        || remote.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("远端名不合法：{remote}"));
    }

    run_with_timeout(
        repo,
        &[a("fetch"), a("--"), remote.to_string()],
        NET_TIMEOUT_SECS,
    )?;
    let tracked = upstream_target(repo, &branch);
    let upstream_branch = tracked.as_ref()
        .filter(|upstream| upstream.remote == remote.trim())
        .map_or(branch.as_str(), |upstream| upstream.remote_branch.as_str());
    let up = format!("refs/remotes/{}/{upstream_branch}", remote.trim());
    let Some(up_sha) = git::git(repo, &[a("rev-parse"), a("--verify"), a("--quiet"), up.clone()])
        .ok()
        .map(|s| s.trim().to_string())
    else {
        return Ok(PullOutcome::NoUpstream(json!({
            "branch": branch,
            "remote": remote.trim(),
            "message": format!("远端没有跟踪分支 {}/{upstream_branch}", remote.trim()),
        })));
    };
    let local = resolve_commit(repo, "HEAD")?;

    let local_only = git::git(
        repo,
        &[a("rev-list"), a("--count"), format!("{up_sha}..{local}")],
    )
    .ok()
    .and_then(|s| s.trim().parse::<i64>().ok())
    .unwrap_or(0);
    let remote_only = git::git(
        repo,
        &[a("rev-list"), a("--count"), format!("{local}..{up_sha}")],
    )
    .ok()
    .and_then(|s| s.trim().parse::<i64>().ok())
    .unwrap_or(0);

    if remote_only == 0 {
        // 本地不落后：没有要拉的（可能本地领先，那是 push 的事）
        return Ok(PullOutcome::Done(json!({
            "branch": branch,
            "local": local,
            "remote": up_sha,
            "ahead": local_only,
            "behind": 0,
            "changed": false,
            "message": "远端没有新提交",
        })));
    }
    if local_only > 0 {
        // ⚠️ 分叉：两边各有独有提交。不改历史，把两侧信息给前端让人决定
        let local_subjects = commit_subjects(repo, &format!("{up_sha}..{local}"), 20);
        let remote_subjects = commit_subjects(repo, &format!("{local}..{up_sha}"), 20);
        return Ok(PullOutcome::Diverged(json!({
            "branch": branch,
            "remote": remote.trim(),
            "local": local,
            "remoteSha": up_sha,
            "ahead": local_only,
            "behind": remote_only,
            "localOnly": local_subjects,
            "remoteOnly": remote_subjects,
            "message": "本地和远端各有独有提交（分叉）。不替你改历史：要么合并，要么变基，自己定。",
        })));
    }

    // 快进到远端（本地没有独有提交，这就是 --ff-only 能做的全部）
    run_with_timeout(
        repo,
        &[a("merge"), a("--ff-only"), up_sha.clone()],
        NET_TIMEOUT_SECS,
    )?;
    let after = resolve_commit(repo, "HEAD").unwrap_or_default();
    let rec = attribution::op_record(
        "pull",
        &repo.to_string_lossy(),
        agent_id,
        agent_name,
        &branch,
        json!({ "remote": remote.trim(), "from": local, "to": after }),
    );
    let attr_error = attribution::append_for_repo(attr_dir, &repo.to_string_lossy(), &attribution::attach_account(rec.clone(), &gh::current_login_cached())).err();
    Ok(PullOutcome::Done(json!({
        "branch": branch,
        "local": local,
        "remote": up_sha,
        "after": after,
        "ahead": 0,
        "behind": remote_only,
        "changed": after != local,
        "fastForward": true,
        "attribution": rec,
        "attributionError": attr_error,
    })))
}

/// 拉取的结局：真拉了 / 分叉了 / 远端没有这个跟踪分支。
#[derive(Debug)]
pub enum PullOutcome {
    Done(Value),
    Diverged(Value),
    NoUpstream(Value),
}

fn commit_subjects(repo: &Path, range: &str, limit: u32) -> Vec<Value> {
    git::git(
        repo,
        &[
            a("log"),
            format!("--max-count={limit}"),
            "--pretty=format:%H%x1f%h%x1f%an%x1f%aI%x1f%s".to_string(),
            range.to_string(),
        ],
    )
    .map(|raw| parse_commit_lines(&raw))
    .unwrap_or_default()
}

/// 某条本地分支自己的同步状态（**只看这条分支**，不看 HEAD）。
///
/// ⚠️ 定案 #4767①：同步面板原来拿的是页面当前分支的 `git status`，
/// 右键推一条非当前分支时 ahead/behind/上游全是别人的 —— 于是「本可推的分支被误禁用」、
/// 或者按错误的基线算笔数。这里按分支名现算。
///
/// 未配上游时 ahead/behind 都是 0（没有基线可算），`firstPush` 用 commitCount 判断。
pub fn branch_status(repo: &Path, branch: &str) -> Result<Value, String> {
    let name = branch.trim();
    if name.is_empty() {
        return Err("要 branch（哪条分支的状态）".to_string());
    }
    check_branch_name(repo, name)?;
    let head = resolve_commit(repo, name)?;
    let commit_count = git::git(repo, &[a("rev-list"), a("--count"), name.to_string()])
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let up = upstream_target(repo, name);
    let (ahead, behind) = match &up {
        Some(u) => {
            let base = format!("refs/remotes/{}/{}", u.remote, u.remote_branch);
            let has_base =
                git::git(repo, &[a("rev-parse"), a("--verify"), a("--quiet"), base.clone()]).is_ok();
            if has_base {
                // left = 上游独有（behind），right = 本地独有（ahead）
                let raw = git::git(
                    repo,
                    &[
                        a("rev-list"),
                        a("--left-right"),
                        a("--count"),
                        format!("{base}...refs/heads/{name}"),
                    ],
                )
                .unwrap_or_default();
                let mut it = raw.split_whitespace();
                let b = it.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                let a = it.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                (a, b)
            } else {
                (0, 0)
            }
        }
        None => (0, 0),
    };
    let current = current_branch(repo).unwrap_or_default();
    // 首次推送的判据与 push_plan **完全一致**（#4777①）：远端跟踪引用不存在、
    // 本地又有提交。用「有没有配上游」判断会在「配了上游但远端还没有这条」时对不上。
    let has_base = match &up {
        Some(u) => {
            let base = format!("refs/remotes/{}/{}", u.remote, u.remote_branch);
            git::git(repo, &[a("rev-parse"), a("--verify"), a("--quiet"), base]).is_ok()
        }
        None => false,
    };
    Ok(json!({
        "branch": name,
        "head": head,
        "commitCount": commit_count,
        "upstream": up.as_ref().map(|u| u.full.clone()),
        "upstreamRemote": up.as_ref().map(|u| u.remote.clone()),
        "upstreamBranch": up.as_ref().map(|u| u.remote_branch.clone()),
        "ahead": ahead,
        "behind": behind,
        // 与推送计划同源的「这次算首次推送吗」
        "firstPush": !has_base && commit_count > 0,
        // 这条分支是不是当前分支：拉取只作用于当前分支，别把面板里选的当成当前
        "current": current.eq_ignore_ascii_case(name),
    }))
}


/// 合到某个提交时，判断「这个提交算不算某条正经分支的末端、该走普通合并吗」。
///
/// ⚠️ 定案 #4777③：多条分支同指一个提交时**不许猜**。
///   · 调用方给了 `explicit` 分支：必须是那几条之一（否则报错，说明它不指向这个提交）；
///   · 只有一条：用它；
///   · 多条又没有 explicit：报 `ambiguous-target`，把候选带出去让用户选。
fn resolve_target_branch(
    repo: &Path,
    target: &str,
    explicit: Option<&str>,
) -> Result<Option<String>, String> {
    let tips = branch_tips_at(repo, target);
    let given = explicit.map(str::trim).filter(|s| !s.is_empty());
    if let Some(g) = given {
        if tips.iter().any(|t| t.eq_ignore_ascii_case(g)) {
            return Ok(Some(g.to_string()));
        }
        return Err(format!(
            "分支 {g} 不指向这个提交（指向它的分支是：{}）。换个分支或改用这条提交",
            if tips.is_empty() { "没有".to_string() } else { tips.join(", ") }
        ));
    }
    match tips.len() {
        0 => Ok(None),
        1 => Ok(Some(tips[0].clone())),
        _ => Err(format!(
            "ambiguous-target\u{1f}这个提交有多条本地分支末端指向它：{}。先明确要合进哪一条",
            tips.join(", ")
        )),
    }
}

/// 推送计划：要推哪条分支、推到远端哪条分支、哪些提交。
///
/// 预览与真推**共用这一份计算**，避免「预览看到的和真推出去的不是一回事」。
struct PushPlan {
    branch: String,
    remote: String,
    /** 远端那边这条分支叫什么（可能是异名：本地 `fix` 跟踪 `origin/hotfix`） */
    target_branch: String,
    local_sha: String,
    shas: Vec<String>,
    /** 这次一共要推多少笔（`shas` 可能被截断，靠它和 truncated 说清） */
    total: usize,
    truncated: bool,
    /** 远端还没有这条分支（首次推送：这次推的是整条链） */
    first_push: bool,
}

/// 分支的上游跟踪目标（从 git 配置读，**不按同名猜**）。
pub struct UpstreamTarget {
    pub remote: String,
    /// 远端那边的分支名
    pub remote_branch: String,
    /// `origin/other-name` 这种给人看的写法
    pub full: String,
}

/// 某条分支跟踪的远端与远端分支名；没配上游就是 None。
///
/// ⚠️ 定案 #4767①：原来推送默认「本地 main 推 origin/main」，可上游可能是
/// `origin/hotfix`（异名）—— 那样比对的基线错了、推的目标也错了。
pub fn upstream_target(repo: &Path, branch: &str) -> Option<UpstreamTarget> {
    let full = branch_upstream(repo, branch)?;
    let (remote, remote_branch) = full.split_once('/')?;
    if remote.trim().is_empty() || remote_branch.trim().is_empty() {
        return None;
    }
    Some(UpstreamTarget {
        remote: remote.to_string(),
        remote_branch: remote_branch.to_string(),
        full,
    })
}

/// 算「这次推什么」，不执行任何写操作。
///
/// ⚠️ 必须按**要推的那条分支**算，不能用 HEAD（2026-12-10 复审抓到的真问题）：
/// 用户在节点右键推的是那条分支，可能不是当前分支；用 HEAD 算会把另一条分支的提交
/// 记进这次推送的归因里（归因错位）。
///
/// ⚠️ 目标远端分支取**该分支自己的上游**（#4767①）：上游是异名要从上游读；
/// 上游所在的远端跟要推的远端对不上时**停下报错**，不猜一个目标硬推。
fn push_plan(repo: &Path, remote: &str, branch: Option<&str>) -> Result<PushPlan, String> {
    let branch = match branch {
        Some(b) if !b.trim().is_empty() => b.trim().to_string(),
        _ => {
            let cur = current_branch(repo)?;
            if cur.is_empty() {
                return Err("当前是 detached HEAD，要显式给 branch".to_string());
            }
            cur
        }
    };
    check_branch_name(repo, &branch)?;
    let up = upstream_target(repo, &branch);
    // 没显式给远端：优先用上游所在的远端，再退回 origin
    let remote = if remote.trim().is_empty() {
        up.as_ref().map(|u| u.remote.clone()).unwrap_or_else(|| "origin".to_string())
    } else {
        remote.trim().to_string()
    };
    if let Some(u) = &up {
        if !u.remote.eq_ignore_ascii_case(&remote) {
            // 不猜：这条分支跟踪的是另一个远端，推错地方比不推更糟
            return Err(format!(
                "{branch} 跟踪的上游在远端 {}（{}），跟要推的远端 {remote} 不是同一个 —— 先确认要推到哪",
                u.remote, u.full
            ));
        }
    }
    let target_branch = up
        .as_ref()
        .map(|u| u.remote_branch.clone())
        .unwrap_or_else(|| branch.clone());

    let local_sha = resolve_commit(repo, &branch)?;
    let base = format!("refs/remotes/{remote}/{target_branch}");
    let branch_ref = format!("refs/heads/{branch}");
    let has_base = git::git(repo, &[a("rev-parse"), a("--verify"), a("--quiet"), base.clone()]).is_ok();
    let range = if has_base {
        format!("{base}..{branch_ref}")
    } else {
        branch_ref.clone()
    };
    // 首次推送推的是整条链（没有基线可比）；其余推基线之后的提交。
    // 列表最多 500 笔，超了**如实标截断**，不假装这就是全部。
    let total = git::git(repo, &[a("rev-list"), a("--count"), range.clone()])
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let shas: Vec<String> = git::git(
        repo,
        &[a("rev-list"), a("--reverse"), a("--max-count=500"), range],
    )
    .map(|raw| {
        raw.lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    })
    .unwrap_or_else(|_| vec![local_sha.clone()]);
    Ok(PushPlan {
        branch,
        remote,
        target_branch,
        local_sha,
        truncated: total > shas.len(),
        shas,
        total,
        first_push: !has_base,
    })
}

/// 推送预览（**只读**）：给「先预览目标、再由真实确认传入」的两段式用。
///
/// 不跑 `git push`、不动任何远端引用 —— 调用方只能拿它给用户看。
pub fn push_preview(repo: &Path, remote: &str, branch: Option<&str>) -> Result<Value, String> {
    let plan = push_plan(repo, remote, branch)?;
    Ok(json!({
        "remote": plan.remote,
        "branch": plan.branch,
        "targetBranch": plan.target_branch,
        "head": plan.local_sha,
        "shas": plan.shas,
        "total": plan.total,
        "truncated": plan.truncated,
        "firstPush": plan.first_push,
        // 工作区有没有未提交改动 —— 如实告知，推的是已提交内容
        "uncommitted": is_dirty(repo).unwrap_or(false),
    }))
}
/// `git push` —— 只在被显式调用时跑，**不自动强推**。
///
/// 被拒（non-fast-forward / 远端更新）返回 `Diverged` 让前端说清原因；
/// 这里绝不追加 `--force` / `+refs/...`。
/// 调用方在预览里看到的「目标」，真推时必须还一模一样。
///
/// ⚠️ 定案 #4767① / #4777①：确认必须**绑定预览到的完整目标**（仓库、分支、远端、
/// 远端分支、预览时的 HEAD）。字段为空表示不校验该项 —— 但**整份为空就不许推**：
/// 没有基线的推送等于没有确认，路由层直接拒（need-preview）。
#[derive(Debug, Default, Clone)]
pub struct PushExpectation {
    pub head: String,
    pub branch: String,
    pub remote: String,
    pub target_branch: String,
}

impl PushExpectation {
    /// 一个字段都没给 = 没有预览基线。
    pub fn is_empty(&self) -> bool {
        self.head.is_empty()
            && self.branch.is_empty()
            && self.remote.is_empty()
            && self.target_branch.is_empty()
    }
}

/// 预览绑定的校验：把「用户确认过的目标」跟现在算出来的计划比一遍。
///
/// 返回 Err 时前缀 `stale-preview`，路由层据此给专门的错误码。
fn expectation_error(plan: &PushPlan, e: &PushExpectation) -> Option<String> {
    let stale = |what: &str, seen: &str, now: &str| {
        Some(format!(
            "stale-preview\u{1f}预览已过期：{what} 从 {seen} 变成了 {now}。重新预览再确认一次"
        ))
    };
    if !e.head.is_empty() && e.head != plan.local_sha {
        return stale("分支 HEAD", &e.head, &plan.local_sha);
    }
    if !e.branch.is_empty() && e.branch != plan.branch {
        return stale("要推的分支", &e.branch, &plan.branch);
    }
    if !e.remote.is_empty() && !e.remote.eq_ignore_ascii_case(&plan.remote) {
        return stale("目标远端", &e.remote, &plan.remote);
    }
    if !e.target_branch.is_empty() && e.target_branch != plan.target_branch {
        return stale("远端分支", &e.target_branch, &plan.target_branch);
    }
    None
}

/// 真推之前先单验一次「预览绑定」：查得早一点，才能**在要凭据之前**就拒绝过期预览。
///
/// ⚠️ #4777①：这一步同时负责「没有预览就不许推」—— 路由层在查 gh 登录态、
/// 发出任何写请求之前就调它。
pub fn check_push_expectation(
    repo: &Path,
    remote: &str,
    branch: Option<&str>,
    expect: &PushExpectation,
) -> Result<(), String> {
    if expect.is_empty() {
        return Err(
            "need-preview\u{1f}推送要先预览（dryRun）并把预览到的分支 / 远端 / 目标 / HEAD 回传，没有基线不写远端"
                .to_string(),
        );
    }
    let plan = push_plan(repo, remote, branch)?;
    match expectation_error(&plan, expect) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

pub fn push(
    repo: &Path,
    remote: &str,
    branch: Option<&str>,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
    expect: &PushExpectation,
) -> Result<PushOutcome, String> {
    // ⚠️ 没有预览基线就不许推（#4777①）：真推必须来自一次已看过的预览
    if expect.is_empty() {
        return Err(
            "need-preview\u{1f}推送要先预览（dryRun）并把预览到的分支 / 远端 / 目标 / HEAD 回传，没有基线不写远端"
                .to_string(),
        );
    }
    // 先算「要推什么」（与预览共用同一份计算，避免预览和真推对不上）
    let plan = push_plan(repo, remote, branch)?;
    // 预览之后本地或配置变了就不再是「用户确认过的那一次」——停，不硬推
    if let Some(msg) = expectation_error(&plan, expect) {
        return Err(msg);
    }
    let branch = plan.branch.clone();
    let remote = plan.remote.trim().to_string();
    let remote = remote.as_str();
    if { check_remote_arg(repo, remote)?; false }
        || remote.starts_with('-')
        || remote.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("远端名不合法：{remote}"));
    }
    let target_branch = plan.target_branch.clone();
    let local_sha = plan.local_sha.clone();
    let shas = plan.shas.clone();

    let args = vec![
        a("push"),
        a("--porcelain"),
        // ⚠️ 2026-12-10 R3 复审：首次推送要**建立上游**，否则推完仍是「无上游」，
        //    status 的 ahead/behind 永远是 0，下次又变成「首次推送」。
        //    对已有上游的分支加这个只会刷新它指向的那条，不会改历史。
        a("--set-upstream"),
        a("--"),
        remote.to_string(),
        // 目标分支取上游的远端分支名（异名也不能推错），见 #4767①
        format!("refs/heads/{branch}:refs/heads/{target_branch}"),
    ];
    match run_with_timeout(repo, &args, NET_TIMEOUT_SECS) {
        Ok(_) => {
            let rec = attribution::push_record(
                &repo.to_string_lossy(),
                agent_id,
                agent_name,
                &remote,
                &branch,
                &shas,
            );
            attribution::append_for_repo(attr_dir, &repo.to_string_lossy(), &attribution::attach_account(rec.clone(), &gh::current_login_cached()))?;
            Ok(PushOutcome::Done(json!({
                "remote": remote,
                "branch": branch,
                "targetBranch": target_branch,
                "head": local_sha,
                "shas": shas,
                "total": plan.total,
                "truncated": plan.truncated,
                "attribution": rec,
            })))
        }
        Err(e) => {
            let low = e.to_lowercase();
            if low.contains("non-fast-forward")
                || low.contains("rejected")
                || low.contains("fetch first")
                || low.contains("stale info")
            {
                Ok(PushOutcome::Rejected(json!({
                    "remote": remote,
                    "branch": branch,
                    "targetBranch": target_branch,
                    "head": local_sha,
                    "message": e,
                    "hint": "远端有新提交，本地推不上去。先 fetch/pull 再推；不自动强推。",
                })))
            } else {
                Err(e)
            }
        }
    }
}

/// 推送的结局：推上去了 / 被远端拒了（不自动强推）。
#[derive(Debug)]
pub enum PushOutcome {
    Done(Value),
    Rejected(Value),
}

// ---------------------------------------------------------------- 工作区 diff

/// 某文件的工作区改动（给未提交虚化节点双击打开用）。
///
/// 三种组合都返：
///   · 已跟踪的修改 → `git diff -- <path>`（含已暂存的就加 `--cached` 取全量）
///   · 未跟踪的新文件 → 没有 diff 可给，返回 `untracked: true` + 文件内容（截断）
///   · 已删除 → diff 里自有体现
pub fn worktree_diff(repo: &Path, path: &str, max_bytes: usize, staged_only: bool) -> Result<Value, String> {
    let rel = safe_relpath(repo, path)?;
    let abs = repo.join(&rel);
    // 若该路径在索引快照中为重命名/复制，把旧路径一并传入 -M -C diff 以便展示完整重命名差异
    let rename_old: Option<String> = read_staged_index_snapshot(repo)
        .ok()
        .and_then(|snap| snap.changes.get(&rel).and_then(|c| c.old_path.clone()));

    if staged_only {
        let head_base = resolve_commit(repo, "HEAD").unwrap_or_else(|_| EMPTY_TREE_SHA.to_string());
        let mut args = vec![a("diff"), a("--cached"), a("-M"), a("-C"), head_base, a("--")];
        if let Some(ref old_p) = rename_old {
            args.push(old_p.clone());
        }
        args.push(rel.clone());
        // 读取失败必须如实返回 Err，绝不能用 unwrap_or_default 伪装成无改动
        let patch = git::git(repo, &args)?;
        let total = patch.len();
        let truncated = total > max_bytes.min(MAX_WORKING_FILE_BYTES);
        let mut end = total.min(max_bytes);
        while end > 0 && !patch.is_char_boundary(end) {
            end -= 1;
        }
        return Ok(json!({
            "path": rel,
            "oldPath": rename_old,
            "untracked": false,
            "stagedOnly": true,
            "exists": abs.exists(),
            "patch": patch[..end].to_string(),
            "truncated": truncated,
            "totalBytes": total,
        }));
    }

    let untracked = !git::git(
        repo,
        &[a("ls-files"), a("--error-unmatch"), a("--"), rel.clone()],
    )
    .is_ok();

    if untracked {
        let raw = { use std::io::Read; let cap = max_bytes.min(MAX_WORKING_FILE_BYTES); let mut buf = Vec::new(); let f = std::fs::File::open(&abs).map_err(|e| format!("读文件失败（{rel}）：{e}"))?; f.take((cap as u64).saturating_add(1)).read_to_end(&mut buf).map_err(|e| format!("读文件失败（{rel}）：{e}"))?; buf };
        let total = std::fs::metadata(&abs).map(|m| m.len().min(usize::MAX as u64) as usize).unwrap_or(raw.len());
        let truncated = total > max_bytes.min(MAX_WORKING_FILE_BYTES);
        // 按字符边界截，别把 UTF-8 劈一半（跟 git.rs 的 show 一个做法）
        let mut end = max_bytes.min(MAX_WORKING_FILE_BYTES).min(raw.len());
        while end > 0 && std::str::from_utf8(&raw[..end]).is_err() {
            end -= 1;
        }
        return Ok(json!({
            "path": rel,
            "untracked": true,
            "patch": String::from_utf8_lossy(&raw[..end]),
            "truncated": truncated,
            "totalBytes": total,
        }));
    }

    // 已跟踪：`git diff <HEAD or EMPTY_TREE> -M -C -- [old] <path>` 一次覆盖「已暂存 + 未暂存」，
    // 读取失败必须透传错误，不伪装成无改动。
    let head_base = resolve_commit(repo, "HEAD").unwrap_or_else(|_| EMPTY_TREE_SHA.to_string());
    let mut args = vec![a("diff"), a("-M"), a("-C"), head_base, a("--")];
    if let Some(ref old_p) = rename_old {
        args.push(old_p.clone());
    }
    args.push(rel.clone());
    let patch = git::git(repo, &args)?;
    let total = patch.len();
    let truncated = total > max_bytes.min(MAX_WORKING_FILE_BYTES);
    let mut end = total.min(max_bytes);
    while end > 0 && !patch.is_char_boundary(end) {
        end -= 1;
    }
    let patch_out = patch[..end].to_string();

    // 文件被删了 / 二进制 → diff 为空，如实说明，不假装没改动
    Ok(json!({
        "path": rel,
        "oldPath": rename_old,
        "untracked": false,
        "exists": abs.exists(),
        "patch": patch_out,
        "truncated": truncated,
        "totalBytes": total,
    }))
}

// ---------------------------------------------------------------- 读工作区文件

/// 读工作区文件全文。
///
/// 用途：冲突「自己改」必须**按原文件范围替换、保留未冲突行** ——
/// 前端得先拿到完整底稿，再把冲突标记段换成用户选的内容；
/// 只凭 diff 的几行上下文重建完整文件会丢行（2026-12-10 复审抓到的真问题）。
///
/// ⚠️ 只读工作区：路径必须在仓库内（`safe_relpath`），`.git` 目录一律不读；
///    二进制（前 8KB 里有 NUL）只回 `binary:true` 不回内容；
///    超 `max_bytes` 标 `truncated` —— 截断的内容**不能拿去写回**，前端要拦。
const MAX_WORKING_FILE_BYTES: usize = 10 * 1024 * 1024;

pub fn read_working_file(repo: &Path, path: &str, max_bytes: usize) -> Result<Value, String> {
    let rel = safe_relpath(repo, path)?;
    if rel.split('/').any(|c| c.eq_ignore_ascii_case(".git")) {
        return Err("不读 .git 目录里的文件".to_string());
    }
    let abs = repo.join(&rel);
    let raw = { use std::io::Read; let cap = max_bytes.min(MAX_WORKING_FILE_BYTES); let mut buf = Vec::new(); let f = std::fs::File::open(&abs).map_err(|e| format!("读文件失败（{rel}）：{e}"))?; f.take((cap as u64).saturating_add(1)).read_to_end(&mut buf).map_err(|e| format!("读文件失败（{rel}）：{e}"))?; buf };
    let total = std::fs::metadata(&abs).map(|m| m.len().min(usize::MAX as u64) as usize).unwrap_or(raw.len());
    let binary = raw.iter().take(8192).any(|b| *b == 0);
    if binary {
        return Ok(json!({
            "path": rel,
            "binary": true,
            "content": "",
            "truncated": false,
            "totalBytes": total,
        }));
    }
    let truncated = total > max_bytes.min(MAX_WORKING_FILE_BYTES);
    // 按字符边界截，别把 UTF-8 劈一半
    let mut end = max_bytes.min(MAX_WORKING_FILE_BYTES).min(raw.len());
    while end > 0 && std::str::from_utf8(&raw[..end]).is_err() {
        end -= 1;
    }
    Ok(json!({
        "path": rel,
        "binary": false,
        "content": String::from_utf8_lossy(&raw[..end]),
        "truncated": truncated,
        "totalBytes": total,
    }))
}

// ---------------------------------------------------------------- 远端视图（给 state / diverged 用）

/// 远端跟踪引用的快照：`{ "origin/main": "<sha>", ... }`。
///
/// 加上 `hasRemoteRefs`：**没查过远端时不能标「仅本地」**。
/// 一个仓从未 fetch 过，`refs/remotes` 就是空的 —— 这时候所有提交都只能叫 `local`，
/// 说它是「仅本地」等于暗示「远端没有」，那是错的。
pub fn remote_snapshot(repo: &Path) -> RemoteSnapshot {
    let raw = git::git(
        repo,
        &[
            a("for-each-ref"),
            "--format=%(refname)\t%(objectname)".to_string(),
            a("refs/remotes"),
        ],
    )
    .unwrap_or_default();
    let mut map = std::collections::HashMap::new();
    for line in raw.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 2 || f[0].ends_with("/HEAD") {
            continue;
        }
        map.insert(f[0].to_string(), f[1].to_string());
    }
    RemoteSnapshot {
        has_remote_refs: !map.is_empty(),
        refs: map,
    }
}

pub struct RemoteSnapshot {
    pub has_remote_refs: bool,
    pub refs: std::collections::HashMap<String, String>,
}

impl RemoteSnapshot {
    /// 这些 SHA 里哪些在远端出现过（直接或作为祖先）。
    ///
    /// 不用 `merge-base --is-ancestor` 逐个跑（上千提交会很慢）：
    /// 取 `git rev-list <remote-ref>` 的集合太贵，所以用「本地已知的 SHA 集合」
    /// 一次性算：`git rev-list --all --remotes` 与 `git rev-list --all` 差集。
    /// 一次调用，O(n)。
    pub fn remote_reachable(&self, repo: &Path) -> HashSet<String> {
        if !self.has_remote_refs {
            return HashSet::new();
        }
        git::git(repo, &[a("rev-list"), a("--remotes")])
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    }
}

/// 给每个分支补 `diverged` / `ahead` / `behind`。
///
/// 判据：优先按该本地分支配置的真实上游（`upstream_target`，支持异名与多远端），
/// 未配置上游时优先匹配 `refs/remotes/origin/<name>`，最后才按确定性顺序回退到其他同名远端分支。
/// 没有对应远端引用时这三个字段是 null —— **不是 0**，「不知道」和「一样多」必须能区分开。
pub fn augment_branches(repo: &Path, branches: &mut [Value]) -> bool {
    let snap = remote_snapshot(repo);
    let has_remote = snap.has_remote_refs;

    // 按远端名与分支名排序的确定性索引：未配上游时优先 origin，其次按字典序兜底
    let mut origin_by_short: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    let mut fallback_by_short: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    let mut sorted_refs: Vec<(&String, &String)> = snap.refs.iter().collect();
    sorted_refs.sort_by(|a, b| a.0.cmp(b.0));
    for (full, sha) in sorted_refs {
        // refs/remotes/<remote>/<branch...> → (<remote>, <branch...>)
        let Some(rest) = full.strip_prefix("refs/remotes/") else { continue };
        let Some((remote_name, short)) = rest.split_once('/') else { continue };
        if remote_name.eq_ignore_ascii_case("origin") {
            origin_by_short.insert(short.to_string(), sha.clone());
        }
        fallback_by_short
            .entry(short.to_string())
            .or_insert_with(|| sha.clone());
    }

    for b in branches.iter_mut() {
        let is_remote = b.get("remote").and_then(|v| v.as_bool()).unwrap_or(false);
        if is_remote {
            // 远端轨道自己没有 ahead/behind 的概念，直接 null
            if let Some(o) = b.as_object_mut() {
                o.insert("diverged".to_string(), json!(false));
                o.insert("ahead".to_string(), Value::Null);
                o.insert("behind".to_string(), Value::Null);
            }
            continue;
        }
        let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let head = b.get("head").and_then(|v| v.as_str()).unwrap_or("").to_string();
        // 1. 优先查该分支真实配置的 upstream（避免历史残留的其他 remote 同名分支导致误判分叉）
        // 2. 无 upstream 时优先 origin/<name>，最后才回退其他 remote/<name>
        let up = upstream_target(repo, &name)
            .and_then(|u| {
                let full_ref = format!("refs/remotes/{}/{}", u.remote, u.remote_branch);
                snap.refs.get(&full_ref).cloned()
            })
            .or_else(|| origin_by_short.get(&name).cloned())
            .or_else(|| fallback_by_short.get(&name).cloned());
        let (diverged, ahead, behind) = match (&up, has_remote) {
            (Some(up_sha), _) if !head.is_empty() => {
                let a = count(repo, &format!("{up_sha}..{head}"));
                let b_ = count(repo, &format!("{head}..{up_sha}"));
                (a > 0 && b_ > 0, Some(a), Some(b_))
            }
            // 没查过远端：给 null（不知道），不给 0（一样多）
            _ => (false, None, None),
        };
        if let Some(o) = b.as_object_mut() {
            o.insert("diverged".to_string(), json!(diverged));
            o.insert("ahead".to_string(), ahead.map(|n| json!(n)).unwrap_or(Value::Null));
            o.insert("behind".to_string(), behind.map(|n| json!(n)).unwrap_or(Value::Null));
        }
    }
    has_remote
}

fn count(repo: &Path, range: &str) -> i64 {
    git::git(repo, &[a("rev-list"), a("--count"), range.to_string()])
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0)
}

/// 给每个提交标 `state`：`"both" | "local" | "remote"`。
///
/// ⚠️ **没查过远端时不能标「仅本地」**（老大定的，2026-12-09）：
/// `has_remote == false` ⇒ 所有提交统一 `"local"`，不区分。
/// 只有确认过远端引用存在，才分三档：
///   · `both`   远端和本地分支都能到
///   · `local`  只有本地分支能到
///   · `remote` 只有远端跟踪引用能到（别人推上去、本地还没 pull）
pub fn augment_commit_states(repo: &Path, commits: &mut [Value]) -> bool {
    let snap = remote_snapshot(repo);
    let has_remote = snap.has_remote_refs;
    let remote_set: HashSet<String> = if has_remote {
        git::git(repo, &[a("rev-list"), a("--remotes")])
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    } else {
        HashSet::new()
    };
    let local_set: HashSet<String> = if has_remote {
        git::git(repo, &[a("rev-list"), a("--branches")])
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    } else {
        HashSet::new()
    };

    for c in commits.iter_mut() {
        let sha = c.get("sha").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let state = if !has_remote {
            // 没查过远端：一律 local，不暗示「远端没有」
            "local"
        } else {
            match (local_set.contains(&sha), remote_set.contains(&sha)) {
                (true, true) => "both",
                (true, false) => "local",
                (false, true) => "remote",
                // 两边都没有：连不上任何分支（悬空/被 reset 掉的旧提交）—— 保守给 local
                (false, false) => "local",
            }
        };
        if let Some(o) = c.as_object_mut() {
            o.insert("state".to_string(), json!(state));
        }
    }
    has_remote
}

/// 把 `git log --all` 之外的「只在远端的提交」补进来。
///
/// ⚠️ 实测：`--all` **已经包含 `refs/remotes`**，所以「只在远端」的提交本来就会画出来。
/// 这里不做额外拼接（不硬造数据），只把本地没有分支指向的远端提交标成 `remote`。
pub fn remote_only_shas(repo: &Path) -> HashSet<String> {
    let snap = remote_snapshot(repo);
    if !snap.has_remote_refs {
        return HashSet::new();
    }
    let remote: HashSet<String> = git::git(repo, &[a("rev-list"), a("--remotes")])
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let local: HashSet<String> = git::git(repo, &[a("rev-list"), a("--branches")])
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    remote.difference(&local).cloned().collect()
}

// ---------------------------------------------------------------- 丢弃 / 搁置 / 退回

/// 校验 `stash@{N}` 引用格式，挡住以 `-` 开头或含非法字符的参数注入。
fn valid_stash_ref(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("stash@{") else {
        return false;
    };
    let Some(num) = rest.strip_suffix('}') else {
        return false;
    };
    !num.is_empty() && num.chars().all(|c| c.is_ascii_digit())
}

/// 按文件丢弃工作区未提交改动（《节点专项说明》第 3 节）。
///
/// 约束：
///   · 不默认全丢：`paths` 为空直接报错；每个路径必须经 `safe_relpath` 校验；
///   · 丢弃后仍有未提交改动时保留未提交节点，已提交历史不动；
///   · 未跟踪文件直接删除；已跟踪文件按 HEAD 还原工作区与暂存区（空仓则取消暂存并删除）。
pub fn discard_paths(repo: &Path, paths: &[String]) -> Result<Value, String> {
    let in_progress = conflict_operation_kind(repo);
    if !in_progress.is_empty() {
        return Err("conflict-pending\u{1f}当前有未完成的冲突，请先解决或取消后再丢弃改动".to_string());
    }
    if paths.is_empty() {
        return Err("要 paths（至少要勾一个要丢弃的文件）—— 不默认全丢".to_string());
    }
    let mut rel: Vec<String> = Vec::new();
    for p in paths {
        let r = safe_relpath(repo, p)?;
        if !rel.contains(&r) {
            rel.push(r);
        }
    }

    let untracked_vec = untracked_among(repo, &rel)?;
    let untracked_set: HashSet<String> = untracked_vec.iter().cloned().collect();
    let tracked: Vec<String> = rel
        .iter()
        .filter(|p| !untracked_set.contains(*p))
        .cloned()
        .collect();

    let has_head = resolve_commit(repo, "HEAD").is_ok();
    if !tracked.is_empty() {
        if has_head {
            // 区分「HEAD 里已有」与「仅暂存新增（HEAD 里不存在）」：
            // 对 staged-new 文件直接跑 `git checkout HEAD --` 会报错，需改走 `git rm -f -r --`。
            let mut ls_args = vec![a("ls-tree"), a("-r"), a("--name-only"), a("HEAD"), a("--")];
            ls_args.extend(tracked.iter().cloned());
            let head_raw = git::git(repo, &ls_args).unwrap_or_default();
            let in_head_set: HashSet<String> = head_raw
                .lines()
                .map(|l| l.trim().replace('\\', "/"))
                .filter(|l| !l.is_empty())
                .collect();
            let mut in_head: Vec<String> = Vec::new();
            let mut staged_new: Vec<String> = Vec::new();
            for p in &tracked {
                let norm = p.replace('\\', "/");
                if in_head_set.contains(&norm) {
                    in_head.push(p.clone());
                } else {
                    staged_new.push(p.clone());
                }
            }
            if !in_head.is_empty() {
                let mut args = vec![a("checkout"), a("HEAD"), a("--")];
                args.extend(in_head);
                run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS)?;
            }
            if !staged_new.is_empty() {
                let mut args = vec![a("rm"), a("-f"), a("-r"), a("--")];
                args.extend(staged_new);
                run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS)?;
            }
        } else {
            let mut args = vec![a("rm"), a("-f"), a("-r"), a("--")];
            args.extend(tracked.iter().cloned());
            run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS)?;
        }
    }

    for p in &untracked_vec {
        let full = repo.join(p);
        if full.is_dir() {
            std::fs::remove_dir_all(&full).map_err(|e| format!("删除未跟踪目录失败（{p}）：{e}"))?;
        } else if full.exists() {
            std::fs::remove_file(&full).map_err(|e| format!("删除未跟踪文件失败（{p}）：{e}"))?;
        }
    }

    let st = git::status(repo).unwrap_or_else(|_| json!({ "dirty": false }));
    Ok(json!({
        "discarded": rel,
        "remainingDirty": st["dirty"].as_bool().unwrap_or(false),
    }))
}

/// 临时搁置当前工作区改动（含未跟踪文件 `git stash push -u`）。
pub fn stash_push(repo: &Path, message: Option<&str>) -> Result<Value, String> {
    let in_progress = conflict_operation_kind(repo);
    if !in_progress.is_empty() {
        return Err(format!(
            "conflict-pending\u{1f}当前有未完成的{}冲突，请先解决或取消后再搁置",
            if in_progress == "cherry-pick" { "复制" } else { "合并" }
        ));
    }
    if resolve_commit(repo, "HEAD").is_err() {
        return Err("空仓库尚无首次提交，无法临时搁置改动".to_string());
    }
    if !is_dirty(repo)? {
        return Err("工作区没有可搁置的未提交改动".to_string());
    }

    let branch = current_branch(repo).unwrap_or_default();
    let msg = message
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            if branch.is_empty() {
                "UC 临时搁置".to_string()
            } else {
                format!("UC 临时搁置（{branch}）")
            }
        });

    let out = run_with_timeout(
        repo,
        &[a("stash"), a("push"), a("-u"), a("-m"), msg],
        WRITE_TIMEOUT_SECS,
    )?;
    if out.contains("No local changes to save") {
        return Err("工作区没有可搁置的未提交改动".to_string());
    }

    let stashes = git::list_stashes(repo);
    Ok(json!({
        "stashed": true,
        "branch": branch,
        "stashCount": stashes.len(),
        "stashes": stashes,
    }))
}

/// 恢复临时搁置的改动（`git stash pop`）。
pub fn stash_pop(repo: &Path, stash_ref: Option<&str>) -> Result<Value, String> {
    let in_progress = conflict_operation_kind(repo);
    if !in_progress.is_empty() {
        return Err("conflict-pending\u{1f}当前有未完成的冲突，请先处理后再恢复搁置".to_string());
    }
    let stashes_before = git::list_stashes(repo);
    if stashes_before.is_empty() {
        return Err("当前仓库没有可恢复的临时搁置".to_string());
    }

    let mut args = vec![a("stash"), a("pop")];
    if let Some(r) = stash_ref.map(str::trim).filter(|s| !s.is_empty()) {
        if !valid_stash_ref(r) {
            return Err(format!("搁置引用不合法：{r}"));
        }
        args.push(r.to_string());
    }

    if let Err(e) = run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS) {
        let low = e.to_lowercase();
        if low.contains("conflict") || low.contains("merge") {
            return Err(format!("stash-conflict\u{1f}恢复搁置时出现冲突，请先检查工作区：{e}"));
        }
        return Err(e);
    }

    let branch = current_branch(repo).unwrap_or_default();
    let stashes = git::list_stashes(repo);
    Ok(json!({
        "restored": true,
        "branch": branch,
        "stashCount": stashes.len(),
        "stashes": stashes,
    }))
}

/// 退回到指定历史提交（《节点专项说明》第 3 节）。
///
/// 明确区分两种模式：
///   · `revert`（生成新提交）：保留全部已有历史，在当前分支末端用 `git commit-tree <target>^{tree} -p HEAD`
///     生成一笔与目标提交内容完全一致的新提交并记录署名；
///   · `reset`（恢复当时提交）：直接将当前分支指针移回目标提交（`git reset --hard <target>`）。
///
/// 两种模式均要求工作区干净且无未完成冲突，绝不悄悄丢弃未提交改动。
pub fn rollback_to_commit(
    repo: &Path,
    target_sha: &str,
    mode: &str,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<Value, String> {
    let in_progress = conflict_operation_kind(repo);
    if !in_progress.is_empty() {
        return Err("conflict-pending\u{1f}当前有未完成的冲突，请先完成或取消后再退回".to_string());
    }
    if is_dirty(repo)? {
        return Err("dirty-worktree\u{1f}当前有未提交改动，请先提交、搁置或丢弃后再退回".to_string());
    }
    let branch = current_branch(repo)?;
    if branch.is_empty() {
        return Err("当前是 detached HEAD，先切到分支再执行退回".to_string());
    }
    let sha_trimmed = target_sha.trim();
    if !is_sha(sha_trimmed) {
        return Err(format!("不是合法的提交号：{target_sha}"));
    }
    let target = resolve_commit(repo, sha_trimmed)?;
    let head = resolve_commit(repo, "HEAD")?;
    if target == head {
        return Err("当前分支已经停在这次提交上，无需退回".to_string());
    }
    let target_short: String = target.chars().take(7).collect();

    match mode {
        "revert" => {
            let msg = format!("退回到 {target_short}（保留历史）");
            let new_sha = run_with_timeout(
                repo,
                &[
                    a("commit-tree"),
                    format!("{target}^{{tree}}"),
                    a("-p"),
                    head.clone(),
                    a("-m"),
                    msg.clone(),
                ],
                WRITE_TIMEOUT_SECS,
            )?
            .trim()
            .to_string();
            if !is_sha(&new_sha) {
                return Err(format!("生成退回提交失败：{new_sha}"));
            }
            run_with_timeout(repo, &[a("reset"), a("--hard"), new_sha.clone()], WRITE_TIMEOUT_SECS)?;
            let short = git::git(repo, &[a("rev-parse"), a("--short"), a("HEAD")])
                .unwrap_or_else(|_| new_sha.chars().take(7).collect());
            let rec = attribution::commit_record(
                &repo.to_string_lossy(),
                agent_id,
                agent_name,
                &new_sha,
                &branch,
                &msg,
            );
            attribution::append_for_repo(
                attr_dir,
                &repo.to_string_lossy(),
                &attribution::attach_account(rec.clone(), &gh::current_login_cached()),
            )?;
            Ok(json!({
                "mode": "revert",
                "branch": branch,
                "before": head,
                "after": new_sha,
                "short": short,
                "target": target,
                "attribution": rec,
            }))
        }
        "reset" => {
            run_with_timeout(repo, &[a("reset"), a("--hard"), target.clone()], WRITE_TIMEOUT_SECS)?;
            Ok(json!({
                "mode": "reset",
                "branch": branch,
                "before": head,
                "after": target,
                "short": target_short,
                "target": target,
            }))
        }
        other => Err(format!("不支持的退回模式：{other}（请选 revert 或 reset）")),
    }
}

// ================================================================ Worktree（Office v2）
//
// 口径（对齐 Office v2 P0 定稿）：
//   · 列表只读 `git worktree list --porcelain`，不碰工作区；
//   · 新建只接受**绝对路径**，且不得落在 UC 数据目录、已有 worktree 内部或主工作树内部；
//   · 移除**绝不静默强删**：dirty 一律先拒（dirty-worktree），要删必须显式 `force:true`；
//   · locked 的 worktree 拒绝移除（locked-worktree），不替用户解锁；
//   · 不删分支、不动主工作树；写操作记本地署名（attribution::op_record），不改 git author。

fn normalize_wt_path_str(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s
        .strip_prefix("//?/UNC/")
        .map(|rest| format!("//{rest}"))
        .or_else(|| s.strip_prefix("//?/").map(String::from))
        .unwrap_or(s);
    let s = s.trim_end_matches('/').to_string();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

/// 把 worktree 路径规范成便于比较的键：绝对化、去尾分隔符、统一 `/`、Windows 小写。
fn wt_path_key(p: &Path) -> String {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let canon = abs.canonicalize().unwrap_or(abs);
    normalize_wt_path_str(&canon)
}

/// 剥离 Windows `\\?\` 扩展前缀，便于传给 git CLI 保持可读路径。
fn strip_win_verbatim(p: &Path) -> std::path::PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        std::path::PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(rest)
    } else {
        p.to_path_buf()
    }
}

/// 严格解析新建 worktree 的物理目标路径：
/// - 必须绝对路径，拒绝 UNC/扩展前缀和 `.`/`..`/空末级组件；
/// - 直接父目录必须已存在且是目录，对其 `canonicalize()` 消除 junction/符号链接/点段/8.3 别名；
/// - 返回 `(物理目标路径, 规范化比较键, 规范化父目录)`。
fn resolve_new_worktree_dest(dest: &Path) -> Result<(std::path::PathBuf, String, std::path::PathBuf), String> {
    if dest.as_os_str().is_empty() {
        return Err("bad-args\u{1f}要 path（新 worktree 的绝对路径）".to_string());
    }
    if !dest.is_absolute() {
        return Err("bad-args\u{1f}worktree 路径必须是绝对路径".to_string());
    }
    let raw_s = dest.to_string_lossy();
    if raw_s.starts_with(r"\\") || raw_s.starts_with("//") {
        return Err("bad-args\u{1f}worktree 路径不支持 UNC 或扩展路径前缀".to_string());
    }
    // 校验末级组件必须是普通目录名（不能是 . / .. / 根目录）
    let mut comps = dest.components();
    let Some(last) = comps.next_back() else {
        return Err("bad-args\u{1f}无效的 worktree 路径".to_string());
    };
    let leaf = match last {
        std::path::Component::Normal(name) => {
            let n = name.to_string_lossy();
            let trimmed_end = n.trim_end_matches(|c| c == '.' || c == ' ');
            if n.trim().is_empty()
                || n == "."
                || n == ".."
                || n != trimmed_end
                || trimmed_end.eq_ignore_ascii_case(".git")
            {
                return Err(format!("bad-args\u{1f}不合法的 worktree 目录名：{n}"));
            }
            name.to_os_string()
        }
        _ => return Err("bad-args\u{1f}worktree 路径末级必须是普通目录名".to_string()),
    };
    let Some(parent) = dest.parent() else {
        return Err("bad-args\u{1f}worktree 路径缺少父目录".to_string());
    };
    if !parent.exists() || !parent.is_dir() {
        return Err(format!(
            "bad-args\u{1f}目标父目录不存在（不会自动创建中间目录）：{}",
            parent.display()
        ));
    }
    let canon_parent = parent
        .canonicalize()
        .map_err(|e| format!("bad-args\u{1f}无法解析父目录真实路径：{e}"))?;
    let clean_parent = strip_win_verbatim(&canon_parent);
    let clean_parent_s = clean_parent.to_string_lossy();
    if clean_parent_s.starts_with(r"\\") || clean_parent_s.starts_with("//") {
        return Err("bad-args\u{1f}父目录真实路径解析到了 UNC 路径，已拒绝".to_string());
    }
    let clean_dest = clean_parent.join(&leaf);
    let key = normalize_wt_path_str(&clean_dest);
    Ok((clean_dest, key, clean_parent))
}

fn path_key_inside(child_key: &str, ancestor_key: &str) -> bool {
    !ancestor_key.is_empty()
        && (child_key == ancestor_key || child_key.starts_with(&format!("{ancestor_key}/")))
}

/// 解析 `git worktree list --porcelain` 的输出为对象数组。
///
/// 每条记录是一组 `key value` 行，空行分隔；`branch refs/heads/x` 归一成 `branch: "x"`。
fn parse_worktree_porcelain(raw: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut cur: Option<serde_json::Map<String, Value>> = None;
    let flush = |out: &mut Vec<Value>, cur: &mut Option<serde_json::Map<String, Value>>| {
        if let Some(m) = cur.take() {
            out.push(Value::Object(m));
        }
    };
    for line in raw.lines() {
        let t = line.trim_end_matches('\r');
        if t.is_empty() {
            flush(&mut out, &mut cur);
            continue;
        }
        // `locked` / `prunable` / `detached` / `bare` 可能是没有值的裸行
        let (k, v) = t.split_once(' ').unwrap_or((t, ""));
        let m = cur.get_or_insert_with(serde_json::Map::new);
        match k {
            "worktree" => {
                m.insert("path".into(), json!(v));
            }
            "HEAD" => {
                m.insert("sha".into(), json!(v));
            }
            "branch" => {
                let name = v.strip_prefix("refs/heads/").unwrap_or(v);
                m.insert("branch".into(), json!(name));
            }
            "detached" => {
                m.insert("detached".into(), json!(true));
            }
            "bare" => {
                m.insert("bare".into(), json!(true));
            }
            "locked" => {
                m.insert("locked".into(), json!(if v.trim().is_empty() { "locked" } else { v }));
            }
            "prunable" => {
                m.insert("prunable".into(), json!(if v.trim().is_empty() { "prunable" } else { v }));
            }
            _ => {}
        }
    }
    flush(&mut out, &mut cur);
    out
}

/// 列出仓库的全部 worktree（含主工作树）。第一项恒为主工作树。
pub fn worktree_list(repo: &Path) -> Result<Value, String> {
    let raw = git::git(repo, &[a("worktree"), a("list"), a("--porcelain")])?;
    let mut items = parse_worktree_porcelain(&raw);
    let repo_key = wt_path_key(repo);
    for (i, it) in items.iter_mut().enumerate() {
        if let Some(m) = it.as_object_mut() {
            let is_main = i == 0;
            m.insert("main".into(), json!(is_main));
            let p = m.get("path").and_then(|v| v.as_str()).unwrap_or("");
            m.insert("current".into(), json!(wt_path_key(Path::new(p)) == repo_key));
            m.insert("locked".into(), json!(m.contains_key("locked")));
            m.insert("prunable".into(), json!(m.contains_key("prunable")));
            m.entry("detached").or_insert(json!(false));
            m.entry("bare").or_insert(json!(false));
        }
    }
    Ok(json!({ "repo": repo.to_string_lossy(), "worktrees": items, "count": items.len() }))
}

/// 新建 worktree。
///
/// - `dest` 必须是绝对路径，且不得在 UC 数据目录（`guard`）、任何已有 worktree 内部、主工作树内部；
/// - `branch` 给新分支名（`-b`）；已存在分支想检出则传 `branch` + `from_sha` 为空且 `reuse=true` 不在此实现——
///   统一口径：始终 `-b <branch> <base>`，base 缺省 HEAD；分支已存在时由 git 明确报错，不偷偷复用；
/// - 不创建中间目录（父目录必须已存在且目标目录不存在或为空）。
pub fn worktree_add(
    repo: &Path,
    dest: &Path,
    branch: &str,
    from_sha: Option<&str>,
    guards: &[&Path],
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<Value, String> {
    let (clean_dest, dest_key, clean_parent) = resolve_new_worktree_dest(dest)?;
    check_branch_name(repo, branch)?;
    let base = match from_sha.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            if !is_sha(s) {
                return Err(format!("fromSha 不是合法的提交号：{s}"));
            }
            resolve_commit(repo, s)?
        }
        None => resolve_commit(repo, "HEAD").map_err(|_| "空仓库尚无首次提交，无法新建 worktree".to_string())?,
    };
    // 已有分支不许被 -b 覆盖：git 自己也会拒，这里先给清楚的中文原因。
    if ref_exists(repo, &format!("refs/heads/{}", branch.trim()))? {
        return Err(format!("分支已存在：{}（不覆盖已有分支，请换名或先删除）", branch.trim()));
    }

    // ① 不得落在 UC 自己的数据目录里（用解析完父目录真实物理路径后的键比对）
    for g in guards {
        let gk = wt_path_key(g);
        if path_key_inside(&dest_key, &gk) {
            return Err(format!(
                "forbidden-path\u{1f}worktree 不能建在 UC 自己的数据目录里：{}",
                g.display()
            ));
        }
    }
    // ② 不得落在仓库真实 git common-dir（.git）内部（解析失败直接拒绝，不依赖 git 自己兜底）
    let common_raw = git::git(repo, &[a("rev-parse"), a("--git-common-dir")])
        .map_err(|e| format!("forbidden-path\u{1f}无法解析仓库 git common-dir，已拒绝新建：{e}"))?;
    let common_trim = common_raw.trim();
    if common_trim.is_empty() {
        return Err("forbidden-path\u{1f}仓库 git common-dir 为空，已拒绝新建".to_string());
    }
    let common_p = Path::new(common_trim);
    let common_abs = if common_p.is_absolute() {
        common_p.to_path_buf()
    } else {
        repo.join(common_p)
    };
    let ck = wt_path_key(&common_abs);
    if path_key_inside(&dest_key, &ck) {
        return Err(format!(
            "forbidden-path\u{1f}worktree 不能建在 .git 目录内：{}",
            common_abs.display()
        ));
    }
    // ③ 不得嵌在任何已有 worktree（含主工作树）内部，也不得等于已有 worktree
    let existing = worktree_list(repo)?;
    let items = existing["worktrees"].as_array().cloned().unwrap_or_default();
    for it in &items {
        let p = it["path"].as_str().unwrap_or("");
        if p.is_empty() {
            continue;
        }
        let k = wt_path_key(Path::new(p));
        if path_key_inside(&dest_key, &k) {
            return Err(format!(
                "worktree-nested\u{1f}不能把 worktree 建在已有工作树内部或与它同路径：{p}"
            ));
        }
    }
    // ④ 不得嵌在其他任何 Git 仓库工作树内（向上检查规范化父链是否存在 .git）
    for anc in clean_parent.ancestors() {
        if anc.join(".git").exists() {
            return Err(format!(
                "worktree-nested\u{1f}不能把 worktree 建在其他 Git 仓库内部：{}",
                anc.display()
            ));
        }
    }
    // ⑤ 目标目录必须不存在（不覆盖任何文件）
    if clean_dest.exists() {
        let empty = clean_dest
            .read_dir()
            .map(|mut d| d.next().is_none())
            .unwrap_or(false);
        if !empty {
            return Err(format!("bad-args\u{1f}目标目录已存在且非空：{}", clean_dest.display()));
        }
        return Err(format!("bad-args\u{1f}目标目录已存在：{}", clean_dest.display()));
    }

    let dest_arg = clean_dest.to_string_lossy().to_string();
    let args = vec![
        a("worktree"),
        a("add"),
        a("-b"),
        branch.trim().to_string(),
        dest_arg.clone(),
        base.clone(),
    ];
    run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS)?;

    let rec = attribution::op_record(
        "worktree-add",
        &repo.to_string_lossy(),
        agent_id,
        agent_name,
        branch.trim(),
        json!({ "path": dest_arg, "fromSha": base }),
    );
    let attr_error = attribution::append_for_repo(
        attr_dir,
        &repo.to_string_lossy(),
        &attribution::attach_account(rec.clone(), &gh::current_login_cached()),
    )
    .err();

    Ok(json!({
        "path": dest_arg,
        "branch": branch.trim(),
        "fromSha": base,
        "attribution": rec,
        "attributionError": attr_error,
    }))
}

/// 移除一个 worktree（不删分支、不动主工作树）。
///
/// - 主工作树 → `forbidden-path`；
/// - locked → `locked-worktree`（不替用户解锁）；
/// - dirty → `dirty-worktree`；只有显式 `force:true` 才 `--force`；
/// - 不存在 → `not-found`。
pub fn worktree_remove(
    repo: &Path,
    dest: &Path,
    force: bool,
    agent_id: &str,
    agent_name: &str,
    attr_dir: &Path,
) -> Result<Value, String> {
    if dest.as_os_str().is_empty() {
        return Err("bad-args\u{1f}要 path（要移除的 worktree 路径）".to_string());
    }
    if !dest.is_absolute() {
        return Err("bad-args\u{1f}worktree 路径必须是绝对路径".to_string());
    }
    let listed = worktree_list(repo)?;
    let items = listed["worktrees"].as_array().cloned().unwrap_or_default();
    let dest_key = wt_path_key(dest);
    let found = items
        .iter()
        .find(|it| it["path"].as_str().map(|p| wt_path_key(Path::new(p)) == dest_key).unwrap_or(false));
    let Some(item) = found else {
        return Err(format!("not-found\u{1f}仓库里没有这个 worktree：{}", dest.display()));
    };
    if item["main"].as_bool() == Some(true) {
        return Err("forbidden-path\u{1f}不能移除主工作树".to_string());
    }
    if item["locked"].as_bool() == Some(true) {
        return Err("locked-worktree\u{1f}这个 worktree 被锁定了，先解锁再移除".to_string());
    }
    let wt_path = std::path::PathBuf::from(item["path"].as_str().unwrap_or(""));
    if wt_path.exists() && is_dirty(&wt_path)? {
        if !force {
            return Err(
                "dirty-worktree\u{1f}这个 worktree 有未提交改动，先提交或自己处理好再移除（显式 force 才会强删）"
                    .to_string(),
            );
        }
    }
    let mut args = vec![a("worktree"), a("remove")];
    if force {
        args.push(a("--force"));
    }
    args.push(wt_path.to_string_lossy().to_string());
    run_with_timeout(repo, &args, WRITE_TIMEOUT_SECS)?;

    let branch = item["branch"].as_str().unwrap_or("").to_string();
    let rec = attribution::op_record(
        "worktree-remove",
        &repo.to_string_lossy(),
        agent_id,
        agent_name,
        &branch,
        json!({ "path": wt_path.to_string_lossy(), "forced": force, "sha": item["sha"] }),
    );
    let attr_error = attribution::append_for_repo(
        attr_dir,
        &repo.to_string_lossy(),
        &attribution::attach_account(rec.clone(), &gh::current_login_cached()),
    )
    .err();

    Ok(json!({
        "removed": true,
        "path": wt_path.to_string_lossy(),
        "branch": branch,
        "forced": force,
        "attribution": rec,
        "attributionError": attr_error,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_helper_is_scoped_and_handles_bundled_paths() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let tmp = tempfile::tempdir().unwrap();
        let gh = tmp.path().join("UC 测试 ' $dir").join("gh");
        std::fs::create_dir(gh.parent().unwrap()).unwrap();
        std::fs::write(
            &gh,
            br#"#!/bin/sh
test "$*" = "auth git-credential get" || exit 1
test "$GH_PROMPT_DISABLED" = 1 && test -z "$MEM3_TOKEN" || exit 1
echo called > "$MARKER"
echo username=demo
echo password=synthetic
"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let marker = tmp.path().join("called");
        let config = tmp.path().join("empty.gitconfig");
        std::fs::write(&config, "").unwrap();
        // 只使用临时目录、空配置和合成助手，全程不连接远端。
        for (url, expected) in [
            ("https://github.com/demo/project.git", true),
            ("https://github.com.example.invalid/demo/project.git", false),
            ("http://github.com/demo/project.git", false),
        ] {
            let mut cmd = Command::new(git::resolve_git_bin());
            cmd.current_dir(tmp.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &config)
                .env("GIT_CONFIG_COUNT", "0")
                .env_remove("GIT_CONFIG_PARAMETERS")
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("MEM3_TOKEN", "must-be-removed")
                .env("MARKER", &marker)
                .args(["-c", "credential.helper="]);
            github_credentials(&mut cmd, gh.to_str().unwrap());
            let mut child = cmd
                .args(["credential", "fill"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            writeln!(child.stdin.take().unwrap(), "url={url}\n").unwrap();
            let out = child.wait_with_output().unwrap();
            assert_eq!(
                out.status.success(),
                expected,
                "{url}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(marker.exists(), expected, "{url}");
            if expected {
                std::fs::remove_file(&marker).unwrap();
            }
        }
    }

    /// 克隆地址白名单：远端放行，本地/UNC/怪协议一律拒。
    #[test]
    fn clone_url_whitelist_rejects_local_and_unc() {
        for good in [
            "https://github.com/hyr980/uc.git",
            "HTTPS://github.com/hyr980/uc.git",
            "http://127.0.0.1:8080/x.git",
            "ssh://git@github.com/hyr980/uc.git",
            "git://example.com/repo.git",
            "git@github.com:hyr980/uc.git",
        ] {
            assert!(check_clone_url(good).is_ok(), "应该放行：{good}");
        }
        for bad in [
            r"\\server\share\repo",
            "//server/share/repo",
            "file:///D:/repos/x",
            "file://server/share/x",
            "ext::sh -c whoami",
            r"D:\repos\x",
            "D:/repos/x",
            "./local-repo",
            "../up",
            "https://",
            "user@:repo",
        ] {
            let e = check_clone_url(bad).unwrap_err();
            assert!(!e.is_empty(), "应该拒：{bad}");
        }
    }

    /// clone 的入参闸门在真正动磁盘之前就拦住：UNC 不会走到 git。
    #[test]
    fn clone_repo_refuses_unc_before_running_git() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        let e = clone_repo(r"\\server\share\repo", &dest).unwrap_err();
        assert!(e.contains("UNC"), "{e}");
        assert!(!dest.exists(), "被拒的克隆不该建目录");
    }

    /// 空目录能建；建完没有提交、没有远端（不做首提、不接远端）。
    #[test]
    fn init_in_empty_dir_creates_repo_without_commit_or_remote() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("fresh");
        std::fs::create_dir_all(&dest).unwrap();

        let out = init_repo(&dest).unwrap();
        assert_eq!(out["initialized"], true);
        assert!(dest.join(".git").exists(), "应该建出 .git");

        // 没提交：HEAD 指向的分支还不存在任何提交
        let commits = git::git(&dest, &[a("rev-list"), a("--all")]).unwrap_or_default();
        assert!(commits.trim().is_empty(), "新建库不该有任何提交：{commits}");
        // 没远端
        let remotes = git::git(&dest, &[a("remote")]).unwrap_or_default();
        assert!(remotes.trim().is_empty(), "新建库不该有远端：{remotes}");
    }

    /// 非空目录一律拒 —— 不覆盖任何文件。
    #[test]
    fn init_refuses_non_empty_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("notempty");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("keep.txt"), "别覆盖我").unwrap();

        let e = init_repo(&dest).unwrap_err();
        assert!(e.contains("不是空的"), "{e}");
        // 文件一个字节都不能动
        assert_eq!(std::fs::read_to_string(dest.join("keep.txt")).unwrap(), "别覆盖我");
        assert!(!dest.join(".git").exists(), "被拒的目录不该留下 .git");
    }

    /// 已有仓库的目录 → 提示用「添加已有仓库」，不重新初始化。
    #[test]
    fn init_refuses_existing_repo_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("already");
        std::fs::create_dir_all(dest.join(".git")).unwrap();

        let e = init_repo(&dest).unwrap_err();
        assert!(e.contains("添加已有仓库"), "{e}");
    }

    /// 仓库内的子目录 → 拒（不给仓库里塞嵌套库）。
    #[test]
    fn init_refuses_path_inside_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let outer = tmp.path().join("outer");
        std::fs::create_dir_all(outer.join(".git")).unwrap();
        let inner = outer.join("sub").join("deep");
        std::fs::create_dir_all(&inner).unwrap();

        let e = init_repo(&inner).unwrap_err();
        assert!(e.contains("已经在 Git 仓库里"), "{e}");
        assert!(!inner.join(".git").exists(), "仓库内不该建出嵌套库");
    }

    /// 不存在的目录 → 不替用户建目录。
    #[test]
    fn init_refuses_missing_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("nope").join("deeper");
        let e = init_repo(&dest).unwrap_err();
        assert!(e.contains("目录不存在"), "{e}");
        assert!(!dest.exists(), "不该顺手把目录建出来");
    }

    /// 相对路径 / 空路径 → 拒。
    #[test]
    fn init_refuses_relative_and_empty() {
        assert!(init_repo(Path::new("relative/dir")).is_err());
        assert!(init_repo(Path::new("")).is_err());
    }

    /// 建在文件上 → 拒。
    #[test]
    fn init_refuses_file_path() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("a.txt");
        std::fs::write(&f, "x").unwrap();
        let e = init_repo(&f).unwrap_err();
        assert!(e.contains("不是目录"), "{e}");
    }

    /// rename / copy 的 name-status 解析：**旧路径在前、新路径在后**。
    ///
    /// 反判据（2026-12-10 复审抓到的真问题）：实现若把第一个路径当 new，
    /// path 与 oldPath 会整个颠倒 —— 下面断言会红。
    #[test]
    fn parse_name_status_rename_old_then_new() {
        let rows = parse_name_status("R100\told/a.txt\tnew/a.txt\nM\tb.txt\nC75\tsrc.txt\tcopy.txt\n");
        assert_eq!(rows.len(), 3);

        assert_eq!(rows[0]["status"], "R");
        assert_eq!(rows[0]["path"], "new/a.txt", "path 必须是新路径");
        assert_eq!(rows[0]["oldPath"], "old/a.txt", "oldPath 必须是旧路径");

        assert_eq!(rows[1]["path"], "b.txt");
        assert!(rows[1]["oldPath"].is_null(), "普通修改没有旧路径");

        assert_eq!(rows[2]["status"], "C");
        assert_eq!(rows[2]["path"], "copy.txt");
        assert_eq!(rows[2]["oldPath"], "src.txt");
    }

    fn setup_test_repo() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "init.defaultBranch=main", "-c", "user.name=测试", "-c", "user.email=t@local", "-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(p)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} 失败: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init"]);
        run(&["config", "user.name", "测试"]);
        run(&["config", "user.email", "t@local"]);
        run(&["config", "commit.gpgsign", "false"]);
        // ⚠️ 2026-12-11：本机 `git config --system core.autocrlf` 是 `true`，
        // checkout 出来的文本会被悄悄换成 CRLF，下面「读回来必须是 v1\n」的断言
        // 就随机器红。测试库自己钉死一次，不依赖机器全局配置。
        run(&["config", "core.autocrlf", "false"]);
        std::fs::write(p.join("a.txt"), "v1\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-m", "init"]);
        tmp
    }

    /// 丢弃改动应同时支持：已跟踪修改、已暂存新增（不在 HEAD 中）与未跟踪文件。
    #[test]
    fn commit_staged_paths_commits_only_index_keeps_worktree_and_other_staged() {
        let dir = std::env::temp_dir().join(format!(
            "uc-git-staged-only-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let attr_dir = dir.join(".attr");
        std::fs::create_dir_all(&attr_dir).unwrap();

        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(&dir)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).to_string()
        };

        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.com"]);
        std::fs::write(dir.join("scene.cs"), "base\n").unwrap();
        std::fs::write(dir.join("other.txt"), "orig\n").unwrap();
        run(&["add", "scene.cs", "other.txt"]);
        run(&["commit", "-m", "init"]);

        // 1. scene.cs 暂存 A，然后工作区追加 B（形成 MM）
        std::fs::write(dir.join("scene.cs"), "base\nA\n").unwrap();
        run(&["add", "scene.cs"]);
        std::fs::write(dir.join("scene.cs"), "base\nA\nB\n").unwrap();
        // 2. other.txt 暂存 C，本次不勾选它
        std::fs::write(dir.join("other.txt"), "orig\nC\n").unwrap();
        run(&["add", "other.txt"]);

        // 3. stagedOnly diff 预览只应看到 A，不含 B
        let diff = worktree_diff(&dir, "scene.cs", 64 * 1024, true).unwrap();
        let patch = diff["patch"].as_str().unwrap_or("");
        assert!(patch.contains("+A"), "staged diff should contain +A: {patch}");
        assert!(!patch.contains("+B"), "staged diff must not contain +B: {patch}");

        // 4. 仅提交 scene.cs 的已暂存内容
        let res = commit_staged_paths(
            &dir,
            &["scene.cs".to_string()],
            "commit staged A only",
            "boss",
            "老大",
            &attr_dir,
        )
        .unwrap();
        assert_eq!(res["stagedOnly"], json!(true));

        // 5. 验收：HEAD 里 scene.cs 只有 A、无 B；工作区仍有 B；other.txt 原暂存 C 纹丝不动
        let head_scene = run(&["show", "HEAD:scene.cs"]);
        assert_eq!(head_scene, "base\nA\n", "HEAD scene.cs must only contain staged A");
        let work_scene = std::fs::read_to_string(dir.join("scene.cs")).unwrap();
        assert_eq!(work_scene, "base\nA\nB\n", "worktree scene.cs must preserve unstaged B");
        let head_other = run(&["show", "HEAD:other.txt"]);
        assert_eq!(head_other, "orig\n", "unselected other.txt must not be committed");
        let index_other = run(&["show", ":other.txt"]);
        assert_eq!(index_other, "orig\nC\n", "unselected other.txt must keep staged C in index");
        let status = run(&["status", "--porcelain=v1"]);
        assert!(status.contains(" M scene.cs"), "scene.cs should remain unstaged M: {status}");
        assert!(status.contains("M  other.txt"), "other.txt should remain staged M: {status}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归测试：git mv 重命名（含空格与中文路径）+ 改名后继续编辑 + 未选暂存文件，
    /// 两种提交模式（stagedOnly 与 working）均须：新提交只有新名、旧名删除不残留、
    /// 工作区后续编辑保留、未选文件原暂存不动。
    #[test]
    fn commit_rename_handles_spaces_chinese_and_keeps_worktree_and_other_staged() {
        let tmp = setup_test_repo();
        let p = tmp.path();
        let attr = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "core.quotepath=false", "-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(p)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).to_string()
        };

        std::fs::create_dir_all(p.join("中文 目录")).unwrap();
        let old_rel = "中文 目录/scene 1.cs";
        let new_rel = "中文 目录/重命名 2.cs";
        std::fs::write(p.join(old_rel), "line1\nline2\nline3\n").unwrap();
        std::fs::write(p.join("other.txt"), "orig\n").unwrap();
        run(&["add", old_rel, "other.txt"]);
        run(&["commit", "-m", "add scene and other"]);

        // 1. git mv 重命名，并在工作区继续编辑新文件，同时暂存未选文件 other.txt
        run(&["mv", old_rel, new_rel]);
        std::fs::write(p.join(new_rel), "line1\nline2\nline3\nworktree_edit\n").unwrap();
        std::fs::write(p.join("other.txt"), "orig\nother_staged\n").unwrap();
        run(&["add", "other.txt"]);

        // 验证 status -z 正确识别 R 及含空格/中文的 oldPath / path
        let st = git::status(p).unwrap();
        let staged_arr = st["staged"].as_array().unwrap();
        let renamed_item = staged_arr
            .iter()
            .find(|x| x["path"] == new_rel)
            .expect("status 应识别重命名新路径");
        assert_eq!(renamed_item["status"], "R");
        assert_eq!(renamed_item["oldPath"], old_rel);

        // 2. stagedOnly 提交（只传新名，不传旧名）
        let res = commit_staged_paths(
            p,
            &[new_rel.to_string()],
            "staged rename",
            "boss",
            "老大",
            attr.path(),
        )
        .unwrap();
        assert_eq!(res["stagedOnly"], json!(true));

        // 3. 用 ls-tree、diff --cached、工作区 diff 核对
        let tree = run(&["ls-tree", "-r", "--name-only", "HEAD"]);
        assert!(tree.contains(new_rel), "HEAD 必须包含新名：{tree}");
        assert!(!tree.contains(old_rel), "HEAD 不得残留旧名：{tree}");
        let head_content = run(&["show", &format!("HEAD:{new_rel}")]);
        assert_eq!(head_content, "line1\nline2\nline3\n", "HEAD 新名应为暂存内容不含工作区后续编辑");

        let cached_names = run(&["diff", "--cached", "--name-only"]);
        assert!(!cached_names.contains(old_rel), "diff --cached 不得残留旧名删除：{cached_names}");
        assert!(!cached_names.contains(new_rel), "diff --cached 不得残留新名：{cached_names}");
        assert!(cached_names.contains("other.txt"), "未选 other.txt 应保持原暂存状态：{cached_names}");

        let work_diff = run(&["diff", "--", new_rel]);
        assert!(work_diff.contains("+worktree_edit"), "改名后继续编辑的内容应仍在工作区：{work_diff}");

        // 4. 再测 working 模式（commit_paths）的重命名：只传新名，旧名删除也须一并进入新提交
        let new_rel2 = "中文 目录/最终 3.cs";
        run(&["mv", new_rel, new_rel2]);
        commit_paths(
            p,
            &[new_rel2.to_string()],
            "working rename",
            "boss",
            "老大",
            attr.path(),
        )
        .unwrap();
        let tree2 = run(&["ls-tree", "-r", "--name-only", "HEAD"]);
        assert!(tree2.contains(new_rel2), "working 模式 HEAD 必须有新名：{tree2}");
        assert!(!tree2.contains(new_rel), "working 模式 HEAD 不得残留旧名：{tree2}");
    }

    /// 回归测试：C 复制场景绝不能删除原件。
    #[test]
    fn commit_copy_does_not_delete_original() {
        let tmp = setup_test_repo();
        let p = tmp.path();
        let attr = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(p)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).to_string()
        };

        let body = "same content line\n".repeat(40);
        std::fs::write(p.join("origin.txt"), &body).unwrap();
        run(&["add", "origin.txt"]);
        run(&["commit", "-m", "add origin"]);

        // 复制 origin.txt -> copy.txt 并暂存
        std::fs::write(p.join("copy.txt"), &body).unwrap();
        run(&["add", "copy.txt"]);

        commit_staged_paths(
            p,
            &["copy.txt".to_string()],
            "commit copy",
            "boss",
            "老大",
            attr.path(),
        )
        .unwrap();

        let tree = run(&["ls-tree", "-r", "--name-only", "HEAD"]);
        assert!(tree.contains("origin.txt"), "复制提交绝不能删除原件：{tree}");
        assert!(tree.contains("copy.txt"), "复制提交必须包含新副本：{tree}");
    }

    /// 回归测试：常规 git commit 经过 pre-commit hook；hook 拒绝时阻止写入且不改真实索引/工作区。
    #[test]
    fn commit_staged_respects_pre_commit_hook_without_mutating_real_index() {
        let tmp = setup_test_repo();
        let p = tmp.path();
        let attr = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(p)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).to_string()
        };

        let head_before = resolve_commit(p, "HEAD").unwrap();
        std::fs::write(p.join("a.txt"), "v1\nstaged\n").unwrap();
        run(&["add", "a.txt"]);
        std::fs::write(p.join("a.txt"), "v1\nstaged\nworktree\n").unwrap();

        // 写一个直接拒绝提交的 pre-commit hook
        let hook_path = p.join(".git").join("hooks").join("pre-commit");
        std::fs::write(&hook_path, "#!/bin/sh\necho 'hook blocked commit' >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&hook_path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&hook_path, perms).unwrap();
        }

        let err = commit_staged_paths(
            p,
            &["a.txt".to_string()],
            "should be blocked",
            "boss",
            "老大",
            attr.path(),
        )
        .unwrap_err();
        assert!(err.contains("hook blocked commit"), "应返回 pre-commit hook 报错：{err}");

        // 失败后 HEAD、真实索引、工作区都纹丝不动
        assert_eq!(resolve_commit(p, "HEAD").unwrap(), head_before);
        assert_eq!(run(&["show", ":a.txt"]), "v1\nstaged\n");
        assert_eq!(std::fs::read_to_string(p.join("a.txt")).unwrap(), "v1\nstaged\nworktree\n");
    }

    /// 回归测试：预览后暂存条目或 HEAD 变化时，快照校验必须拒绝提交并提示刷新。
    #[test]
    fn commit_staged_rejects_stale_snapshot_and_in_progress_merge() {
        let tmp = setup_test_repo();
        let p = tmp.path();
        let attr = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(p)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).to_string()
        };

        std::fs::write(p.join("a.txt"), "v1\nsnap1\n").unwrap();
        run(&["add", "a.txt"]);
        let st = git::status(p).unwrap();
        let entry = &st["staged"][0];
        let snap = StagedCommitSnapshot {
            branch: st["branch"].as_str().unwrap().to_string(),
            head: st["head"].as_str().unwrap().to_string(),
            entries: vec![StagedEntryExpectation {
                path: entry["path"].as_str().unwrap().to_string(),
                status: entry["status"].as_str().unwrap().to_string(),
                old_path: entry["oldPath"].as_str().map(|s| s.to_string()),
                mode: entry["mode"].as_str().unwrap().to_string(),
                blob: entry["blob"].as_str().unwrap().to_string(),
            }],
        };

        // 模拟预览之后外部又改了暂存内容
        std::fs::write(p.join("a.txt"), "v1\nsnap2_mutated\n").unwrap();
        run(&["add", "a.txt"]);

        let err = commit_staged_paths_checked(
            p,
            &["a.txt".to_string()],
            "stale attempt",
            "boss",
            "老大",
            attr.path(),
            Some(&snap),
        )
        .unwrap_err();
        assert!(err.starts_with("stale-snapshot\u{1f}"), "快照漂移必须报 stale-snapshot：{err}");

        // 模拟合并进行中（存在 MERGE_HEAD）：两种部分提交都必须阻止
        let head = resolve_commit(p, "HEAD").unwrap();
        std::fs::write(p.join(".git").join("MERGE_HEAD"), format!("{head}\n")).unwrap();
        let e1 = commit_staged_paths(p, &["a.txt".to_string()], "blocked", "boss", "老大", attr.path()).unwrap_err();
        assert!(e1.starts_with("conflict-pending\u{1f}"), "合并中必须阻止暂存提交：{e1}");
        let e2 = commit_paths(p, &["a.txt".to_string()], "blocked", "boss", "老大", attr.path()).unwrap_err();
        assert!(e2.starts_with("conflict-pending\u{1f}"), "合并中必须阻止工作区部分提交：{e2}");
    }

    /// 回归测试：存在多个 remote 同名分支（如历史残留的 devmedia/main 与真实上游 origin/main）时，
    /// augment_branches 必须按配置的真实上游（其次 origin）比对，绝不能误报分叉。
    #[test]
    fn augment_branches_prefers_configured_upstream_over_other_remotes() {
        let tmp = setup_test_repo();
        let p = tmp.path();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(p)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).to_string()
        };

        let base = resolve_commit(p, "HEAD").unwrap();
        // 在分叉提交上挂一个按字母排在 origin 前面的远端引用 refs/remotes/devmedia/main
        run(&["checkout", "-b", "stale-branch", &base]);
        std::fs::write(p.join("stale.txt"), "stale\n").unwrap();
        run(&["add", "stale.txt"]);
        run(&["commit", "-m", "stale commit"]);
        let stale_sha = resolve_commit(p, "HEAD").unwrap();
        run(&["update-ref", "refs/remotes/devmedia/main", &stale_sha]);

        // 切回 main 推进一笔，并把 origin/main 对齐到当前 main HEAD
        run(&["checkout", "main"]);
        std::fs::write(p.join("a.txt"), "v2\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-m", "advance main"]);
        let main_head = resolve_commit(p, "HEAD").unwrap();
        run(&["update-ref", "refs/remotes/origin/main", &main_head]);
        run(&["config", "branch.main.remote", "origin"]);
        run(&["config", "branch.main.merge", "refs/heads/main"]);

        let mut branches = vec![json!({
            "ref": "refs/heads/main",
            "name": "main",
            "head": main_head,
            "remote": false,
        })];
        let has_remote = augment_branches(p, &mut branches);
        assert!(has_remote);
        assert_eq!(branches[0]["diverged"], json!(false), "与 origin/main 一致不得误报分叉");
        assert_eq!(branches[0]["ahead"], json!(0));
        assert_eq!(branches[0]["behind"], json!(0));
    }

    #[test]
    fn discard_handles_modified_staged_new_and_untracked() {
        let tmp = setup_test_repo();
        let p = tmp.path();
        std::fs::write(p.join("a.txt"), "v2\n").unwrap();
        std::fs::write(p.join("staged_new.txt"), "new\n").unwrap();
        std::fs::write(p.join("untracked.txt"), "u\n").unwrap();
        let status = std::process::Command::new("git")
            .args(["add", "staged_new.txt"])
            .current_dir(p)
            .status()
            .unwrap();
        assert!(status.success());

        let res = discard_paths(
            p,
            &[
                "a.txt".to_string(),
                "staged_new.txt".to_string(),
                "untracked.txt".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(res["remainingDirty"], false);
        assert_eq!(std::fs::read_to_string(p.join("a.txt")).unwrap(), "v1\n");
        assert!(!p.join("staged_new.txt").exists());
        assert!(!p.join("untracked.txt").exists());
    }

    /// 临时搁置（含未跟踪文件）与恢复往返。
    #[test]
    fn stash_push_and_pop_roundtrip() {
        let tmp = setup_test_repo();
        let p = tmp.path();
        std::fs::write(p.join("a.txt"), "wip\n").unwrap();
        std::fs::write(p.join("extra.txt"), "untracked\n").unwrap();

        let pushed = stash_push(p, Some("test stash")).unwrap();
        assert_eq!(pushed["stashed"], true);
        assert_eq!(pushed["stashCount"], 1);
        assert_eq!(std::fs::read_to_string(p.join("a.txt")).unwrap(), "v1\n");
        assert!(!p.join("extra.txt").exists());

        let popped = stash_pop(p, Some("stash@{0}")).unwrap();
        assert_eq!(popped["restored"], true);
        assert_eq!(popped["stashCount"], 0);
        assert_eq!(std::fs::read_to_string(p.join("a.txt")).unwrap(), "wip\n");
        assert!(p.join("extra.txt").exists());
    }

    /// 回滚两种模式：revert 生成新提交并保留历史，reset 直接移动分支指针。
    #[test]
    fn rollback_revert_and_reset_modes() {
        let tmp = setup_test_repo();
        let p = tmp.path();
        let attr = tempfile::tempdir().unwrap();
        let first_sha = resolve_commit(p, "HEAD").unwrap();

        std::fs::write(p.join("a.txt"), "v2\n").unwrap();
        let out = std::process::Command::new("git")
            .args(["-c", "commit.gpgsign=false", "commit", "-am", "second"])
            .current_dir(p)
            .output()
            .unwrap();
        assert!(out.status.success());
        let second_sha = resolve_commit(p, "HEAD").unwrap();
        assert_ne!(first_sha, second_sha);

        // revert 模式：内容回到 v1，但 HEAD 是新提交且父提交仍为 second_sha
        let rev = rollback_to_commit(p, &first_sha, "revert", "boss", "老大", attr.path()).unwrap();
        assert_eq!(rev["mode"], "revert");
        assert_eq!(std::fs::read_to_string(p.join("a.txt")).unwrap(), "v1\n");
        let after_rev = resolve_commit(p, "HEAD").unwrap();
        assert_ne!(after_rev, first_sha);
        assert_ne!(after_rev, second_sha);

        // reset 模式：指针直接回到 first_sha
        let rst = rollback_to_commit(p, &first_sha, "reset", "boss", "老大", attr.path()).unwrap();
        assert_eq!(rst["mode"], "reset");
        assert_eq!(resolve_commit(p, "HEAD").unwrap(), first_sha);
    }

    /// worktree 列表 / 新建 / 移除往返 + 本地署名；不删分支。
    #[test]
    fn worktree_add_list_remove_roundtrip() {
        let tmp = setup_test_repo();
        let p = tmp.path();
        let attr = tempfile::tempdir().unwrap();
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let wt = p.parent().unwrap().join(format!("uc-wt-a-{uniq}"));
        let wt2 = p.parent().unwrap().join(format!("uc-wt-b-{uniq}"));

        let listed0 = worktree_list(p).unwrap();
        assert_eq!(listed0["count"], 1);
        assert_eq!(listed0["worktrees"][0]["main"], true);
        assert_eq!(listed0["worktrees"][0]["current"], true);

        let added = worktree_add(p, &wt, "feat-wt", None, &[], "fish", "大肥鱼", attr.path()).unwrap();
        assert_eq!(added["branch"], "feat-wt");
        assert_eq!(added["attribution"]["kind"], "worktree-add");
        assert_eq!(added["attribution"]["agentId"], "fish");
        assert!(wt.join("a.txt").exists(), "worktree 应检出仓库内容");

        let listed1 = worktree_list(p).unwrap();
        assert_eq!(listed1["count"], 2);
        let feat = listed1["worktrees"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["branch"] == "feat-wt")
            .cloned()
            .expect("列表应含 feat-wt");
        assert_eq!(feat["main"], false);

        // 分支已存在 → 拒绝新建
        let e = worktree_add(p, &wt2, "feat-wt", None, &[], "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("分支已存在"), "{e}");

        // 移除：干净 worktree 直接可删；分支保留
        let removed = worktree_remove(p, &wt, false, "fish", "大肥鱼", attr.path()).unwrap();
        assert_eq!(removed["removed"], true);
        assert_eq!(removed["forced"], false);
        assert_eq!(removed["attribution"]["kind"], "worktree-remove");
        assert!(!wt.exists(), "worktree 目录应已删除");
        assert!(ref_exists(p, "refs/heads/feat-wt").unwrap(), "移除 worktree 不应删分支");
        assert_eq!(worktree_list(p).unwrap()["count"], 1);
    }

    /// 安全闸门：嵌套路径 / 相对路径 / UC 数据目录 / 主工作树 / dirty / locked 一律拒。
    #[test]
    fn worktree_safety_gates() {
        let tmp = setup_test_repo();
        let p = tmp.path();
        let attr = tempfile::tempdir().unwrap();
        let uniq = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let parent = p.parent().unwrap();

        // 相对路径
        let e = worktree_add(p, Path::new("rel-wt"), "feat-rel", None, &[], "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("绝对路径"), "{e}");
        assert!(!p.join("rel-wt").exists());

        // 主工作树内部（嵌套）
        let inside = p.join("nested-wt");
        let e = worktree_add(p, &inside, "feat-in", None, &[], "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("worktree-nested"), "{e}");
        assert!(!inside.exists());

        // UC 数据目录
        let guard = tempfile::tempdir().unwrap();
        let gpath = guard.path().join("wt-in-data");
        let e = worktree_add(p, &gpath, "feat-g", None, &[guard.path()], "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("forbidden-path"), "{e}");
        assert!(!gpath.exists());

        // 正常建一个
        let wt = parent.join(format!("uc-wt-safe-{uniq}"));
        worktree_add(p, &wt, "feat-safe", None, &[], "fish", "大肥鱼", attr.path()).unwrap();

        // 另一个 worktree 内部再建 → 拒
        let nested = wt.join("inner");
        let e = worktree_add(p, &nested, "feat-n2", None, &[], "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("worktree-nested"), "{e}");

        // 目标已存在（也是已有 worktree）→ 拒：先撞上嵌套/同路径闸门
        let e = worktree_add(p, &wt, "feat-dup", None, &[], "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("worktree-nested"), "{e}");
        // 目标已存在但不在任何 worktree 里 → 拒（不覆盖非空目录）
        let plain = parent.join(format!("uc-wt-plain-{uniq}"));
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(plain.join("keep.txt"), "x").unwrap();
        let e = worktree_add(p, &plain, "feat-plain", None, &[], "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("bad-args"), "{e}");
        assert!(!plain.join(".git").exists(), "被拒目录不该被改动");
        std::fs::remove_dir_all(&plain).unwrap();

        // 主工作树不能移除
        let e = worktree_remove(p, p, false, "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("主工作树"), "{e}");

        // 未登记路径 → not-found
        let e = worktree_remove(p, &parent.join("nope"), false, "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("not-found"), "{e}");

        // dirty：默认拒（dirty-worktree），force 才删
        std::fs::write(wt.join("untracked.txt"), "dirty\n").unwrap();
        let e = worktree_remove(p, &wt, false, "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("dirty-worktree"), "{e}");
        assert!(wt.exists(), "dirty 被拒后目录必须还在");
        let removed = worktree_remove(p, &wt, true, "fish", "大肥鱼", attr.path()).unwrap();
        assert_eq!(removed["forced"], true);
        assert!(!wt.exists());

        // locked：即便 force 也拒（不替用户解锁）
        let wtl = parent.join(format!("uc-wt-locked-{uniq}"));
        worktree_add(p, &wtl, "feat-locked", None, &[], "fish", "大肥鱼", attr.path()).unwrap();
        git::git(p, &[a("worktree"), a("lock"), wtl.to_string_lossy().to_string()]).unwrap();
        let e = worktree_remove(p, &wtl, true, "fish", "大肥鱼", attr.path()).unwrap_err();
        assert!(e.contains("locked-worktree"), "{e}");
        assert!(wtl.exists());
        git::git(p, &[a("worktree"), a("unlock"), wtl.to_string_lossy().to_string()]).unwrap();
        worktree_remove(p, &wtl, false, "fish", "大肥鱼", attr.path()).unwrap();
        assert!(!wtl.exists());
    }
}
