//! 抖音只读 DOM 适配。只有 /user/self 可以作为本人身份来源，不能采用正在浏览的作者。
pub fn live_body(op: &str) -> Option<&'static str> {
    match op {
        "account_identity" => Some(r#"
        if (location.origin !== 'https://www.douyin.com' || !/^\/user\/self\/?$/.test(location.pathname) || new URL(location.href).searchParams.has('modal_id'))
            return {ok:false,code:'self-page-required',missing_reason:'请在抖音实例打开 https://www.douyin.com/user/self 后确认账号'};
        const root = document.querySelector('[data-e2e="user-info"]');
        const canonical = document.querySelector('link[rel="canonical"]')?.href || '';
        const uid = canonical.match(/^https:\/\/www\.douyin\.com\/user\/(MS4w[\w-]{8,180})\/?$/)?.[1];
        if (!root || !document.querySelector('[data-e2e="user-watchlater-tab"]') || !uid)
            return {ok:false,code:'self-identity-unavailable',missing_reason:'未能核实本人主页的稳定标识，请检查登录状态或等待页面加载'};
        return {ok:true,data:{accountId:uid,name:(root.querySelector('h1')?.innerText||'').trim().slice(0,100),avatar:''}};
        "#),
        "recommend_feed" => Some(r#"
        if (location.origin !== 'https://www.douyin.com' || !/^\/(?:jingxuan|recommend)?\/?$/.test(location.pathname) || new URL(location.href).searchParams.has('modal_id'))
            return {ok:false,code:'feed-page-required',missing_reason:'请先打开抖音精选页'};
        const items = [], seen = new Set();
        for (const card of document.querySelectorAll('[data-aweme-id]')) {
            const id = card.dataset.awemeId;
            if (!/^\d{15,22}$/.test(id) || !card.getClientRects().length || seen.has(id)) continue;
            const text = (card.innerText || '').trim().slice(0,240);
            if (!text) continue;
            seen.add(id);
            items.push({id,text});
            if (items.length === 20) break;
        }
        if (!items.length) return {ok:false,code:'feed-empty-on-page',missing_reason:'精选页未加载可读作品卡片'};
        return {ok:true,data:{items,partial:true}};
        "#),
        "video_detail" => Some(r#"
        const id = String((__PARAMS__).itemId || '');
        if (location.origin !== 'https://www.douyin.com' || !/^\d{15,22}$/.test(id))
            return {ok:false,code:'invalid-video-id',missing_reason:'需要抖音作品的数字 ID'};
        const url = new URL(location.href);
        const pageId = url.pathname.match(/^\/video\/(\d+)\/?$/)?.[1];
        if (pageId !== id || url.searchParams.has('modal_id'))
            return {ok:false,code:'not-found-in-page',missing_reason:'请打开对应的独立作品页'};
        const canonical = document.querySelector('link[rel="canonical"]')?.href;
        if (canonical && new URL(canonical).pathname.replace(/\/$/,'') !== '/video/'+id)
            return {ok:false,code:'video-id-mismatch',missing_reason:'页面与作品 ID 不一致'};
        const title = (document.querySelector('meta[property="og:title"]')?.content || document.querySelector('h1')?.innerText || '').trim().slice(0,500);
        const videos = [...document.querySelectorAll('video')].filter(n=>n.getClientRects().length && Number.isFinite(n.duration) && n.duration>0);
        if (!title || !videos.length) return {ok:false,code:'video-not-ready',missing_reason:'页面未加载可核实的作品标题与视频'};
        const durationSec = videos.length===1 ? videos[0].duration : null;
        return {ok:true,data:{contentId:id,title,durationSec,url:location.origin+'/video/'+id,partial:true}};
        "#),
        // 评论区：只读当前独立作品页已加载的一级评论 DOM（未对真实抖音实测；找不到就如实失败）
        "comments_list" => Some(r#"
        const id = String((__PARAMS__).itemId || '');
        const limit = Math.min(Math.max(Number((__PARAMS__).limit) || 10, 1), 50);
        const cursor = Math.max(Number((__PARAMS__).cursor) || 0, 0);
        if (location.origin !== 'https://www.douyin.com' || !/^\d{15,22}$/.test(id))
            return {ok:false,code:'invalid-video-id',missing_reason:'需要抖音作品的数字 ID'};
        const url = new URL(location.href);
        const pageId = url.pathname.match(/^\/video\/(\d+)\/?$/)?.[1];
        if (pageId !== id) return {ok:false,code:'not-found-in-page',missing_reason:'当前页面不是该作品的独立作品页'};
        const nodes = [];
        for (const n of document.querySelectorAll('[data-e2e="comment-item"], [data-e2e="comment-list-item"]')) {
            if (!n.getClientRects().length) continue;
            const text = (n.querySelector('[data-e2e="comment-item-content"], [data-e2e="comment-content"]')?.innerText || n.innerText || '').trim().slice(0,500);
            const cid = n.getAttribute('data-comment-id') || n.getAttribute('data-id') || '';
            if (!text) continue;
            nodes.push({ id: String(cid), author: { id: '', name: '' }, message: text });
        }
        if (!nodes.length) return {ok:false,code:'comment-not-loaded',missing_reason:'当前作品页没有已加载的评论（未滚动加载或被风控）'};
        const start = cursor * limit;
        const slice = nodes.slice(start, start + limit);
        const next = start + limit < nodes.length ? String(cursor + 1) : null;
        return {ok:true,data:{ contentId:id, items:slice, cursor:next, partial:true, source:'page-dom' }};
        "#),
        _ => None,
    }
}
