# Rust 重构：本地目录

新版支持跨环境自动定位二进制与本地目录：

- **二进制发现顺序**：`UC_BIN_DIR` / `CONSOLE_BIN_DIR` → 当前可执行文件同级目录 → 源码仓库 `rust/target/release` → `rust/target/debug`。
- **数据与模型目录优先级**（显式设了 `CONSOLE_DATA_ROOT` / `CONSOLE_MODELS_ROOT` 时优先使用）：
  1. **源码仓库版**：向上找到 `package.json` + `rust/Cargo.toml`（或 `CONSOLE_REPO_ROOT`），使用 `<repo_root>/local/data/` 与 `local/models/`。
  2. **安装版 / 绿色便携版**：程序根目录下检测到 `.uc-portable`、`bin/console-supervisor(.exe)`、`host/` 或 `tools/install-host-plugin.mjs` 时，统一使用程序根目录同级的 `<程序目录>/local/data/`、`local/models/`（桌面端安装版 WebView2 缓存落 `local/webview/`），不落到 `%LOCALAPPDATA%`。
  3. **其他孤立运行态兜底**：仅在既非源码仓库又非安装/便携形态时，回退系统应用数据目录（Windows `%LOCALAPPDATA%\UnifiedConsole`，其他系统 `$XDG_DATA_HOME/unified-console` 或 `~/.local/share/unified-console`）。

```text
<UC 根目录>/
├── local/
│   ├── data/          # 记忆库、交接、实际配置、日志、附件和运行状态
│   ├── models/        # 模型权重、分词器、onnxruntime.dll 及可选本地词表
│   └── webview/       # 安装版 WebView2 缓存（源码开发版用默认位置）
└── extensions/        # 可选 DLC 扩展（无则零痕迹，删目录即卸载）
    └── <ext-id>/
        ├── extension.json
        ├── data/      # 扩展运行库与配置（如 switches.json / voices.json / garden.db）
        ├── workspace/ # 扩展专用工作区
        └── models/    # 扩展独立模型权重（不进 Git / 不随包分发）
```

Rust 版首次运行时创建这两个目录；所有模块从同一个根推导自己的路径，不自行回退到旧版目录。记忆库与交接库仍然分库，只统一存放位置。系统托管的凭据继续走系统保护，不导出明文。

Git 仓库只放代码、文档、无真实值的配置示例和人工测试数据。`local/` 不放占位文件、不提交任何真实内容。旧版的忽略规则继续保留。这份约定不改变 Node.js 旧版的实际路径，也不触发迁移、启动或重启；以后在副本上验证迁移，再切换正式实例。
