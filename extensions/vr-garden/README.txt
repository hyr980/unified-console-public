《共在之境》VR 花园扩展（extensions/vr-garden/）
================================================

这是统一控制台（UC）的一个**可选扩展**。删掉整个 vr-garden 目录即彻底卸载，
不留痕迹；没手动启动时它不占进程、不占端口。

一、它是干什么的
----------------
把「AI 角色共在的 VR 花园」接进 UC：角色有自己的位置和听觉范围，
玩家在近处说话能被听见、远处只能得到"有人在那边说话"的提醒。
电脑端先跑通全链路，Unity 联调放在最后。


二、目录里都有什么
------------------
  extension.json        扩展清单。UC 启动时只读这一个文件判断"装没装"。
  scene-map.json        真实 Unity 花园 1:1 几何地图（可选由 data/scene-map.json 覆盖）
  console-garden.exe    后端入口（由 console-garden/ 编译产出后拷到这一层）
  console-garden/       后端源码（独立 Cargo 包，不属于主仓 workspace）
  workers/              3 个模型子进程入口占位，各自独立开关、默认全关
  models/               模型权重，**需要你自己放**（见下面第四节）
  data/                 运行期数据（garden.db、switches.json、voices.json、voices/），首次启动自动建
  workspace/            花园长会话共用的工作目录，首次启动自动建


三、怎么启动
------------
不要在资源管理器里双击 exe，那样拿不到 UC 注入的环境变量。

正确做法：在 UC 里手动开启这个扩展（默认是「已安装、未启动」）。
UC 的 console-supervisor 会：
  1. 按顺序找可执行文件：
       extensions/vr-garden/console-garden.exe          （分发形态，优先）
       extensions/vr-garden/console-garden/target/release/console-garden.exe
       extensions/vr-garden/console-garden/target/debug/console-garden.exe
  2. 自动建好 workspace/ 与 data/
  3. 注入环境变量后拉起进程，监听 127.0.0.1:19390
  4. 停止时干净终止并释放端口

默认端口 19390（若被占先清本扩展残留孤儿，仍被占则自动递推 19410..=19430），可用环境变量 GARDEN_PORT 覆盖。
默认仅监听 127.0.0.1；开启 lanEnabled=true 并平滑重启后由 supervisor 注入 GARDEN_LISTEN_HOST=0.0.0.0。
（不与 UC 现有的 8787 / 19391 / 19394 / 19395 / 19396 / 19398 冲突。）

自己手动起（开发调试用）：
    设置 GARDEN_PORT / GARDEN_DATA_DIR / GARDEN_WORKSPACE_DIR /
         GARDEN_MODELS_DIR / GARDEN_WORKERS_DIR /
         CONSOLE_DATA_ROOT / CONSOLE_INTERNAL_TOKEN
    然后跑 console-garden.exe

其中 CONSOLE_DATA_ROOT 指向 UC 的数据根（里面有 control/bindings.json
和 internal.token），console-garden 靠它找花园绑定、发 purpose="garden" 唤醒。


四、模型权重放哪（必须自己放，不随包分发）
------------------------------------------
因为体积和许可证原因，模型权重不在仓库也不在安装包里。按需放进 models/：

  models/speech_input/    语音转写模型的权重
  models/speech_output/   语音合成（TTS）模型的权重
  models/motion/          动作生成模型的权重

**不放也能跑**：三个模型子进程默认全部关闭（speech_input / speech_output /
motion 各自独立的开关，默认 false）。关着的模块走降级或直接跳过，
不会假装成功——调用方会明确收到"未接通"。


五、八个开关（data/switches.json，严格 camelCase）
------------------------------------------------
  vrMode           母开关（默认 false）：开⇒拉起 3 个模型并锁定 hearingRouting=true；关⇒卸掉 3 个模型
  speechInput      语音转写（默认 false，VR 模式下仍可单独开关）
  speechOutput     语音合成（默认 false，VR 模式下仍可单独开关）
  motion           动作生成（默认 false，VR 模式下仍可单独开关）
  hearingRouting   听觉距离路由（默认 false 全场可闻；开则按 5m/15m 衰减；vrMode=true 期间锁死 true）
  randomWake       空闲随机唤醒（默认 false）
  lanEnabled       局域网开放偏好（默认 false；仅限本机回环修改，重启生效）
  concurrencyMode  并发模式（默认 true，与 vrMode 完全独立）：≥2 个 AI 在场时开=2 套槽位，关=1 套串行

查询与切换：GET/POST /v1/config/switches
当前状态也在 GET /v1/status 里回显（含在场 AI 数、当前生效槽位数）；详细说明见同级 README.md。


六、第一次接花园会话要做什么
----------------------------
在任意已接 UC MCP 的宿主中开一个会话，工作目录指向：
    <UC根目录>\extensions\vr-garden\workspace

然后把它绑成 purpose="garden"（用 console_bind_session 工具，
purpose 填 garden）。这一条和办公室那条 purpose="office" 相互独立，
换花园会话不会动办公室绑定。


七、删掉它会怎样
----------------
直接删整个 extensions/vr-garden/ 目录。
UC 下次启动扫不到 extension.json，就当它没装过：不显示、不启动、不占端口。
主仓 rust/ 的编译与测试完全不受影响（它是独立 Cargo 包，不在 workspace members 里）。
