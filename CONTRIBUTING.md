# 参与开发

## 环境

- Node.js >= 22.19
- .NET 10 SDK（改桌面端时）
- Windows 10 及以上

```bash
npm install --prefix backend/memory/service
```

## 开发流程

开发实例和正式实例端口、数据目录都分开，互不影响：

```bash
node tools/dev.mjs            # 起开发实例
node tools/dev.mjs --status   # 查状态
node tools/dev.mjs --stop     # 停
```

提交前跑一遍验收：

```bash
node tools/run-all.mjs
```

如果只改了某一块，可以单独跑对应的用例，比如 `node tools/smoke-ownroot.mjs`。用例都用真服务或假端点验证，不用 mock 掉被测逻辑。

## 代码约定

- 后端与 `control/` 零第三方依赖，只用 Node 内置模块；只有 `backend/memory/service` 用到 npm 包。
- 路径一律从环境变量或 `shared/env.mjs` 推导，不在代码里写死盘符和绝对路径。
- 每件事只有一个正本。配置项定义在模块的 `DEFAULTS` 里，别处只引用不复制。
- 注释写清"为什么这样做"和踩过的坑，别只写"做了什么"。

## 提 PR

1. 从 `main` 拉分支
2. 改动 + 验收用例
3. 说明改了什么、为什么、怎么验的

## 许可

提交即表示同意以 MIT 许可发布。
