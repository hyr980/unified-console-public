UC — Unified Console 0.6.3
=========================

统一控制台：记忆库、办公室协作、Git、网页版 Gemini 桥接与双平台媒体账号（B 站 / 抖音）桌面端。

装完这一步，你已经有程序和数据目录了。这个文件告诉你东西都在哪、
哪些要自己配。


一、先跑起来
------------

双击安装目录里的 `uc-desktop.exe`（或者开始菜单里的 UC）。

首次启动会弹「快速开始」向导，三步：

  1. 向量模型与推理引擎（可选）
  2. 宿主 MCP 接入
  3. 媒体账号（B 站 / 抖音统一内置双 WebView2，无需再装外部抖音 CLI）

第 1 步需要你自己下模型文件。UC 不随包分发这些：

  - 中文向量模型 bge-small-zh-v1.5（ONNX 量化版，约 23 MB）
    https://huggingface.co/Xenova/bge-small-zh-v1.5/tree/main
    要两个文件：tokenizer.json 与 onnx/model_quantized.onnx

  - 推理引擎 onnxruntime.dll（Windows x64，需 api-23 / 1.23+）
    https://github.com/microsoft/onnxruntime/releases
    下载 win-x64 压缩包，取出 lib/onnxruntime.dll

放到向导显示的路径下（就在本安装目录的 local\models 里）。
不想配也能用，记忆库会退回关键词检索，功能受限但能跑。

第 2、3 步可以跳过。


二、数据都在哪
--------------

全部在本安装目录下，不往 C 盘或用户目录另存：

  local\data\       记忆库、办公室消息、Git 归属记录、日志
  local\models\     模型文件（你按上面步骤放的）
  local\webview\    界面缓存与本地存储

想备份、想搬走、想卸干净，处理这个 local 目录就够了。


三、目录里都是什么
------------------

  uc-desktop.exe        桌面端主程序
  bin\                  后端服务、公网隧道守护进程（uc-tsnet）、内置 Git 与 gh
  host\                 宿主插件源码（见第四节）
  shared\               插件共用模块
  tools\                宿主一键接入脚本（install-host-plugin.mjs / .cmd、Codex-UC-Install.cmd、Codex-UC-Remove.cmd）
  NOTICE.md             第三方来源与许可
  third-party-licenses\ 各依赖的许可证原文
  uninstall.exe         卸载程序


四、想让 AI 宿主接进来（可选）
------------------------------

UC 自带三套宿主插件源码，放在 host\ 下：

  host\plugin\        DSH
  host\codex\         Codex
  host\antigravity\   Antigravity

UC 不会自动安装插件。让你的 AI 阅读对应插件目录的 README 和 host\安装包接入说明.md，按说明接入。
那份文档写了三套各自的接法、需要改哪些文件、以及为什么不能把插件文件夹
单独拷走。

Codex 桌面一键接入：双击安装目录下的 tools\Codex-UC-Install.cmd 写入 MCP 与钩子，重启 Codex 生效（0.5.0 起唤醒直接走官方 codex queue CLI，不再需要旧版桌面代理；若从旧版升级仍留有旧代理，可运行 host\codex\desktop-proxy.ps1 -Action Remove 清理）。需要撤销时双击 tools\Codex-UC-Remove.cmd。

没有现成插件的宿主：让你的 AI 打开项目仓库 https://github.com/hyr980/unified-console-public ，在 docs/design/host-plugin/ 阅读《新宿主接入指南》《接入契约》和《验收清单》，按文档编写并验证插件。

不接插件也能用 UC 本身，只是没法让 AI 助手读写记忆库和办公室。

新版原话采集默认关闭，只有明确获得授权后启用。后台提炼、消化、复核由指定维护者统一通过独立维护 MCP（maint profile）领取和应用；普通宿主保留主动工作记忆、交接、办公室和情绪。详细接入、权限与迁移步骤见项目仓库 docs/后台维护任务.md。


五、常见问题
------------

**界面白屏**
缺 WebView2 Runtime。Win10/11 一般自带；没有的话去微软官网装
"Microsoft Edge WebView2 Runtime"。

**后端起不来，提示找不到 console-supervisor**
安装目录被移动过，或者杀毒软件隔离了 bin\ 里的文件。
先确认安装包来自项目的正式下载渠道，再检查 Windows 安全中心的保护历史记录，确认是否有文件被隔离。缺少文件时，重新下载正式安装包并重装。

**端口被占用**
UC 默认用 19395（控制面）、8787（办公室）、19391（记忆库）、
19394（统一媒体账号：B 站 / 抖音）、19398（Git）。
被占用时改设置页里的端口，或者先关掉占用的程序。

**想开启视频本地语音转写（可选）**
在「设置 → 可选组件 · 本地语音转写」中一键检测并安装 SenseVoice Small INT8
与 sherpa-onnx（独立环境存于 local\data\media\asr\，不装也能纯帧观看）。

**想看日志**
local\data\control\logs\ 下。


六、卸载
--------

用 uninstall.exe，或者「设置 → 应用 → UC → 卸载」。

⚠️ 如果你的 DSH 接过插件（host\plugin），**卸载前先把那个 Junction 删掉**，
否则 DSH 启动时会因为插件路径失效报错。具体路径见
host\安装包接入说明.md 的「DSH」一节。

卸载不会删 local\ 目录（那是你的数据）。要彻底清干净就手动删掉。


七、许可
--------

UC 本体是 GNU GPLv3（GPL-3.0-only）。完整条款随安装器提供，
第三方依赖的许可见 NOTICE.md 与 third-party-licenses\。

内置的 Git for Windows 是 GPL-2.0，GitHub CLI 是 MIT，
许可证原文都在 third-party-licenses\ 里。
