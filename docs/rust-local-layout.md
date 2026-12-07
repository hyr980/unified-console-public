# Rust 重构：本地目录

新版支持跨环境自动定位二进制与本地目录：

- **二进制发现顺序**：`UC_BIN_DIR` / `CONSOLE_BIN_DIR` → 当前可执行文件同级目录 → 源码仓库 `rust/target/release` → `rust/target/debug`。
- **数据与模型目录优先级**（显式设了 `CONSOLE_DATA_ROOT` / `CONSOLE_MODELS_ROOT` 时优先使用）：
  1. **源码仓库版**：向上找到 `package.json` + `rust/Cargo.toml`（或 `CONSOLE_REPO_ROOT`），使用 `<repo_root>/local/data/` 与 `local/models/`。
  2. **绿色便携版**：脱离源码目录但可执行文件同级存在 `.uc-portable` 标记或 `local/data/` 时，使用同级 `local/data/` 与 `local/models/`。
  3. **独立运行版**：Windows 默认使用 `%LOCALAPPDATA%\UnifiedConsole\data` 与 `%LOCALAPPDATA%\UnifiedConsole\models`（其他系统为 `$XDG_DATA_HOME/unified-console` 或 `~/.local/share/unified-console`）。

```text
<数据与模型基目录>/
├── data/      # 记忆库、交接、实际配置、日志、附件和运行状态
└── models/    # 模型权重、分词器、onnxruntime.dll 及可选本地词表
```

Rust 版首次运行时创建这两个目录；所有模块从同一个根推导自己的路径，不自行回退到旧版目录。记忆库与交接库仍然分库，只统一存放位置。系统托管的凭据继续走系统保护，不导出明文。

Git 仓库只放代码、文档、无真实值的配置示例和人工测试数据。`local/` 不放占位文件、不提交任何真实内容。旧版的忽略规则继续保留。这份约定不改变 Node.js 旧版的实际路径，也不触发迁移、启动或重启；以后在副本上验证迁移，再切换正式实例。
