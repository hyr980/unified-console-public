# 分发清单

[项目 LICENSE](../LICENSE) 是本项目代码的 GNU GPLv3（GPL-3.0-only）许可，衍生修改与再分发须同样开源，但不会重新许可第三方素材、数据或运行时。引用论文和实际随包分发代码是两件事；详细来源记录在 [NOTICE](../NOTICE.md)。以下是本项目的保守打包规则，并非逐项权利审计完成的声明。

| 内容 | 当前发布规则 |
| --- | --- |
| 自有源码、文档、空白配置模板 | 可作为项目源码发布，遵循 GNU GPLv3 并保留版权与许可文本；模板不能含真实运行资料。 |
| Rust/npm 依赖、vendored 代码、图标字体、运行时和外部 CLI | 按实际版本、递归依赖与产物核对许可、版权、NOTICE 及适用义务；未核对的不随包发。不因为某个依赖出现在锁文件就断言它被打进二进制，也不能只看顶层依赖。 |
| BGE、Horizon-Labs 权重与分词器 | 本项目不打包。未来若要随包，核对所用具体版本、转换产物及配套文件各自的许可、来源和声明要求；不能把底座许可直接写成整套文件的结论。 |
| NRC-VAD 原始数据及从中抽取的 `emotion-word-vad.json` | 均不要纳入公开产物。原词表作者明示禁止再分发；派生 JSON 按项目保守规则一并排除。见 [NRC-VAD 发布页](https://saifmohammad.com/WebPages/nrc-vad.html)。 |
| 来源链不全的 `goemotions-v1`、来历不明素材 | 不发。在能追溯实际文件、底座、训练数据或素材许可前，不标为可分发。 |
| `local/`、数据库、真实配置、日志、头像、登录态、令牌 | 不提交、不打包、不随安装器附带。 |

当前默认 v3 情绪引擎不读取 `emotion-word-vad.json`；仅当显式切回 `CONSOLE_EMOTION_ENGINE=legacy` 时才可选读取本机模型目录中的该文件。项目不提供该文件，不把其内容编译进程序，也不随包分发；缺文件或格式无效时只使用原有任务信号。旧提交与旧构建仍需按其实际内容核查。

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

