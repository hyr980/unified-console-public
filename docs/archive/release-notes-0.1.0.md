# UC 0.1.0

统一控制台（Unified Console）的第一个 Windows 安装包。

记忆库、办公室协作、Git 可视化与媒体管理，跑在一个桌面端里。AI 宿主（DSH / Codex / Antigravity）可以接进来读写同一份记忆、在同一个办公室里协作。

---

## 下载

| 文件 | 说明 |
|---|---|
| `UC_0.1.0_x64-setup.exe` | Windows x64 安装程序，约 56 MB |

双击安装，按用户装到 `%LOCALAPPDATA%\UC`，**不需要管理员权限**。开始菜单会出现快捷方式。

---

## 装完第一件事

打开 UC，会弹「快速开始」向导，三步。

**第 1 步要你自己下模型。** UC 不随包分发这些文件：

- 中文向量模型 **bge-small-zh-v1.5**（ONNX 量化版，约 23 MB）
  https://huggingface.co/Xenova/bge-small-zh-v1.5/tree/main
  需要 `tokenizer.json` 与 `onnx/model_quantized.onnx`
- 推理引擎 **onnxruntime.dll**（Windows x64，api-23 / 1.23+）
  https://github.com/microsoft/onnxruntime/releases
  取 win-x64 压缩包里的 `lib/onnxruntime.dll`

放到向导显示的路径（安装目录的 `local\models` 下）。

不配也能用，记忆库会退回关键词检索，功能受限但能跑。第 2、3 步可以直接跳过。

**系统要求**：Windows 10/11 x64，WebView2 Runtime（一般自带）。

---

## 这个版本有什么

### 安装与数据

- **首次提供安装包**。之前只发过免安装的便携目录。
- 如果默认端口上已经有另一套 UC 后台，安装版会提示先退出另一套，不会接过去读写它的数据。
- **数据跟着安装目录走**：记忆、办公室、Git 记录、模型、界面缓存全在 `<安装目录>\local\` 下（`data` / `models` / `webview`）。装到哪个盘，数据就在哪个盘。
- **卸载不删数据**：`local\` 会留着。要彻底清干净手动删。
- **后端随包**：七个 Rust 服务 + 内置 Git（MinGit 2.56.1）+ GitHub CLI，干净机器不用另装。

### 界面

- 记忆库向量图谱、办公室聊天、Git 提交图画布、媒体账号管理
- 称呼默认是「用户」（此前写死成开发者自己的叫法），设置页可改
- 深浅色主题、界面动效开关

### 宿主插件

`host\` 下带三套插件源码：

```
host\plugin\        DSH
host\codex\         Codex
host\antigravity\   Antigravity
```

**UC 不会自动安装、也不会改你的宿主配置。** Codex 和 Antigravity 的启动入口会使用随包的 `bin/console-mcp.exe`，不需要源码仓库。 要用哪套照 `host\安装包接入说明.md` 自己接。

⚠️ 插件**不能拷到别处用**——它用相对路径引用同级的 `shared/`，三套深度还不一样，单独挪出去会报找不到模块。只能原地接进去（建软链指回来）或改宿主配置指过来。

---

## 不随包分发的东西

- **向量模型与 ONNX 运行时**：体积大，由用户自己下（见上面第 1 步）
- **情绪词表**：授权不允许再分发
- **任何账号、登录态、记忆数据**

---

## 已知限制

- 干净 Windows 机器的完整验收还没做完（开发机有 git 和 WebView2，没测过从零装）
- 宿主插件要手动接入，暂无自动化安装工具
- 部分界面交互（在输入框里添加仓库、勾选文件提交等）目前只有手动验证，没有自动化测试覆盖
- 抖音 CLI 是可选依赖，不装不影响其余功能

---

## 许可

UC 本体是 **GNU GPLv3**（GPL-3.0-only）。安装器里带完整条款。

内置的 Git for Windows 是 GPL-2.0，GitHub CLI 是 MIT。第三方依赖的许可证原文在安装目录的 `third-party-licenses\` 下，来源与致谢见 `NOTICE.md`。

---

## 反馈

项目仓库：https://github.com/hyr980/unified-console-public

出问题请开 issue，附上：

- Windows 版本
- 安装目录路径
- `local\data\control\logs\` 里的相关日志
- 界面上看到的现象（截图更好）
