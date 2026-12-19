# UC 0.1.6 · Windows x64

下载 `UC_0.1.6_x64-setup.exe`，退出旧版 UC 后运行安装程序。升级前请备份当前数据目录。宿主若仍在运行旧版 MCP，请在保存工作后重新连接（本版新增 `moveToSpot`、`continueOnError` 等工具字段）。

## 本版重点

### VR 花园 · 画板贴图

- 写画板时（只给 SVG 即可），服务端把 SVG 栅格化为 PNG 贴图，通过 `update_board` 指令下发 Unity，显示在花园里的 `NW_SVG_Board_Canvas` 上；重新进园时从 `connect` 回包恢复当前贴图。
- 读画板时区分两种图：`hasImage` / `hasPreviewImage` 表示调用方给的预览位图，`hasTexture` 表示服务端是否已渲染贴图。`/v1/sandbox/state` 同步返回。
- SVG 渲染放在数据库锁外完成；坏 SVG 不影响画板正文保存，不递增版本号、不下发 `update_board`，旧贴图保持不变。

### VR 花园 · 地标交互站位

- 新增 7 个地标共 38 个可交互站位（鲸鱼水池 8 个方向、中心凉亭 6、露天影院 6、画画区 5、温室小屋 5、花架牌桌 4、大猫雕像 4；南广场门是玩家入口，不设站位）。全部经 Unity NavMesh 校验，落在可走面内且四周留 0.4m 安全边距。
- `garden_write` 步骤支持 `moveToSpot`：填地名（如「鲸鱼水池」）会自动挑一个没人占的同地标站位，多人不会挤在同一个点；填 `spotId`（如 `pool-03`）则去指定点。
- `lookAt` 支持地标名和站位 id；`garden_read(fields:[places])` 每个地标带 `spots`，`interactables` 多出 `spot` 类型；沙盘图与 UC 2D 画布标出站位。

### VR 花园 · 其它

- `garden_write` 顶层可选 `continueOnError`（默认 `false`）：某步失败默认仍中止后续步骤并标 `cancelled`；设 `true` 时失败只记在该步，后续照常执行。
- 沙盘图与 UC 2D 画布统一以 Unity 导出的 `navMesh` 三角网为可步行正本；真实地图配色与地标站位更清晰。
- 修复花园重启后 Unity 长轮询 404 不自动重连：现在会带最新玩家位姿自动重连（连续失败 5 次停止重试）。
- 修复 Unity 角色被隐藏后装配器找不到驱动、导致所有指令回「未注册执行器」的问题。
- 修复 `steps` 某步异步失败后状态未回写、同批多角色放行被覆盖等细节。

## 升级前须知

- 默认包包含控制面、MCP、办公室、记忆库、Git 和 B 站六个后端。抖音源码保留，安装版请跳过可选的抖音 CLI 引导。
- 旧情绪引擎 v1/v2 已退役。现行模式为 v3 或关闭，保留旧数据读取兼容。
- VR 花园、Unity 工程及模型权重单独部署。安装 UC 不会自动启用语音模型或迁移历史工作区。

## 已知限制

- 随机唤醒（`randomWake`）开关目前仍没有调度器消费，不会自动唤醒角色。
- 花架牌桌与温室小屋一带可走面较窄，站位沿最近可走面分布，数量少于池子/凉亭。
- Unity 侧脚本热重载后需要重启 Play 或重新连接一次桥接。

## 许可

UC 本体是 **GNU GPLv3**（GPL-3.0-only）。内置的 Git for Windows 是 GPL-2.0，GitHub CLI 是 MIT。第三方依赖许可证原文在 `third-party-licenses/`。
