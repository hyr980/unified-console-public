//! Exact tool definitions, fixed `CORE_NAMES` prompt-cache prefix order, catalog metadata, and Bili/Douyin op tables.
//! CRITICAL: `visible_tools(agent_id)` MUST emit the exact 16 tools in the exact same order and schema
//! as `control/mcp.mjs` so LLM prompt-cache prefixes are NEVER invalidated!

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
    "office_tools",
    "bili_call",
    "bili_ops",
    "douyin_call",
    "douyin_ops",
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
];

pub const CATALOG_CONSOLE_NAMES: &[&str] = &[
    "open_account",
    "console_ensure",
    "console_list_agents",
    "console_list_sessions",
    "console_unbind_session",
    "console_remove_agent",
];

pub const CATALOG_OFFICE_NAMES: &[&str] = &[
    "office_members",
    "office_send",
    "office_send_image",
];

pub fn is_known_tool(name: &str) -> bool {
    VISIBLE_CORE_ORDER.contains(&name)
        || CATALOG_MEMORY_NAMES.contains(&name)
        || CATALOG_CONSOLE_NAMES.contains(&name)
        || CATALOG_OFFICE_NAMES.contains(&name)
        || name == TOOL_SCHEMA_NAME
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

/// `tools/list` 里直接带完整 schema 的工具（不折叠）。
///
/// 判据（老大 2026-12-09 定）：**常用的**、以及**拿来检索工具的工具**不折叠。
/// 其余（bili/douyin 那套低频 op 入口等）只给一句话，参数细节走 `tool_schema`。
///
/// 保持完整 schema 的代价是每轮多占一点上下文；收益是省掉一次往返。
/// 这几个都是每轮真会调的，所以划算。
pub const RESIDENT_TOOLS: &[&str] = &[
    // 开场必调的一对
    "console_status",
    "console_whoami",
    // 记忆库主路径
    "memory_search",
    "memory_get",
    "memory_write",
    "memory_call",
    // 办公室主路径
    "office_call",
    // 检索工具的工具：查目录 / 查 schema / 查 op 清单 / 读时间
    "console_catalog",
    "tool_schema",
    "office_tools",
    "bili_ops",
    "douyin_ops",
    "now",
];

/// `tools/list` 里给非驻留工具的一句话摘要。
///
/// 只取到第一个**句号**为止；分号不算句末 —— 原先把分号也当结束符，
/// `bili_call` 的摘要会停在「…清单见 bili_ops；」这种半句上，读起来像被截断。
/// 宁可多留半句，也不要给一句说一半的话。
fn brief_of(desc: &str) -> String {
    let end = desc
        .find('。')
        .map(|i| i + '。'.len_utf8())
        .unwrap_or(desc.len());
    desc[..end].trim().to_string()
}

/// 把一个工具定义压成目录级：保留 name、一句话、参数名与必填项。
///
/// ⚠️ 2026-12-09 修（Dot 查出的回归）：`inputSchema` **必须给**，不能省。
/// MCP 协议要求 `tools/list` 每一项都有合法 `inputSchema`，DSH 会先校验整份工具表，
/// 一条不合格就**整批不注册** —— 我第一版让 4 个非驻留工具不带 schema，
/// 结果 UC 全部工具在宿主里消失了（`mcp__unified-console-v4__*` 一个都没有）。
/// 「手喂 JSON 有回复」只证明 stdio 通，不证明工具表合规。
///
/// 所以瘦的只是**内容**不是**结构**：schema 仍然合法（`type: object`），
/// 但每个参数只留名字和类型，不带 description 长文；完整说明走 `tool_schema({name})`。
fn slim_tool(def: &Value) -> Value {
    let name = def.get("name").cloned().unwrap_or(Value::Null);
    let desc = def.get("description").and_then(|v| v.as_str()).unwrap_or("");
    let schema = def.get("inputSchema");
    let required: Vec<Value> = schema
        .and_then(|s| s.get("required"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // 每个参数只留 name + type（外加 enum 这类取值约束），不带 description。
    // 这样模型能照着调，但看不到长篇说明 —— 说明在 tool_schema 里。
    let mut props = serde_json::Map::new();
    if let Some(src) = schema.and_then(|s| s.get("properties")).and_then(|v| v.as_object()) {
        for (k, v) in src {
            let mut slim = serde_json::Map::new();
            for key in ["type", "enum", "items"] {
                if let Some(val) = v.get(key) {
                    slim.insert(key.to_string(), val.clone());
                }
            }
            if slim.is_empty() {
                slim.insert("type".to_string(), json!("string"));
            }
            props.insert(k.clone(), Value::Object(slim));
        }
    }

    // 先把参数名列出来（props 下面还要用，不能在 json! 里被 move）
    let param_names: Vec<Value> = props.keys().map(|k| Value::String(k.clone())).collect();
    let brief = brief_of(desc);

    // ⚠️ 字段别重复：description / brief / schemaOnDemand 三处都在写同一句摘要和同一个工具名，
    // 瘦目录因此比完整目录还大（实测 7011 > 6436）。协议只要求 name + description + inputSchema，
    // 摘要已经在 description 里，`params` 也跟 properties 的键重复 —— 只留必要字段。
    json!({
        "name": name,
        "description": format!(
            "{}（完整参数说明：{}({{name:\"{}\"}})）",
            brief,
            TOOL_SCHEMA_NAME,
            name.as_str().unwrap_or("")
        ),
        "inputSchema": {
            "type": "object",
            "properties": Value::Object(props),
            "required": required,
        },
        // 供程序化判断「这个工具的详情在别处」，模型读 description 就够了
        "slim": true,
        "params": param_names,
    })
}

// ---------------------------------------------------------------------------
// VR 花园工具（块 3）
// ---------------------------------------------------------------------------

/// 读花园的工具名。
pub const GARDEN_READ: &str = "garden_read";
/// 写花园的工具名。
pub const GARDEN_WRITE: &str = "garden_write";
/// 花园工作区专用收尾工具名。
///
/// ⚠️ 这个名字是**跨仓契约**：`host/plugin/lib/reminder.js` 的
/// `gardenWrapupPromptText` 直接把它写进自动提醒文案里、
/// `console-memory` 那边要靠它的写入识别「来自 VR 空间」。
/// 改名字必须同时改那两处，否则提醒会指向一个不存在的工具。
pub const GARDEN_POOL_WRITE: &str = "garden_pool_write";

/// 三个花园工具（`tools/list` 里是否出现由 [`GardenCtx`] 决定）。
pub const GARDEN_TOOL_NAMES: &[&str] = &[GARDEN_READ, GARDEN_WRITE, GARDEN_POOL_WRITE];

/// 花园工具定义（`garden_read`）。
///
/// 参数按 `extensions/vr-garden/console-garden/src/http/tools.rs` 的**扁平契约**给：
/// 花园那边收的是 `ReadRequest { characterId, query }`，其中 `query` 是个带
/// `kind` 标签的枚举。这里把它拍平成一层 —— Agent 只填 `view` 和几个可选参数，
/// `characterId` 由 MCP 用 `agent_id` 自动补，`kind` 由 `view` 映射过去。
///
/// 为什么要"扁平"：模型每次调用都要现编 JSON，多一层嵌套就多一处编错。
/// 蓝图 §三.4 与三方拓扑 §4.1 都写了「插件自动补全机器字段」这条。
fn garden_read_def() -> Value {
    json!({
        "name": GARDEN_READ,
        "description": "读 VR 花园现场（附近的人 / 历史 / 动作索引 / 当前视角截图 / 画板 / 地图 / 牌桌）。view=view、board、map 时可能会当轮直接返回图片内容块。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "view": {
                    "type": "string",
                    "enum": ["nearby", "places", "interactables", "history", "motion_index", "view", "board", "map", "cards"],
                    // ⚠️ 这里**只写一句人话**，不写玩法规则。理由两条：
                    //    ① 会话中途改工具描述会让三家宿主的 KV Cache 整段失效；
                    //    ② 规则写在 schema 里，每次 `tools/list` 都要为它付 token。
                    //    牌桌怎么打、牌面码长什么样，属于花园自己该讲的事，MCP 只报"有什么可读"。
                    "description": "读什么：nearby=附近的人（默认）；places=已知地点；interactables=交互点；history=我能感知到的历史；motion_index=动作索引；view=看当前视角（可能回图）；board=看画板（可能回图 + SVG 源码）；cards 看牌桌状态；map 看俯视网格图（可能回图）"
                },
                "radiusM": { "type": "number", "description": "view=nearby 时的半径（米），默认 15" },
                "limit": { "type": "number", "description": "view=history/places/motion_index 时的条数上限" },
                "sinceSeq": { "type": "number", "description": "view=history 时只要这个序号之后的" },
                "query": { "type": "string", "description": "view=motion_index 的动作词过滤" }
            },
            "required": []
        }
    })
}

/// 花园工具定义（`garden_write`）。
///
/// 同样是扁平契约：一次调用把这一轮想做的**所有**事打包提交（说 + 动 + 表情 +
/// 移动 + 交互），花园那边分配同一个 `replyId` 分轨执行，毫秒级返回 `accepted`。
///
/// ⚠️ `requestId` 的用法必须写清：花园按 `(场景, 调用方, requestId)` 去重，
/// **重试要沿用同一个 ID**（换了就是两条指令，Unity 会把同一个动作演两遍）。
/// 不传则由 MCP 生成一个带时间戳与随机数的 ID 并回显在结果里，
/// 这样"失败重试"这一轮也有 ID 可用。
fn garden_write_def() -> Value {
    json!({
        "name": GARDEN_WRITE,
        "description": "在 VR 花园里行动一次（说话 / 动作 / 表情 / 移动 / 坐下站起触碰进出场 / 打牌），可一次打包多件；身份由 MCP 自动补。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "requestId": { "type": "string", "description": "可选幂等键。重试请沿用同一个（换了会重复执行）；不传由 MCP 生成并在结果里回显" },
                "text": { "type": "string", "description": "要说的话（走语音合成）" },
                "to": { "type": "string", "description": "说话对象角色 id；不填就是对在场所有人说" },
                "voiceId": { "type": "string", "description": "可选音色 id，不填用角色默认音色" },
                "motion": { "type": "string", "description": "动作提示词（如「挥手」）。花园先查动作索引，没有才生成" },
                "expression": { "type": "string", "description": "表情名" },
                "moveTo": {
                    "type": "object",
                    "description": "走到某个坐标 {x,y,z}",
                    "properties": {
                        "x": { "type": "number" }, "y": { "type": "number" }, "z": { "type": "number" }
                    }
                },
                "follow": { "type": "boolean", "description": "true=跟随玩家，false=停止跟随" },
                "lookAt": { "type": "string", "description": "看向某个角色 id 或点名物" },
                "sit": { "type": "string", "description": "坐到某个座位 id" },
                "stand": { "type": "boolean", "description": "true=站起来" },
                "touch": { "type": "string", "description": "碰某个角色 id" },
                "enter": { "type": "boolean", "description": "true=进场（要求该角色有 purpose=garden 的会话绑定）" },
                "leave": { "type": "boolean", "description": "true=离场" },
                "stopSpeech": { "type": "string", "description": "停播：填要停的 replyId，或填 \"current\" 停当前在播的那条" },
                // ⚠️ 2026-12-14（块 4）：画板写入参数。
                //    不加这一项的话调用方**根本不知道能传**，而 MCP 侧原来也确实没实现它 ——
                //    两边任何一个缺了，`garden_read(board)` 就永远读到空板。
                "board": {
                    "type": "object",
                    "description": "画板写入（整块覆盖，不是增量）。只想更新矢量就把 image 留空 —— 那时旧图会被清掉，避免图和 svg 对不上。",
                    "properties": {
                        "svg": { "type": "string", "description": "画板矢量源码（正本，可编辑）" },
                        "summary": { "type": "string", "description": "一句话说明画着什么；不填由后端按 svg 长度给默认描述" },
                        "image": {
                            "type": "object",
                            "description": "预览位图（可选，必须 data 与 mimeType 成对）",
                            "properties": {
                                "data": { "type": "string", "description": "base64（不含 data: 前缀）" },
                                "mimeType": { "type": "string", "description": "如 image/png、image/jpeg" }
                            },
                            "required": ["data", "mimeType"]
                        }
                    },
                    "required": ["svg"]
                },
                // ⚠️ 2026-12-14（阶段 B）：牌桌动作。
                //
                // `op` 的值**故意用 snake_case 的 `pass_bid`**，与花园 `CardActionIntent`
                // 的 serde 口径逐字一致 —— MCP 这边只校验、不改名。少一层
                // `passBid ↔ pass_bid` 转换就少一处会漂的地方（那种漂不报错，
                // 只会让「不抢地主」变成花园不认识的 op）。
                //
                // 描述只写形状 + "先读状态确认轮到自己"，**不写斗地主规则**：
                // 规则进 schema 会让每次 `tools/list` 都为它付 token，
                // 而且会话中途改描述会把三家宿主的 KV Cache 全打掉。
                "cardAction": {
                    "type": "object",
                    "description": "牌桌动作：**只传这一项也能成一次有效调用**。动之前先 garden_read(cards) 确认轮到自己、手上有哪些牌。",
                    "properties": {
                        "op": {
                            "type": "string",
                            "enum": ["bid", "rob", "pass_bid", "play", "pass"],
                            "description": "bid=叫地主；rob=抢地主；pass_bid=不叫/不抢；play=出牌（要带 cards）；pass=不出"
                        },
                        "cards": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "只在 op=play 时给，例如 [\"3S\",\"10H\"]；其它 op 带它会被拒（静默忽略会让你以为牌打出去了）"
                        }
                    },
                    "required": ["op"]
                }
            },
            "required": []
        }
    })
}

/// 花园工作区专用收尾工具定义（`garden_pool_write`）。
///
/// 参数与 `pool_write` **完全一致**，只多一件事：MCP 会往请求体里自动注入
/// 「来自 VR 空间」的来源标记（字段名见 [`crate::garden::VR_SOURCE_SPACE_FIELD`]）。
///
/// ⚠️ 为什么不复用 `pool_write` 而是另开一个工具：宿主的自动收尾提醒在花园工作区
/// 走的是另一套文案（`reminder.js` 的 `gardenWrapupPromptText`），它要点名一个
/// **只在花园里存在**的工具名 —— 这样模型在花园会话里看到 `pool_write` 被屏蔽、
/// `garden_pool_write` 在上面，不会把 VR 里的对话记到办公室的竞争档里去。
fn garden_pool_write_def() -> Value {
    json!({
        "name": GARDEN_POOL_WRITE,
        "description": "花园工作区专用收尾写入（等价 pool_write，但会自动打上「来自 VR 空间」的来源标记）。花园工作区里请用它，别用 pool_write。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "workspace": { "type": "string", "description": "工作区绝对路径（花园会话就是花园专用工作区）" },
                "kind": { "type": "string", "description": "事件类别：rule=规则 / pitfall=坑 / fact=事实 / todo=待办 / work=干活 / said=他说过的话" },
                "body": { "type": "string", "description": "正文（竞争档没有标题，正文就是全部内容）" },
                "dryRun": { "type": "boolean", "description": "true=只校验不落库" }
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

/// 花园上下文下的完整工具定义查询（`tool_schema` 走这条）。
pub fn full_tool_def_with_garden(
    agent_id: &str,
    data_root: &Path,
    garden: &GardenCtx,
    name: &str,
) -> Option<Value> {
    visible_tools_with_garden(agent_id, data_root, garden)
        .into_iter()
        .find(|t| t.get("name").and_then(|v| v.as_str()) == Some(name))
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
    if name == GARDEN_READ || name == GARDEN_WRITE {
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

/// 花园上下文下的 `tools/list`。
pub fn tools_list_response_with_garden(
    agent_id: &str,
    data_root: &Path,
    garden: &GardenCtx,
) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for def in visible_tools_with_garden(agent_id, data_root, garden) {
        let name = def.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if RESIDENT_TOOLS.contains(&name) {
            out.push(def);
        } else {
            out.push(slim_tool(&def));
        }
    }
    // 瘦目录自带的那个查询工具本身也列出来，否则模型不知道有它
    if !out
        .iter()
        .any(|t| t.get("name").and_then(|v| v.as_str()) == Some(TOOL_SCHEMA_NAME))
    {
        out.push(json!({
            "name": TOOL_SCHEMA_NAME,
            "description": "查某个工具的完整参数 schema（tools/list 默认只给一句话摘要）。按 name 查；不传 name 则列出全部工具名。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "工具名，如 bili_call / douyin_call / console_bind_session" }
                },
                "required": []
            }
        }));
    }
    out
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
    CatalogBrief { name: "console_unbind_session", what: "解除我自己的某条会话绑定", args: "purpose expectedVersion?" },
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
    CatalogBrief { name: "console_switch_session", what: "请宿主切到新会话（交接链最后一步）；purpose 缺省 office，花园传 garden", args: "workspace? fromSessionId? purpose?" },
];

pub const CATALOG_OFFICE_BRIEFS: &[CatalogBrief] = &[
    CatalogBrief { name: "office_members", what: "列办公室全体成员卡与在线/忙闲状态", args: "" },
    CatalogBrief { name: "office_send", what: "向办公室发送一条信封消息（入账＋定向唤醒）", args: "to type data" },
    CatalogBrief { name: "office_send_image", what: "把本地图片/base64/图片链接存成办公室附件并发送消息", args: "to filePath? base64? imageUrl? text? type?" },
];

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

pub const BILI_OPS: &[OpSpec] = &[
    OpSpec { op: "video", path: "/api/video", method: "POST", what: "视频基本信息（标题、UP、分P、cid）", args: "bvid? url?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "subtitle", path: "/api/subtitle", method: "POST", what: "字幕全文", args: "bvid? url? cid? part?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "subtitle_has", path: "/api/subtitle/has", method: "POST", what: "这个视频有没有字幕（硬判据：接口回 2 字节＝没有）", args: "bvid? url? part?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "search", path: "/api/search", method: "POST", what: "搜视频（按关键词）", args: "keyword page? limit?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "recommend", path: "/api/recommend", method: "POST", what: "B 站首页推荐流（账号级，要登录；连刷每次整批换新）", args: "limit? count? freshIdx?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "comments", path: "/api/comments", method: "POST", what: "评论（默认按热度）", args: "bvid? url? limit? sort?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "danmaku", path: "/api/danmaku", method: "POST", what: "弹幕（免登录）", args: "bvid? url? part? limit? maxChars?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "frames", path: "/api/frames", method: "POST", what: "抽帧看画面（靠本机 ffmpeg，慢）", args: "bvid? url? count? timestamps? part?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "im_sessions", path: "/api/im/sessions", method: "POST", what: "私信会话列表（最近谁找过我、有没有未读）", args: "size? unreadOnly?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "im_messages", path: "/api/im/messages", method: "POST", what: "某个人跟我的私信全文（从旧到新，可往前翻页）", args: "talkerId size? endSeqno?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "im_unread", path: "/api/im/unread", method: "POST", what: "只看未读几条（最轻的一次问）", args: "", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "im_inbox", path: "/api/im/inbox", method: "POST", what: "⭐ 未读私信 + 里面的 BV 号（一条命令拿\"他扔过来的视频\"）", args: "perSession? maxSessions?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "im_send", path: "/api/im/send", method: "POST", what: "回一条私信（末尾自动带「—— 昵称（agentId）」署名）", args: "talkerId text sign? dry?", needs_login: true, per_agent: false, self_sender: true },
    OpSpec { op: "im_check", path: "/api/im/check", method: "POST", what: "立刻查一次有没有新私信（通常不用手动调，看守会自动跑）", args: "notify? force? targets?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "seen_mark", path: "/api/seen/mark", method: "POST", what: "记一条看片记录", args: "bvid title? score? note? tags? duration?", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "seen_list", path: "/api/seen/list", method: "POST", what: "列我看过的", args: "limit?", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "seen_has", path: "/api/seen/has", method: "POST", what: "我看过这个没有", args: "bvid", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "profile_get", path: "/api/profile/get", method: "POST", what: "读我的画像", args: "", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "profile_update", path: "/api/profile/update", method: "POST", what: "改我的画像（关键词、备注）", args: "keywords? note?", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "digest_write", path: "/api/digest/write", method: "POST", what: "写我的日报", args: "date? items? header?", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "digest_list", path: "/api/digest/list", method: "POST", what: "列我的日报", args: "", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "pick", path: "/api/pick", method: "POST", what: "挑一批我没看过的（按画像关键词）", args: "limit? pages?", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "login_qr", path: "/api/login/qr", method: "POST", what: "拉登录二维码", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "login_poll", path: "/api/login/poll", method: "POST", what: "问一次扫了没（调用方自己隔 2 秒问一次）", args: "qrcodeKey", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "status", path: "/api/status", method: "GET", what: "后端在不在、登录态如何、开关状态", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "config_get", path: "/api/config", method: "GET", what: "读 B 站功能开关（总开关/推荐/搜索/看视频/登录）", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "config_set", path: "/api/config", method: "POST", what: "改 B 站功能开关（只给要改的那几个，值只能是 true/false）", args: "enabled? recommend? search? watch? im? login?", needs_login: false, per_agent: false, self_sender: false },
];

/// Git 板块的 op 表（2026-12-09 起，读 + 写；2026-12-10 补了新路由：repos_init / merge_state / merge_into_commit / cherry_pick / diff_between / branch_upstream）。
///
/// ⚠️ 跟 bili/douyin 的区别：Git 的 op 参数走 **query string**（GET），不是 JSON body
/// —— 后端接口是 `GET /api/graph?repo=…&limit=…` 这种形状。
/// 所以 `git_call` 的 args 会被拼进 query，不是塞进 body。
///
/// 第一版**没有任何写 op**：不提交、不推送、不切分支。
/// 见 `docs/Git板块设计说明.md` 第 1 节与第 4 节。
pub const GIT_OPS: &[OpSpec] = &[
    OpSpec { op: "version", path: "/api/version", method: "GET", what: "git 版本与可执行文件位置（判断能力位）", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "repos", path: "/api/repos", method: "GET", what: "已登记的本地仓库列表（含 origin 与归一化 URL）", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "graph", path: "/api/graph", method: "GET", what: "读提交图：commits（sha/parents/author/date/subject）+ branches 轨道", args: "repo limit?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "status", path: "/api/status", method: "GET", what: "工作区状态：当前分支、upstream、ahead/behind、暂存/未暂存/未跟踪", args: "repo", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "show", path: "/api/show", method: "GET", what: "某次提交的改动内容（超 maxBytes 会截断并如实标 truncated；合并提交可用 parent 选看哪一边）", args: "repo sha maxBytes? parent?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "repos_clone", path: "/api/repos/clone", method: "POST", what: "克隆远端仓库到本机并直接登记（dest 必须不存在或为空）", args: "url dest", needs_login: false, per_agent: false, self_sender: false },
    // ── 写操作（2026-12-09：老大定案「以后都走 UC」，Agent 的提交/推送默认走这里）──
    // 身份由 MCP 自己注入（agentId/agentName），调用方传的一律覆盖 —— 署名不能由调用方伪造。
    OpSpec { op: "commit", path: "/api/commit", method: "POST", what: "提交勾选的路径（写操作；身份由 MCP 注入）", args: "repo paths message", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "branch_create", path: "/api/branch/create", method: "POST", what: "从某笔提交建分支，可选建完就切过去（写操作）", args: "repo fromSha name checkout?", needs_login: false, per_agent: true, self_sender: false },
    OpSpec { op: "branch_checkout", path: "/api/branch/checkout", method: "POST", what: "切分支；未提交改动挡住时返 dirty-worktree，不替用户丢改动（写操作）", args: "repo name", needs_login: false, per_agent: true, self_sender: false },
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

pub const DOUYIN_OPS: &[OpSpec] = &[
    OpSpec { op: "auth_status", path: "/api/auth/status", method: "POST", what: "查抖音登录状态、有效期与缺失权限", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "auth_login_begin", path: "/api/auth/login/begin", method: "POST", what: "发起扫码登录（返回二维码 PNG 路径与有效期，不阻塞）", args: "force?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "auth_login_complete", path: "/api/auth/login/complete", method: "POST", what: "轮询扫码授权结果（后端自动串行防并发）", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "auth_logout", path: "/api/auth/logout", method: "POST", what: "退出当前抖音本地登录态", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "search_all", path: "/api/search/all", method: "POST", what: "V3 综合搜索", args: "keyword count? cursor? sortType? publishTime?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "search_video", path: "/api/search/video", method: "POST", what: "V3 视频搜索", args: "keyword count? cursor? sortType? publishTime?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "search_image_text", path: "/api/search/image-text", method: "POST", what: "V3 图文搜索", args: "keyword count? cursor? sortType? publishTime?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "search_users", path: "/api/search/users", method: "POST", what: "V3 用户搜索", args: "keyword count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_list", path: "/api/video/list", method: "POST", what: "查自己已发布的抖音作品列表", args: "count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_get", path: "/api/video/get", method: "POST", what: "查单个作品详情", args: "videoId? itemId?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_text", path: "/api/video/text", method: "POST", what: "获取作品文本/口播内容", args: "videoId? itemId?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_upload", path: "/api/video/upload", method: "POST", what: "上传本地视频文件（写操作，需开启 write 开关）", args: "file dryRun? yes?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_upload_image", path: "/api/video/upload-image", method: "POST", what: "上传视频封面图（写操作，需开启 write 开关）", args: "file dryRun? yes?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "video_publish", path: "/api/video/publish", method: "POST", what: "投稿发布抖音作品（写操作，需确认后开 write 并传 yes）", args: "videoId title? coverId? dryRun? yes?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "comment_list", path: "/api/comment/list", method: "POST", what: "查作品评论列表", args: "itemId count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "comment_reply_list", path: "/api/comment/reply-list", method: "POST", what: "查某条评论的回复列表", args: "itemId commentId count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "comment_create", path: "/api/comment/create", method: "POST", what: "发表评论（写操作，需开启 write 开关）", args: "itemId content dryRun? yes?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "comment_reply", path: "/api/comment/reply", method: "POST", what: "回复评论（写操作，需开启 write 开关）", args: "itemId commentId content dryRun? yes?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "user_profile", path: "/api/user/profile", method: "POST", what: "查当前授权账号资料与昵称", args: "", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "user_follower_count", path: "/api/user/follower-count", method: "POST", what: "查当前粉丝数", args: "", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "user_likes", path: "/api/user/likes", method: "POST", what: "查喜欢的作品", args: "count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "user_favorites", path: "/api/user/favorites", method: "POST", what: "查收藏的作品", args: "count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "user_following", path: "/api/user/following", method: "POST", what: "查关注列表", args: "count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "user_mutuals", path: "/api/user/mutuals", method: "POST", what: "查互关好友列表", args: "count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "history_video", path: "/api/history/video", method: "POST", what: "查视频观看历史", args: "count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "history_live", path: "/api/history/live", method: "POST", what: "查直播观看历史", args: "count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "history_comment", path: "/api/history/comment", method: "POST", what: "查评论历史", args: "count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "history_search", path: "/api/history/search", method: "POST", what: "查搜索历史词", args: "count? cursor?", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "avatar_call", path: "/api/avatar/call", method: "POST", what: "调 AI 分身子命令（args 数组以 avatar 或 high-code-avatar 开头）", args: "args", needs_login: true, per_agent: false, self_sender: false },
    OpSpec { op: "status", path: "/api/status", method: "GET", what: "抖音后端状态、CLI 版本与当前开关", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "config_get", path: "/api/config", method: "GET", what: "读抖音功能开关", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "config_set", path: "/api/config", method: "POST", what: "改抖音功能开关（enabled / login / read / write / avatar）", args: "enabled? login? read? write? avatar?", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "cli_version", path: "/api/cli/version", method: "POST", what: "查看本地 douyin-open-cli 版本", args: "", needs_login: false, per_agent: false, self_sender: false },
    OpSpec { op: "cli_check_update", path: "/api/cli/check-update", method: "POST", what: "检查官方 douyin-open-cli 是否有新版", args: "", needs_login: false, per_agent: false, self_sender: false },
];

pub fn find_bili_op(op: &str) -> Option<&'static OpSpec> {
    BILI_OPS.iter().find(|x| x.op == op)
}

pub fn find_douyin_op(op: &str) -> Option<&'static OpSpec> {
    DOUYIN_OPS.iter().find(|x| x.op == op)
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
    let base = "调记忆库其余工具（pool_search / pool_write / memory_list / memory_edit / memory_budget / feel / console_switch_session）；清单见 console_catalog({group:\"memory\"})。";
    if garden.in_garden_workspace() {
        // ⚠️ 屏蔽说明写在这里而不是只靠 dispatch 拦截：模型是先读 description 再决定调什么的。
        //    只在 dispatch 拦，它得先撞一次错才知道，那一轮就白烧了。
        return format!(
            "{base}⚠️ 当前在 VR 花园工作区：收尾写入请改用 {GARDEN_POOL_WRITE}（自动带 VR 来源标记），pool_write 已屏蔽；其余读记忆工具照常。"
        );
    }
    base.to_string()
}

fn core_visible_tools(agent_id: &str, _data_root: &Path, garden: &GardenCtx) -> Vec<Value> {
    let is_fish = agent_id == "fish";
    let office_call_desc = if is_fish {
        "调办公室工具（list_tasks / read_messages / over 等），清单见 office_tools。普通回信用 tool=reply，另填 to 和 text，不传信封。"
    } else {
        "调办公室工具（list_tasks / read_messages / over 等），清单见 office_tools。"
    };
    let office_call_props = if is_fish {
        json!({
            "tool": { "type": "string", "description": "工具名，如 list_tasks / next_task_id / over" },
            "args": { "type": "object", "description": "工具参数" },
            "to": { "type": "string", "description": "tool=reply 时填写收件人 id，例如 codex" },
            "text": { "type": "string", "description": "tool=reply 时填写短回信正文" }
        })
    } else {
        json!({
            "tool": { "type": "string", "description": "工具名，如 list_tasks / next_task_id / over" },
            "args": { "type": "object", "description": "工具参数" }
        })
    };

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
            "description": "绑定当前会话为 office / maintenance / garden 入口。带 expectedVersion 作乐观锁；host/workspace 不传则沿用原值。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sessionId": { "type": "string", "description": "要绑定的会话 id" },
                    // ⚠️ 2026-12-13：加 `garden`（《共在之境》VR 花园专用工作区，purpose="garden"）。
                    //    后端 `set_binding` 本来就接任意 purpose 字符串（不是白名单），
                    //    挡路的只有这个 enum —— 不放开的话，花园会话在真链路上根本绑不上，
                    //    块 1 的"双绑定互不串线"就无法落地（测试里是直接写 store 造出来的，
                    //    那不算真链路能绑）。
                    "purpose": { "type": "string", "enum": ["office", "maintenance", "garden"], "description": "用途：office / maintenance / garden" },
                    "workspace": { "type": "string", "description": "工作区标识；不传沿用原值，传 null 清空" },
                    "host": { "type": "string", "description": "宿主 host:port（推送唤醒用）；不传沿用原值，传 null 清空" },
                    "expectedVersion": { "type": "number", "description": "乐观锁版本号" }
                },
                "required": ["sessionId", "purpose"]
            }
        }),
        json!({
            "name": "memory_search",
            "description": "检索共享记忆库。domain=memory(默认) 查知识，handover 查交接（默认 mine=true 只看自己，传 false 看全部）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "查什么" },
                    "topK": { "type": "number", "description": "条数，默认 5 上限 20" },
                    "mode": { "type": "string", "enum": ["related", "diverse", "vector"], "description": "默认 related" },
                    "domain": { "type": "string", "enum": ["memory", "handover", "all"], "description": "默认 memory" },
                    "category": { "type": "string", "description": "可选类目过滤" },
                    "mine": { "type": "boolean", "description": "handover 默认 true 只看自己；传 false 看全部" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "memory_get",
            "description": "按 id 或标题读记忆正文（计入阅读热度）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "number", "description": "条目 id" },
                    "title": { "type": "string", "description": "或者用标题找" },
                    "domain": { "type": "string", "enum": ["memory", "handover"] }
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
                    "tool": { "type": "string", "description": "工具名，如 pool_search / pool_write / memory_list / memory_edit / memory_budget / feel" },
                    "args": { "type": "object", "description": "该工具的参数（见 console_catalog 返回的 args）" }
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
            "name": "office_tools",
            "description": "列办公室可用工具清单。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        }),
        json!({
            "name": "bili_call",
            "description": "调 B 站后端操作（video / search / im_inbox / im_send 等，清单见 bili_ops；身份字段由工具自动补全）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "description": "操作名，如 video / subtitle / search / comments / danmaku / frames / im_inbox / seen_mark / pick / login_qr" },
                    "args": { "type": "object", "description": "该操作的参数（见 bili_ops 返回的 args）" }
                },
                "required": ["op"]
            }
        }),
        json!({
            "name": "bili_ops",
            "description": "列 B 站后端可用 op 及参数（先查再调 bili_call）。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        }),
        json!({
            "name": "douyin_call",
            "description": "调抖音后端操作（auth_status / search_video / video_list / video_publish 等，清单见 douyin_ops；写操作和 AI 分身受开关保护）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "description": "操作名，如 auth_status / auth_login_begin / search_video / video_list / user_profile / config_get" },
                    "args": { "type": "object", "description": "该操作的参数（见 douyin_ops 返回的 args）" }
                },
                "required": ["op"]
            }
        }),
        json!({
            "name": "douyin_ops",
            "description": "列抖音后端可用 op 及参数（先查再调 douyin_call）。",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        }),
        json!({
            "name": "git_call",
            "description": "调 Git 板块操作（只读：version / repos / graph / status / show；写：commit / branch_create / branch_checkout / merge* / fetch / pull / push，清单见 git_ops）。写操作身份由 MCP 注入。repo 必须是已登记的仓库路径。",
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
            "description": "列 Git 板块可用 op 及参数（先查再调 git_call）。",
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

/// `console_catalog` 的 `group` 枚举值。未装花园时与改动前**逐字一致**。
fn catalog_groups(garden: &GardenCtx) -> Vec<&'static str> {
    let mut g = vec!["console", "memory", "office", "bili", "douyin", "git"];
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
        let mut base = json!({
            "ok": true,
            "resident": VISIBLE_CORE_ORDER,
            "note": "这些是开机常驻的（请求前部，永不改动）。其余工具在目录里，按名字直接调即可。",
            "domains": [
                { "group": "console", "what": "控制面其余入口：开户、确保服务、列 agent/会话、解绑、移除身份卡", "count": CATALOG_CONSOLE_NAMES.len() },
                { "group": "memory", "what": "记忆库其余入口：列类目、改条目、注入预算、短期池、情绪上报、换会话（交接那条链的最后一步）", "count": CATALOG_MEMORY_NAMES.len() },
                { "group": "office", "what": "办公室其余入口：成员卡、发消息、发图", "count": CATALOG_OFFICE_NAMES.len() },
                { "group": "bili", "what": "B 站全部操作走 bili_call 的 op 参数；清单用 bili_ops 查（不是一个个工具）", "count": 0 },
                { "group": "douyin", "what": "抖音全部操作走 douyin_call 的 op 参数；清单用 douyin_ops 查（写操作与 AI 分身受开关保护）", "count": 0 },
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
            "what": "办公室其余入口：成员卡、发消息、发图",
            "tools": briefs_to_json(CATALOG_OFFICE_BRIEFS),
            "howToCall": "按名字直接调；参数见上面的 args（`?` 结尾的是可选）。",
            "note": "这些工具不在开机常驻集里（省钱：前部越小，每轮越便宜），但它们是活的，随时可调。",
        })),
        "bili" => Ok(json!({
            "ok": true,
            "group": "bili",
            "what": "B 站全部操作走 bili_call 的 op 参数；清单用 bili_ops 查（不是一个个工具）",
            "tools": [],
            "seeAlso": ["bili_ops"],
            "howToCall": "这个域没有独立工具：调 bili_ops 看清单，再按清单用 bili_call 的 op 参数走。",
            "note": "这些工具不在开机常驻集里（省钱：前部越小，每轮越便宜），但它们是活的，随时可调。",
        })),
        "douyin" => Ok(json!({
            "ok": true,
            "group": "douyin",
            "what": "抖音全部操作走 douyin_call 的 op 参数；清单用 douyin_ops 查（写操作与 AI 分身受开关保护）",
            "tools": [],
            "seeAlso": ["douyin_ops"],
            "howToCall": "这个域没有独立工具：调 douyin_ops 看清单，再按清单用 douyin_call 的 op 参数走。",
            "note": "这些工具不在开机常驻集里（省钱：前部越小，每轮越便宜），但它们是活的，随时可调。",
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
            "what": "读花园现场：附近的人 / 历史 / 动作索引 / 当前视角截图 / 画板（view=view|board 可能当轮直接回图片）",
            "args": "view? radiusM? limit? sinceSeq? query?",
        }),
        json!({
            "name": GARDEN_WRITE,
            "what": "在花园里行动一次（说话 / 动作 / 表情 / 移动 / 交互），可打包多件；身份自动补",
            "args": "requestId? text? to? voiceId? motion? expression? moveTo? follow? lookAt? sit? stand? touch? enter? leave? stopSpeech?",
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

    /// Git 板块的声明必须跟后端契约一致（#4777①③ / dot #1360）。
    ///
    /// 判据：push 明确写出「预览必做」和四个 expect* 字段；merge_into_commit 带 targetBranch。
    /// 少任何一条，Agent 照说明调用就会被后端以 need-preview / ambiguous-target 拒。
    #[test]
    fn git_ops_declares_preview_binding_and_target_branch() {
        let push = GIT_OPS.iter().find(|o| o.op == "push").expect("要有 push");
        assert!(
            push.what.contains("need-preview"),
            "说明里要提缺基线的错误码：{}",
            push.what
        );
        assert!(
            push.what.contains("stale-preview"),
            "说明里要提过期错误码：{}",
            push.what
        );
        for field in ["expectHead", "expectBranch", "expectRemote", "expectTarget"] {
            assert!(push.args.contains(field), "args 少了 {field}：{}", push.args);
        }
        assert!(
            push.what.contains("必做"),
            "要写清预览不是可选项：{}",
            push.what
        );

        let merge = GIT_OPS
            .iter()
            .find(|o| o.op == "merge_into_commit")
            .expect("要有 merge_into_commit");
        assert!(
            merge.args.contains("targetBranch"),
            "args 少了 targetBranch：{}",
            merge.args
        );
        assert!(
            merge.what.contains("ambiguous-target"),
            "说明里要提多分支歧义的错误码：{}",
            merge.what
        );
    }

    fn root() -> std::path::PathBuf {
        std::path::PathBuf::from(".")
    }

    /// 驻留表里的名字必须都是真实存在的工具，否则 tools/list 会「以为常驻其实没有」。
    /// （反过来不要求：可以有不驻留的真实工具。）
    #[test]
    fn resident_tools_all_exist() {
        for name in RESIDENT_TOOLS {
            if *name == TOOL_SCHEMA_NAME {
                continue; // 它不在 visible_tools 里，是 tools_list_response 补的
            }
            assert!(
                full_tool_def("fish", &root(), name).is_some(),
                "RESIDENT_TOOLS 里的 {name} 在 visible_tools 里不存在"
            );
        }
    }

    /// 瘦目录不能丢必填参数名 —— 丢了模型就不知道该先查 schema。
    /// 只查非驻留工具（驻留的带完整 inputSchema，`required` 在 schema 里，不在顶层）。
    #[test]
    fn slim_tools_keep_required_params() {
        let slim = tools_list_response("fish", &root());
        let full = visible_tools("fish", &root());
        let mut checked = 0;
        for def in &full {
            let name = def.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if RESIDENT_TOOLS.contains(&name) {
                continue;
            }
            let Some(s) = slim
                .iter()
                .find(|t| t.get("name").and_then(|v| v.as_str()) == Some(name))
            else {
                panic!("瘦目录漏了工具 {name}");
            };
            let want: Vec<&str> = def
                .get("inputSchema")
                .and_then(|s| s.get("required"))
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            let got: Vec<&str> = s
                .get("inputSchema")
                .and_then(|sc| sc.get("required"))
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            assert_eq!(want, got, "{name} 的必填参数在瘦目录里对不上");
            checked += 1;
        }
        // 判据：确实有非驻留工具被检查到，否则这条测试等于没跑
        assert!(checked > 0, "没有任何非驻留工具被检查，这条测试形同虚设");
    }

    /// **协议合规（2026-12-09 回归的护栏）**：每一项都必须有合法的 `inputSchema`。
    ///
    /// 缺了这一条，DSH 校验整份工具表时一条不合格就**整批不注册**，
    /// UC 全部工具在宿主里消失，而手喂 JSON 仍然有回复（stdio 是通的）—— 极难定位。
    #[test]
    fn every_tool_has_valid_input_schema() {
        let list = tools_list_response("fish", &root());
        assert!(!list.is_empty(), "tools/list 不能为空");
        for t in &list {
            let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("<无 name>");
            let schema = t
                .get("inputSchema")
                .unwrap_or_else(|| panic!("{name} 缺 inputSchema —— MCP 协议必填，缺了宿主整批不注册"));
            assert_eq!(
                schema.get("type").and_then(|v| v.as_str()),
                Some("object"),
                "{name} 的 inputSchema.type 必须是 object"
            );
            assert!(
                schema.get("properties").map(|v| v.is_object()).unwrap_or(false),
                "{name} 的 inputSchema.properties 必须是对象"
            );
            assert!(
                schema.get("required").map(|v| v.is_array()).unwrap_or(false),
                "{name} 的 inputSchema.required 必须是数组"
            );
            // description 也不能缺，宿主要拿它当工具说明
            assert!(
                t.get("description").and_then(|v| v.as_str()).map(|s| !s.is_empty()).unwrap_or(false),
                "{name} 缺 description"
            );
        }
    }

    /// 驻留工具带完整 schema（参数带 description）；非驻留的 schema 合法但参数没有 description。
    #[test]
    fn resident_full_others_slim() {
        let list = tools_list_response("fish", &root());
        for t in &list {
            let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let props = t
                .get("inputSchema")
                .and_then(|s| s.get("properties"))
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            if RESIDENT_TOOLS.contains(&name) {
                // 驻留：至少有一个参数带 description（完整定义）
                let has_desc = props
                    .values()
                    .any(|p| p.get("description").and_then(|v| v.as_str()).is_some());
                assert!(has_desc || props.is_empty(), "驻留工具 {name} 应带完整参数说明");
            } else {
                // 非驻留：schema 合法，但参数不该带 description（那才是省下来的部分）
                for (k, p) in &props {
                    assert!(
                        p.get("description").is_none(),
                        "非驻留工具 {name} 的参数 {k} 不该带 description（详情走 tool_schema）"
                    );
                }
                assert_eq!(t.get("slim").and_then(|v| v.as_bool()), Some(true), "{name} 应标记 slim");
            }
        }
    }

    /// 瘦目录必须自带 tool_schema，且它自己在驻留表里（不然模型不知道有这东西）。
    #[test]
    fn tools_list_contains_schema_lookup() {
        let list = tools_list_response("fish", &root());
        let found = list
            .iter()
            .find(|t| t.get("name").and_then(|v| v.as_str()) == Some(TOOL_SCHEMA_NAME));
        assert!(found.is_some(), "tools/list 里没有 tool_schema");
        assert!(RESIDENT_TOOLS.contains(&TOOL_SCHEMA_NAME));
    }

    /// 体积判据：瘦目录必须明显小于完整目录（否则这套机制没有意义）。
    #[test]
    fn slim_is_smaller_than_full() {
        let slim = serde_json::to_string(&tools_list_response("fish", &root())).unwrap();
        let full = serde_json::to_string(&visible_tools("fish", &root())).unwrap();
        assert!(
            slim.len() < full.len(),
            "瘦目录 {} 字节不比完整目录 {} 字节小",
            slim.len(),
            full.len()
        );
    }

    /// 非驻留工具的完整 schema 必须查得到。
    #[test]
    fn full_def_available_for_slim_tools() {
        for name in ["bili_call", "douyin_call", "console_register_session", "console_bind_session"] {
            let def = full_tool_def("fish", &root(), name);
            assert!(def.is_some(), "tool_schema 查不到 {name}");
            assert!(
                def.unwrap().get("inputSchema").is_some(),
                "{name} 的完整定义缺 inputSchema"
            );
        }
    }
}
