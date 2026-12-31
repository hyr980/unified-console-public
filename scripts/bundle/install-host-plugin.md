# 宿主插件安装说明

装完 UC 本体之后，如果你想让 DSH / Codex / Antigravity 这些宿主接进统一控制台，
在 UC 安装目录里跑一次：

```
tools\install-host-plugin.cmd
```

它会自己检测已经装了哪些宿主，把对应的那份插件接进去。重启宿主后生效。

---

## 为什么要跑这一步

DSH 插件源码放在安装目录的 `host/plugin/` 下面，和 `shared/` 是**相对路径**引用的关系（Codex / Antigravity 运行期已收口为纯 Rust `console-mcp`）：

```
# （Codex/Antigravity 运行期已改为纯 Rust console-mcp，无 ../../shared/ 依赖）
host/plugin/lib/xxx.mjs   用  ../../../shared/  （往上三级）
```

所以**不能把 DSH 插件文件夹单独拷到别处**——一挪位置就找不到 `shared/`，
加载时直接报 `Cannot find module ...\shared\...`（2026-12-12 实测，三套插件全部如此）。

能用的只有两种方式：

1. 原地留在安装目录里接进去（本脚本做的事）
2. 从别处建软链指回安装目录（本脚本在 DSH 上用的方式）

---

## 各宿主分别做了什么

| 宿主 | 动作 | 说明 |
|---|---|---|
| **DSH** | 在 `<DSH_HOME>\profiles\<profile>\node_modules\@dsh\console-host` 建 **Junction**，指向安装目录的 `host\plugin` | 只装桌面端在用的 profile。改之前不会碰你的其他 profile |
| **Codex** | 往 `%CODEX_HOME%\config.toml` 追加 `[mcp_servers.unified_console_v4]` 段（纯 Rust `console-mcp.exe --codex-host`）；往 `hooks.json` 合并 Stop / PostToolUse / UserPromptSubmit 的纯 Rust 交接与情绪钩子（`wrapup-hook.mjs` 仅升级/卸载时清理旧版残留） | 都是**幂等**的：已经有就不重复加。改之前备份成 `<文件名>.bak-uc-<时间戳>` |
| **Antigravity** | 跑插件自带的 `install.mjs`，装到 `~\.gemini\config\plugins\unified-console` | 用的是 `prod` 配置（生产端口），不是联调那组 |

### 数据放在哪

**数据跟着安装目录走**：`<安装目录>\local\data`（模型 `<安装目录>\local\models`）。

不往 `%LOCALAPPDATA%` 塞。装到 D 盘，数据就在 D 盘；要整体搬迁、备份、或者卸干净，
处理安装目录这一个地方就够了。

### 用到的端口

脚本写进配置的是 UC 安装包这一套生产默认值：

| 服务 | 端口 |
|---|---|
| 控制面 | 19395 |
| 办公室 | 8787 |
| 记忆库 | 19391 |
| 媒体（B 站与抖音共用） | 19394 |
| Git | 19398 |

---

## 常用参数

```
tools\install-host-plugin.cmd --dry-run            只打印要做什么，一个字节都不写
tools\install-host-plugin.cmd --host=dsh           只装 DSH（可选 codex / antigravity）
tools\install-host-plugin.cmd --uninstall          撤掉装进去的东西
tools\Codex-UC-Install.cmd                         Codex 一键装 MCP 与钩子（等价 --host=codex）
tools\Codex-UC-Remove.cmd                          Codex 一键撤销（等价 --host=codex --uninstall）
```

0.5.0 起 Codex 唤醒直接调用官方 `codex queue --thread <sessionId> --message <text>` CLI，不再需要安装桌面代理或设置 `CODEX_CLI_PATH`。如从旧版升级仍留有旧代理，可运行 `tools\install-host-plugin.cmd --host=codex --native-steer --uninstall` 或 `host\codex\desktop-proxy.ps1 -Action Remove` 清理。

`--uninstall` 在 **Codex** 上会先备份再自动移除 `config.toml` 中的 `[mcp_servers.unified_console_v4]` 与 `hooks.json` 中由 UC 托管的钩子（带 `uc-managed` 标记或指向本安装目录）。

---

## ⚠️ 卸载 UC 之前请先撤插件

DSH 那边是个 Junction，指向安装目录里的 `host\plugin`。
**UC 被卸载掉以后，这个链接指向的目录就不存在了**，插件会加载失败
（实测：`Cannot find module ...\console-host\lib\index.js`）。

正确顺序：

```
1. tools\install-host-plugin.cmd --uninstall
2. 再去「应用和功能」里卸载 UC
```

忘了也没关系——重新装一遍 UC，链接会重新指回去；或者手动删掉
`<DSH_HOME>\profiles\desktop\node_modules\@dsh\console-host` 这个链接。

---

## 装完怎么确认

**DSH**：重启后开一个新会话，让 Agent 调 `console_status`。
确认实例 ID 和数据根正确，`office`、`memory`、`git` 都为 ready。再单独验收会话登记与定向唤醒。

**Codex**：重开 Codex，`/mcp` 里应该能看到 `unified_console_v4`。
钩子生效后，当前会显示「注入当前情绪状态」状态提示（旧自动收尾提醒已于 0.1.7 移除，不再提示「检查本轮短期记忆」）。

**Antigravity**：重启后在插件列表里看到 `unified-console`，且 MCP 里有
`unified_console_v4`。

---

## 前置条件

- **Node.js 22.19 以上**。安装器与 DSH 插件依赖 Node；Codex、Antigravity 日常宿主唯一运行时为 Rust v2，缺少新版二进制时停止安装。
  DSH、Codex、Antigravity 通常自带 Node；找不到时用系统装的。
  脚本会打印它实际用的是哪个 Node。
- 宿主得**先启动过一次**，生成自己的配置目录，脚本才检测得到。

---

## 这份插件是源码，不是编译产物

- **DSH `host/plugin/`** 和 `shared/` 里是可读的 `.mjs` / `.js` 源码，跟着 UC 本体一起分发（GPL-3.0）；**Codex / Antigravity** 运行期已改为纯 Rust `console-mcp.exe`（`--codex-host` / `--antigravity-host`），旧 Node `.mjs` 入口已归档至 `host/legacy-node-{codex,antigravity}/`。
想改就改，改完重启宿主生效。上游代码见软件主页。
