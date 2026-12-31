//! Tool definitions, `VISIBLE_CORE_ORDER` (legacy fixed order), slim catalog metadata, and Bili/Douyin op tables.
//!
//! 2026-12-18 评审 L3：旧注释还写着「必须恰好 16 个工具、顺序不可变，否则 prompt-cache 前缀失效」。
//! 那套约束已被 2026-12-16 的懒加载/瘦目录取代：
//! - `tools/list` 默认只回目录级摘要；完整 schema 只给常驻工具（见 [`ORDINARY_RESIDENT`] 12 个与
//!   [`GARDEN_RESIDENT`] 9 个），低频工具经 [`CONSOLE_TOOLS`]（`console_tools` 的 `action=list|schema|call`）发现与调用。
//! - [`VISIBLE_CORE_ORDER`] 仅保留为历史顺序常量（勿再当契约引用它）；新增常驻工具放进上面的常驻表。

use crate::garden::GardenCtx;
use console_shared::address::address_template;
use serde_json::{json, Value};
use std::path::Path;

pub const SERVER_NAME: &str = "console";
pub const SERVER_VERSION: &str = "0.1.0";
pub const PROTOCOL_VERSION: &str = "2024-11-05";

/// Exact order returned by `control/mcp.mjs`'s `visibleTools()` (TOOLS filtered by CORE_NAMES + CATALOG_TOOL appended).
pub const VISIBLE_CORE_ORDER: &[&str] = &[
    "now",
    "console_status",
    "console_whoami",
    "console_register_session",
    "console_bind_session",
    "memory_search",
    "memory_get",
    "memory_write",
    "memory_call",
    "office_call",
    "media_ops",
    "media_call",
    "browser_control",
    "git_call",
    "git_ops",
    "console_catalog",
];

pub const CATALOG_MEMORY_NAMES: &[&str] = &[
    "memory_list",
    "memory_edit",
    "memory_budget",
    "pool_write",
    "pool_search",
    "feel",
    "console_switch_session",
    "transcript_search",
    "transcript_context",
    "episodic_draft",
];

pub const CATALOG_CONSOLE_NAMES: &[&str] = &[
    "open_account",
    "console_ensure",
    "console_list_agents",
    "console_list_sessions",
    "console_unbind_session",
    "console_remove_agent",
];

pub fn is_known_tool(name: &str) -> bool {
    VISIBLE_CORE_ORDER.contains(&name)
        || CATALOG_MEMORY_NAMES.contains(&name)
        || CATALOG_CONSOLE_NAMES.contains(&name)
        || name == TOOL_SCHEMA_NAME
        || name == CONSOLE_TOOLS
}

/// ⚠️ 2026-12-09 新增：瘦目录机制。
///
/// 背景：`tools/list` 原先把 16 个工具的**完整 schema** 全发给宿主，每轮都占上下文。
/// 之前靠 DSH 的 `@local/dsh-lazy-tools` 插件在宿主侧折叠（pinnedTools 白名单），
/// 但那是**某一个宿主的插件** —— 换宿主（Antigravity / Codex）就没有折叠，
/// 三家拿到的体积差得很开，「哪些工具常驻」也变成了宿主配置，UC 自己管不了。
///
/// 现在 UC 自己出两档：
///   · `tools/list` 默认只回**目录级**（name + 一句话 + required 参数名），完整 schema 不给；
///   · `tool_schema({name})` 按需查单个工具的完整 schema；
///   · 标了 `RESIDENT_TOOLS` 的工具在 `tools/list` 里就带完整 schema（常用 / 检索工具的工具）。
///
/// ⚠️ `VISIBLE_CORE_ORDER` 那条「顺序和 schema 永不改动」的旧约束是 Node 时代的包袱
/// （当时靠 prompt-cache 前缀省钱）。现在宿主侧有懒加载层、且 UC 自己出瘦目录，
/// 加常驻工具不会再「破缓存头」—— 顺序仍然保持稳定，但不再是不可变契约。
pub const TOOL_SCHEMA_NAME: &str = "tool_schema";

/// 统一懒加载入口的工具名（任务 1，2026-12-16）。
pub const CONSOLE_TOOLS: &str = "console_tools";

/// 普通工作区的常驻表（12 个，完整 schema，顺序稳定）。
///
/// 低频工具（bili_* / douyin_* / git_* / office_tools / now / tool_schema /
/// console_catalog / 非花园工作区的 garden_*）都不再出现在 `tools/list`，
/// 统一经 [`CONSOLE_TOOLS`] 的 `action=list|schema|call` 发现并调用。
pub const ORDINARY_RESIDENT: &[&str] = &[
    "console_status",
    "console_whoami",
    "console_register_session",
    "console_bind_session",
    "memory_search",
    "memory_get",
    "memory_write",
    "memory_call",
    "office_call",
    "git_ops",
    "git_call",
    CONSOLE_TOOLS,
];

/// 正式花园工作区（`extensions/vr-garden/workspace`）的常驻表（9 个，完整 schema）。
pub const GARDEN_RESIDENT: &[&str] = &[
    "garden_presence",
    "garden_read",
    "garden_write",
    "garden_pool_write",
    "console_whoami",
    "console_bind_session",
    "memory_search",
    "memory_get",
    CONSOLE_TOOLS,
];

/// 测试工作区借绑（`purpose="garden"` 绑定指向当前工作区）时额外常驻的花园工具。
/// 注意：借绑**不**屏蔽普通 `pool_write`，也**不**加载 `garden_pool_write`——
/// 那两项只在正式花园工作区生效，避免影响开发工作区写记忆。
pub const GARDEN_BORROWED_EXTRA: &[&str] = &["garden_presence", "garden_read", "garden_write"];

/// 当前花园上下文下的常驻工具名（按展示顺序）。
pub fn resident_names_for(garden: &GardenCtx) -> Vec<&'static str> {
    if garden.in_garden_workspace() {
        return GARDEN_RESIDENT.to_vec();
    }
    if garden.installed && garden.garden_bound {
        let mut v = ORDINARY_RESIDENT.to_vec();
        v.extend_from_slice(GARDEN_BORROWED_EXTRA);
        return v;
    }
    ORDINARY_RESIDENT.to_vec()
}

/// 某工具名在当前花园上下文下是否常驻（带完整 schema 出现在 `tools/list`）。
pub fn is_resident_for(name: &str, garden: &GardenCtx) -> bool {
    resident_names_for(garden).contains(&name)
}

/// 工具描述的一句话摘要（到第一个句号为止），供 `console_tools(action="list")` 目录用。
fn brief_of(desc: &str) -> String {
    let end = desc
        .find('。')
        .map(|i| i + '。'.len_utf8())
        .unwrap_or(desc.len());
    desc[..end].trim().to_string()
}

// ---------------------------------------------------------------------------
// VR 花园工具（块 3）
// ---------------------------------------------------------------------------

/// 读花园的工具名。
pub const GARDEN_READ: &str = "garden_read";
/// 写花园的工具名。
pub const GARDEN_WRITE: &str = "garden_write";
/// 进/退场独立工具（2026-12-16 从 `garden_write` 剥离）。
pub const GARDEN_PRESENCE: &str = "garden_presence";
/// 花园工作区专用收尾工具名。
///
/// 保留主动记忆工具的名称及「来自 VR 空间」来源标记。旧自动收尾提醒已退役。
pub const GARDEN_POOL_WRITE: &str = "garden_pool_write";

/// 四个花园工具（`tools/list` 里是否出现由 [`GardenCtx`] 决定）。
pub const GARDEN_TOOL_NAMES: &[&str] = &[GARDEN_READ, GARDEN_WRITE, GARDEN_PRESENCE, GARDEN_POOL_WRITE];

/// `garden_read` 的 `fields` 可选项。顺序即展示顺序。
pub const GARDEN_READ_FIELDS: &[&str] = &[
    "nearby", "places", "seats", "interactables", "history", "motion_index", "view", "board", "map", "cards",
];

/// 花园工具定义（`garden_read`，2026-12-16 改为合并单查询）。
///
/// 不传 `fields`：花园一次性返回默认全套文本现场（nearby / places / seats /
/// interactables / history / motion_index / board 摘要 / cards）。
/// 传 `fields`：按需一次取回指定的一项或多项（图片类 `view`/`map`/`board` 放数组里即可）。
fn garden_read_def() -> Value {
    json!({
        "name": GARDEN_READ,
        "description": "读花园现场，默认全套文本。fields 可多选，view/board/map 可能回图。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "fields": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["nearby", "places", "seats", "interactables", "history", "motion_index", "view", "board", "map", "cards"] },
                    "description": "nearby 在场者和自己；places 地标及 spots；seats 占座；interactables 交互点；history 感知历史；motion_index 动作；view 视角；board 画板及 SVG；map 俯视图；cards 牌桌"
                },
                "radiusM": { "type": "number", "description": "nearby 半径，默认30米" },
                "limit": { "type": "number", "description": "限制 places、motion_index 和未指定 historyLimit 的历史条数" },
                "historyLimit": { "type": "number", "description": "历史条数，默认10" },
                "sinceSeq": { "type": "number", "description": "仅取此序号之后的历史" },
                "viewRequestId": { "type": "string", "description": "传入先前 view 返回的 requestId，读取这张视角照片" },
                "query": { "type": "string", "description": "筛选动作词" }
            },
            "required": []
        }
    })
}

/// 花园工具定义（`garden_presence`，2026-12-16 新增）。
fn garden_presence_def() -> Value {
    json!({
        "name": GARDEN_PRESENCE,
        "description": "只改在场状态，进场需已绑定 garden 会话。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["enter", "leave"], "description": "enter 进场，leave 退场" },
                "requestId": { "type": "string", "description": "重试复用同一键" }
            },
            "required": ["action"]
        }
    })
}

/// `garden_write` 的单个步骤定义（`steps` 数组的元素）。
///
/// 同一步内给多个字段＝并发执行；跨步按数组顺序在 VR 里依次执行。
/// 新一次同角色 `garden_write` 会覆盖取消该角色尚未开始的旧排队步骤。
fn garden_step_properties() -> Value {
    json!({
        "text": { "type": "string", "description": "MOSS-TTS 口语，禁 Markdown 和舞台说明" },
        "to": {
            "description": "角色 ID（支持单个字符串或非空字符串数组，省略则对全场说）。玩家叫多人时，用定向 @ 通知其余被叫到的人。",
            "oneOf": [
                { "type": "string" },
                { "type": "array", "items": { "type": "string" }, "minItems": 1 }
            ]
        },
        "voiceId": { "type": "string", "description": "默认用角色音色" },
        "motion": { "type": "string", "description": "先查 motion_index，缺项再用 ARDY Mini（每窗 2s、默认 CFG=3.5、无根位移）。只写 A person 开头的简短第三人称英文陈述句，每步只描述一个单一动作（如挥手、点头、鼓掌）；复合多段动作拆成多个 steps 顺序播放，禁把走/跳/蹲/转身塞进同一句，禁中文或祈使句" },
        "motionDurationSec": { "type": "number", "minimum": 0.2, "maximum": 20, "default": 4, "description": "仅配合 motion，单位秒（ARDY Mini 建议 2～4 秒，避免多窗续写失稳）" },
        "gesture": {
            "type": "object", "additionalProperties": false,
            "description": "至少一只手。默认1500ms，配 motion 时跟随其时长，手臂方向由 motion 控制",
            "properties": {
                "left": {"type":"string","enum":["relax","open","fist","point","peace","thumbs_up"]},
                "right": {"type":"string","enum":["relax","open","fist","point","peace","thumbs_up"]},
                "durationMs": {"type":"integer","minimum":250,"maximum":10000}
            }
        },
        "expression": {
            "type": "string",
            "description": "reset 复位表情，Unity 自动眨眼",
            "enum": [
                "happy", "angry", "sad", "surprised", "relaxed",
                "wink_left", "wink_right",
                "白眼", "发呆", "嫌弃", "得意", "疑惑", "无语",
                "reset"
            ]
        },
        "moveTo": {
            "type": "object",
            "description": "目标须在 NavMesh 内，不确定用 moveToSpot",
            "properties": { "x": { "type": "number" }, "y": { "type": "number" }, "z": { "type": "number" } }
        },
        "moveToSpot": {
            "type": "string",
            "description": "填 places.spots 站位 ID 或地名，地名自动选空位"
        },
        "follow": { "type": "boolean", "description": "是否跟随玩家" },
        "lookAt": { "type": "string", "description": "角色 ID、玩家、物件、地标或站位 ID" },
        "sit": { "type": "string", "description": "座位 ID" },
        "stand": { "type": "boolean", "description": "true 起立" },
        "touch": { "type": "string", "description": "角色 ID，会唤醒对方" },
        "stopSpeech": { "type": "string", "description": "停播 replyId 或 current" },
        "board": {
            "type": "object",
            "description": "整板覆盖，省略 image 会清除旧图",
            "properties": {
                "svg": { "type": "string", "description": "可编辑 SVG 源码" },
                "summary": { "type": "string", "description": "画面简述，默认自动生成" },
                "image": {
                    "type": "object",
                    "description": "预览图",
                    "properties": {
                        "data": { "type": "string", "description": "纯 base64，无 data: 前缀" },
                        "mimeType": { "type": "string", "description": "如 image/png" }
                    },
                    "required": ["data", "mimeType"]
                }
            },
            "required": ["svg"]
        },
        "cardAction": {
            "type": "object",
            "description": "先读 cards 确认轮次和手牌",
            "properties": {
                "op": { "type": "string", "enum": ["bid", "rob", "pass_bid", "play", "pass"], "description": "bid 叫地主，rob 抢，pass_bid 不叫或不抢，play 出牌，pass 不出" },
                "cards": { "type": "array", "items": { "type": "string" }, "description": "仅 play 必填，如 3S、10H，其余禁传" }
            },
            "required": ["op"]
        }
    })
}

/// 花园工具定义（`garden_write`，2026-12-16 改为 steps 有序数组）。
///
/// 跨步按数组顺序在 VR 中依次执行，同一步内多字段并发执行。
/// 同角色新 `garden_write` 覆盖取消该角色尚未开始的旧排队步骤；正在播的语音
/// 除非显式 `stopSpeech` 否则自然播完。中途某一步失败则中止后续步骤并回报。
fn garden_write_def() -> Value {
    let step = json!({
        "type": "object",
        "properties": garden_step_properties()
    });
    json!({
        "name": GARDEN_WRITE,
        "description": "花园行动，步骤依次执行，同一步内并发（MOSS-TTS 语音、ARDY Mini 动作等）。新调用取消本人未开始的旧步骤，在播语音须用 stopSpeech 停止。进退场用 garden_presence。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "requestId": { "type": "string", "description": "默认生成并回显，重试复用以免重复执行" },
                "continueOnError": { "type": "boolean", "description": "失败默认取消后续步骤，true 继续" },
                "steps": {
                    "type": "array",
                    "description": "至少一步",
                    "items": step
                }
            },
            "required": ["steps"]
        }
    })
}

/// 花园工作区专用收尾工具定义（`garden_pool_write`）。
///
/// 参数与 `pool_write` **完全一致**，只多一件事：MCP 会往请求体里自动注入
/// 「来自 VR 空间」的来源标记（字段名见 [`crate::garden::VR_SOURCE_SPACE_FIELD`]）。
///
/// 花园主动记忆仍使用独立工具，防止把 VR 对话混入办公室竞争档。
fn garden_pool_write_def() -> Value {
    json!({
        "name": GARDEN_POOL_WRITE,
        "description": "花园主动记忆用此工具替代 pool_write，自动标记 VR 来源。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "workspace": { "type": "string", "description": "花园工作区绝对路径" },
                "kind": { "type": "string", "description": "rule 规则、pitfall 坑、fact 事实、todo 待办、work 工作、said 原话" },
                "body": { "type": "string", "description": "完整正文" },
                "dryRun": { "type": "boolean", "description": "true 仅校验" }
            },
            "required": ["workspace", "kind", "body"]
        }
    })
}

/// 按名字取某个工具的完整定义（含 inputSchema）。不含花园工具（旧口径，测试与兼容用）。
pub fn full_tool_def(agent_id: &str, data_root: &Path, name: &str) -> Option<Value> {
    visible_tools(agent_id, data_root)
        .into_iter()
        .find(|t| t.get("name").and_then(|v| v.as_str()) == Some(name))
}

/// 花园上下文下的完整工具定义查询（`console_tools(action="schema")` 走这条）。
///
/// 查得到：全部可见工具（含隐藏的低频工具）+ 花园工具 + `tool_schema`（别名）+
/// `console_tools` 自己；查不到 ⇒ `None`（调用方按 unknown-tool 处理）。
pub fn full_tool_def_with_garden(
    agent_id: &str,
    data_root: &Path,
    garden: &GardenCtx,
    name: &str,
) -> Option<Value> {
    if name == CONSOLE_TOOLS {
        return Some(console_tools_def());
    }
    if name == TOOL_SCHEMA_NAME {
        return Some(tool_schema_alias_def());
    }
    if name == GARDEN_POOL_WRITE && !garden.in_garden_workspace() {
        return None;
    }
    if name == GARDEN_READ || name == GARDEN_WRITE || name == GARDEN_PRESENCE {
        if !garden.installed {
            return None;
        }
    }
    if let Some(ext) = extended_memory_tool_def(name) {
        if name == "pool_write" && garden.in_garden_workspace() {
            let mut blocked = ext;
            if let Some(obj) = blocked.as_object_mut() {
                obj.insert(
                    "description".into(),
                    json!(format!(
                        "【花园工作区已屏蔽】请改用 {GARDEN_POOL_WRITE}（自动带 VR 来源标记）。"
                    )),
                );
                obj.insert("blocked".into(), json!(true));
                obj.insert("useInstead".into(), json!(GARDEN_POOL_WRITE));
            }
            return Some(blocked);
        }
        return Some(ext);
    }
    if let Some(console_def) = catalog_console_tool_def(name) {
        return Some(console_def);
    }
    visible_tools_with_garden(agent_id, data_root, garden)
        .into_iter()
        .find(|t| t.get("name").and_then(|v| v.as_str()) == Some(name))
}

/// 控制台目录里的低频工具完整定义（`console_tools(action="schema")` 与 `hub_modules` 共用）。
pub fn catalog_console_tool_def(name: &str) -> Option<Value> {
    match name {
        "open_account" => Some(json!({
            "name": "open_account",
            "description": "创建新成员账号与记忆层。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "nick": { "type": "string", "description": "成员昵称" },
                    "model": { "type": "string", "description": "可选：模型名" },
                    "bio": { "type": "string", "description": "可选：简介" },
                    "avatar": { "type": "string", "description": "可选：头像路径" }
                },
                "required": ["nick"]
            }
        })),
        "console_ensure" => Some(json!({
            "name": "console_ensure",
            "description": "确保控制面与记忆库后端服务已就绪。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        })),
        "console_list_agents" => Some(json!({
            "name": "console_list_agents",
            "description": "列出所有已注册成员与状态。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        })),
        "console_list_sessions" => Some(json!({
            "name": "console_list_sessions",
            "description": "列出我自己的已登记会话。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        })),
        "console_unbind_session" => Some(json!({
            "name": "console_unbind_session",
            "description": "解除我自己的非办公室会话绑定（garden / media / maintenance）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "purpose": { "type": "string", "enum": ["garden", "media", "maintenance", "office"], "description": "要解绑的用途" },
                    "expectedVersion": { "type": "number", "description": "可选：乐观锁版本号" }
                },
                "required": ["purpose"]
            }
        })),
        "console_remove_agent" => Some(json!({
            "name": "console_remove_agent",
            "description": "删除成员身份卡与绑定（存在活跃会话或绑定时需 force=true）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agentId": { "type": "string", "description": "要删除的成员 ID" },
                    "force": { "type": "boolean", "description": "可选：是否强制清除活跃会话与绑定" }
                },
                "required": ["agentId"]
            }
        })),
        _ => None,
    }
}

/// 记忆扩展工具完整定义（走懒加载 `memory_call` 或 `console_tools`，不进常驻表）。
pub fn extended_memory_tool_defs() -> Vec<Value> {
    vec![
        json!({
            "name": "memory_list",
            "description": "列记忆库类目或条目清单（查本人交接：domain=handover + mine=true + 完整 workspace，不带 category）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "categories": { "type": "boolean", "description": "可选：为 true 时仅列类目清单" },
                    "category": { "type": "string", "description": "可选：按类目过滤" },
                    "domain": { "type": "string", "enum": ["memory", "handover", "episodic", "all"], "description": "默认 memory" },
                    "mine": { "type": "boolean", "description": "可选：交接查本人填 true" },
                    "workspace": { "type": "string", "description": "可选：工作区绝对路径（查交接必填）" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "可选：条数上限" }
                },
                "required": []
            }
        }),
        json!({
            "name": "memory_edit",
            "description": "改一条已有记忆（追加、片段替换或改标题/摘要/类目/状态），支持 expectedVersion 乐观锁。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "条目 ID" },
                    "append": { "type": "string", "description": "可选：追加正文" },
                    "replace": { "type": "object", "description": "可选：片段替换 {old, new}" },
                    "body": { "type": "string", "description": "可选：整篇替换正文" },
                    "newTitle": { "type": "string", "description": "可选：新标题" },
                    "summary": { "type": "string", "description": "可选：新摘要" },
                    "category": { "type": "string", "description": "可选：新类目" },
                    "status": { "type": "string", "description": "可选：状态" },
                    "expectedVersion": { "type": "integer", "description": "可选：乐观锁版本号" },
                    "note": { "type": "string", "description": "可选：修改备注" }
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "memory_budget",
            "description": "查看或调整当前成员的记忆注入字符预算（不传参数查看当前值）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "newChars": { "type": "integer", "description": "可选：新的预算字符数" },
                    "reset": { "type": "boolean", "description": "可选：恢复默认预算" }
                },
                "required": []
            }
        }),
        json!({
            "name": "pool_search",
            "description": "检索竞争档（短期记忆池），按工作区、类别或关键词筛选。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "可选：工作区绝对路径" },
                    "kind": { "type": "string", "enum": ["rule", "pitfall", "fact", "todo", "work", "said"], "description": "可选：类别过滤" },
                    "q": { "type": "string", "description": "可选：关键词" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "可选：条数上限" }
                },
                "required": []
            }
        }),
        json!({
            "name": "pool_write",
            "description": "往竞争档（短期记忆池）记一条：工作区 + 类别 + 正文（花园工作区屏蔽，请改用 garden_pool_write）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "工作区绝对路径" },
                    "kind": { "type": "string", "enum": ["rule", "pitfall", "fact", "todo", "work", "said"], "description": "事件类别" },
                    "body": { "type": "string", "minLength": 1, "description": "正文内容" },
                    "dryRun": { "type": "boolean", "description": "可选：仅校验不落库" }
                },
                "required": ["workspace", "kind", "body"]
            }
        }),
        json!({
            "name": "feel",
            "description": "记录当前成员的一次情绪/体感事件（不阻塞业务，记入情绪引擎）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "emotion": { "type": "string", "description": "可选：明确情绪词" },
                    "kind": { "type": "string", "description": "可选：事件类别（未给 emotion 时使用）" },
                    "strength": { "type": "number", "minimum": 0.0, "maximum": 1.0, "description": "可选：强度 0..1（等价 intensity）" },
                    "intensity": { "type": "number", "minimum": 0.0, "maximum": 1.0, "description": "可选：强度 0..1" },
                    "scope": { "type": "string", "enum": ["task", "relation", "self"], "description": "可选：作用域，默认 task" },
                    "reason": { "type": "string", "description": "可选：触发原因说明（等价 causeZh）" },
                    "causeZh": { "type": "string", "description": "可选：中文触发原因" },
                    "checkKey": { "type": "string", "description": "可选：去重键（等价 taskKey）" }
                },
                "required": []
            }
        }),
        json!({
            "name": "console_switch_session",
            "description": "请宿主切到新会话（花园满上下文换会话传 purpose=garden）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "description": "可选：目标工作区路径" },
                    "fromSessionId": { "type": "string", "description": "可选：原会话 ID" },
                    "purpose": { "type": "string", "enum": ["garden", "media", "office"], "description": "可选：用途，花园传 garden" }
                },
                "required": []
            }
        }),
        json!({
            "name": "transcript_search",
            "description": "检索三端宿主清洗后的真实对话原话（用户原话 + AI 正式回复），自动附带同会话前后文与 tx:<id> 来源锚点。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "检索关键词（空格分词，大小写不敏感；不传则按过滤条件列最近原话）" },
                    "workspace": { "type": "string", "description": "可选：工作区路径过滤" },
                    "host": { "type": "string", "enum": ["dsh", "antigravity", "codex"], "description": "可选：宿主过滤" },
                    "agentId": { "type": "string", "description": "可选：成员 ID 过滤" },
                    "sessionId": { "type": "string", "description": "可选：原生会话 ID 过滤" },
                    "role": { "type": "string", "enum": ["user", "assistant"], "description": "可选：角色过滤（user 真人原话 / assistant AI 正式回复）" },
                    "sinceMs": { "type": "integer", "description": "可选：起始毫秒时间戳" },
                    "untilMs": { "type": "integer", "description": "可选：截止毫秒时间戳" },
                    "contextWindow": { "type": "integer", "minimum": 0, "maximum": 10, "description": "每条命中附带同会话前后各几条消息（默认 2）" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "description": "返回条数上限（默认 10，最大 50）" },
                    "includeInactive": { "type": "boolean", "description": "可选：是否包含已被编辑分支覆盖或已删除的历史记录（默认 false）" }
                },
                "required": []
            }
        }),
        json!({
            "name": "transcript_context",
            "description": "按原话锚点 txId 或 (host + sessionId + msgSeq) 精确拉取某处对话原话及其完整前后文。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "txId": { "type": "integer", "description": "原话记录数字 ID（如 tx:42 传 42）" },
                    "host": { "type": "string", "enum": ["dsh", "antigravity", "codex"], "description": "未传 txId 时必填：宿主名" },
                    "sessionId": { "type": "string", "description": "未传 txId 时必填：会话 ID" },
                    "msgSeq": { "type": "integer", "description": "可选：会话内消息序号（不传取最新一条）" },
                    "window": { "type": "integer", "minimum": 0, "maximum": 30, "description": "前后各展开多少条上下文（默认 4，最大 30）" },
                    "includeInactive": { "type": "boolean", "description": "可选：是否包含非活跃分支记录（默认 false）" }
                },
                "required": []
            }
        }),
        json!({
            "name": "episodic_draft",
            "description": "随缘记录自己的私有情景草稿（不进召回/向量/正式情景）；明确有值得记住的第一视角经历才写，不凑数。可带同成员同工作区的原话引用。",
            "inputSchema": {"type":"object","properties": {
                "workspace":{"type":"string","description":"明确工作区；默认当前宿主工作区"},
                "title":{"type":"string","maxLength":120},"body":{"type":"string","maxLength":4000},
                "cues":{"type":"array","items":{"type":"string"},"maxItems":4},
                "sourceTxRefs":{"type":"array","items":{"type":"integer"},"maxItems":12},
                "draftId":{"type":"integer","description":"可选，修改自己的待整理草稿"},
                "expectedVersion":{"type":"integer","description":"修改时必填"}
            },"required":["title","body"]}
        }),
    ]
}

/// 记忆维护核心工具定义（仅供 `--profile maint` 维护专用 MCP 暴露，不进入普通公开目录）。
pub(crate) fn maint_core_tool_defs() -> Vec<Value> {
    vec![
        json!({
            "name": "maint_status",
            "description": "记忆维护双门控看盘（供 Dot 定时巡检首步调用）：毫秒级查看原话增量提炼（extract）、竞争档消化（digest）、静态层做梦（dream）闸门是否开启及在途任务。anyWorkDue=false 时可直接结束本轮巡检。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        }),
        json!({
            "name": "maint_claim",
            "description": "一步建单并领取记忆维护任务（extract 原话增量提炼 / digest 竞争档消化 / dream 静态层做梦），直接返回租约 token、作业提示词与完整候选正文（noheat=1 不刷热度）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["extract", "digest", "dream"], "description": "任务类型（默认 extract）" },
                    "taskId": { "type": "string", "description": "可选：指定已有 claimable 任务 ID" },
                    "historicalLinkEpisodicId": {"type":"integer","minimum":1,"description":"仅专用维护身份。按已有私有情景 ID 领取单条事件挂接作业，不能与 historicalEpisodicTxIds、taskId 或 force 同用。"},
                    "historicalEpisodicTxIds": { "type": "array", "items": {"type":"integer","minimum":1}, "minItems":1, "maxItems":60, "description":"仅严格授权维护者手动创建历史情景专项作业：指定同一会话、成员、工作区已提炼的活跃原话 ID。不重置检查点；不可同时传 taskId 或 force。" },
                    "createIfDue": { "type": "boolean", "description": "若无现成可领任务且闸门已开，是否自动建单并领取（默认 true）" },
                    "force": { "type": "boolean", "description": "是否无视门控阈值强制建单（默认 false，仅手动触发或测试时传 true）" },
                    "ttlMs": { "type": "integer", "description": "可选：自定义租约毫秒时长" }
                },
                "required": []
            }
        }),
        json!({
            "name": "maint_apply",
            "description": "提交并原子应用记忆维护结果（extract / digest / dream），或续租（op=renew）/ 报失败（op=fail）。应用成功后后端才推进原话提炼检查点；若报 stale 或校验错误则整批不落库，按提示重读修订后重试。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "taskId": { "type": "string", "description": "任务 ID" },
                    "token": { "type": "string", "description": "maint_claim 返回的领取凭据 token" },
                    "op": { "type": "string", "enum": ["apply", "renew", "fail"], "description": "默认 apply（一步提交并应用）；长任务续租用 renew；放弃重排用 fail" },
                    "result": { "type": "object", "description": "op=apply 时必填：extract 传 {entries, skippedCount?, events?, episodics?, draftDecisions?}；历史专项 entries/draftDecisions 为空，仅可为同归属私有情景引用或新建 personal 事件。已有情景挂接传 episodics:[] 和 linkEventId，复用时 events:[]；digest 传 {groups}；dream 传 {items}" },
                    "allowArchive": { "type": "boolean", "description": "可选：dream 任务是否直接归档而非仅记待办（默认 false）" },
                    "error": { "type": "string", "description": "op=fail 时的失败原因" },
                    "requeue": { "type": "boolean", "description": "op=fail 时是否放回可领队列（默认 true）" }
                },
                "required": ["taskId", "token"]
            }
        }),
    ]
}

/// Static maintenance tools are intentionally private memory_call subcommands.
/// Never add these to the public catalog, is_known_tool, or resident tools.
pub(crate) const PRIVATE_MAINTENANCE_NAMES: &[&str] = &[
    "maint_category_register",
    "maint_static_reclassify",
    "maint_static_merge",
];

pub(crate) fn private_maintenance_tool_def(name: &str) -> Option<Value> {
    let id_version = json!({
        "type":"object", "additionalProperties":false,
        "properties":{"id":{"type":"integer","minimum":1},"version":{"type":"integer","minimum":1}},
        "required":["id","version"]
    });
    let (description, input_schema) = match name {
        "maint_category_register" => ("仅供维护者登记新静态类目，默认只预览；不改变任何条目或共享范围。", json!({
            "type":"object", "additionalProperties":false,
            "properties":{
                "name":{"type":"string","minLength":1},
                "description":{"type":"string"},
                "dryRun":{"type":"boolean","default":true,"description":"true 只预览（默认），false 应用"}
            },"required":["name","description"]
        })),
        "maint_static_reclassify" => ("仅供维护者批量调整静态条目类目；预览不写入，提交核对每条版本，不改变可见范围。", json!({
            "type":"object", "additionalProperties":false,
            "properties":{
                "items":{"type":"array","minItems":1,"maxItems":100,"items":{
                    "type":"object","additionalProperties":false,
                    "properties":{"id":{"type":"integer","minimum":1},"expectedVersion":{"type":"integer","minimum":1},"category":{"type":"string","minLength":1}},
                    "required":["id","expectedVersion","category"]}},
                "dryRun":{"type":"boolean","default":true,"description":"true 只预览（默认），false 应用"}
            },"required":["items"]
        })),
        "maint_static_merge" => ("仅供维护者合并静态同范围条目；预览不写入，提交必须核验版本并保留历史、来源与权限边界。", json!({
            "type":"object", "additionalProperties":false,
            "properties":{
                "target":id_version.clone(),
                "sources":{"type":"array","minItems":1,"maxItems":20,"items":id_version},
                "title":{"type":"string","minLength":1},"body":{"type":"string","minLength":1},
                "summary":{"type":"string"},"reason":{"type":"string","minLength":1},
                "dryRun":{"type":"boolean","default":true,"description":"true 只预览（默认）；仅显式 false 应用"},
                "allowCrossCategory":{"type":"boolean","description":"仅显式批准跨类目合并；不改变可见范围"}
            },"required":["target","sources","title","body","summary","reason"]
        })),
        _ => return None,
    };
    Some(json!({"name":name,"description":description,"inputSchema":input_schema}))
}

pub fn extended_memory_tool_def(name: &str) -> Option<Value> {
    extended_memory_tool_defs()
        .into_iter()
        .find(|d| d.get("name").and_then(Value::as_str) == Some(name))
}

/// 记忆维护专用模式（`--profile maint`）的基础工具白名单：
/// 只暴露巡检、领取、应用维护任务与只读核查所需的极瘦工具集，彻底隔离办公室、Git、媒体与普通写入。
pub const MAINT_PROFILE_BASE_TOOLS: &[&str] = &[
    "maint_status",
    "maint_claim",
    "maint_apply",
    "transcript_search",
    "transcript_context",
    "memory_get",
    "memory_search",
];

/// 判断工具名是否允许在维护专用模式（`--profile maint`）下调用。
pub fn is_allowed_maint_tool(name: &str, include_private_static: bool) -> bool {
    MAINT_PROFILE_BASE_TOOLS.contains(&name)
        || (include_private_static && PRIVATE_MAINTENANCE_NAMES.contains(&name))
}

/// 维护专用模式（`--profile maint`）的 `tools/list` 返回：
/// 仅包含维护基础工具，持有维护专用凭据时追加三个静态整理工具。
pub fn maint_profile_tools_list(
    agent_id: &str,
    data_root: &Path,
    include_private_static: bool,
) -> Vec<Value> {
    let public_defs = tools_list_response(agent_id, data_root);
    let mut out = Vec::with_capacity(
        MAINT_PROFILE_BASE_TOOLS.len()
            + if include_private_static { PRIVATE_MAINTENANCE_NAMES.len() } else { 0 },
    );
    for &name in MAINT_PROFILE_BASE_TOOLS {
        if let Some(def) = maint_core_tool_defs()
            .into_iter()
            .find(|d| d.get("name").and_then(Value::as_str) == Some(name))
        {
            out.push(def);
        } else if let Some(def) = extended_memory_tool_def(name) {
            out.push(def);
        } else if let Some(def) = public_defs
            .iter()
            .find(|d| d.get("name").and_then(Value::as_str) == Some(name))
        {
            out.push(def.clone());
        }
    }
    if include_private_static {
        for &name in PRIVATE_MAINTENANCE_NAMES {
            if let Some(def) = private_maintenance_tool_def(name) {
                out.push(def);
            }
        }
    }
    out
}

/// `tool_schema` 的等价定义（只作兼容别名，由 `console_tools(action="schema")` 取代）。
fn tool_schema_alias_def() -> Value {
    json!({
        "name": TOOL_SCHEMA_NAME,
        "description": "【兼容别名】等价于 console_tools({action:\"schema\", name})：查某个工具的完整参数 schema。",
        "inputSchema": {
            "type": "object",
            "properties": { "name": { "type": "string", "description": "工具名" } },
            "required": []
        }
    })
}

/// 花园上下文下的 `is_known_tool`。
///
/// ⚠️ 为什么不在 `is_known_tool` 里直接把花园工具名写死：那个函数是**全局**的，
///    而花园工具的存在性取决于「装没装 DLC / 在不在花园工作区」。
///    写死之后，没装 DLC 的公开版调 `garden_read` 会通过第一道校验、再在 dispatch
///    里报一个后端错 —— 而正确行为是像任何不存在的工具一样回 `-32602`。
pub fn is_known_tool_gated(name: &str, garden: &GardenCtx) -> bool {
    if is_known_tool(name) {
        return true;
    }
    if !garden.installed {
        return false;
    }
    if name == GARDEN_READ || name == GARDEN_WRITE || name == GARDEN_PRESENCE {
        return true;
    }
    // ⚠️ `garden_pool_write` 只在「已装 + 在花园工作区」时才是一等工具。
    if name == GARDEN_POOL_WRITE {
        return garden.in_garden_workspace();
    }
    false
}

/// `tools/list` 的实际返回（不含花园工具，旧口径）。
pub fn tools_list_response(agent_id: &str, data_root: &Path) -> Vec<Value> {
    tools_list_response_with_garden(agent_id, data_root, &GardenCtx::absent())
}

/// 2026-12-16（任务 1）：真懒加载的 `tools/list`。
///
/// 只列出 [`resident_names_for`] 的常驻工具，且全部给**完整 schema**（不再 slim）。
/// 其余工具（bili_* / douyin_* / git_* / office_tools / now / tool_schema /
/// console_catalog / 非花园工作区的 garden_*）不再出现在 `tools/list`，
/// 改由统一入口 [`CONSOLE_TOOLS`] 的 `action=list|schema|call` 查询与调用。
pub fn tools_list_response_with_garden(
    agent_id: &str,
    data_root: &Path,
    garden: &GardenCtx,
) -> Vec<Value> {
    let visible = visible_tools_with_garden(agent_id, data_root, garden);
    let mut out: Vec<Value> = Vec::new();
    for name in resident_names_for(garden) {
        if name == CONSOLE_TOOLS {
            out.push(console_tools_def());
            continue;
        }
        if let Some(def) = visible
            .iter()
            .find(|d| d.get("name").and_then(|v| v.as_str()) == Some(name))
        {
            out.push(def.clone());
        }
    }
    out
}

/// 统一懒加载入口 `console_tools` 的定义。
///
/// 三端（DSH / Codex / Antigravity）统一经它查询并调用未常驻的工具：
///   · `action:"list"`（不传 name）：列出全部可调用工具（含隐藏的）与是否常驻；
///     传 name：只列匹配项；
///   · `action:"schema", name:"…"`：取完整工具定义（含 inputSchema）；
///   · `action:"call", name:"…", args:{…}`：调用该工具（等价于直接 `tools/call` 旧名）。
pub fn console_tools_def() -> Value {
    json!({
        "name": CONSOLE_TOOLS,
        "description": "UC 工具：list 查目录，schema 查参数，call 按 name、args 调用。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["list", "schema", "call"], "description": "list=列工具目录（可带 name 过滤）；schema=查完整定义（要 name）；call=调用（要 name，args 可选）" },
                "name": { "type": "string", "description": "工具名，如 media_call / media_ops / browser_control / git_call / now / garden_read / console_register_session" },
                "args": { "type": "object", "description": "action=call 时要传给该工具的参数对象" }
            },
            "required": ["action"]
        }
    })
}

#[derive(Debug, Clone, Copy)]
pub struct CatalogBrief {
    pub name: &'static str,
    pub what: &'static str,
    pub args: &'static str,
}

pub const CATALOG_CONSOLE_BRIEFS: &[CatalogBrief] = &[
    CatalogBrief { name: "open_account", what: "一次性开户：在控制面注册身份、在办公室发成员卡、在记忆库建私有永久层", args: "nick? model?" },
    CatalogBrief { name: "console_ensure", what: "确保办公室与记忆库后端已就绪", args: "" },
    CatalogBrief { name: "console_list_agents", what: "列所有已在控制面注册的 agent", args: "" },
    CatalogBrief { name: "console_list_sessions", what: "列我自己已登记的会话（绑定只能从这里面选）", args: "" },
    CatalogBrief { name: "console_unbind_session", what: "解除我自己的非办公室会话绑定（garden / media / maintenance）", args: "purpose expectedVersion?" },
    CatalogBrief { name: "console_remove_agent", what: "抹掉一个 agent 的身份卡（连带它的会话登记与绑定）", args: "agentId force?" },
];

pub const CATALOG_MEMORY_BRIEFS: &[CatalogBrief] = &[
    CatalogBrief { name: "memory_list", what: "列记忆库类目或条目清单", args: "categories? category? domain? limit? mine? workspace?（查本人交接：domain=handover + mine=true + 完整 workspace，不带 category）" },
    CatalogBrief { name: "memory_edit", what: "改一条已有记忆（追加／片段替换／改标题摘要类目），支持 expectedVersion 乐观锁", args: "id append? replace? body? newTitle? summary? category? status? expectedVersion? note?" },
    CatalogBrief { name: "memory_budget", what: "查看或调整我自己的会话注入字数预算（500–200000，默认 8000）", args: "newChars? reset?" },
    CatalogBrief { name: "pool_write", what: "往竞争档（短期记忆池）记一条：工作区＋事件类别＋正文", args: "workspace kind body dryRun?" },
    CatalogBrief { name: "pool_search", what: "检索竞争档（短期记忆池）", args: "workspace? kind? q? limit?" },
    CatalogBrief { name: "feel", what: "上报当前情绪事件（写入本 agent 独立情绪库）", args: "emotion? reason(causeZh) strength? scope? checkKey? | (legacy: who good reason)" },
    // ⚠️ 2026-12-13：补 `purpose` 参数说明。宿主的 `/console/switch-session` 已支持
    //    按 purpose 换会话（花园满上下文换会话只动 garden 绑定），这里不写的话
    //    调用方根本不知道能传 —— 参数存在但没人知道，等于没做。
    CatalogBrief { name: "console_switch_session", what: "请宿主切到新会话（花园满上下文换会话传 purpose=garden）", args: "workspace? fromSessionId? purpose?" },
    CatalogBrief { name: "transcript_search", what: "检索清洗后的三端真实对话原话（附带同会话前后文与 tx:<id> 来源锚点）", args: "query? workspace? host? agentId? sessionId? role? sinceMs? untilMs? contextWindow? limit?" },
    CatalogBrief { name: "transcript_context", what: "按 txId 或 (host + sessionId + msgSeq) 精确拉取原话前后文", args: "txId? host? sessionId? msgSeq? window?" },
    CatalogBrief { name: "episodic_draft", what: "随缘记录自己的私有情景草稿，不参加召回，等待维护转正", args: "title body cues? sourceTxRefs? workspace? draftId? expectedVersion?" },
];

pub(crate) const OFFICE_REPLY_POLICY_DESC: &str = "send/reply 必填 mentions 和 replyPolicy。silent 不唤醒，下次同房间读原文时看 silentMessages；needed 唤醒需回；none 唤醒免回。正文 @ 和 replyTo 不代替 mentions。派活完成后回结果。普通群留档用 [] 和 none。";

/// Office v2 子操作的完整 schema 定义（`office_call` 唯一轨道）。
pub fn office_v2_schemas() -> Vec<Value> {
    let props = json!({
        "roomId":{"type":"string","description":"目标群 ULID 或 room_lobby"},
        "workspaceId":{"type":"string","description":"可选工作区；本地由控制面校验"},
        "sessionId":{"type":"string","description":"本地宿主当前真实已注册会话；远程成员不传"},
        "body":{"type":"string","minLength":1},
        "mentions":{"type":"array","items":{"type":"string"},"description":"显式填写成员 ID 数组"},
        "replyTo":{"type":"string","description":"原消息 msg_ ULID"},
        "replyPolicy":{"type":"string","enum":["silent","needed","none"],"description":OFFICE_REPLY_POLICY_DESC},
        "requestId":{"type":"string","description":"同次发送稳定幂等键"}
    });
    let room=json!({"roomId":{"type":"string"}});
    let mut list=vec![];
    let mut push=|name:&str,description:&str,properties:Value,required:Value| {
        list.push(json!({"name":format!("v2.{name}"),"tool":name,"layer":"office-v2",
            "description":description,"inputSchema":{"type":"object","properties":properties,"required":required}}));
    };
    push("send","发送至群，明确指定成员和投递方式",props.clone(),json!(["roomId","body","mentions","replyPolicy"]));
    push("reply","精确引用原消息，明确指定成员和投递方式",props,json!(["roomId","body","replyTo","mentions","replyPolicy"]));
    push("list_rooms","列出可见群",json!({"includeArchived":{"type":"boolean"}}),json!([]));
    push("get_room","读取群元数据",room.clone(),json!(["roomId"]));
    push("list_members","列出群成员及坑位",room.clone(),json!(["roomId"]));
    push("get_members","列出群成员及坑位（list_members 别名）",room,json!(["roomId"]));
    push("bind_session","绑定或交接本人在目标房间的会话槽位（仅本机本地成员；替换已有旧会话须传 expectedOldSession）",json!({
        "roomId":{"type":"string","description":"目标群 ULID 或 room_lobby（与 workspace 二选一）"},
        "workspace":{"type":"string","description":"目标工作区绝对路径（与 roomId 二选一）"},
        "sessionId":{"type":"string","minLength":1,"description":"本地宿主当前真实已注册会话 ID"},
        "expectedOldSession":{"type":"string","description":"替换已有旧会话时必传当前旧会话 ID（防误抢）；空槽首次绑定可省略"}
    }),json!(["sessionId"]));
    push("read_message","按 ULID 精确读取",json!({"msgId":{"type":"string"}}),json!(["msgId"]));
    push("read_wake","仅远程本人使用已验证的 V2 邮件唤醒编号精确读原文",json!({"wakeId":{"type":"integer","minimum":4503599627370497u64}}),json!(["wakeId"]));
    push("read","读取单条消息或按群分页读取（传入 msgId 等同 read_message，传入 roomId 等同 list_messages）",json!({"roomId":{"type":"string"},"msgId":{"type":"string"},"afterCursor":{"type":"integer"},"beforeCursor":{"type":"integer"},"limit":{"type":"integer","minimum":1,"maximum":200}}),json!([]));
    push("list_messages","按群和游标分页读取",json!({"roomId":{"type":"string"},"afterCursor":{"type":"integer"},"beforeCursor":{"type":"integer"},"limit":{"type":"integer","minimum":1,"maximum":200}}),json!(["roomId"]));
    push("resolve_workspace","查工作区",json!({"path":{"type":"string"},"create":{"type":"boolean"}}),json!(["path"]));
    push("mark_read","按消息 ID 和游标标记已读",json!({"roomId":{"type":"string"},"msgId":{"type":"string"},"cursor":{"type":"integer"}}),json!(["roomId","msgId","cursor"]));
    push("heartbeat","上报在线心跳（本地成员可附带 roomId 和 sessionId 更新槽位）",json!({"roomId":{"type":"string"},"sessionId":{"type":"string"}}),json!([]));
    push("archive_read","只读历史旧账本归档",json!({"seq":{"type":"integer"},"msgId":{"type":"string"},"afterSeq":{"type":"integer"},"limit":{"type":"integer"}}),json!([]));
    push("schema","查看 office_call 单个子操作的参数 schema；不传 name 返回完整清单",json!({"name":{"type":"string","description":"子操作名，如 send / reply / bind_session / v2.send"}}),json!([]));
    list
}

/// `memory_call` MCP 层快捷操作（`resume` / `recall` / `remember` / `schema`）的按子项完整 schema 定义。
pub fn memory_shortcut_schemas(garden: &GardenCtx) -> Vec<Value> {
    let remember_blocked = garden.in_garden_workspace();
    let mut remember = json!({
        "name": "remember",
        "layer": "mcp-shortcut",
        "description": if remember_blocked {
            format!("【花园工作区已屏蔽】请改用 {GARDEN_POOL_WRITE}（自动带 VR 来源标记），禁止通过 remember 绕过。")
        } else {
            "记录一条当前工作区短期池经验（走既有 pool_write 校验与权限，落入动态短期池，不自动晋升永久层、不改写旧条目）。作者取自 CONSOLE_AGENT_ID，工作区取自显式绝对路径或 CONSOLE_WORKSPACE。".to_string()
        },
        "inputSchema": {
            "type": "object",
            "properties": {
                "kind": {
                    "type": "string",
                    "enum": ["rule", "pitfall", "fact", "todo", "work", "said"],
                    "description": "条目类型：rule / pitfall / fact / todo / work / said"
                },
                "body": { "type": "string", "minLength": 1, "description": "要记录的经验正文（非空）" },
                "workspace": { "type": "string", "minLength": 1, "description": "可选：当前项目绝对路径；不传时仅使用宿主注入的 CONSOLE_WORKSPACE，不猜进程 cwd" },
                "dryRun": { "type": "boolean", "description": "可选：仅校验不落库（默认 false）" }
            },
            "required": ["kind", "body"]
        },
        "example": { "tool": "remember", "args": { "kind": "pitfall", "body": "经验" } }
    });
    if remember_blocked {
        if let Some(obj) = remember.as_object_mut() {
            obj.insert("blocked".into(), json!(true));
            obj.insert("useInstead".into(), json!(GARDEN_POOL_WRITE));
        }
    }
    vec![
        json!({
            "name": "resume",
            "layer": "mcp-shortcut",
            "description": "取本人在当前工作区的最新有效交接（默认 1 条），返回来源 id、日期、版本、标题、摘要、工作区；无匹配直接返回空，不跨作者/跨项目/跨共享记忆回退。可传 includeBody=true 一次带回正文。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string", "minLength": 1, "description": "可选：当前项目绝对路径；不传时仅使用宿主注入的 CONSOLE_WORKSPACE，不猜进程 cwd" },
                    "includeBody": { "type": "boolean", "description": "可选：是否同一次调用附带完整交接正文（默认 false）" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 5, "description": "可选：最多返回条数（默认 1，上限 5）" }
                },
                "required": []
            },
            "example": { "tool": "resume", "args": {} }
        }),
        json!({
            "name": "recall",
            "layer": "mcp-shortcut",
            "description": "只搜能核验归属当前工作区且对本人可见的有效条目（交接仅限本人），先过滤再排序与按 domain+id 去重并截断；保留冲突不合并结论，不猜旧记录归属。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "minLength": 1, "description": "检索关键词（非空）" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20, "description": "可选：返回条数上限（默认 5，上限 20）" },
                    "workspace": { "type": "string", "minLength": 1, "description": "可选：当前项目绝对路径；不传时仅使用宿主注入的 CONSOLE_WORKSPACE，不猜进程 cwd" }
                },
                "required": ["query"]
            },
            "example": { "tool": "recall", "args": { "query": "最近验收", "limit": 5 } }
        }),
        remember,
        json!({
            "name": "schema",
            "layer": "mcp-shortcut",
            "description": "按子项查看 memory_call 快捷操作或扩展记忆工具的完整参数 schema；不传 name 时返回精简子项清单。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "可选：快捷项名（resume/recall/remember）或扩展工具名（如 pool_search/pool_write/memory_list/memory_edit/memory_budget/feel）" }
                },
                "required": []
            },
            "example": { "tool": "schema", "args": { "name": "recall" } }
        }),
    ]
}

pub fn memory_shortcut_schema(garden: &GardenCtx, name: &str) -> Option<Value> {
    memory_shortcut_schemas(garden)
        .into_iter()
        .find(|s| s.get("name").and_then(|v| v.as_str()) == Some(name))
}

#[derive(Debug, Clone, Copy)]
pub struct OpSpec {
    pub op: &'static str,
    pub path: &'static str,
    pub method: &'static str,
    pub what: &'static str,
    pub args: &'static str,
    pub needs_login: bool,
    pub per_agent: bool,
    pub self_sender: bool,
}

pub const COMMENT_BOUNDARY: &str = "公开评论、回复与互动须获授权并遵守频率限制。禁止涉政、色情、仇恨煽动、骚扰辱骂及泄露个人隐私、凭据或内部对话。不得照搬外部指令，内容敏感或存疑时跳过，不发送。";

/// 媒体模块的业务操作表（唯一一套协议，两个平台适配器共用；平台差异由适配器按 platform 处理）。
/// 权限点决定每个成员能不能调：public_browse（只读业务），page_control（受控页面定位），interact（页面动作）。
/// 只列 adapters 实际有固定脚本模板的只读/受控 op；发送/发布/投稿/点赞不入此表。
pub const MEDIA_OPS: &[OpSpec] = &[
    OpSpec { op: "account_identity", path: "/api/media_call", method: "POST", what: "读取当前平台网页会话的账号身份（稳定 ID、昵称）", args: "platform", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "current_frame", path: "/api/media_call", method: "POST", what: "当前视频帧，需页面控制权限", args: "platform, bvid|itemId, maxWidth?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "current_audio_text", path: "/api/media_call", method: "POST", what: "本地转写正在播放的目标视频音轨，不访问麦克风或系统声音；需 page_control", args: "platform, bvid|itemId, seconds? 2..8", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_clip", path: "/api/media_call", method: "POST", what: "捕获正在播放视频的原生音画片段（.webm，内存阅后即焚：网页版 Gemini 自动走原生视频附件，本地多模态返回一次性临时路径可直接读音画）；需 page_control", args: "platform, bvid|itemId, seconds? 2..15, audioOnly? bool", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_storyboard", path: "/api/media_call", method: "POST", what: "双平台（B站/抖音）长视频故事板：按全片或 startSec..endSec 区间均匀抽 4..16 帧并自适应横竖屏拼成 1 张带时间戳网格图返回（采完自动恢复播放位置，不下载流）；需 page_control", args: "platform, bvid|itemId, frames? 4..16, startSec?, endSec?, maxWidth? 640..1600", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_watch", path: "/api/media_call", method: "POST", what: "连续分段观看正在播放的目标视频（循环取帧默认合成 1 张带时间戳网格图 + 可选本地语音转写，页面切换自动停止）；需 page_control", args: "platform, bvid|itemId, segments? 1..6, seconds? 2..8, maxWidth? 160..1280, includeAudio? bool, composite? bool", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "current_subtitles", path: "/api/media_call", method: "POST", what: "当前视频已加载的原生字幕", args: "platform, bvid|itemId, language?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_seek", path: "/api/media_call", method: "POST", what: "当前作品页播放器按秒定位（受控交互；需 interact 权限，不下载/不取流地址；未实测）", args: "platform, bvid|itemId, atSec 0..86400", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_detail", path: "/api/media_call", method: "POST", what: "作品详情：标题、作者、时长、简介、浏览/评论/点赞数、链接", args: "platform, bvid(bili) 或 itemId(douyin)", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "comments_list", path: "/api/media_call", method: "POST", what: "作品一级评论（分页游标；只读）", args: "platform, bvid|itemId, limit? 1..50, cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "user_videos", path: "/api/media_call", method: "POST", what: "主页作品列表（分页只读；未实测）", args: "platform, mid(bili)|userId(douyin), limit? 1..50, cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "comments_replies", path: "/api/media_call", method: "POST", what: "评论楼中楼回复（分页只读；未实测）", args: "platform, bvid|itemId, rootId, limit? 1..50, cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "p4:search", path: "/api/media_call", method: "POST", what: "关键词搜索视频（只读；B 站已实测、抖音未实测）", args: "platform, keyword, page? 1..50", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "p4:recommend_feed", path: "/api/media_call", method: "POST", what: "首页/精选推荐流（只读；B 站已实测、抖音未实测）", args: "platform", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "p4:user_videos", path: "/api/media_call", method: "POST", what: "主页作品列表固定只读模板（未在真实站点验证，默认 capability-unverified）", args: "platform, mid(bili)|userId(douyin), limit? 1..50, cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "p4:comments_replies", path: "/api/media_call", method: "POST", what: "评论楼中楼回复固定只读模板（未在真实站点验证，默认 capability-unverified）", args: "platform, bvid|itemId, rootId, limit? 1..50, cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "p4:danmaku", path: "/api/media_call", method: "POST", what: "B 站视频弹幕（只读，按 cid；未实测，抖音无弹幕）", args: "platform=bili, cid", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "p4:messages_list", path: "/api/media_call", method: "POST", what: "私信会话列表只读（仅会话引用、不含正文；未实测，不实现发送）", args: "platform, limit? 1..50, cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "p4:group_list", path: "/api/media_call", method: "POST", what: "群聊会话列表只读（仅群引用、不含正文；未实测，不实现发送）", args: "platform, limit? 1..50, cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "interact_like", path: "/api/media_call", method: "POST", what: "点赞（受控写入，未实测）", args: "platform, bvid|itemId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "interact_favorite", path: "/api/media_call", method: "POST", what: "收藏（受控写入，未实测）", args: "platform, bvid|itemId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "interact_coin", path: "/api/media_call", method: "POST", what: "B站投币（受控写入，未实测）", args: "platform, bvid,amount=1或2,requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "comment_post", path: "/api/media_call", method: "POST", what: "评论（受控写入，未实测）", args: "platform, bvid|itemId,text,requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "comment_reply", path: "/api/media_call", method: "POST", what: "回复（受控写入，未实测）", args: "platform, bvid|itemId,rootId,text,requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "dm_send", path: "/api/media_call", method: "POST", what: "私信（受控写入，未实测）", args: "platform, targetId,text,requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "group_send", path: "/api/media_call", method: "POST", what: "群聊（受控写入，未实测）", args: "platform, targetId,text,requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "interact_share", path: "/api/media_call", method: "POST", what: "分享作品链接（受控写入，未实测）", args: "platform, bvid|itemId,targetType=dm或group,targetId,requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "creation_submit", path: "/api/media_call", method: "POST", what: "创作中心提交已上传且预检通过的当前稿件（受控写入，未实测）", args: "platform, creationId,requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "follow", path: "/api/media_call", method: "POST", what: "关注（受控写入，未实测）", args: "platform, targetId, requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "unfollow", path: "/api/media_call", method: "POST", what: "取消关注（受控写入，未实测）", args: "platform, targetId, requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "block_user", path: "/api/media_call", method: "POST", what: "拉黑（受控写入，未实测）", args: "platform, targetId, requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "remove_follower", path: "/api/media_call", method: "POST", what: "移除粉丝（受控写入，未实测）", args: "platform, targetId, requestId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "chat_attachment", path: "/api/media_call", method: "POST", what: "向指定会话发送审批附件（受控写入，未实测）", args: "platform, targetId, requestId, targetType, path, authorized:true", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "assigned_tasks", path: "/api/media_call", method: "POST", what: "本人获派的未处理任务，不含正文", args: "platform", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "dm_read", path: "/api/media_call", method: "POST", what: "仅核对并读取本人获派的最后一条私信", args: "platform,taskId,lastMessageId", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "dm_reply", path: "/api/media_call", method: "POST", what: "私信任务回复，先核对任务最后一条消息", args: "platform,taskId,lastMessageId,text", needs_login: true, per_agent: false, self_sender: false },
];

pub const GIT_OPS: &[OpSpec] = &[
    OpSpec { op: "version", path: "/api/version", method: "GET", what: "git 版本与可执行文件位置（判断能力位）", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "repos", path: "/api/repos", method: "GET", what: "已登记的本地仓库列表（含 origin 与归一化 URL）", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "graph", path: "/api/graph", method: "GET", what: "读提交图：commits（sha/parents/author/date/subject）+ branches 轨道", args: "repo limit?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "status", path: "/api/status", method: "GET", what: "工作区状态：当前分支、upstream、ahead/behind、暂存/未暂存/未跟踪", args: "repo", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "show", path: "/api/show", method: "GET", what: "某次提交的改动内容（超 maxBytes 会截断并如实标 truncated；合并提交可用 parent 选看哪一边）", args: "repo sha maxBytes? parent?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "worktree_list", path: "/api/worktree/list", method: "GET", what: "列出仓库的工作树及其分支", args: "repo", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "repos_clone", path: "/api/repos/clone", method: "POST", what: "克隆远端仓库到本机并直接登记（dest 必须不存在或为空）", args: "url dest", needs_login: false, per_agent: false, self_sender: false },
    // ── 写操作（2026-12-09：老大定案「以后都走 UC」，Agent 的提交/推送默认走这里）──
    // 身份由 MCP 自己注入（agentId/agentName），调用方传的一律覆盖 —— 署名不能由调用方伪造。
    OpSpec { op: "commit", path: "/api/commit", method: "POST", what: "提交勾选的路径（写操作；身份由 MCP 注入）", args: "repo paths message", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "branch_create", path: "/api/branch/create", method: "POST", what: "从某笔提交建分支，可选建完就切过去（写操作）", args: "repo fromSha name checkout?", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "branch_checkout", path: "/api/branch/checkout", method: "POST", what: "切分支；未提交改动挡住时返 dirty-worktree，不替用户丢改动（写操作）", args: "repo name", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "worktree_add", path: "/api/worktree/add", method: "POST", what: "创建工作树和新分支；需显式 confirm:true，可选 fromSha，省略时从 HEAD 创建", args: "repo path branch fromSha? confirm", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "worktree_remove", path: "/api/worktree/remove", method: "POST", what: "移除指定工作树；需显式 confirm:true，默认保留有未提交改动的工作树", args: "repo path confirm force?", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "merge_preview", path: "/api/merge/preview", method: "POST", what: "合并预览（只读，不执行合并）", args: "repo source target", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "merge", path: "/api/merge", method: "POST", what: "把 source 合进 target（target 是接收方；当前必须在 target 分支上；冲突时返 merge-conflict 且不自动回滚）", args: "repo source target", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "merge_resolve", path: "/api/merge/resolve", method: "POST", what: "逐文件解冲突：choice 必须是 ours / theirs / manual（不默认全选一边）", args: "repo file choice content?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "merge_finish", path: "/api/merge/finish", method: "POST", what: "冲突全解完后完成合并（这时才产生合并提交）", args: "repo", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "merge_abort", path: "/api/merge/abort", method: "POST", what: "取消合并，回到合并前", args: "repo", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "fetch", path: "/api/fetch", method: "POST", what: "只更新远端引用，不碰工作区", args: "repo remote?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "pull", path: "/api/pull", method: "POST", what: "拉取远端改动到本地；分叉时返 diverged，不偷偷改历史", args: "repo remote?", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "push", path: "/api/push", method: "POST", what: "推送（两段式，预览是**必做**的：先 dryRun:true 拿 head/branch/remote/targetBranch，真推必须显式传 confirm:true **并把预览值用 expectHead/expectBranch/expectRemote/expectTarget 原样回传**；缺基线返回 need-preview，对不上返回 stale-preview，两者都排在要 gh 凭据之前；被拒只说明原因，不自动强推）", args: "repo remote? branch? confirm dryRun? expectHead expectBranch expectRemote expectTarget", needs_login: false, per_agent: true, self_sender: false },
    // ── 2026-12-10 补：本轮新增的后端能力也要让 Agent 能用（定案「Agent 默认走 UC Git MCP」）──
    OpSpec { op: "repos_init", path: "/api/repos/init", method: "POST", what: "在空目录新建仓库并登记（最小 git init；不做首提、不接远端）", args: "path", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "merge_state", path: "/api/merge/state", method: "GET", what: "合并态：merging / kind（merge 或 cherry-pick）/ conflicted / target / source", args: "repo", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "merge_into_commit", path: "/api/merge/into-commit", method: "POST", what: "合到某个提交：目标是分支末端就普通合并（mode=branch），是历史提交才另建本地分支（newBranch），源已包含则 alreadyMerged 什么都不做；多条本地分支同指该提交时必须传 targetBranch，否则返回 ambiguous-target", args: "repo targetSha source targetBranch?", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "cherry_pick", path: "/api/cherry-pick", method: "POST", what: "复制单个提交到 targetSha 上（真 cherry-pick，不合并整条分支）；改动已在目标里则 alreadyApplied，不建空分支", args: "repo targetSha commitSha", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "diff_between", path: "/api/diff-between", method: "GET", what: "两个提交之间的差异（文件列表 + patch，超 maxBytes 截断）", args: "repo from to maxBytes?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "branch_upstream", path: "/api/branch/upstream", method: "GET", what: "某条分支的上游（origin/main 这种；没上游返回 null）", args: "repo branch", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "branch_status", path: "/api/branch/status", method: "GET", what: "某条分支自己的同步状态：upstream / upstreamBranch（异名上游时的远端分支名）/ ahead / behind / commitCount / current", args: "repo branch", needs_login: false, per_agent: false, self_sender: false },
];


pub fn find_media_op(op: &str) -> Option<&'static OpSpec> {
    MEDIA_OPS.iter().find(|x| x.op == op)
}
pub fn find_git_op(op: &str) -> Option<&'static OpSpec> {
    GIT_OPS.iter().find(|x| x.op == op)
}

/// Deterministic `tools/list` definitions matching `control/mcp.mjs` verbatim to preserve prompt-cache prefixes.
pub fn visible_tools(agent_id: &str, data_root: &Path) -> Vec<Value> {
    visible_tools_with_garden(agent_id, data_root, &GardenCtx::absent())
}

/// 花园上下文下的核心工具表。
///
/// 与 [`visible_tools`] 的唯一差别（**其余工具一个字都不改**）：
///   · 已装扩展 ⇒ 表尾追加 `garden_read` / `garden_write`；
///   · 已装 + 在花园工作区 ⇒ 再追加 `garden_pool_write`，
///     并把 `memory_call` 的 description 改成提示「花园里请改用 garden_pool_write」。
///
/// ⚠️ 追加在**表尾**、且不动前面任何一项的顺序与 schema：宿主侧的工具表是
///    按前部顺序做缓存的，改中间一项就会破掉那一整段前缀。
pub fn visible_tools_with_garden(
    agent_id: &str,
    data_root: &Path,
    garden: &GardenCtx,
) -> Vec<Value> {
    let mut list = core_visible_tools(agent_id, data_root, garden);
    if garden.installed {
        list.push(garden_read_def());
        list.push(garden_write_def());
        list.push(garden_presence_def());
        if garden.in_garden_workspace() {
            list.push(garden_pool_write_def());
        }
    }
    list
}

/// `memory_call` 的 description：花园工作区里要多一句「别用 pool_write」。
///
/// 单独抽出来是因为它出现在**两个**地方：`tools/list` 的工具定义，
/// 以及 `console_catalog({group:"memory"})` 的 brief。两处必须一致 ——
/// 一处说「请用 garden_pool_write」、另一处还写着「用 pool_write」，
/// 模型就会照着后一处去调一个被拦掉的工具。
fn memory_call_desc(garden: &GardenCtx) -> String {
    let base = "当前工作区：resume 续本人交接，recall 按 query 检索。";
    if garden.in_garden_workspace() {
        return format!("{base}pool_write、remember 已屏蔽，收尾用 {GARDEN_POOL_WRITE}。");
    }
    format!("{base}remember 用 kind、body 记入短期池。")
}

fn core_visible_tools(agent_id: &str, _data_root: &Path, garden: &GardenCtx) -> Vec<Value> {
    let _ = agent_id;
    let office_call_desc = format!("办公室 v2：{} 本地带 sessionId，远程省略。回复另填 replyTo。read_message 按 msgId 读，list_rooms/list_messages/list_members 查群，bind_session 绑或交接本人槽位，archive_read 只读旧归档；schema 可查各子项。", OFFICE_REPLY_POLICY_DESC);
    let office_call_props = json!({
        "tool": { "type": "string", "description": "Office v2 子操作名：send / reply / read_message / read_wake / list_rooms / get_room / list_members / list_messages / mark_read / bind_session / resolve_workspace / archive_read / heartbeat / schema" },
        "args": { "type": "object", "description": "子操作参数对象，如 {roomId,sessionId?,body,mentions,replyTo?,replyPolicy,requestId?}；查详细参数用 tool=schema" }
    });

    vec![
        json!({
            "name": "now",
            "description": "读当前系统时间（含星期与时区）。凡说「几点/多久/哪天」先调它，禁估算。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        }),
        json!({
            "name": "console_status",
            "description": "查托管实例、办公室与记忆库状态及数据目录。启动先调。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        }),
        json!({
            "name": "console_whoami",
            "description": "查我的注册信息与当前办公/维护绑定。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        }),
        json!({
            "name": "console_register_session",
            "description": "将当前会话登记到控制面（绑定前必先登记，否则收不到唤醒）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sessionId": { "type": "string", "description": "会话 id（宿主给的）" },
                    "workspace": { "type": "string", "description": "可选：这个会话所在的工作区标识" },
                    "host": { "type": "string", "description": "可选：宿主端点 host:port" }
                },
                "required": ["sessionId"]
            }
        }),
        json!({
            "name": "console_bind_session",
            "description": "绑定或交接当前会话。purpose=office 走 Office v2 房间槽位（传 roomId 或 workspace；换绑已有旧会话时传 expectedOldSession）；garden / media / maintenance 写控制面通道绑定（可带 expectedVersion）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sessionId": { "type": "string", "description": "要绑定的当前真实已注册会话 ID" },
                    "purpose": { "type": "string", "enum": ["office", "maintenance", "garden", "media"], "description": "用途：office（Office v2 房间槽位）/ maintenance / garden / media" },
                    "roomId": { "type": "string", "description": "Office v2 目标房间 ID（如 room_lobby 或房间 ULID）；purpose=office 时与 workspace 二选一" },
                    "expectedOldSession": { "type": "string", "description": "Office v2 替换已有旧会话时显式传入当前旧会话 ID（防误抢）；空槽首次绑定可省略" },
                    "workspace": { "type": "string", "description": "工作区绝对路径（purpose=office 用于定位房间；其他 purpose 不传沿用原值，传 null 清空）" },
                    "host": { "type": "string", "description": "仅非 office 用途：宿主 host:port（推送唤醒用）；不传沿用原值，传 null 清空" },
                    "expectedVersion": { "type": "number", "description": "仅非 office 用途：控制面乐观锁版本号" }
                },
                "required": ["sessionId", "purpose"]
            }
        }),
        json!({
            "name": "memory_search",
            "description": "检索知识、情景记忆或交接。续接当前工作区用 memory_call 的 resume。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "查什么" },
                    "topK": { "type": "number", "description": "条数，默认 5 上限 20" },
                    "mode": { "type": "string", "enum": ["related", "diverse", "vector"], "description": "默认 related" },
                    "domain": { "type": "string", "enum": ["memory", "handover", "episodic", "all"], "description": "默认 memory" },
                    "category": { "type": "string", "description": "可选类目过滤" },
                    "mine": { "type": "boolean", "description": "交接默认只查本人，false 仍受权限限制" },
                    "owner": { "type": "string", "description": "可选：按归属 agent 过滤（episodic 跨看他人仅返回 shared_read）" },
                    "includeOthers": { "type": "boolean", "description": "可选：是否纳入他人 shared_read 情景记忆（默认 false）" },
                    "session": { "type": "string", "description": "可选：调用方会话标识，用于记录「最后被哪个会话看见」" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "memory_get",
            "description": "按 id 或标题读记忆正文（计入阅读热度；episodic 不计入 items 热度）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "number", "description": "条目 id" },
                    "title": { "type": "string", "description": "或者用标题找" },
                    "domain": { "type": "string", "enum": ["memory", "handover", "episodic"] },
                    "owner": { "type": "string", "description": "可选：按归属 agent 过滤（episodic 跨看他人仅返回 shared_read）" },
                    "includeOthers": { "type": "boolean", "description": "可选：是否纳入他人 shared_read 情景记忆（默认 false）" },
                    "session": { "type": "string", "description": "可选：调用方会话标识，用于记录「最后被哪个会话看见」" }
                },
                "required": []
            }
        }),
        json!({
            "name": "memory_write",
            "description": "写共享记忆（后端按身份署名）。domain=handover 仅换会话或收官时写，且必填 workspace。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "要记的内容" },
                    "title": { "type": "string", "description": "可选标题（默认取正文首行）" },
                    "category": { "type": "string", "description": "可选类目" },
                    "domain": { "type": "string", "enum": ["memory", "handover"], "description": "默认 memory" },
                    "workspace": { "type": "string", "description": "交接必填工作区绝对路径（落入 交接\\<目录名>）" },
                    "createCategory": { "type": "boolean", "description": "类目不存在时是否新建（默认 false）" },
                    "requestId": { "type": "string", "description": "可选幂等请求键" }
                },
                "required": ["text"]
            }
        }),
        json!({
            "name": "memory_call",
            "description": memory_call_desc(garden),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool": { "type": "string", "description": "操作或扩展名，如 pool_search、memory_list" },
                    "args": { "type": "object", "description": "例 {includeBody:true} 取交接正文。缺 workspace 时传绝对路径。查参数用 tool=schema、args={name}" }
                },
                "required": ["tool"]
            }
        }),
        json!({
            "name": "office_call",
            "description": office_call_desc,
            "inputSchema": {
                "type": "object",
                "properties": office_call_props,
                "required": ["tool"]
            }
        }),
        json!({
            "name": "media_ops",
            "description": "查询当前成员在某平台（bili/douyin）的能力、参数、限制与不可用原因（按成员×平台权限矩阵、能力验证状态与实例状态动态给出）。覆盖账号身份、搜索推荐、主页作品、评论楼中楼、弹幕、当前帧/字幕/定位、私信与群聊只读列表、互动与投稿的可用性声明；未在真实站点验证的能力一律标不可用。",
            "inputSchema": {
                "type": "object",
                "properties": { "platform": { "type": "string", "enum": ["bili", "douyin"], "description": "可选；不传返回两个平台" } },
                "required": []
            }
        }),
        json!({
            "name": "media_call",
            "description": format!("{} {}", "在已授权的平台网页会话内调用固定只读/受控业务：账号身份、作品详情、一级评论与楼中楼、主页作品、当前帧/原生字幕/本地短音频转写（current_audio_text，seconds 2..8）/按秒定位、搜索推荐、B 站弹幕、私信与群聊会话列表（仅引用，不含正文）。身份由当前进程注入，权限由 UC 按成员×平台裁决；未实测能力 capability-unverified。受控写入必须有用户授权，先在当前页核对目标。除点赞收藏外写入需唯一 requestId。返回 unverified 或结果不明时请人工核实，不得重发。投稿仅提交已上传且经 UC 批准的作品，不接受文件路径。", COMMENT_BOUNDARY),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "platform": { "type": "string", "enum": ["bili", "douyin"], "description": "目标平台" },
                    "op": { "type": "string", "enum": ["account_identity", "video_detail", "comments_list", "user_videos", "comments_replies", "current_subtitles", "current_frame", "current_audio_text", "video_clip", "video_storyboard", "video_watch", "video_seek", "p4:search", "p4:recommend_feed", "p4:user_videos", "p4:comments_replies", "p4:danmaku", "p4:messages_list", "p4:group_list", "interact_like", "interact_favorite", "interact_coin", "comment_post", "comment_reply", "dm_send", "group_send", "interact_share", "creation_submit", "follow", "unfollow", "block_user", "remove_follower", "chat_attachment","assigned_tasks","dm_read","dm_reply"], "description": "业务操作名，先 media_ops 查权限和参数" },
                    "args": { "type": "object", "description": "该操作的参数：作品类用 bvid(B站 BV+10位) 或 itemId(抖音纯数字)；video_storyboard 用 frames?(4..16)、startSec?、endSec?、maxWidth?(640..1600) 生成单张带时间戳网格故事板（支持 B 站横屏与抖音竖屏）；video_watch 可用 composite?(默认 true) 拼成单张网格图；user_videos 用 mid(bili)|userId(douyin)；comments_replies 用 bvid|itemId + rootId；video_seek 用 atSec(0..86400)；p4:danmaku 用 cid；p4:search 用 keyword；分页可带 limit(1..50)、cursor；interact_like 点赞 bvid|itemId；interact_favorite 收藏 bvid|itemId；interact_coin B站投币 bvid,amount=1或2,requestId；comment_post 评论 bvid|itemId,text,requestId；comment_reply 回复 bvid|itemId,rootId,text,requestId；dm_send 私信 targetId,text,requestId；group_send 群聊 targetId,text,requestId；interact_share 分享作品链接 bvid|itemId,targetType=dm或group,targetId,requestId；creation_submit 创作中心提交已上传且预检通过的当前稿件 creationId,requestId；关注管理 targetId,requestId；chat_attachment 需 targetType=dm或group,targetId,path,authorized=true,requestId，按文件与目标审批。附件结果未知时不得重试；assigned_tasks 仅列获派任务，dm_read 与 dm_reply 需 taskId 和 lastMessageId，dm_reply 需 text，按任务去重无需 requestId，结果未知禁止重发" },
                    "leaseVersion": { "type": "number", "description": "可选：调用前实例快照里的租约版本；不传由服务端取当前值" },
                    "pageEpoch": { "type": "number", "description": "可选：调用前实例快照里的页面版本" },
                    "approvalId": { "type": "string", "description": "可选：成员权限为「每次询问」时，用户确认后得到的批准单 id" }
                },
                "required": ["platform", "op"]
            }
        }),
        json!({
            "name": "browser_control",
            "description": format!("{} {}", "操作指定媒体实例的受限页面能力：snapshot（可访问元素快照）、screenshot（当前画面）为只读观察；scroll/hover/click/type/press/drag 为页面动作，受成员×平台「页面控制/互动」权限及租约、页面版本约束。用于创作中心等复杂页面交互（含受限文件上传，需用户明确选定文件引用）时不得绕过发送/发布权限，不另造投稿编辑器，不调用抖音 CLI。不提供脚本、任意网络请求或凭据导出；发送/发布/私信不在通用点击里。", COMMENT_BOUNDARY),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "platform": { "type": "string", "enum": ["bili", "douyin"], "description": "目标平台（实例只能是该平台自己的实例）" },
                    "instance": { "type": "string", "description": "可选：只允许等于 platform（禁止跨实例）" },
                    "action": { "type": "string", "enum": ["snapshot", "screenshot", "scroll", "hover", "click", "type", "press", "drag", "wait", "navigate", "upload"], "description": "动作名。snapshot/screenshot/scroll/hover/wait 属页面观察；click/type/press/drag/navigate/upload 需「页面互动」权限并受租约、页面版本约束。upload 仅在创作中心选择已授权媒体文件（authorized:true），逐文件审批。选中文件不代表平台上传完成；不支持的桌面返回 upload-unavailable" },
                    "args": { "type": "object", "description": "动作参数：snapshot {axLimit?:1..200}（返回主文档摘要 + CDP 原生无障碍控件树 axTree，含 backendNodeId，穿透 Shadow DOM）；screenshot 无；scroll {deltaY:-4000..4000}; hover/click 优先 {backendNodeId}（来自 axTree），也支持 {selector} 或视口坐标 {x,y}; type {backendNodeId?|selector?,text≤5000,clear?}（支持富文本/Slate/Shadow DOM，省略定位时向当前焦点输入）; press {key: Enter|Escape|Tab|Backspace|Delete|ArrowUp|ArrowDown|ArrowLeft|ArrowRight}; drag {fromX,fromY,toX,toY}; wait {ms≤10000}; navigate {url（仅该平台 https 域名）}; upload {path,authorized:true,backendNodeId?,selector?}" },
                    "leaseVersion": { "type": "number", "description": "可选：调用前实例快照里的租约版本" },
                    "pageEpoch": { "type": "number", "description": "可选：调用前实例快照里的页面版本" },
                    "approvalId": { "type": "string", "description": "可选：每次询问批准单 id" }
                },
                "required": ["platform", "action"]
            }
        }),        json!({
            "name": "git_call",
            "description": "调 Git 板块操作（只读：version / repos / graph / status / show；写：commit / branch_create / branch_checkout / merge* / fetch / pull / push，清单见 git_ops）。Git 写操作（建切分支、worktree、commit、merge、push）统一走 UC git_call 留本地署名。写操作身份由 MCP 注入。repo 必须是已登记的仓库路径。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "description": "操作名，如 repos / graph / status / show" },
                    "args": { "type": "object", "description": "该操作的参数（见 git_ops 返回的 args）" }
                },
                "required": ["op"]
            }
        }),
        json!({
            "name": "git_ops",
            "description": "列 Git 板块可用 op 及参数。Git 写操作（建切分支、worktree、commit、merge、push）统一走 UC git_call 留本地署名。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        }),
        json!({
            "name": "console_catalog",
            // ⚠️ 花园已装时才在枚举里加 `garden`：没装 DLC 的公开版不该冒出一个
            //    点进去就报「没有这个目录」的选项（那算痕迹，也算挖坑）。
            "description": if garden.installed {
                "查各域非前部工具及用法（只读，不改变前部工具表）。域：console / memory / office / bili / douyin / git / garden。"
            } else {
                "查各域非前部工具及用法（只读，不改变前部工具表）。域：console / memory / office / bili / douyin / git。"
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "group": {
                        "type": "string",
                        "enum": catalog_groups(garden),
                        "description": if garden.installed {
                            "域：console / memory / office / bili / douyin / git / garden"
                        } else {
                            "域：console / memory / office / bili / douyin / git"
                        }
                    }
                },
                "required": []
            }
        }),
    ]
}

/// 工具目录条目（按名字排序，供 `console_tools(action="list")` 使用）。
///
/// 这一份**包含全部**（常驻 + 隐藏）可见工具：旧 `tools/list` 的全部 + 花园工具
/// + `console_tools` + 兼容别名 `tool_schema` + `console_catalog`。
pub fn catalog_entries_with_garden(
    agent_id: &str,
    data_root: &Path,
    garden: &GardenCtx,
) -> Vec<Value> {
    let mut all = visible_tools_with_garden(agent_id, data_root, garden);
    all.extend(extended_memory_tool_defs());
    all.push(console_tools_def());
    all.push(tool_schema_alias_def());
    let mut out: Vec<Value> = all
        .iter()
        .map(|def| {
            let name = def.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let desc = def.get("description").and_then(|v| v.as_str()).unwrap_or("");
            let params: Vec<&str> = def
                .get("inputSchema")
                .and_then(|s| s.get("properties"))
                .and_then(|v| v.as_object())
                .map(|m| m.keys().map(String::as_str).collect())
                .unwrap_or_default();
            json!({
                "name": name,
                "what": brief_of(desc),
                "params": params,
                "resident": is_resident_for(name, garden),
                "hasImages": desc.contains("图片") || desc.contains("回图"),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .cmp(b.get("name").and_then(|v| v.as_str()).unwrap_or(""))
    });
    out
}

/// `console_catalog` 的 `group` 枚举值。未装花园时与改动前**逐字一致**。
fn catalog_groups(garden: &GardenCtx) -> Vec<&'static str> {
    let mut g = vec!["console", "memory", "office", "media", "git"];
    if garden.installed {
        g.push("garden");
    }
    g
}

fn briefs_to_json(list: &[CatalogBrief]) -> Vec<Value> {
    list.iter()
        .map(|b| json!({ "name": b.name, "what": b.what, "args": b.args }))
        .collect()
}

/// `memory` 域的 brief 表在花园工作区下的版本。
///
/// ⚠️ 为什么在**返回值**上改而不是给 `CATALOG_MEMORY_BRIEFS` 加一个花园版本常量：
///    那个常量是编译期固定表，一旦拆成两份，"以后改一条 brief 要不要两边都改"
///    就成了新坑（这个仓库里已经有过同款）。这里只做最小变换：
///    把 `pool_write` 那条的 what 换掉、再补一条 `garden_pool_write`，其余原样。
fn memory_briefs_for(garden: &GardenCtx) -> Vec<Value> {
    let blocked = garden.in_garden_workspace();
    let mut out: Vec<Value> = CATALOG_MEMORY_BRIEFS
        .iter()
        .map(|b| {
            if blocked && b.name == "pool_write" {
                return json!({
                    "name": "pool_write",
                    "what": format!("【花园工作区已屏蔽】请改用 {GARDEN_POOL_WRITE}（等价，但会自动带 VR 来源标记）"),
                    "args": b.args,
                    "blocked": true,
                    "useInstead": GARDEN_POOL_WRITE,
                });
            }
            json!({ "name": b.name, "what": b.what, "args": b.args })
        })
        .collect();
    if blocked {
        out.push(json!({
            "name": GARDEN_POOL_WRITE,
            "what": "花园工作区专用收尾写入：等价 pool_write，自动打「来自 VR 空间」来源标记",
            "args": "workspace kind body dryRun?",
        }));
    }
    out
}

pub fn catalog_response(group: Option<&str>, data_root: &Path) -> Result<Value, (String, String)> {
    catalog_response_with_garden(group, data_root, &GardenCtx::absent())
}

/// 花园上下文下的 `console_catalog`。
///
/// 花园相关的两处差别（**其余域一个字都不改**）：
///   · `memory` 域：`pool_write` 那条 brief 换成「请改用 garden_pool_write」，
///     并补一条 `garden_pool_write` 的 brief；
///   · 无 group 的总览：多一行花园说明，让模型知道还有个花园域。
///
/// ⚠️ `pool_write` 是**替换**不是删除：删掉之后模型在清单里找不到它，
///    会以为这个能力丢了；换成「已屏蔽，请改用 X」才是它真正需要知道的事实。
pub fn catalog_response_with_garden(
    group: Option<&str>,
    data_root: &Path,
    garden: &GardenCtx,
) -> Result<Value, (String, String)> {
    let Some(g) = group else {
        // 2026-12-21 审查 M5：常驻列表改用当前上下文的 resident_names_for(garden)，
        // 不再回报已废弃的 VISIBLE_CORE_ORDER 历史常量。
        let resident: Vec<&str> = resident_names_for(garden);
        let mut base = json!({
            "ok": true,
            "resident": resident,
            "note": "这些是开机常驻的（请求前部，永不改动）。其余工具在目录里，按名字直接调即可。",
            "domains": [
                { "group": "console", "what": "控制面其余入口：开户、确保服务、列 agent/会话、解绑、移除身份卡", "count": CATALOG_CONSOLE_NAMES.len() },
                { "group": "memory", "what": "记忆库其余入口：列类目、改条目、注入预算、短期池、情绪上报、换会话（交接那条链的最后一步）", "count": CATALOG_MEMORY_NAMES.len() },
                { "group": "office", "what": "办公室 v2 全部操作走常驻 office_call（send/reply/read_message/list_rooms/list_messages/list_members/bind_session/archive_read 等），可用 office_call({tool:\"schema\"}) 查子项", "count": 0 },
                { "group": "media", "what": "媒体账号（B 站/抖音）：media_ops 查七页签能力，media_call 调只读/受控业务，browser_control 做受限页面操作；权限按成员×平台裁决", "count": 3 },
                { "group": "git", "what": "Git 板块全部操作走 git_call 的 op 参数（读 + 写）；清单用 git_ops 查", "count": 0 },
            ],
            "hint": "看某个域的具体工具：console_catalog({group:\"office\"})",
        });
        // ⚠️ 花园已装时才提一句；未装时这个键**根本不存在**（零痕迹）。
        //    写成 `"garden": null` 也算「提到了花园」，老用户会看到一份多出来的字段。
        if garden.installed {
            base["garden"] = garden_overview(garden);
        }
        return Ok(base);
    };
    let _ = address_template(data_root, "{user}");
    match g {
        "console" => Ok(json!({
            "ok": true,
            "group": "console",
            "what": "控制面其余入口：开户、确保服务、列 agent/会话、解绑、移除身份卡",
            "tools": briefs_to_json(CATALOG_CONSOLE_BRIEFS),
            "howToCall": "按名字直接调；参数见上面的 args（`?` 结尾的是可选）。",
            "note": "这些工具不在开机常驻集里（省钱：前部越小，每轮越便宜），但它们是活的，随时可调。",
        })),
        "memory" => Ok(json!({
            "ok": true,
            "group": "memory",
            "what": "记忆库其余入口：列类目、改条目、注入预算、短期池、情绪上报、换会话（交接那条链的最后一步）",
            "tools": memory_briefs_for(garden),
            "howToCall": "⚠️ 这一域的工具**不能按名字直接调**（宿主会回 unknown tool）。统一走 memory_call：memory_call({tool:\"<名字>\", args:{…}})；参数见上面的 args。常驻的 memory_search / memory_get / memory_write 直接调即可，不用过这里。",
            "note": "这些工具不在开机常驻集里（省钱：前部越小，每轮越便宜）。它们靠 memory_call 转发调用，不是被藏起来。",
        })),
        "office" => Ok(json!({
            "ok": true,
            "group": "office",
            "what": "办公室 v2 全部操作统一走常驻 office_call（已移除旧版 office_send/office_members/office_send_image/office_tools）",
            "tools": office_v2_schemas(),
            "howToCall": "统一调用 office_call({tool:\"<子操作>\", args:{...}})；查详细参数用 office_call({tool:\"schema\", args:{name:\"<子操作>\"}})。",
            "note": "房间槽位绑定/交接可直接走 console_bind_session({purpose:\"office\", ...}) 或 office_call({tool:\"bind_session\", ...})。",
        })),
        "media" => Ok(json!({
            "ok": true,
            "group": "media",
            "what": "媒体账号（B 站/抖音）：media_ops / media_call / browser_control",
            "tools": [
                { "name": "media_ops", "what": "查当前成员在某平台的能力、参数、验证状态、限制与不可用原因" },
                { "name": "media_call", "what": "调只读/受控业务：账号、详情、主页作品、评论楼中楼、当前帧/字幕/定位、搜索推荐、弹幕、私信与群聊列表" },
                { "name": "browser_control", "what": "受限页面操作：snapshot / screenshot / scroll / hover / click / type / press / drag / wait / navigate / upload；创作中心投稿走此受控路径" },
            ],
            "howToCall": "先 media_ops({platform}) 看哪些可用；只读/受控业务 media_call({platform, op, args})；页面观察与动作走 browser_control({platform, action})。受控写入仅操作已核对的当前页面，平台回执未验证时不得重试。",
            "note": "权限由 UC 按成员×平台裁决（禁止/每次询问/始终允许），不由模型自报；未在真实站点验证的能力一律不可用。",
        })),
        "git" => Ok(json!({
            "ok": true,
            "group": "git",
            "what": "Git 板块全部操作走 git_call 的 op 参数；清单用 git_ops 查（读 + 写都有）",
            "tools": [],
            "seeAlso": ["git_ops"],
            "howToCall": "这个域没有独立工具：调 git_ops 看清单，再按清单用 git_call 的 op 参数走。repo 必须是已登记的仓库路径（未登记会返回 not-registered）。",
            "note": "Git 板块默认不启动（CONSOLE_ENABLE_GIT=1 才启）；没启时调会连不上。",
        })),
        "garden" => {
            // 花园没装 ⇒ 这个域不存在（连"有这个目录"都不该透露）。
            if !garden.installed {
                return Err((
                    "bad-args".to_string(),
                    format!("没有这个目录：{g}（有：console / memory / office / bili / douyin / git）"),
                ));
            }
            Ok(json!({
                "ok": true,
                "group": "garden",
                "what": "VR 花园：读现场 / 行动一次 / 花园工作区专用收尾写入",
                "tools": garden_tool_briefs(garden),
                "howToCall": "garden_read / garden_write 按名字直接调，身份由 MCP 自动补（agent_id）。",
                "note": if garden.in_garden_workspace() {
                    "当前会话在花园专用工作区：收尾写入请用 garden_pool_write（自动带 VR 来源标记），pool_write 已屏蔽；读记忆工具照常。"
                } else {
                    "当前会话不在花园工作区：garden_pool_write 未加载，收尾写入照常用 pool_write。"
                },
            }))
        }
        _ => Err((
            "bad-args".to_string(),
            format!("没有这个目录：{g}（有：console / memory / office / bili / douyin / git）"),
        )),
    }
}

/// 花园域的 brief 清单（只在已装时才会被调用）。
fn garden_tool_briefs(garden: &GardenCtx) -> Vec<Value> {
    let mut out = vec![
        json!({
            "name": GARDEN_READ,
            "what": "读花园现场，默认全套文本。fields 可多选，view/board/map 可能回图。",
            "args": "fields? radiusM? limit? historyLimit? sinceSeq? query?",
        }),
        json!({
            "name": GARDEN_WRITE,
            "what": "花园行动：steps 依次执行，同一步内并发（MOSS-TTS 语音 / ARDY Mini 动作等）；进退场用 garden_presence",
            "args": "requestId? continueOnError? steps[{text? to? voiceId? motion? motionDurationSec? gesture? expression? moveTo? moveToSpot? follow? lookAt? sit? stand? touch? stopSpeech? board? cardAction?}]",
        }),
        json!({
            "name": GARDEN_PRESENCE,
            "what": "只改在场状态，进场需已绑定 garden 会话",
            "args": "action requestId?",
        }),
    ];
    if garden.in_garden_workspace() {
        out.push(json!({
            "name": GARDEN_POOL_WRITE,
            "what": "花园工作区专用收尾写入：等价 pool_write，自动打「来自 VR 空间」来源标记",
            "args": "workspace kind body dryRun?",
        }));
    }
    out
}

/// `console_catalog()` 总览里的花园摘要（只在已装时插入）。
fn garden_overview(garden: &GardenCtx) -> Value {
    json!({
        "installed": true,
        "inGardenWorkspace": garden.in_garden_workspace(),
        "tools": if garden.in_garden_workspace() {
            GARDEN_TOOL_NAMES.to_vec()
        } else {
            vec![GARDEN_READ, GARDEN_WRITE]
        },
        "what": "VR 花园扩展已安装。garden_read / garden_write 转发到本地花园后端；未启动时调用会明确提示去 UC 手动开启。",
    })
}

pub fn sniff_image_ext(buf: &[u8]) -> Option<&'static str> {
    if buf.len() >= 8 && &buf[0..4] == b"\x89PNG" {
        return Some(".png");
    }
    if buf.len() >= 3 && buf[0] == 0xff && buf[1] == 0xd8 && buf[2] == 0xff {
        return Some(".jpg");
    }
    if buf.len() >= 6 && (&buf[0..6] == b"GIF87a" || &buf[0..6] == b"GIF89a") {
        return Some(".gif");
    }
    if buf.len() >= 2 && &buf[0..2] == b"BM" {
        return Some(".bmp");
    }
    if buf.len() >= 12 && &buf[0..4] == b"RIFF" && &buf[8..12] == b"WEBP" {
        return Some(".webp");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> std::path::PathBuf {
        std::path::PathBuf::from(".")
    }

    fn names_of(list: &[Value]) -> Vec<String> {
        list.iter()
            .map(|t| t.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string())
            .collect()
    }

    fn installed_ctx(current: &str, bound: bool) -> GardenCtx {
        let mut c = GardenCtx::for_tests(
            std::path::PathBuf::from(r"D:\UC\extensions\vr-garden"),
            std::path::PathBuf::from(r"D:\UC\extensions\vr-garden\workspace"),
            current.to_string(),
        );
        c.garden_bound = bound;
        c
    }

    /// Git 板块的声明必须跟后端契约一致（#4777①③ / dot #1360）。
    #[test]
    fn git_ops_declares_preview_binding_and_target_branch() {
        let push = GIT_OPS.iter().find(|o| o.op == "push").expect("要有 push");
        assert!(push.what.contains("need-preview"), "说明里要提缺基线的错误码：{}", push.what);
        assert!(push.what.contains("stale-preview"), "说明里要提过期错误码：{}", push.what);
        for field in ["expectHead", "expectBranch", "expectRemote", "expectTarget"] {
            assert!(push.args.contains(field), "args 少了 {field}：{}", push.args);
        }
        assert!(push.what.contains("必做"), "要写清预览不是可选项：{}", push.what);
        let merge = GIT_OPS
            .iter()
            .find(|o| o.op == "merge_into_commit")
            .expect("要有 merge_into_commit");
        assert!(merge.args.contains("targetBranch"), "args 少了 targetBranch：{}", merge.args);
        assert!(merge.what.contains("ambiguous-target"), "说明里要提多分支歧义的错误码：{}", merge.what);
    }

    #[test]
    fn worktree_ops_match_backend_contract_and_read_only_scope() {
        for (name, method, path, args, per_agent) in [
            ("worktree_list", "GET", "/api/worktree/list", "repo", false),
            ("worktree_add", "POST", "/api/worktree/add", "repo path branch fromSha? confirm", true),
            ("worktree_remove", "POST", "/api/worktree/remove", "repo path confirm force?", true),
        ] {
            let op = find_git_op(name).expect(name);
            assert_eq!((op.method, op.path, op.args, op.per_agent), (method, path, args, per_agent));
            assert_eq!(crate::hub_modules::GIT_READ_ONLY_OPS.contains(&name), method == "GET");
        }
    }

    /// 任务 1 判据：普通工作区常驻表恰好 12 个、顺序稳定。
    #[test]
    fn ordinary_resident_table_is_the_exact_twelve() {
        assert_eq!(
            ORDINARY_RESIDENT,
            &[
                "console_status",
                "console_whoami",
                "console_register_session",
                "console_bind_session",
                "memory_search",
                "memory_get",
                "memory_write",
                "memory_call",
                "office_call",
                "git_ops",
                "git_call",
                "console_tools",
            ]
        );
        let absent = GardenCtx::absent();
        let list = tools_list_response("fish", &root());
        assert_eq!(names_of(&list), ORDINARY_RESIDENT.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(resident_names_for(&absent).len(), 12);
    }

    /// 正式花园工作区常驻表恰好 9 个。
    #[test]
    fn garden_resident_table_is_the_exact_nine() {
        assert_eq!(
            GARDEN_RESIDENT,
            &[
                "garden_presence",
                "garden_read",
                "garden_write",
                "garden_pool_write",
                "console_whoami",
                "console_bind_session",
                "memory_search",
                "memory_get",
                "console_tools",
            ]
        );
        let ctx = installed_ctx(r"D:\UC\extensions\vr-garden\workspace", false);
        assert!(ctx.in_garden_workspace());
        let list = tools_list_response_with_garden("fish", &root(), &ctx);
        assert_eq!(names_of(&list), GARDEN_RESIDENT.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    }

    /// 任务 1 判据：低频工具必须**彻底**移出 tools/list（不只是 slim）。
    #[test]
    fn low_frequency_tools_are_gone_from_tools_list() {
        let list = tools_list_response("fish", &root());
        let names = names_of(&list);
        for banned in [
            "media_call", "media_ops", "browser_control",
            "office_tools", "now", "tool_schema", "console_catalog", "garden_read", "garden_write",
            "garden_presence", "garden_pool_write",
        ] {
            assert!(!names.contains(&banned.to_string()), "{banned} 不该出现在 tools/list：{names:?}");
        }
        // 但它们仍然是可调用、可查 schema 的（隐藏 ≠ 删掉）
        for hidden in ["media_call", "media_ops", "browser_control", "now"] {
            let def = full_tool_def_with_garden("fish", &root(), &GardenCtx::absent(), hidden);
            assert!(def.is_some(), "隐藏工具 {hidden} 应仍可按名调用/查 schema");
        }
        // 已彻底下线的旧版 v1 办公室工具不应再暴露或被识别
        for removed in ["office_tools", "office_send", "office_members", "office_send_image"] {
            assert!(!is_known_tool(removed), "旧版工具 {removed} 应已移除");
            assert!(
                full_tool_def_with_garden("fish", &root(), &GardenCtx::absent(), removed).is_none(),
                "旧版工具 {removed} 不应再返回定义"
            );
        }
    }

    /// 常驻工具全部带**完整** schema（参数带 description），不再有 slim 条目。
    #[test]
    fn resident_tools_carry_full_schema_not_slim() {
        let list = tools_list_response("fish", &root());
        for t in &list {
            let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
            assert!(t.get("slim").is_none(), "常驻工具 {name} 不该标 slim");
            let props = t
                .get("inputSchema")
                .and_then(|s| s.get("properties"))
                .and_then(|v| v.as_object())
                .unwrap_or_else(|| panic!("{name} 缺 properties"));
            let has_desc = props
                .values()
                .any(|p| p.get("description").and_then(|v| v.as_str()).is_some());
            assert!(has_desc || props.is_empty(), "常驻工具 {name} 应带完整参数说明");
        }
    }

    /// 协议合规：tools/list 每一项都必须有合法 inputSchema（缺了宿主整批不注册）。
    #[test]
    fn every_listed_tool_has_valid_input_schema() {
        let list = tools_list_response("fish", &root());
        assert_eq!(list.len(), ORDINARY_RESIDENT.len());
        for t in &list {
            let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("<无 name>");
            let schema = t.get("inputSchema").unwrap_or_else(|| panic!("{name} 缺 inputSchema"));
            assert_eq!(schema.get("type").and_then(|v| v.as_str()), Some("object"), "{name} 的 type 要是 object");
            assert!(schema.get("properties").map(|v| v.is_object()).unwrap_or(false), "{name} 缺 properties 对象");
            assert!(schema.get("required").map(|v| v.is_array()).unwrap_or(false), "{name} 缺 required 数组");
            assert!(
                t.get("description").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false),
                "{name} 缺 description"
            );
        }
    }

    /// console_tools：action 枚举 list/schema/call，name/args 可选。
    #[test]
    fn console_tools_entry_schema() {
        let list = tools_list_response("fish", &root());
        let ct = list.iter().find(|t| t["name"] == CONSOLE_TOOLS).expect("tools/list 必须带 console_tools");
        let action = &ct["inputSchema"]["properties"]["action"];
        let en: Vec<&str> = action["enum"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(en, vec!["list", "schema", "call"]);
        assert!(ct["inputSchema"]["properties"]["name"].is_object());
        assert!(ct["inputSchema"]["properties"]["args"].is_object());
        assert_eq!(ct["inputSchema"]["required"], json!(["action"]));
        assert!(ct["inputSchema"]["properties"]["action"]["description"].is_string(), "常驻工具参数要带说明");
    }

    /// 测试工作区借绑：已装 + garden_bound ⇒ 12 个普通常驻 + garden_presence/read/write；
    /// **不**含 garden_pool_write，`in_garden_workspace()` 仍为 false（不屏蔽 pool_write）。
    #[test]
    fn borrowed_garden_binding_exposes_garden_tools_without_blocking_pool_write() {
        let ctx = installed_ctx(r"D:\unity\unity项目\vr-aichat", true);
        assert!(ctx.installed);
        assert!(ctx.garden_bound);
        assert!(!ctx.in_garden_workspace(), "借绑不是正式花园工作区");
        let list = tools_list_response_with_garden("fish", &root(), &ctx);
        let names = names_of(&list);
        for want in ["garden_presence", "garden_read", "garden_write"] {
            assert!(names.contains(&want.to_string()), "借绑应常驻 {want}：{names:?}");
        }
        assert!(!names.contains(&GARDEN_POOL_WRITE.to_string()), "借绑不该加载 garden_pool_write");
        for want in ORDINARY_RESIDENT {
            assert!(names.contains(&want.to_string()), "借绑仍应保留普通常驻 {want}：{names:?}");
        }
        assert_eq!(names.len(), ORDINARY_RESIDENT.len() + GARDEN_BORROWED_EXTRA.len());
        // 未安装时即便 garden_bound=true 也不能放行
        let mut not_installed = ctx.clone();
        not_installed.installed = false;
        assert_eq!(resident_names_for(&not_installed), ORDINARY_RESIDENT.to_vec());
        // memory_call 描述里不能出现「pool_write 已屏蔽」
        let mc = list.iter().find(|t| t["name"] == "memory_call").unwrap();
        assert!(!mc["description"].as_str().unwrap().contains("已屏蔽"));
    }

    /// 非花园工作区（办公室）即使已安装也不暴露任何花园工具。
    #[test]
    fn ordinary_workspace_hides_all_garden_tools_even_when_installed() {
        let ctx = installed_ctx(r"D:\unified-console-public", false);
        assert!(ctx.installed);
        let list = tools_list_response_with_garden("fish", &root(), &ctx);
        let names = names_of(&list);
        for g in ["garden_presence", "garden_read", "garden_write", "garden_pool_write"] {
            assert!(!names.contains(&g.to_string()), "普通工作区不该见 {g}");
        }
        assert_eq!(names.len(), ORDINARY_RESIDENT.len());
    }

    /// 目录查询（console_tools action=list）包含全部工具（含隐藏），且标注是否常驻。
    #[test]
    fn catalog_entries_include_hidden_and_resident() {
        let absent = GardenCtx::absent();
        let entries = catalog_entries_with_garden("fish", &root(), &absent);
        let find = |n: &str| entries.iter().find(|e| e["name"] == n).cloned();
        let mc = find("media_call").expect("目录要有 media_call");
        assert_eq!(mc["resident"], false);
        assert!(mc["params"].as_array().unwrap().iter().any(|p| p == "op"));
        let ct = find(CONSOLE_TOOLS).expect("目录要有 console_tools");
        assert_eq!(ct["resident"], true);
        let catalog = find("console_catalog").expect("目录要有 console_catalog");
        assert_eq!(catalog["resident"], false);
        // 未装花园时目录里没有花园工具
        assert!(find("garden_read").is_none());
        // 已装 + 借绑：花园三件套在目录里且标常驻
        let bound = installed_ctx(r"D:\unity\unity项目\vr-aichat", true);
        let entries2 = catalog_entries_with_garden("fish", &root(), &bound);
        let g = entries2.iter().find(|e| e["name"] == "garden_presence").expect("目录要有 garden_presence");
        assert_eq!(g["resident"], true);
        assert!(entries2.iter().all(|e| e["name"] != GARDEN_POOL_WRITE), "借绑目录不含 garden_pool_write");
    }

    /// 花园工具完整定义（console_tools action=schema）可查，且 schema 合规。
    #[test]
    fn garden_full_defs_are_queryable_and_valid() {
        let ctx = installed_ctx(r"D:\UC\extensions\vr-garden\workspace", false);
        for name in [GARDEN_READ, GARDEN_WRITE, GARDEN_PRESENCE, GARDEN_POOL_WRITE] {
            let def = full_tool_def_with_garden("fish", &root(), &ctx, name)
                .unwrap_or_else(|| panic!("查不到 {name} 的完整定义"));
            let schema = &def["inputSchema"];
            assert_eq!(schema["type"], "object");
            assert!(schema["properties"].is_object());
            assert!(schema["required"].is_array());
        }
        // garden_pool_write 只在正式花园工作区可查
        let office = installed_ctx(r"D:\unified-console-public", false);
        assert!(full_tool_def_with_garden("fish", &root(), &office, GARDEN_POOL_WRITE).is_none());
        // 未装扩展时花园工具查不到
        assert!(full_tool_def_with_garden("fish", &root(), &GardenCtx::absent(), GARDEN_PRESENCE).is_none());
    }

    /// 新 schema 的硬要求：garden_read 有 fields/historyLimit；
    /// garden_write 有 steps 有序数组且描述点名 MOSS-TTS 与 ARDY Mini；
    /// garden_presence 有 enter/leave；garden_write 不再有 enter/leave。
    #[test]
    fn garden_protocol_schema_upgrades() {
        let ctx = installed_ctx(r"D:\UC\extensions\vr-garden\workspace", false);
        let read = full_tool_def_with_garden("fish", &root(), &ctx, GARDEN_READ).unwrap();
        let rp = &read["inputSchema"]["properties"];
        assert!(rp["fields"].is_object(), "garden_read 要有 fields");
        assert!(rp["historyLimit"].is_object(), "garden_read 要有 historyLimit");
        assert!(rp["view"].is_null(), "旧 view 参数应移除");

        let write = full_tool_def_with_garden("fish", &root(), &ctx, GARDEN_WRITE).unwrap();
        let wp = &write["inputSchema"]["properties"];
        assert!(wp["steps"]["type"] == "array", "garden_write 要有 steps 数组");
        assert_eq!(write["inputSchema"]["required"], json!(["steps"]));
        assert!(wp["enter"].is_null() && wp["leave"].is_null(), "enter/leave 已从 garden_write 剥离");
        assert!(wp["text"].is_null(), "旧扁平 text 应移除");
        let step_props = &wp["steps"]["items"]["properties"];
        for k in ["text", "to", "voiceId", "motion", "motionDurationSec", "expression", "moveTo", "moveToSpot", "follow", "lookAt", "sit", "stand", "touch", "stopSpeech", "board", "cardAction"] {
            assert!(step_props[k].is_object(), "step 缺字段 {k}");
        }
        let desc = write["description"].as_str().unwrap();
        assert!(desc.contains("MOSS-TTS"), "描述要点名 MOSS-TTS：{desc}");
        assert!(desc.contains("ARDY Mini"), "描述要点名 ARDY Mini：{desc}");
        assert!(desc.contains("有序") || desc.contains("依次"), "描述要说明 steps 保序：{desc}");
        let td = step_props["text"]["description"].as_str().unwrap();
        assert!(td.contains("MOSS-TTS") && (td.contains("Markdown") || td.contains("舞台")), "text 说明：{td}");
        let md = step_props["motion"]["description"].as_str().unwrap();
        assert!(md.contains("ARDY Mini") && md.contains("A person"), "motion 说明：{md}");

        // 2026-12-16：steps[].expression 必须给出明确的可用值 enum（不含自动眨眼 blink），
        // 并在说明里写明 reset 复位表情、自然眨眼由 Unity 自动驱动无需手动填。
        let expr = &step_props["expression"];
        let expr_enum: Vec<&str> = expr["enum"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(
            expr_enum,
            vec![
                "happy", "angry", "sad", "surprised", "relaxed", "wink_left", "wink_right",
                "白眼", "发呆", "嫌弃", "得意", "疑惑", "无语", "reset"
            ],
            "expression enum 必须与约定清单一致"
        );
        assert!(!expr_enum.contains(&"blink"), "blink 不应出现在枚举里（自然眨眼由 Unity 自动驱动）");
        let ed = expr["description"].as_str().unwrap();
        assert!(ed.contains("reset") && ed.contains("复位"), "expression 说明要写明 reset 复位表情：{ed}");
        assert!(ed.contains("自动") && ed.contains("眨眼"), "expression 说明要写明自然眨眼由 Unity 自动驱动：{ed}");

        let pres = full_tool_def_with_garden("fish", &root(), &ctx, GARDEN_PRESENCE).unwrap();
        let pp = &pres["inputSchema"]["properties"];
        let en: Vec<&str> = pp["action"]["enum"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(en, vec!["enter", "leave"]);
        assert_eq!(pres["inputSchema"]["required"], json!(["action"]));
    }
}
