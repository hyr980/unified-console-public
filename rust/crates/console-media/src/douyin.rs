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
        // 评论区：只读当前独立作品页已加载的一级评论（优先读 React Fiber commentInfo 取真实 cid / user.uid，缺失回退 DOM 属性）
        "comments_list" => Some(r#"
        const id = String((__PARAMS__).itemId || '');
        const limit = Math.min(Math.max(Number((__PARAMS__).limit) || 10, 1), 50);
        const cursor = Math.max(Number((__PARAMS__).cursor) || 0, 0);
        if (location.origin !== 'https://www.douyin.com' || !/^\d{15,22}$/.test(id))
            return {ok:false,code:'invalid-video-id',missing_reason:'需要抖音作品的数字 ID'};
        const url = new URL(location.href);
        const pageId = url.pathname.match(/^\/video\/(\d+)\/?$/)?.[1];
        if (pageId !== id) return {ok:false,code:'not-found-in-page',missing_reason:'当前页面不是该作品的独立作品页'};
        const fiberProp = (el, propName, maxDepth = 6) => {
            if (!el) return null;
            const fk = Object.keys(el).find(k => k.startsWith('__reactFiber$'));
            if (!fk) return null;
            let cur = el[fk];
            for (let i = 0; cur && i < maxDepth; i++, cur = cur.return) {
                const mp = cur.memoizedProps;
                if (mp && typeof mp === 'object' && mp[propName] && typeof mp[propName] === 'object') return mp[propName];
            }
            return null;
        };
        const nodes = [];
        for (const n of document.querySelectorAll('[data-e2e="comment-item"], [data-e2e="comment-list-item"]')) {
            if (!n.getClientRects().length) continue;
            const ci = fiberProp(n, 'commentInfo', 6);
            if (ci && String(ci.replyId ?? '0') !== '0') continue;
            const cid = String((ci && ci.cid) || n.getAttribute('data-comment-id') || n.getAttribute('data-id') || '').trim();
            const authorId = String((ci && ci.user && (ci.user.uid || ci.user.sec_uid || ci.user.secUid)) || n.getAttribute('data-author-id') || '').trim();
            const authorName = String((ci && ci.user && ci.user.nickname) || (n.querySelector('[data-e2e="comment-author"]')?.innerText || '')).trim().slice(0, 80);
            const text = String((ci && ci.text) || (n.querySelector('[data-e2e="comment-item-content"], [data-e2e="comment-content"]')?.innerText || n.innerText || '')).trim().slice(0, 500);
            const like = Number((ci && ci.diggCount) || n.getAttribute('data-likes') || 0);
            const ctime = Number((ci && ci.createTime) || n.getAttribute('data-ctime') || 0);
            if (!text) continue;
            nodes.push({ id: cid, author: { id: authorId, name: authorName }, message: text, like: Number.isFinite(like) ? like : 0, ctime: Number.isFinite(ctime) ? ctime : 0 });
        }
        if (!nodes.length) return {ok:false,code:'comment-not-loaded',missing_reason:'当前作品页没有已加载的评论（未滚动加载或被风控）'};
        const start = cursor * limit;
        const slice = nodes.slice(start, start + limit);
        const next = start + limit < nodes.length ? String(cursor + 1) : null;
        return {ok:true,data:{ contentId:id, items:slice, cursor:next, partial:true, source:'page-dom' }};
        "#),
        // 主页作品列表：只读当前已打开的用户主页 DOM（未对真实抖音实测；选择器基于常见 data-e2e 结构）
        "user_videos" => Some(r#"
        const p = __PARAMS__;
        const uid = String(p.userId || '');
        const limit = Math.min(Math.max(Number(p.limit) || 20, 1), 50);
        const cursor = Math.max(Number(p.cursor) || 0, 0);
        if (location.origin !== 'https://www.douyin.com' || !/^[\w-]{8,180}$/.test(uid))
            return {ok:false,code:'invalid-user-id',missing_reason:'需要抖音用户的稳定 ID'};
        const canonical = document.querySelector('link[rel="canonical"]')?.href || '';
        const pageUid = location.pathname.match(/^\/user\/([\w-]+)\/?$/)?.[1] || canonical.match(/\/user\/([\w-]+)/)?.[1];
        if (pageUid !== uid) return {ok:false,code:'wrong-user-page',missing_reason:'当前页面不是该用户主页，请先在实例内打开对应主页'};
        const cards = [];
        for (const n of document.querySelectorAll('[data-e2e="user-post-list"] [data-aweme-id], [data-e2e="user-post-item"]')) {
            const id = n.getAttribute('data-aweme-id') || n.getAttribute('data-item-id') || '';
            if (!/^\d{15,22}$/.test(id)) continue;
            const title = (n.querySelector('[data-e2e="video-desc"], [data-e2e="user-post-item-desc"]')?.innerText || n.innerText || '').trim().slice(0,200);
            cards.push({ itemId: id, title, url: location.origin + '/video/' + id });
        }
        if (!cards.length) return {ok:false,code:'user-videos-empty',missing_reason:'当前主页没有已加载的作品列表（未滚动或被风控）'};
        const start = cursor * limit;
        const slice = cards.slice(start, start + limit);
        const next = start + limit < cards.length ? String(cursor + 1) : null;
        return {ok:true,data:{ userId:uid, items:slice, cursor:next, partial:true, source:'page-dom' }};
        "#),
        // 评论楼中楼：只读当前作品页已展开的某条一级评论下的回复 DOM（未对真实抖音实测）
        "comments_replies" => Some(r#"
        const p = __PARAMS__;
        const id = String(p.itemId || '');
        const rootId = String(p.rootId || '');
        const limit = Math.min(Math.max(Number(p.limit) || 20, 1), 50);
        const cursor = Math.max(Number(p.cursor) || 0, 0);
        if (location.origin !== 'https://www.douyin.com' || !/^\d{15,22}$/.test(id))
            return {ok:false,code:'invalid-video-id',missing_reason:'需要抖音作品的数字 ID'};
        if (!/^[\w-]{1,160}$/.test(rootId)) return {ok:false,code:'invalid-root-id',missing_reason:'rootId 不合法'};
        const url = new URL(location.href);
        const pageId = url.pathname.match(/^\/video\/(\d+)\/?$/)?.[1];
        if (pageId !== id) return {ok:false,code:'not-found-in-page',missing_reason:'当前页面不是该作品的独立作品页'};
        const root = document.querySelector('[data-e2e="comment-item"][data-comment-id="' + rootId + '"], [data-e2e="comment-list-item"][data-id="' + rootId + '"]');
        if (!root) return {ok:false,code:'root-comment-not-found',missing_reason:'当前页面未找到该一级评论（需先展开楼中楼）'};
        const nodes = [];
        for (const n of root.querySelectorAll('[data-e2e="comment-item-content"], [data-e2e="comment-reply-item"], [data-e2e="comment-list-item"]')) {
            const text = (n.innerText || '').trim().slice(0,500);
            const rid = n.getAttribute('data-comment-id') || n.getAttribute('data-id') || '';
            if (text) nodes.push({ id: String(rid), author: { id:'', name:'' }, message: text });
        }
        if (!nodes.length) return {ok:false,code:'replies-not-loaded',missing_reason:'楼中楼回复尚未加载（未展开或被风控）'};
        const start = cursor * limit;
        const slice = nodes.slice(start, start + limit);
        const next = start + limit < nodes.length ? String(cursor + 1) : null;
        return {ok:true,data:{ contentId:id, rootId, items:slice, cursor:next, partial:true, source:'page-dom' }};
        "#),
        _ => None,
    }
}
