# R2 桌面记忆图谱

桌面端由 Tauri 代理沿用普通成员凭据和工作区。网页不接收令牌。以下为隔离服务下的请求示例。

```http
GET /v2/graph HTTP/1.1
Authorization: Bearer <synthetic-token>
X-UC-Member: alice
X-UC-Workspace: ws-alpha
```

```json
{"ok":true,"points":[{"id":"LT-202701011000-001","xyz":[0.1,0.0,0.0],"links":[]},{"id":"LT-202701011000-002","xyz":[-0.1,0.0,0.0],"links":[{"id":"LT-202701011000-001","weight":0.98}]}]}
```

此只读 HTTP 接口沿用列表可见性，并检查长期记忆的向量资格、当前索引指纹、维度和正文摘要。只返回投影和连线。使用 DirectML 1024 维索引中已有的数据，在当前可见集合内进行三维 PCA。按第一主轴排序，每条从前 64 个候选中取余弦相似度至少 0.55 的前三条边。连线表示近似邻居。没有对应点的列表记录由桌面端放在外圈。

服务缺少匹配的活动索引时返回 409 index-unavailable。可投影条数超过 10000 时返回 422 graph-limit。两种情况均可继续浏览列表。

POST /v2/maintenance/workspace_list 使用空对象请求。结果包含 canInspect、canWrite、canPermanent 和 globalOnly。注册凭据模式下每个工作区附带 selector，空值表示当前凭据不支持选择。客户端应原样传递已匹配的选择器，服务对每次请求独立鉴权。canInspect 只说明配置了维护凭据，实际维护权限仍需服务校验。
