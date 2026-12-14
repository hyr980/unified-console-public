# 模型子进程入口（占位）

这三个是**重型模型子进程**，各自独立开关、默认全部关闭。

| 子进程 | 目录 | 干什么 | 默认 |
| --- | --- | --- | --- |
| `speech_input` | `speech_input/` | 语音转写（把玩家说的话变成文本） | **关** |
| `speech_output` | `speech_output/` | 语音合成（把 AI 的话变成声音） | **关** |
| `motion` | `motion/` | 动作生成（按语义生成肢体动作） | **关** |

## 为什么默认关

三个都是重活：Python 运行时 + 模型权重，同时开起来能把显存和内存吃满。
蓝图定的是「各自独立开关，按需单开，不开的走轻量降级/跳过」。
关着的时候，后端会明确回报「未接通」，**不会伪造结果**。

## 开关怎么切

```http
GET  /v1/config/switches      # 查当前 8 个开关
POST /v1/config/switches      # 局部修改（严格 camelCase，拒绝未知键）
```

八个开关均为 camelCase：
- `vrMode`（默认 `false`）：母开关，开则同时拉起以下三个模型并锁定 `hearingRouting=true`，关则同时关掉以下三个模型
- `speechInput` / `speechOutput` / `motion`（默认 `false`）：三个模型各自独立开关（VR 模式下仍可单独开关）
- `hearingRouting`（默认 `false`）：听觉距离路由（VR 模式下锁死 `true`）
- `randomWake`（默认 `false`）：空闲随机唤醒
- `lanEnabled`（默认 `false`）：局域网监听偏好（仅限回环修改，重启生效）
- `concurrencyMode`（默认 `true`）：并发槽位开关（与 `vrMode` 完全独立）

持久化在 `GARDEN_DATA_DIR/switches.json`，重启后保留。

## 模型权重放哪

不放也能跑（开关关着就行）。要用哪个就把权重放进：

```
extensions/vr-garden/models/speech_input/
extensions/vr-garden/models/speech_output/
extensions/vr-garden/models/motion/
```

`models/` 整个目录不进仓库也不进安装包（体积 + 第三方许可）。
详见扩展根目录的 `README.txt` 第四节。

## 目前状态

**占位。** 这三个 worker 的具体实现还没接（见蓝图分块清单，块 2 只要求
「开关存在、默认关、关着真的不拉起、调用明确回报未接通」；
worker 本体在后续阶段实现）。

所以现在这三个目录里没有实际可执行脚本，这是预期状态，不是缺文件。
