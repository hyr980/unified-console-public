# 旧版 tracked schema 迁移合成测试夹具

SPDX-License-Identifier: GPL-3.0-only

这些 SQL 文件全部由脚本生成，只包含合成数据。不包含真实数据库内容。

- `tracked_combined.sql`：从 `console-memory/src/{db.rs,buckets.rs,resident.rs,transcript.rs}` 提取的 13 张表，合并保存在一个测试数据库中。主库原始定义没有 `items.created_at` 和 `items.updated_at`。`entries` 来自 `resident.rs` 内的测试表定义。
- `tracked_main.sql`、`tracked_transcripts.sql`：按旧系统的主库与原话库拆分。
- `minimal_items.sql`：只有 `items` 表，其他可选表缺失。
- `extended_times.sql`：适配器额外支持、但当前主库源码定义中不存在的时间列。
- `handover.sql`：高编号交接记录。
- `corrupt_type.sql`：故意写入错误存储类型。
- `empty.sql`：有完整表结构但没有记录。

在仓库的 `rust` 目录运行：

```text
cargo test --offline --locked -p console-memory-v2 --test synthetic_legacy_fixtures
```

测试会在 `CARGO_TARGET_TMPDIR` 下创建并自动清理临时数据库，并显式使用独立的锚点目录。

从该目录检查或重新生成夹具（仅使用内存中的 SQLite 校验）：

```text
python generate_fixtures.py --check
python generate_fixtures.py
```
