//! 平台适配器：把「业务操作」翻成在该平台网页会话内执行的**固定脚本模板**（宿主内置模板）。
//!
//! 口径（如实标注，见 P1 汇报与 §11）：
//!   - B 站适配器：在已登录的 bili 网页会话内 `fetch` API 域名上的 web 端点（`/x/web-interface/nav`、
//!     `/x/web-interface/view`、`/x/v2/reply` 等）并归一化字段。端点路径取自社区长期观测的 web 接口；
//!     P1 只在本地模拟站点上验收，除 search / recommend_feed 外**未对真实 B 站实测**。
//!   - 抖音适配器：仅做页面 DOM 提取（账号身份、作品详情、评论、主页作品、楼中楼等），选择器基于
//!     公开可见的页面结构；P1 只在本地模拟页面验收，**未对真实抖音实测**，网页接口签名与风控均未涉及。
//!   - 模型永远拿不到脚本：脚本只由本模块按 (平台, 操作) 从静态白名单里取，参数经 JSON 序列化注入。
//!   - 任何"没拿到正文"的情况都回 `ok:false` + 缺失原因，绝不把标题/空数组当成功。
//!   - 写操作（点赞/收藏/发送/投稿）不进 media_call 枚举：互动仅提供 build_interact_script 模板供
//!     受控状态机调用；私信发送走 P2 受控路径；投稿走受限 browser_control 创作中心，不另造编辑器/API。

use serde_json::{json, Value};

/// 某个平台适配器支持的业务操作（P1 只读 + 已登记的受控查询）。
/// `p4:*` 的白名单只代表「有固定脚本模板」，真实可用性另由 p4 闸门裁决。
pub const BILI_OPS: &[&str] = &[
    "p4:search", "p4:recommend_feed", "p4:user_videos", "p4:comments_replies", "p4:danmaku", "p4:messages_list", "p4:group_list",
    "account_identity", "video_detail", "comments_list", "user_videos", "comments_replies", "current_subtitles", "current_frame", "current_audio_text", "video_clip", "video_storyboard", "video_watch", "video_seek",
];
pub const DOUYIN_OPS: &[&str] = &[
    "p4:search", "p4:recommend_feed", "p4:user_videos", "p4:comments_replies", "p4:messages_list", "p4:group_list",
    "account_identity", "video_detail", "comments_list", "user_videos", "comments_replies", "current_subtitles", "current_frame", "current_audio_text", "video_clip", "video_storyboard", "video_watch", "video_seek",
];

pub fn supports(platform: &str, op: &str) -> bool {
    match platform {
        "bili" => BILI_OPS.contains(&op),
        "douyin" => DOUYIN_OPS.contains(&op),
        _ => false,
    }
}

pub fn clean_keyword(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty() && t.chars().count() <= 80 &&
        t.chars().all(|c| c.is_alphanumeric() || " ._-:".contains(c))).then(|| t.to_owned())
}

// 真实页面固定使用 API 域名；本机测试页只请求本机，不能误访线上。
fn script_body(platform: &str, body: &str) -> String {
    let guard = match platform {
        "bili" => r#"if (!local && !['https://www.bilibili.com','https://message.bilibili.com','https://member.bilibili.com','https://space.bilibili.com','https://m.bilibili.com'].includes(location.origin)) return {ok:false,code:'wrong-page-origin'};
        const apiBase = local ? '' : 'https://api.bilibili.com';"#,
        _ => r#"if (!local && !['https://www.douyin.com','https://creator.douyin.com'].includes(location.origin)) return {ok:false,code:'wrong-page-origin'};"#,
    };
    format!("const local = ['127.0.0.1','localhost'].includes(location.hostname); {guard} {body}")
}

/// 允许出现在脚本里的参数字符白名单：只允许字母数字与 . _ - :，杜绝拼接注入。
pub fn clean_param(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() || t.len() > 160 {
        return None;
    }
    if t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':')) {
        Some(t.to_string())
    } else {
        None
    }
}

fn js(s: &Value) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "null".into())
}

/// 生成固定只读脚本（一整段 async IIFE，结果为 JSON 字符串）。
/// `op` 与参数都必须已被调用方按白名单清洗。
pub fn build_script(platform: &str, op: &str, params: &Value) -> Result<String, String> {
    if !supports(platform, op) {
        return Err(format!("unsupported-op: {platform}/{op}"));
    }
    // 统一入口参数白名单：字符串型 ID 一律先过 clean_param（只允许字母数字与 . _ - :），
    // 杜绝把引号/分号/空格等注入字符塞进脚本模板（模板里以 JSON 字面量注入，但仍以白名单为第一道闸）。
    if let Some(obj) = params.as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                if clean_param(s).is_none() && !(k == "keyword" && clean_keyword(s).is_some()) {
                    return Err(format!("参数 {k} 含非法字符或为空"));
                }
            }
        }
    }
    if let Some(cap) = op.strip_prefix("p4:") {
        return build_p4_script(platform,cap,params);
    }
    if matches!(op, "current_frame" | "current_subtitles" | "current_audio_text" | "video_clip" | "video_storyboard" | "video_seek") {
        return crate::online::build_script(platform, op, params);
    }
    let body = match (platform, op) {
        ("bili", "account_identity") => r#"
        const r = await fetch(apiBase + '/x/web-interface/nav', { credentials: 'include' });
        if (!r.ok) return { ok: false, code: 'upstream-http-' + r.status, missing_reason: '账号接口 HTTP ' + r.status };
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data || j.data.isLogin !== true) return { ok: false, code: 'not-logged-in', missing_reason: '未登录或登录已失效' };
        return { ok: true, data: { accountId: String(j.data.mid), name: j.data.uname || '', avatar: j.data.face || '' } };
        "#,
        ("bili", "video_detail") => r#"
        const p = __PARAMS__;
        const bvid = p.bvid;
        const r = await fetch(apiBase + '/x/web-interface/view?bvid=' + encodeURIComponent(bvid), { credentials: 'include' });
        if (!r.ok) return { ok: false, code: 'upstream-http-' + r.status, missing_reason: '作品接口 HTTP ' + r.status };
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data) return { ok: false, code: 'upstream-code-' + (j && j.code), missing_reason: '作品不存在、不可见或接口拒绝（code=' + (j && j.code) + '）' };
        const d = j.data;
        if (String(d.bvid) !== bvid) return { ok: false, code: 'video-id-mismatch', missing_reason: '接口返回的作品 ID 与请求不一致' };
        const pages = (Array.isArray(d.pages) ? d.pages : []).map(x => ({ page: Number(x.page) || 0, cid: String(x.cid || ''), part: String(x.part || ''), durationSec: Number(x.duration) || 0 })).filter(x => x.page > 0 && x.cid);
        const reqPage = Number(p.page || 1);
        const sel = pages.find(x => x.page === reqPage);
        if (pages.length && !sel) return { ok: false, code: 'page-not-found', missing_reason: '请求的分集 p=' + reqPage + ' 不在作品分集列表中（共 ' + pages.length + ' P）' };
        const pageCount = pages.length || 1;
        const durationSec = sel ? sel.durationSec : (d.duration || 0);
        const canonical = 'https://www.bilibili.com/video/' + d.bvid + (reqPage > 1 ? '?p=' + reqPage : '');
        return { ok: true, data: { contentId: d.bvid, aid: String(d.aid || ''), title: d.title || '', owner: { id: String(d.owner && d.owner.mid), name: (d.owner && d.owner.name) || '' }, durationSec, totalDurationSec: d.duration || 0, desc: d.desc || '', stat: { view: (d.stat && d.stat.view) || 0, reply: (d.stat && d.stat.reply) || 0, like: (d.stat && d.stat.like) || 0 }, page: reqPage, pageCount, cid: sel ? sel.cid : null, pages, url: canonical } };
        "#,
        ("bili", "comments_list") => r#"
        const p = __PARAMS__;
        const bvid = p.bvid;
        const limit = Math.min(Math.max(Number(p.limit) || 10, 1), 50);
        const cursor = Number(p.cursor) || 0;
        const vr = await fetch(apiBase + '/x/web-interface/view?bvid=' + encodeURIComponent(bvid), { credentials: 'include' });
        const vj = await vr.json();
        if (!vj || vj.code !== 0 || !vj.data || !vj.data.aid) return { ok: false, code: 'upstream-code-' + (vj && vj.code), missing_reason: '取不到作品 aid' };
        const r = await fetch(apiBase + '/x/v2/reply?type=1&oid=' + vj.data.aid + '&ps=' + limit + '&sort=1&pn=' + (cursor + 1), { credentials: 'include' });
        if (!r.ok) return { ok: false, code: 'upstream-http-' + r.status, missing_reason: '评论接口 HTTP ' + r.status };
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data) return { ok: false, code: 'upstream-code-' + (j && j.code), missing_reason: '评论不可见或被拒绝（code=' + (j && j.code) + '）' };
        const replies = Array.isArray(j.data.replies) ? j.data.replies : [];
        const items = replies.map(x => ({ id: String(x.rpid), author: { id: String(x.member && x.member.mid), name: (x.member && x.member.uname) || '' }, message: (x.content && x.content.message) || '', like: x.like || 0, ctime: x.ctime || 0 }));
        const page = j.data.page || {};
        const count = Number(page.count) || items.length;
        const next = (cursor + 1) * limit < count ? String(cursor + 1) : null;
        return { ok: true, data: { contentId: vj.data.bvid, items, cursor: next, partial: replies.length < limit && next !== null } };
        "#,
        ("douyin", "account_identity") => r#"
        const root = document.querySelector('[data-e2e="user-info"]');
        if (!root) return { ok: false, code: 'not-logged-in', missing_reason: '页面上未找到已登录的账号信息' };
        const uid = root.getAttribute('data-uid') || '';
        if (!uid) return { ok: false, code: 'not-logged-in', missing_reason: '页面账号信息缺少稳定 ID' };
        return { ok: true, data: { accountId: uid, name: root.getAttribute('data-nickname') || (root.textContent || '').trim(), avatar: root.getAttribute('data-avatar') || '' } };
        "#,
        ("douyin", "video_detail") => r#"
        const p = __PARAMS__;
        const id = p.itemId;
        const root = document.querySelector('[data-e2e="video-detail"][data-item-id="' + id + '"]');
        if (!root) return { ok: false, code: 'not-found-in-page', missing_reason: '当前页面没有这个作品的详情（未打开该作品页或作品不可见）' };
        const title = (root.querySelector('[data-e2e="video-title"]') || {}).textContent || '';
        const ownerName = (root.querySelector('[data-e2e="video-author-name"]') || {}).textContent || '';
        const ownerId = root.getAttribute('data-author-id') || '';
        const stat = (sel) => { const n = root.querySelector('[data-e2e="' + sel + '"]'); const v = Number((n && n.textContent || '').replace(/[^0-9]/g, '')); return Number.isFinite(v) ? v : 0; };
        const dur = Number(root.getAttribute('data-duration') || 0);
        return { ok: true, data: { contentId: id, title: title.trim(), owner: { id: ownerId, name: ownerName.trim() }, durationSec: dur, desc: (root.querySelector('[data-e2e="video-desc"]') || {}).textContent || '', stat: { view: stat('video-view-count'), reply: stat('video-comment-count'), like: stat('video-like-count') }, url: location.origin + '/video/' + id } };
        "#,
        ("douyin", "comments_list") => r#"
        const p = __PARAMS__;
        const id = p.itemId;
        const limit = Math.min(Math.max(Number(p.limit) || 10, 1), 50);
        const cursor = Number(p.cursor) || 0;
        const listRoot = document.querySelector('[data-e2e="comment-list"]');
        if (!listRoot) return { ok: false, code: 'not-found-in-page', missing_reason: '当前页面没有评论列表（未打开该作品页或评论未加载）' };
        if (listRoot.getAttribute('data-item-id') !== id) return { ok: false, code: 'not-found-in-page', missing_reason: '当前评论列表不属于该作品' };
        const nodes = Array.from(listRoot.querySelectorAll('[data-e2e="comment-item"]'));
        const total = Number(listRoot.getAttribute('data-total') || nodes.length);
        const start = cursor * limit;
        const slice = nodes.slice(start, start + limit).map(n => ({ id: n.getAttribute('data-comment-id') || '', author: { id: n.getAttribute('data-author-id') || '', name: (n.querySelector('[data-e2e="comment-author"]') || {}).textContent || '' }, message: (n.querySelector('[data-e2e="comment-text"]') || {}).textContent || '', like: Number(n.getAttribute('data-likes') || 0), ctime: Number(n.getAttribute('data-ctime') || 0) }));
        const next = start + limit < total ? String(cursor + 1) : null;
        return { ok: true, data: { contentId: id, items: slice, cursor: next, partial: false } };
        "#,
        ("bili", "user_videos") => r#"
        const p = __PARAMS__;
        const mid = p.mid;
        const limit = Math.min(Math.max(Number(p.limit) || 20, 1), 50);
        const cursor = Number(p.cursor) || 0;
        // B 站 web 端点（社区长期观测，未对真实站点实测）
        const r = await fetch(apiBase + '/x/space/wbi/arc/search?mid=' + encodeURIComponent(mid) + '&ps=' + limit + '&pn=' + (cursor + 1), { credentials: 'include' });
        if (!r.ok) return { ok: false, code: 'upstream-http-' + r.status, missing_reason: '主页作品接口 HTTP ' + r.status };
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data || !j.data.list) return { ok: false, code: 'upstream-code-' + (j && j.code), missing_reason: '主页作品不可见或被拒绝（code=' + (j && j.code) + '）' };
        const list = (j.data.list.vlist || []).slice(0, limit);
        const items = list.map(x => ({ bvid: x.bvid || '', title: x.title || '', play: x.play || 0, created: x.created || 0, url: 'https://www.bilibili.com/video/' + (x.bvid || '') }));
        const count = Number(j.data.page && j.data.page.count) || items.length;
        const next = (cursor + 1) * limit < count ? String(cursor + 1) : null;
        if (!items.length) return { ok: false, code: 'user-videos-empty', missing_reason: '主页没有可读作品（可能需 wbi 签名或被风控）' };
        return { ok: true, data: { mid, items, cursor: next, partial: next !== null } };
        "#,
        ("bili", "comments_replies") => r#"
        const p = __PARAMS__;
        const bvid = p.bvid;
        const rootId = p.rootId;
        const limit = Math.min(Math.max(Number(p.limit) || 20, 1), 50);
        const cursor = Number(p.cursor) || 0;
        // B 站 web 端点（社区长期观测，未对真实站点实测）
        const vr = await fetch(apiBase + '/x/web-interface/view?bvid=' + encodeURIComponent(bvid), { credentials: 'include' });
        const vj = await vr.json();
        if (!vj || vj.code !== 0 || !vj.data || !vj.data.aid) return { ok: false, code: 'upstream-code-' + (vj && vj.code), missing_reason: '取不到作品 aid' };
        const r = await fetch(apiBase + '/x/v2/reply/reply?type=1&oid=' + vj.data.aid + '&root=' + encodeURIComponent(rootId) + '&ps=' + limit + '&pn=' + (cursor + 1), { credentials: 'include' });
        if (!r.ok) return { ok: false, code: 'upstream-http-' + r.status, missing_reason: '楼中楼接口 HTTP ' + r.status };
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data) return { ok: false, code: 'upstream-code-' + (j && j.code), missing_reason: '楼中楼不可见或被拒绝（code=' + (j && j.code) + '）' };
        const replies = Array.isArray(j.data.replies) ? j.data.replies : [];
        const items = replies.map(x => ({ id: String(x.rpid), rootId, author: { id: String(x.member && x.member.mid), name: (x.member && x.member.uname) || '' }, message: (x.content && x.content.message) || '', like: x.like || 0, ctime: x.ctime || 0 }));
        const count = Number(j.data.page && j.data.page.count) || items.length;
        const next = (cursor + 1) * limit < count ? String(cursor + 1) : null;
        if (!items.length) return { ok: false, code: 'replies-empty', missing_reason: '该一级评论下没有可读回复' };
        return { ok: true, data: { contentId: vj.data.bvid, rootId, items, cursor: next, partial: next !== null } };
        "#,
        ("douyin", "user_videos") | ("douyin", "comments_replies") => {
            // 抖音真实网页 DOM 模板在 douyin.rs::live_body；本地合成页保留静态模板便于回归
            r#"
            return { ok: false, code: 'not-found-in-page', missing_reason: '当前页面没有已加载的对应内容（请在实例内打开目标主页或展开楼中楼）' };
            "#
        }
        _ => return Err("unsupported-op".into()),
    };
    // 参数以 JSON 字面量注入（已确保仅白名单字符）
    let live = if platform == "douyin" { crate::douyin::live_body(op) } else { None };
    let body = match live {
        Some(real) => format!("if (!local) {{ {real} }} {body}"),
        None => body.to_owned(),
    };
    let body = script_body(platform, &body.replace("__PARAMS__", &js(params)));
    // 兼容旧 webview：顶层 await 包进 async IIFE，结果 JSON.stringify 后返回
    Ok(format!(
        "(async () => {{ try {{ {body} }} catch (e) {{ return {{ ok: false, code: 'adapter-exception', missing_reason: String(e && e.message || e) }}; }} }})()"
    ))
}

/// 页面脚本通过 ExecuteScript 返回的是 JSON 编码的字符串：剥掉外层引号再解析。
pub fn parse_eval_result(raw: &str) -> Value {
    let t = raw.trim();
    if t.is_empty() {
        return json!({ "ok": false, "code": "empty-result", "missing_reason": "页面脚本没有返回结果" });
    }
    let inner: String = if t.starts_with('"') && t.ends_with('"') {
        serde_json::from_str::<String>(t).unwrap_or_else(|_| t.trim_matches('"').to_string())
    } else {
        t.to_string()
    };
    match serde_json::from_str::<Value>(&inner) {
        Ok(v) => v,
        Err(e) => json!({ "ok": false, "code": "unparseable-result", "missing_reason": format!("脚本结果无法解析：{e}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_routes_and_search() {
        for platform in ["bili","douyin"] {
            assert!(build_p4_script(platform, "search", &json!({"keyword":"动画 3D"})).is_ok());
            assert!(build_p4_script(platform, "search", &json!({"keyword":"x'; alert(1)"})).is_err());
        }
        for op in ["account_identity","video_detail","comments_list"] {
            let s = build_script("bili", op, &json!({})).unwrap();
            assert!(s.contains("https://api.bilibili.com"));
            assert!(s.contains("fetch(apiBase +"));
            assert!(!s.contains("fetch('/x/"));
        }
    }

    #[test]
    fn only_whitelisted_ops_and_clean_params() {
        assert!(build_script("bili", "account_identity", &json!({})).is_ok());
        assert!(build_script("bili", "send_message", &json!({})).is_err());
        assert!(build_script("douyin", "video_detail", &json!({"itemId":"7123456789012345678"})).is_ok());
        assert_eq!(clean_param("BV1xx411c7mD"), Some("BV1xx411c7mD".into()));
        assert_eq!(clean_param("7123456789012345678"), Some("7123456789012345678".into()));
        assert!(clean_param("'; alert(1); //").is_none());
        assert!(clean_param("a\"; alert(1)").is_none());
        assert!(clean_param("a b").is_none());
    }

    #[test]
    fn eval_result_unwraps_double_encoded_json() {
        let v = json!({"ok": true, "data": {"accountId": "10001"}});
        let encoded = serde_json::to_string(&v.to_string()).unwrap(); // 页面返回字符串的 JSON 编码
        assert_eq!(parse_eval_result(&encoded), v);
        let bad = parse_eval_result("not json");
        assert_eq!(bad["ok"], false);
        assert_eq!(bad["code"], "unparseable-result");
    }

    #[test]
    fn new_read_templates_are_static_and_sanitized() {
        for (p, op, args) in [
            ("bili", "user_videos", json!({"mid": "12345", "limit": 10})),
            ("bili", "comments_replies", json!({"bvid": "BV1xx411c7mD", "rootId": "123456"})),
            ("bili", "p4:danmaku", json!({"cid": "170001"})),
            ("bili", "p4:messages_list", json!({"limit": 10})),
            ("bili", "p4:group_list", json!({"limit": 10})),
            ("douyin", "user_videos", json!({"userId": "MS4w12345678", "limit": 10})),
            ("douyin", "comments_replies", json!({"itemId": "7123456789012345678", "rootId": "99"})),
            ("douyin", "p4:messages_list", json!({"limit": 10})),
            ("douyin", "p4:group_list", json!({"limit": 10})),
        ] {
            let s = build_script(p, op, &args).unwrap_or_else(|e| panic!("{p}/{op} 应生成固定模板：{e}"));
            assert!(s.starts_with("(async () =>"), "{p}/{op}");
            assert!(!s.contains("'; alert"), "{p}/{op}");
        }
        assert!(build_script("douyin", "p4:danmaku", &json!({"cid": "1"})).is_err());
        assert!(build_script("bili", "user_videos", &json!({"mid": "1'; alert(1)"})).is_err());
        assert!(build_script("bili", "comments_replies", &json!({"bvid": "BV1xx411c7mD", "rootId": "x\""})).is_err());
        // 发送/投稿/互动写操作不进只读入口
        for op in ["send_message", "publish", "interact_like", "interact_favorite"] {
            assert!(build_script("bili", op, &json!({})).is_err(), "{op} 不能进 build_script");
        }
        for (p, op, key) in [
            ("bili", "interact_like", "bvid"),
            ("bili", "interact_favorite", "bvid"),
            ("douyin", "interact_like", "itemId"),
            ("douyin", "interact_favorite", "itemId"),
        ] {
            let s = build_interact_script(p, op, &json!({key: if key == "bvid" { "BV1xx411c7mD" } else { "7123456789012345678" }})).unwrap();
            assert!(s.contains("el.click()"));
            assert!(s.contains("unverified: true"));
        }
        assert!(build_interact_script("bili", "publish", &json!({})).is_err());
    }
}

/// P4 可行性探索：固定只读查询脚本（不接真实站点实测；与 P1 同样的同源 fetch / DOM 提取模式）。
/// 返回 Ok(script) 表示「已实现、可在隔离合成端点回归」；未实现的能力返回 Err("p4-not-implemented")。
/// 真正对外可用与否由 p4 登记表的 verification 与权限闸门决定，这里只提供脚本模板。
pub fn build_p4_script(platform: &str, cap: &str, args: &serde_json::Value) -> Result<String, String> {
    let body = match (platform, cap) {
        ("bili", "search") => {
            let kw = args.get("keyword").and_then(|v| v.as_str()).and_then(clean_keyword).ok_or("参数 keyword 缺失或含非法字符")?;
            let page = args.get("page").and_then(|v| v.as_u64()).unwrap_or(1).clamp(1, 50);
            format!(r#"
        const r = await fetch(apiBase + '/x/web-interface/search/type?search_type=video&page={page}&keyword=' + encodeURIComponent({kw_js}), {{ credentials: 'include' }});
        if (!r.ok) return {{ ok: false, code: 'upstream-http-' + r.status, missing_reason: '搜索接口 HTTP ' + r.status }};
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data) return {{ ok: false, code: 'upstream-code-' + (j && j.code), missing_reason: '搜索被拒绝或未登录（code=' + (j && j.code) + '）' }};
        const list = Array.isArray(j.data.result) ? j.data.result : [];
        return {{ ok: true, data: {{ items: list.slice(0, 20).map(x => ({{ bvid: x.bvid || '', title: String(x.title || '').replace(/<[^>]+>/g, ''), author: x.author || '', play: x.play || 0 }})) }} }};
            "#, kw_js = serde_json::to_string(&kw).unwrap_or_else(|_| "\"\"".to_string()))
        }
        ("bili", "recommend_feed") => r#"
        const r = await fetch(apiBase + '/x/web-interface/index/top/feed/rcmd?ps=12', { credentials: 'include' });
        if (!r.ok) return { ok: false, code: 'upstream-http-' + r.status, missing_reason: '推荐接口 HTTP ' + r.status };
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data) return { ok: false, code: 'upstream-code-' + (j && j.code), missing_reason: '推荐被拒绝（code=' + (j && j.code) + '）' };
        const list = Array.isArray(j.data.item) ? j.data.item : [];
        return { ok: true, data: { items: list.slice(0, 20).map(x => ({ bvid: x.bvid || '', title: x.title || '', author: (x.owner && x.owner.name) || '' })) } };
        "#.to_string(),
        ("bili", "danmaku") => {
            let cid = args.get("cid").and_then(|v| v.as_str()).map(clean_param).flatten().ok_or("参数 cid 缺失或非数字")?;
            format!(r#"
        const r = await fetch(apiBase + '/x/v1/dm/list.so?oid=' + encodeURIComponent({cid_js}), {{ credentials: 'include' }});
        if (!r.ok) return {{ ok: false, code: 'upstream-http-' + r.status, missing_reason: '弹幕接口 HTTP ' + r.status }};
        const t = await r.text();
        const xml = new DOMParser().parseFromString(t, 'application/xml');
        if (xml.querySelector('parsererror')) return {{ok:false,code:'invalid-danmaku-xml'}};
        const items = Array.from(xml.querySelectorAll('d[p]')).slice(0, 200).map(n => ({{
            progressMs: Math.round(parseFloat(n.getAttribute('p').split(',')[0]) * 1000),
            text: n.textContent || ''
        }})).filter(x => Number.isFinite(x.progressMs) && x.progressMs >= 0);
        if (items.length === 0) return {{ ok: false, code: 'danmaku-empty', missing_reason: '没有取到弹幕正文' }};
        return {{ ok: true, data: {{ items: items }} }};
            "#, cid_js = serde_json::to_string(&cid).unwrap_or_else(|_| "\"\"".to_string()))
        }
        ("douyin", "search") => {
            let kw = args.get("keyword").and_then(|v| v.as_str()).and_then(clean_keyword).ok_or("参数 keyword 缺失或含非法字符")?;
            format!(r#"
        // 抖音：页面 DOM 提取（未对真实站点实测）；只读当前已加载的搜索结果卡片
        const cards = Array.from(document.querySelectorAll('[data-e2e="scroll-list"] [data-e2e="video-card"], [data-e2e="search-result-card"]')).slice(0, 20);
        const items = cards.map(c => ({{ id: c.getAttribute('data-item-id') || '', title: (c.textContent || '').trim().slice(0, 80) }}));
        if (items.length === 0) return {{ ok: false, code: 'search-empty-on-page', missing_reason: '当前页面没有可读的搜索结果（未打开搜索页或结果未加载）', keyword: {kw_js} }};
        return {{ ok: true, data: {{ items: items, keyword: {kw_js} }} }};
            "#, kw_js = serde_json::to_string(&kw).unwrap_or_else(|_| "\"\"".to_string()))
        }
        ("douyin", "recommend_feed") => r#"
        const cards = Array.from(document.querySelectorAll('[data-e2e="feed-active-video"] [data-e2e="video-desc"], [data-e2e="recommend-list-item-container"]')).slice(0, 20);
        if (cards.length === 0) return { ok: false, code: 'feed-empty-on-page', missing_reason: '当前页面没有可读的推荐内容（未打开推荐页或内容未加载）' };
        return { ok: true, data: { items: cards.map(c => ({ text: (c.textContent || '').trim().slice(0, 120) })) } };
        "#.to_string(),
        // ── 主页作品 / 评论楼中楼：只读模板，未对真实站点实测 ──
        ("bili", "user_videos") => {
            let mid = args.get("mid").and_then(|v| v.as_str()).map(clean_param).ok_or("参数 mid 缺失或非数字")?;
            format!(r#"
        const limit = Math.min(Math.max(Number(__PARAMS__.limit) || 20, 1), 50);
        const cursor = Number(__PARAMS__.cursor) || 0;
        // B 站 web 端点（社区长期观测，未对真实站点实测；可能需要 wbi 签名）
        const r = await fetch(apiBase + '/x/space/wbi/arc/search?mid=' + encodeURIComponent({mid_js}) + '&ps=' + limit + '&pn=' + (cursor + 1), {{ credentials: 'include' }});
        if (!r.ok) return {{ ok: false, code: 'upstream-http-' + r.status, missing_reason: '主页作品接口 HTTP ' + r.status }};
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data || !j.data.list) return {{ ok: false, code: 'upstream-code-' + (j && j.code), missing_reason: '主页作品不可见或被拒绝（code=' + (j && j.code) + '）' }};
        const list = (j.data.list.vlist || []).slice(0, limit);
        const items = list.map(x => ({{ bvid: x.bvid || '', title: x.title || '', play: x.play || 0, created: x.created || 0, url: 'https://www.bilibili.com/video/' + (x.bvid || '') }}));
        if (!items.length) return {{ ok: false, code: 'user-videos-empty', missing_reason: '主页没有可读作品（可能需 wbi 签名或被风控）' }};
        const count = Number(j.data.page && j.data.page.count) || items.length;
        const next = (cursor + 1) * limit < count ? String(cursor + 1) : null;
        return {{ ok: true, data: {{ mid: {mid_js}, items, cursor: next, partial: next !== null }} }};
            "#, mid_js = serde_json::to_string(&mid).unwrap_or_else(|_| "\"\"".to_string()))
        }
        ("bili", "comments_replies") => {
            let bvid = args.get("bvid").and_then(|v| v.as_str()).map(clean_param).ok_or("参数 bvid 缺失或非法")?;
            let root_id = args.get("rootId").and_then(|v| v.as_str()).map(clean_param).ok_or("参数 rootId 缺失或非法")?;
            format!(r#"
        const limit = Math.min(Math.max(Number(__PARAMS__.limit) || 20, 1), 50);
        const cursor = Number(__PARAMS__.cursor) || 0;
        // B 站 web 端点（社区长期观测，未对真实站点实测）
        const vr = await fetch(apiBase + '/x/web-interface/view?bvid=' + encodeURIComponent({bvid_js}), {{ credentials: 'include' }});
        const vj = await vr.json();
        if (!vj || vj.code !== 0 || !vj.data || !vj.data.aid) return {{ ok: false, code: 'upstream-code-' + (vj && vj.code), missing_reason: '取不到作品 aid' }};
        const r = await fetch(apiBase + '/x/v2/reply/reply?type=1&oid=' + vj.data.aid + '&root=' + encodeURIComponent({root_js}) + '&ps=' + limit + '&pn=' + (cursor + 1), {{ credentials: 'include' }});
        if (!r.ok) return {{ ok: false, code: 'upstream-http-' + r.status, missing_reason: '楼中楼接口 HTTP ' + r.status }};
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data) return {{ ok: false, code: 'upstream-code-' + (j && j.code), missing_reason: '楼中楼不可见或被拒绝（code=' + (j && j.code) + '）' }};
        const replies = Array.isArray(j.data.replies) ? j.data.replies : [];
        const items = replies.map(x => ({{ id: String(x.rpid), rootId: {root_js}, author: {{ id: String(x.member && x.member.mid), name: (x.member && x.member.uname) || '' }}, message: (x.content && x.content.message) || '', like: x.like || 0, ctime: x.ctime || 0 }}));
        if (!items.length) return {{ ok: false, code: 'replies-empty', missing_reason: '该一级评论下没有可读回复' }};
        const count = Number(j.data.page && j.data.page.count) || items.length;
        const next = (cursor + 1) * limit < count ? String(cursor + 1) : null;
        return {{ ok: true, data: {{ contentId: {bvid_js}, rootId: {root_js}, items, cursor: next, partial: next !== null }} }};
            "#, bvid_js = serde_json::to_string(&bvid).unwrap_or_else(|_| "\"\"".to_string()), root_js = serde_json::to_string(&root_id).unwrap_or_else(|_| "\"\"".to_string()))
        }
        ("douyin", "user_videos") => {
            let uid = args.get("userId").and_then(|v| v.as_str()).map(clean_param).ok_or("参数 userId 缺失或非法")?;
            format!(r#"
        // 抖音：页面 DOM 提取（未对真实站点实测）；只读当前已打开的用户主页作品卡片
        const uid = {uid_js};
        const limit = Math.min(Math.max(Number(__PARAMS__.limit) || 20, 1), 50);
        const cursor = Number(__PARAMS__.cursor) || 0;
        const cards = Array.from(document.querySelectorAll('[data-e2e="user-post-list"] [data-aweme-id], [data-e2e="user-post-item"]')).slice(0, limit);
        const items = cards.map(c => ({{ itemId: c.getAttribute('data-aweme-id') || c.getAttribute('data-item-id') || '', title: (c.textContent || '').trim().slice(0, 200) }}));
        if (!items.length) return {{ ok: false, code: 'user-videos-empty', missing_reason: '当前主页没有已加载的作品列表', userId: uid }};
        const start = cursor * limit;
        const slice = items.slice(start, start + limit);
        const next = start + limit < items.length ? String(cursor + 1) : null;
        return {{ ok: true, data: {{ userId: uid, items: slice, cursor: next, partial: true, source: 'page-dom' }} }};
            "#, uid_js = serde_json::to_string(&uid).unwrap_or_else(|_| "\"\"".to_string()))
        }
        ("douyin", "comments_replies") => {
            let root_id = args.get("rootId").and_then(|v| v.as_str()).map(clean_param).ok_or("参数 rootId 缺失或非法")?;
            format!(r#"
        // 抖音：页面 DOM 提取（未对真实站点实测）；只读已展开的楼中楼回复
        const rootId = {root_js};
        const limit = Math.min(Math.max(Number(__PARAMS__.limit) || 20, 1), 50);
        const cursor = Number(__PARAMS__.cursor) || 0;
        const root = document.querySelector('[data-e2e="comment-item"][data-comment-id="' + rootId + '"], [data-e2e="comment-list-item"][data-id="' + rootId + '"]');
        if (!root) return {{ ok: false, code: 'root-comment-not-found', missing_reason: '当前页面未找到该一级评论（需先展开楼中楼）' }};
        const nodes = Array.from(root.querySelectorAll('[data-e2e="comment-reply-item"], [data-e2e="comment-list-item"]'));
        const items = nodes.map(n => ({{ id: n.getAttribute('data-comment-id') || n.getAttribute('data-id') || '', author: {{ id: '', name: '' }}, message: (n.innerText || '').trim().slice(0, 500) }})).filter(x => x.message);
        if (!items.length) return {{ ok: false, code: 'replies-not-loaded', missing_reason: '楼中楼回复尚未加载' }};
        const start = cursor * limit;
        const slice = items.slice(start, start + limit);
        const next = start + limit < items.length ? String(cursor + 1) : null;
        return {{ ok: true, data: {{ rootId, items: slice, cursor: next, partial: true, source: 'page-dom' }} }};
            "#, root_js = serde_json::to_string(&root_id).unwrap_or_else(|_| "\"\"".to_string()))
        }
        // ── 私信会话列表 / 群聊列表：只读模板，绝不实现发送 ──
        ("bili", "messages_list") => r#"
        // B 站 web 端点（社区长期观测，未对真实站点实测）；只读私信会话列表，不读取/发送正文
        const limit = Math.min(Math.max(Number(__PARAMS__.limit) || 20, 1), 50);
        const cursor = Number(__PARAMS__.cursor) || 0;
        const r = await fetch(apiBase + '/x/im/session/v2/msg/sessions?limit=' + limit + '&offset=' + (cursor * limit), { credentials: 'include' });
        if (!r.ok) return { ok: false, code: 'upstream-http-' + r.status, missing_reason: '私信会话接口 HTTP ' + r.status };
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data) return { ok: false, code: 'upstream-code-' + (j && j.code), missing_reason: '私信会话不可见或被拒绝（code=' + (j && j.code) + '）' };
        const items = Array.isArray(j.data.session_list) ? j.data.session_list.slice(0, limit).map(s => ({
            conversationId: String(s.talker_id || s.peer_id || ''), kind: s.group_id ? 'group' : 'direct',
            unread: Number(s.unread) || 0, lastTs: Number(s.last_msg && s.last_msg.timestamp) || 0
        })) : [];
        if (!items.length) return { ok: false, code: 'messages-empty', missing_reason: '没有可读私信会话列表' };
        const next = items.length === limit ? String(cursor + 1) : null;
        return { ok: true, data: { items, cursor: next, partial: next !== null, containsMessageBody: false } };
        "#.to_string(),
        ("bili", "group_list") => r#"
        // B 站 web 端点（社区长期观测，未对真实站点实测）；只读群聊会话元信息，不含消息正文
        const limit = Math.min(Math.max(Number(__PARAMS__.limit) || 20, 1), 50);
        const cursor = Number(__PARAMS__.cursor) || 0;
        const r = await fetch(apiBase + '/x/im/session/v2/msg/sessions?limit=' + limit + '&offset=' + (cursor * limit), { credentials: 'include' });
        if (!r.ok) return { ok: false, code: 'upstream-http-' + r.status, missing_reason: '群聊列表接口 HTTP ' + r.status };
        const j = await r.json();
        if (!j || j.code !== 0 || !j.data) return { ok: false, code: 'upstream-code-' + (j && j.code), missing_reason: '群聊列表不可见或被拒绝（code=' + (j && j.code) + '）' };
        const raw = Array.isArray(j.data.session_list) ? j.data.session_list : [];
        const items = raw.filter(s => !!s.group_id).slice(0, limit).map(s => ({ conversationId: String(s.group_id), name: s.group_name || '', unread: Number(s.unread) || 0 }));
        if (!items.length) return { ok: false, code: 'groups-empty', missing_reason: '没有可读群聊列表' };
        const next = items.length === limit ? String(cursor + 1) : null;
        return { ok: true, data: { items, cursor: next, partial: next !== null, containsMessageBody: false } };
        "#.to_string(),
        ("douyin", "messages_list") => r#"
        // 抖音：页面 DOM 提取（未对真实站点实测）；只读当前已打开的私信会话列表，不含正文、不发送
        const limit = Math.min(Math.max(Number(__PARAMS__.limit) || 20, 1), 50);
        const cursor = Number(__PARAMS__.cursor) || 0;
        if (location.origin !== 'https://www.douyin.com' || !/^\/im(?:\/|$)/.test(location.pathname))
            return { ok: false, code: 'im-page-required', missing_reason: '请先在实例内打开抖音私信页' };
        const nodes = Array.from(document.querySelectorAll('[data-e2e="im-conversation-list"] [data-conversation-id], [data-e2e="chat-list-item"]')).slice(0, limit);
        const items = nodes.map(n => ({ conversationId: n.getAttribute('data-conversation-id') || n.getAttribute('data-id') || '', kind: 'direct', name: (n.innerText || '').trim().slice(0, 80) }));
        if (!items.length) return { ok: false, code: 'messages-empty', missing_reason: '私信页没有已加载的会话列表' };
        const start = cursor * limit;
        const slice = items.slice(start, start + limit);
        const next = start + limit < items.length ? String(cursor + 1) : null;
        return { ok: true, data: { items: slice, cursor: next, partial: true, containsMessageBody: false, source: 'page-dom' } };
        "#.to_string(),
        ("douyin", "group_list") => r#"
        // 抖音：页面 DOM 提取（未对真实站点实测）；只读当前已打开的群聊会话元信息，不含正文
        const limit = Math.min(Math.max(Number(__PARAMS__.limit) || 20, 1), 50);
        const cursor = Number(__PARAMS__.cursor) || 0;
        if (location.origin !== 'https://www.douyin.com' || !/^\/im(?:\/|$)/.test(location.pathname))
            return { ok: false, code: 'im-page-required', missing_reason: '请先在实例内打开抖音私信/群聊页' };
        const nodes = Array.from(document.querySelectorAll('[data-e2e="im-group-list"] [data-conversation-id], [data-e2e="chat-list-item"][data-group-id]')).slice(0, limit);
        const items = nodes.map(n => ({ conversationId: n.getAttribute('data-conversation-id') || n.getAttribute('data-group-id') || '', name: (n.innerText || '').trim().slice(0, 80) }));
        if (!items.length) return { ok: false, code: 'groups-empty', missing_reason: '没有已加载的群聊列表（未打开群聊页或被风控）' };
        const start = cursor * limit;
        const slice = items.slice(start, start + limit);
        const next = start + limit < items.length ? String(cursor + 1) : null;
        return { ok: true, data: { items: slice, cursor: next, partial: true, containsMessageBody: false, source: 'page-dom' } };
        "#.to_string(),
        _ => return Err("p4-not-implemented".into()),
    };
    let body = match (platform,crate::douyin::live_body(cap)) {
        ("douyin", Some(real)) => format!("if (!local) {{ {real} }} {body}"),
        _ => body,
    };
    let body = script_body(platform, &body.replace("__PARAMS__", &js(args)));
    Ok(format!("(async () => {{ try {{ {body} }} catch (e) {{ return {{ ok: false, code: 'adapter-exception', missing_reason: String(e && e.message || e) }}; }} }})()"))
}

/// 写操作模板（点赞/收藏）仅供受控状态机在独立授权路径下调用：
/// 不进 media_call 枚举、不自动执行；必须已有 interact 权限与用户确认，且只能在对应作品页点击目标按钮。
/// 未对真实站点实测；返回点击后页面可见状态，不伪造平台回执。
pub fn build_interact_script(platform: &str, op: &str, params: &Value) -> Result<String, String> {
    let (key, selector) = match (platform, op) {
        ("bili", "interact_like") => ("bvid", r#"[data-e2e="like-button"], .like-button, .video-like"#),
        ("bili", "interact_favorite") => ("bvid", r#"[data-e2e="favorite-button"], .collect-button, .video-fav, .video-favorite"#),
        ("douyin", "interact_like") => ("itemId", r#"[data-e2e="video-player-digg"], [data-e2e="video-like"], [data-e2e="like-button"]"#),
        ("douyin", "interact_favorite") => ("itemId", r#"[data-e2e="video-player-collect"], [data-e2e="video-collect"], [data-e2e="favorite-button"]"#),
        _ => return Err(format!("unsupported-interact-op: {platform}/{op}")),
    };
    let id = params.get(key).and_then(|v| v.as_str()).map(clean_param).ok_or("缺少作品 ID 或含非法字符")?;
    let id_js = js(&json!(id));
    let sel_js = js(&json!(selector));
    let body = format!(r#"
        const id = {id_js};
        const sel = {sel_js};
        const modalId = new URLSearchParams(location.search).get('modal_id');
        if (modalId !== id && (location.pathname.split('/')[1] !== 'video' || location.pathname.split('/')[2] !== id))
            return {{ok:false,code:'wrong-work'}};
        const pickVisible = (root) => [...root.querySelectorAll(sel)].filter(node => node.getClientRects().length);
        let targets = [];
        const activeScope = document.querySelector('[data-e2e="detail-video-item"], [data-e2e="feed-active-video"]');
        if (activeScope) targets = pickVisible(activeScope);
        if (!targets.length) targets = pickVisible(document);
        let el = targets.length === 1 ? targets[0] : null;
        let stateNode = el;
        // 抖音独立详情页：video-player-digg/collect 隐藏在 display:none 中但保留真实 data-e2e-state；
        // 可见可点击按钮在 [data-e2e="detail-video-info"] 下的 4 个 div[tabindex="0"][data-popupid]（0=点赞, 2=收藏）。
        if (!el && location.hostname === 'www.douyin.com') {{
            const info = document.querySelector('[data-e2e="detail-video-info"]');
            if (info) {{
                const btns = [...info.querySelectorAll('div[tabindex="0"][data-popupid]')].filter(n => n.getClientRects().length);
                const idx = {op_js} === 'interact_like' ? 0 : ({op_js} === 'interact_favorite' ? 2 : -1);
                if (idx >= 0 && btns.length >= 3 && btns[idx]) {{
                    el = btns[idx];
                    const hiddenAttr = {op_js} === 'interact_like' ? '[data-e2e="video-player-digg"]' : '[data-e2e="video-player-collect"]';
                    stateNode = document.querySelector(hiddenAttr) || el;
                }}
            }}
        }}
        if (!el || !el.getClientRects().length) return {{ ok: false, code: 'interact-target-missing', missing_reason: '当前页面未找到可确认的互动按钮（未打开对应作品页或元素不可见）' }};
        const readState = () => (stateNode && stateNode.getAttribute('data-e2e-state')) || el.getAttribute('aria-pressed') || el.className || '';
        const e2eState = (stateNode && stateNode.getAttribute('data-e2e-state')) || '';
        const before = readState();
        const beforeText = (el.parentElement?.textContent || el.textContent || '').trim();
        const isActive = el.matches('[aria-pressed="true"],.active,.on,.liked,.collected,[data-state="active"]')
            || e2eState === 'video-player-is-digged' || e2eState === 'video-player-is-collected';
        if (isActive)
            return {{ok:true,data:{{contentId:id,alreadyActive:true,unverified: true}}}};
        const isKnownRealInactive = el.matches('.video-like, .video-fav')
            || e2eState === 'video-player-no-digged' || e2eState === 'video-player-no-collect' || e2eState === 'video-player-no-collected'
            || el.matches('[data-e2e="video-player-digg"], [data-e2e="video-player-collect"]')
            || !!el.closest('[data-e2e="detail-video-info"]');
        if (!isKnownRealInactive && el.getAttribute('aria-pressed') !== 'false' && !el.matches('[data-state="inactive"],.inactive,.off'))
            return {{ok:false,code:'interaction-state-unknown'}};
        el.click();
        let after = before, afterText = beforeText;
        for (let t = 0; t < 10; t++) {{
            await new Promise(r => setTimeout(r, 100));
            after = readState();
            afterText = (el.parentElement?.textContent || el.textContent || '').trim();
            if (after !== before || afterText !== beforeText) break;
        }}
        return {{ ok: true, data: {{ contentId: id, action: {op_js}, observedChange: after !== before || afterText !== beforeText, before, after, source: 'page-dom', unverified: true }} }};
    "#, op_js = js(&json!(op)));
    let body = script_body(platform, &body);
    Ok(format!("(async () => {{ try {{ {body} }} catch (e) {{ return {{ ok: false, code: 'interact-exception', missing_reason: String(e && e.message || e) }}; }} }})()"))
}
