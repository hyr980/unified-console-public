//! 平台适配器：把「业务操作」翻成在该平台网页会话内执行的**固定只读脚本**（宿主内置模板）。
//!
//! 口径（如实标注，见 P1 汇报）：
//!   - B 站适配器：在已登录的 bili 网页会话内 `fetch` API 域名上的 web 端点（`/x/web-interface/nav`、
//!     `/x/web-interface/view`、`/x/v2/reply`）并归一化字段。端点路径取自社区长期观测的 web 接口；
//!     P1 只在本地模拟站点上验收，**未对真实 B 站实测**。
//!   - 抖音适配器：仅做页面 DOM 提取（账号身份、作品详情、一级评论列表），选择器基于公开可见的
//!     页面结构；P1 只在本地模拟页面验收，**未对真实抖音实测**，网页接口签名与风控均未涉及。
//!   - 模型永远拿不到脚本：脚本只由本模块按 (平台, 操作) 从静态白名单里取，参数经 JSON 序列化注入。
//!   - 任何"没拿到正文"的情况都回 `ok:false` + 缺失原因，绝不把标题/空数组当成功。

use serde_json::{json, Value};

/// 某个平台适配器支持的业务操作（P1）。
pub const BILI_OPS: &[&str] = &["p4:search", "p4:recommend_feed", "account_identity", "video_detail", "comments_list", "current_subtitles", "current_frame"];
pub const DOUYIN_OPS: &[&str] = &["account_identity", "video_detail", "comments_list", "current_subtitles", "current_frame"];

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
        "bili" => r#"if (!local && location.origin !== 'https://www.bilibili.com') return {ok:false,code:'wrong-page-origin'};
        const apiBase = local ? '' : 'https://api.bilibili.com';"#,
        _ => r#"if (!local && location.origin !== 'https://www.douyin.com') return {ok:false,code:'wrong-page-origin'};"#,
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
    if let Some(cap) = op.strip_prefix("p4:") {
        return build_p4_script(platform,cap,params);
    }
    if matches!(op, "current_frame" | "current_subtitles") {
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
        return { ok: true, data: { contentId: d.bvid, title: d.title || '', owner: { id: String(d.owner && d.owner.mid), name: (d.owner && d.owner.name) || '' }, durationSec: d.duration || 0, desc: d.desc || '', stat: { view: (d.stat && d.stat.view) || 0, reply: (d.stat && d.stat.reply) || 0, like: (d.stat && d.stat.like) || 0 }, url: 'https://www.bilibili.com/video/' + d.bvid } };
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
        _ => return Err("p4-not-implemented".into()),
    };
    let body = match (platform,crate::douyin::live_body(cap)) {
        ("douyin", Some(real)) => format!("if (!local) {{ {real} }} {body}"),
        _ => body,
    };
    let body = script_body(platform, &body);
    Ok(format!("(async () => {{ try {{ {body} }} catch (e) {{ return {{ ok: false, code: 'adapter-exception', missing_reason: String(e && e.message || e) }}; }} }})()"))
}
