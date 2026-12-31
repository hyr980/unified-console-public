# 内置 Git 与 gh（发行包要带的东西）

> 定案 #4720 / #4759 / #4768③：UC 的 Git 板块**不依赖用户机器预装** Git 与 gh。
> 本文写「带什么、放哪、代码怎么找、怎么可重复地打出来、许可怎么记」。
> **二进制本身不进仓库**（`.gitignore` 排掉 `desktop/src-tauri/bin/`），由打包脚本按固定版本取官方资产放进去。

## 1. 需要两个可执行文件

| 文件 | 来源（官方） | 用途 |
| --- | --- | --- |
| MinGit（Git for Windows 官方最小发行包）（`cmd/git.exe` 等） | <https://git-scm.com/download/win> → GitHub Releases `git-for-windows/git` | 本地仓库一切读写（读提交图、提交、合并、推送） |
| `gh.exe` | <https://github.com/cli/cli/releases> | GitHub 侧：登录、仓库/搜索/PR/Issue、Star、Fork |

发行版本以 [git-gh-pins.json](../scripts/bundle/git-gh-pins.json) 为准：0.6.0 固定 `MinGit 2.56.1.windows.2` 与 `gh 2.106.1`，不追随未验证的「最新」。

⚠️ MinGit 不是单文件：须保留官方 ZIP 的目录结构；若需要缺失子命令，再评估完整 PortableGit。
gh 是单文件，直接放。

## 2. 代码怎么找（四档，安装包不靠 PATH）

`rust/crates/console-git/src/git.rs` 的 `resolve_git_bin` / `resolve_gh_bin`：

1. `CONSOLE_GIT_BIN` / `CONSOLE_GH_BIN`（显式指定，测试和特殊部署用）
2. `UC_BIN_DIR` / `CONSOLE_BIN_DIR` 下的 `git.exe` / `gh.exe`
3. **可执行文件旁边**的 `bin/` → `resources/bin/` → `resources/`（安装包自带的走这档，`bundled_bin`）
4. 兜底交给系统 `PATH`

⚠️ 第 3 档是 #4768③ 补的：双击安装后的 exe 没人给我们设 `UC_BIN_DIR`，
只认环境变量就等于「安装包带了也找不到」。

⚠️ 判断依据是「文件存在」，不是「能不能跑」；跑起来报错会如实返回给页面（`/api/version`、GitHub 状态里的 `gh-not-installed`）。

## 3. 可重复打包（固定版本 + 校验 + 许可 + 清单）

工具都在 `scripts/bundle/`：

```powershell
# ① 固定版本：读官方 release API，把 tag / 资产名 / 官方 URL / SHA256 写进 pins.json
pwsh scripts/bundle/bundle-git-gh.ps1 -Pin                 # 最新一版
pwsh scripts/bundle/bundle-git-gh.ps1 -Pin -GitTag v2.56.1.windows.2 -GhTag v2.106.1

# ② 校验打包逻辑本身（离线，不下载）
pwsh scripts/bundle/bundle-git-gh.ps1 -SelfTest

# ③ 按 pins 下载官方资产 → 校验 SHA256 → 解到暂存目录 → 生成 manifest
pwsh scripts/bundle/bundle-git-gh.ps1 -Yes

# ④ 离线组装（手里已有官方包时；仍校验 SHA256，不联网）
pwsh scripts/bundle/bundle-git-gh.ps1 -FromLocal <PortableGit-...-64-bit.7z.exe>

# ⑤ 出包前卡口（离线，全部文件逐个核哈希）
node scripts/bundle/check-bundle.mjs --strict
```

判据：

- **不加 `-Yes` 不下载**：脚本先打印「从哪下、多大」，确认后才下（下载外部二进制要单独确认）。
- **哈希不符就停**：`Assert-Hash` 不一致直接抛错，不留半成品。
- **未固定不出包**：`pins.json` 里 version/url/sha256 有空就拒（`Assert-Pins`）。
- **许可证随包**：Git 的 `LICENSE.txt`（GPL-2.0）与 gh 的 `LICENSE`（MIT）从包里复制到
  `third-party-licenses/git-for-windows-<版本>.txt`、`github-cli-<版本>.txt`。
- **清单可复算**：`desktop/src-tauri/bin/manifest.json` 记版本 + 每个文件的 SHA256，`check-bundle.mjs` 逐个复算。
- **不绑作者机器**：pins/脚本/文档里不许出现绝对路径（`check-bundle.mjs` 会扫）。

产物结构（都在 `.gitignore` 里，不进提交）：

```
desktop/src-tauri/bin/
  git/            ← MinGit 完整解压内容（cmd/git.exe …）
  gh.exe
  manifest.json
third-party-licenses/
  git-for-windows-<版本>.txt
  github-cli-<版本>.txt
```

## 4. 接进安装包（Tauri）

`desktop/src-tauri/tauri.conf.json` 里已经预置了 `bundle.resources` 映射（以下 JSON 为节选，仅展示 `bin/git/` 与 `bin/gh.exe`，完整映射见 `desktop/src-tauri/tauri.conf.json`），
且 `bundle.active` 已设为 `true`（`targets: ["nsis"]`，Windows NSIS 打包配置已启用）：

```json
"bundle": {
  "active": true,
  "targets": ["nsis"],
  "resources": {
    "bin/git/": "bin/git/",
    "bin/gh.exe": "bin/gh.exe"
  }
}
```

发安装包时在仓库根运行 `npm --prefix desktop run installer:build`：独立目标目录构建六个后端、暂存隧道、严格验收并生成 NSIS 安装包。已启用 bundle，无需手动改配置；初次需准备工具链。产物里应能在安装目录看到 `bin/git/cmd/git.exe` 与 `bin/gh.exe`，
对应第 2 节第 3 档发现路径。

- 目标是让安装后的目录里 `<安装目录>/bin/git/... ` 与 `<安装目录>/bin/gh.exe` 存在（对应第 2 节第 3 档）。
- 若安装器把资源放到 `resources/` 子目录，第 3 档也会命中 `resources/bin/`，两种布局都覆盖了。
- 桌面壳启动后端时**不必**再设 `UC_BIN_DIR`；如果设了，一定指到安装目录下的 `bin`，不要指到开发机路径。
- 整包的便携验收（不安装、独立数据目录、Office 一起起来）见 [便携验收包](archive/便携验收包.md)。

## 5. 干净机验证（尚未做）

验收判据（能打红的那种）：

1. 一台**没装 Git、没装 gh、没登录 GitHub** 的 Windows 上装 UC；
2. 打开 Git 页面：`/api/version` 返回内置 git 的版本号（不是「找不到 git」）；
3. 添加本地仓库能看提交图；断网时本地操作照常；
4. 点「登录 GitHub」能弹设备码（说明内置 gh 起得来），登录后能看到远端仓库；
5. 路径含空格与中文（`C:\Program Files\统一控制台\`）照常工作；
6. 卸载后不留残留（`bin/` 随安装目录一起删）。

独立、未预装 Git/gh 的 Windows 整机安装验收仍须另做；构建时的随包完整性与隔离宿主冒烟不等同于真实干净机测试。

## 6. 已经做到的 / 还没做的

- 已做到：四档发现（含 exe 同级）、固定清单模板、打包脚本（pin / 自检 / 下载校验 / 离线组装）、
  离线核对工具、`.gitignore` 排除、许可与 NOTICE 入口、本文档。
- 已发布安装包，固定版本资产与全部清单文件均由严格打包检查核验；真实干净机验收与操作系统签名链仍不应冒称已完成。
