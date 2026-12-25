# 分发清单

[项目 LICENSE](../../LICENSE) 是本项目代码的 GNU GPLv3（GPL-3.0-only）许可，衍生修改与再分发须同样开源，但不会重新许可第三方素材、数据或运行时。引用论文和实际随包分发代码是两件事；详细来源记录在 [NOTICE](../../NOTICE.md)。以下是本项目的保守打包规则，并非逐项权利审计完成的声明。

| 内容 | 当前发布规则 |
| --- | --- |
| 自有源码、文档、空白配置模板 | 可作为项目源码发布，遵循 GNU GPLv3 并保留版权与许可文本；模板不能含真实运行资料。 |
| Rust/npm 依赖、vendored 代码、图标字体、运行时和外部 CLI | 按实际版本、递归依赖与产物核对许可、版权、NOTICE 及适用义务；未核对的不随包发。不因为某个依赖出现在锁文件就断言它被打进二进制，也不能只看顶层依赖。 |
| BGE、Horizon-Labs 权重与分词器 | 本项目不打包。未来若要随包，核对所用具体版本、转换产物及配套文件各自的许可、来源和声明要求；不能把底座许可直接写成整套文件的结论。 |
| NRC-VAD 原始数据及从中抽取的 `emotion-word-vad.json` | 均不要纳入公开产物。原词表作者明示禁止再分发；派生 JSON 按项目保守规则一并排除。见 [NRC-VAD 发布页](https://saifmohammad.com/WebPages/nrc-vad.html)。 |
| 来源链不全的 `goemotions-v1`、来历不明素材 | 不发。在能追溯实际文件、底座、训练数据或素材许可前，不标为可分发。 |
| `local/`、数据库、真实配置、日志、头像、登录态、令牌 | 不提交、不打包、不随安装器附带。 |

现行 v3 情绪引擎不读取 `emotion-word-vad.json`，旧版 v1/v2 情绪引擎已退役移除。项目不提供该文件，不把其内容编译进程序，也不随包分发。旧提交与旧构建仍需按其实际内容核查。

**发布前检查：**分别列出 Git 源码快照与最终 ZIP、EXE 或安装器的文件；用锁文件和实际构建配置列出第三方依赖版本，检查图标和运行时的来源；把应保留的版权、许可证及上游 NOTICE 按条款附带。在干净机器解包检查缺省运行。检查表未完成前，不发布二进制，也不写「全部可分发」。

**怎么核对 Rust 依赖的许可：**别靠在 `Cargo.lock` 里搜 `license` 字段——锁文件根本不记录许可。用 `cargo metadata` 读注册表元数据（这是本机实际会拉到的版本）。下面这条只用 Node，不额外依赖 `jq`（本机并没装）：

```bash
cargo metadata --format-version 1 --manifest-path rust/Cargo.toml --features console-memory/onnx \
  | node -e "let s='';process.stdin.on('data',d=>s+=d).on('end',()=>{const j=JSON.parse(s);const m=new Map();for(const p of j.packages){if(p.name.startsWith('console-'))continue;m.set(p.name+' '+p.version,p.license||'NO-LICENSE')}for(const [k,v] of [...m].sort())console.log(v+'\t'+k)})"
```

重点看两类：`NO-LICENSE`（元数据缺失，必须回源仓库确认）和选项里出现 `GPL` / `AGPL`（若同时给了宽松选项，选宽松那条即不受传染；若只有 GPL，需单独决策）。`0.11.0` 的 `manifolds-rs` 及其传递依赖（`ann-search-rs`、`faer`、`ndarray`、`gemm`、`nano-gemm`、`pulp`、`equator`）全部是 MIT 或 MIT OR Apache-2.0。

**怎么核对 npm 依赖的许可：**`package-lock.json` 的 `license` 字段经常是空的，**`NONE` 不等于「无许可」**——读 `node_modules/<包>/package.json` 的 `license` 字段，或回上游仓库确认。

**2026-12-09 全量核查结果**（后端 Rust 347 包、桌面壳 447 包、前端 npm 128 包，零 `NO-LICENSE`，全部可分发）：

- 第三方依赖里唯一带 GPL 的是本项目自有的 `console-*` 与 `uc-desktop`（项目自身声明 `GPL-3.0-only`），与第三方无关。
- **MPL-2.0** 五个（`cssparser`、`cssparser-macros`、`dtoa-short`、`option-ext`、`selectors`）：由 Tauri 间接引入，弱传染是文件级，本项目未修改其源码、仅链接使用，不触发传染。
- **Unicode-3.0** 十八个（`icu_*`、`litemap`、`tinystr`、`yoke`、`zerofrom`、`zerovec`、`zerotrie`、`writeable`、`potential_utf`、`unicode-ident`）：ICU 官方许可，允许自由分发，需保留声明。
- `r-efi` 为 `MIT OR Apache-2.0 OR LGPL-2.1-or-later` 三选一，按 MIT 用不传染；`ryu` 为 `Apache-2.0 OR BSL-1.0`；`dunce` 为 `CC0-1.0 OR MIT-0 OR Apache-2.0`。
- 前端 `package-lock.json` 里 8 个 `license=NONE` 实测全是宽松许可（`three`、`fflate`、`meshoptimizer`、`@tweenjs/tween.js`、`@types/three`、`@types/webxr`、`@types/stats.js` 为 MIT，`@dimforge/rapier3d-compat` 为 Apache-2.0）；`caniuse-lite` 为 CC-BY-4.0（browserslist 数据表，仅需署名）。
- `three` 的可选依赖（`rapier3d-compat` 物理引擎、`tween.js`、`meshoptimizer`、`fflate`）会被 npm 自动装进 `node_modules`，但源码零引用、不进 Vite 构建产物——按上文口径「不因为某个依赖出现在锁文件就断言它被打进二进制」，不影响分发。

**WebView2 安装与分发：** 当前 `desktop/src-tauri/tauri.conf.json` 没有覆盖 `webviewInstallMode`；Tauri 默认使用官方下载引导程序补装 Evergreen Runtime，不随应用固定嵌入微软运行时。见 [Tauri 安装器选项](https://v2.tauri.app/distribute/windows-installer/#webview2-installation-options) 与 [Microsoft WebView2 分发指南](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution)。若安装模式改变，必须重新核验实际包含的微软分发组件、适用条款与声明。

**怎么核对 Go 辅助进程（`tools/uc-tsnet`）的许可：**用 `go list -deps` 只看实际编入目标平台的模块（不把仅用于测试或其他操作系统的间接包混进来）：

```powershell
cd tools/uc-tsnet
go list -f '{{if and .Module (not .Module.Main)}}{{.Module.Path}}@{{.Module.Version}} {{.Module.Dir}}{{end}}' -deps . | Sort-Object -Unique
```

**2026-12-25 `uc-tsnet.exe` 实测核查结果**（`tools/uc-tsnet`，Go 1.27.5 windows/amd64）：
- 直接依赖仅 `tailscale.com v1.78.1`（BSD-3-Clause），许可正本已归档至 `third-party-licenses/tailscale-v1.78.1.txt`。
- 实际二进制用 `go version -m <uc-tsnet.exe>` 复核为 **43 个**第三方 Go 模块（含 Tailscale），其根 LICENSE/COPYING 均已核对并归档；版权、专利、NOTICE（如有）及 Go 运行时声明见 [Windows amd64 Go 依赖许可清单](../../third-party-licenses/uc-tsnet-go-dependencies-windows-amd64.txt)。根许可为宽松许可，无缺失。锁文件与根许可证不足以判定所有嵌入资产均可分发；发布前复核具体文件、第三方嵌入资源及许可义务。
- 额外检查：实际 exe 逐字节包含 `web-client-prebuilt` 所带 HTML、CSS/JS gzip 与 Inter 3.019 WOFF2；已归档 [Inter OFL 1.1](../../third-party-licenses/inter-3.019-OFL.txt)。JS 内有 React、scheduler、classnames 等 MIT 声明。已依据上游锁定提交的父版本取得精确 `package.json`/`yarn.lock`，核对 50 个运行时包与 2 个可能生成嵌入代码/样式的构建包；52 份 npm tarball 均通过锁定哈希，元数据仅 MIT、ISC 或 0BSD。完整 [前端物料许可清单](../../third-party-licenses/tailscale-web-client-prebuilt-20240226-notices.txt) 包含原始或历史共同许可、后补文本及 wouter/client-only 两项没有原始全文的明确证据局限、作者归属和标准文本参考。未发现禁止分发项；不把声明缺失冒充完整原件，也不把保守依赖闭包冒充逐字节的完整构建证明。发版前复核这一边界的处理及最终安装包是否包含全部归档。
- 当前 Tauri 资源配置包含整个 `third-party-licenses/` 目录；打包后必须实际解包确认该清单、Tailscale 原始许可和其他相关声明全部存在，不能把源码已归档等同安装包已验收。Go 依赖、目标平台或构建参数变化时重新生成清单，以最终二进制为准。

