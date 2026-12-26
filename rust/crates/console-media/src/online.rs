//! 只读当前作品页已加载的视频和字幕。上游统一检查成员、分区、账号和页面版本。
//! 不导航、不 seek、不切轨、不请求媒体地址。跨域或受保护的画面由浏览器拒绝。
use serde_json::{json, Value};

pub fn prepare(platform: &str, op: &str, args: &Value) -> Result<Value, String> {
    let key = match platform {
        "bili" => "bvid",
        "douyin" => "itemId",
        _ => return Err("不支持的平台".into()),
    };
    let option = match op {
        "current_frame" => "maxWidth",
        "current_subtitles" => "language",
        _ => return Err("不支持的当前视频操作".into()),
    };
    let params = args.as_object().ok_or("参数必须是对象")?;
    if params.keys().any(|k| k != key && k != option) {
        return Err(format!("只接受 {key} 和 {option}"));
    }
    let id = args[key].as_str().ok_or_else(|| format!("缺少 {key}"))?;
    let valid = match platform {
        "bili" => {
            id.len() == 12 && id.starts_with("BV") && id.bytes().all(|c| c.is_ascii_alphanumeric())
        }
        _ => (15..=22).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit()),
    };
    if !valid {
        return Err(format!("{key} 不是有效作品 ID"));
    }
    let mut out = json!({ (key): id });
    if op == "current_frame" {
        let width = match args.get(option) {
            None => 1024,
            Some(n) => n
                .as_u64()
                .filter(|n| (160..=1280).contains(n))
                .ok_or("maxWidth 须为 160..1280 的整数")?,
        };
        out[option] = json!(width);
    } else if let Some(v) = args.get(option) {
        let lang = v.as_str().ok_or("language 须为语言标签")?;
        if lang.len() > 35
            || !lang
                .split('-')
                .all(|s| (1..=8).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric()))
        {
            return Err("language 须为语言标签".into());
        }
        out[option] = json!(lang.to_ascii_lowercase());
    }
    Ok(out)
}

pub fn build_script(platform: &str, op: &str, params: &Value) -> Result<String, String> {
    let approved = prepare(platform, op, params)?;
    let body = if op == "current_frame" {
        FRAME
    } else {
        SUBTITLES
    };
    Ok(format!(
        "(() => {{ const p = {approved}; {SELECT_VIDEO} {body} {END} }})()"
    ))
}

const SELECT_VIDEO: &str = r#"
const fail = (code, missing_reason) => ({ok:false, code, missing_reason});
try {
    const bili = !!p.bvid;
    const contentId = p.bvid || p.itemId;
    const expectedOrigin = bili ? 'https://www.bilibili.com' : 'https://www.douyin.com';
    if (location.origin !== expectedOrigin || window !== window.top)
        return fail('wrong-page-origin','当前页面不是指定平台的作品页');
    const path = location.pathname.match(/^\/video\/([a-zA-Z0-9]+)\/?$/);
    const modal = bili ? null : new URLSearchParams(location.search).get('modal_id');
    if ((modal || (path && path[1])) !== contentId)
        return fail('wrong-video','当前作品与请求的作品 ID 不符');
    const canonical = document.querySelector('link[rel="canonical"]')?.href;
    if (!modal && canonical && new URL(canonical).pathname.replace(/\/$/,'') !== '/video/'+contentId)
        return fail('wrong-video','规范链接与目标作品 ID 不符');
    const selector = bili ? '#bilibili-player video, .bpx-player-video-wrap video' :
        '[data-e2e="feed-active-video"] video, [data-e2e="video-detail"] video, [data-aweme-id] video, .xgplayer video';
    const candidates = Array.from(document.querySelectorAll(selector)).filter(v => {
        const r = v.getBoundingClientRect();
        const style = getComputedStyle(v);
        if (style.visibility !== 'visible' || Number(style.opacity) === 0 ||
            Math.min(innerWidth, r.right) <= Math.max(0,r.left) ||
            Math.min(innerHeight,r.bottom) <= Math.max(0,r.top)) return false;
        const keys = bili ? ['data-bvid'] : ['data-item-id','data-aweme-id'];
        const ids = keys.map(k => v.closest('['+k+']')?.getAttribute(k)).filter(Boolean);
        return (ids.length > 0 || !modal) && ids.every(id => id === contentId);
    });
    if (!candidates.length) return fail('video-missing','未找到与作品对应的可见播放器');
    if (candidates.length !== 1) return fail('video-ambiguous','有多个可见播放器，无法确认当前作品');
    const video = candidates[0];
    const atSec = video.currentTime;
    if (!Number.isFinite(atSec) || video.seeking || video.error)
        return fail('video-not-ready','视频尚未就绪');
"#;

const FRAME: &str = r#"
    if (video.mediaKeys) return fail('frame-protected','受保护的视频不能提帧');
    if (video.readyState < 2 || !video.videoWidth || !video.videoHeight)
        return fail('frame-missing','播放器还没有可读取的画面');
    const canvas = document.createElement('canvas');
    let scale = Math.min(1,p.maxWidth/video.videoWidth,1280/video.videoHeight);
    for (let i=0; i<4; i++) {
        const width = canvas.width = Math.max(1,Math.round(video.videoWidth*scale));
        const height = canvas.height = Math.max(1,Math.round(video.videoHeight*scale));
        const ctx = canvas.getContext('2d');
        if (!ctx) return fail('frame-unavailable','浏览器无法创建画布');
        ctx.drawImage(video,0,0,width,height);
        const png = canvas.toDataURL('image/png');
        const prefix = 'data:image/png;base64,';
        if (!png.startsWith(prefix) || png.length === prefix.length)
            return fail('frame-unavailable','浏览器未返回 PNG 画面');
        if (png.length-prefix.length <= 2*1024*1024)
            return {ok:true,data:{contentId,atSec,width,height,mimeType:'image/png',dataBase64:png.slice(prefix.length)}};
        scale *= 0.7;
    }
    return fail('frame-too-large','画面缩小后仍超过传输上限');
"#;

const SUBTITLES: &str = r#"
    const tracks = Array.from(video.textTracks || []).filter(t =>
        (t.kind === 'subtitles' || t.kind === 'captions') &&
        (!p.language || t.language.toLowerCase() === p.language));
    if (!tracks.length) return fail('subtitle-missing','当前播放器没有匹配的标准字幕轨道');
    const loaded = tracks.filter(t => t.cues && t.cues.length);
    const track = loaded.find(t => t.mode === 'showing') || loaded[0];
    if (!track) return fail('subtitle-unavailable','字幕轨尚未加载或无法读取');
    const cues = [];
    let chars = 0, partial = false;
    const entries = track.cues;
    for (let i=0;i<entries.length;i++) {
        if (i>=1000 || cues.length>=500) {partial=true; break;}
        const {startTime:startSec,endTime:endSec,text:raw} = entries[i];
        const text = typeof raw === 'string' ? raw.trim() : '';
        if (!text || !Number.isFinite(startSec) || !Number.isFinite(endSec) || endSec < startSec) {
            partial = true;
            continue;
        }
        if (chars+text.length > 32000) {partial=true; break;}
        cues.push({startSec,endSec,text});
        chars += text.length;
    }
    if (!cues.length) return fail('subtitle-empty','没有可读的字幕正文');
    return {ok:true,partial,data:{contentId,language:track.language,cues,partial}};
"#;

const END: &str = r#"
} catch (e) {
    if (e && e.name === 'SecurityError') return fail('media-cross-origin','浏览器禁止跨域读取该媒体');
    return fail('media-read-failed','浏览器无法读取当前媒体');
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binds_platform_id_and_normalizes_options() {
        let args = json!({"itemId":"7123456789123456789","language":"zh-CN"});
        let first = prepare("douyin", "current_subtitles", &args).unwrap();
        assert_eq!(first["language"], "zh-cn");
        assert_eq!(
            first,
            prepare("douyin", "current_subtitles", &first).unwrap()
        );
        assert!(prepare("bili", "current_subtitles", &args).is_err());
        assert_eq!(
            prepare("bili", "current_frame", &json!({"bvid":"BV1xx411c7mD"})).unwrap()["maxWidth"],
            1024
        );
    }
    #[test]
    fn rejects_control_parameters_and_malformed_ids() {
        for args in [
            json!({"bvid":"BV1xx411c7mD","atSec":10}),
            json!({"bvid":"BV1xx411c7mD","maxWidth":1281}),
            json!({"bvid":"BV1xx411c7mD","maxWidth":15.1}),
            json!({"bvid":"BV1xx411'7mD"}),
        ] {
            assert!(build_script("bili", "current_frame", &args).is_err());
        }
        assert!(build_script(
            "douyin",
            "current_subtitles",
            &json!({"itemId":"123456789","language":"en';"})
        )
        .is_err());
    }
}
