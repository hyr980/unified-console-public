//! 只读当前作品页已加载的视频和字幕。上游统一检查成员、分区、账号和页面版本。
//! 不导航、不 seek、不切轨、不请求媒体地址。跨域或受保护的画面由浏览器拒绝。
#[path = "local_asr.rs"]
pub(crate) mod local_asr;
use serde_json::{json, Value};

pub fn prepare(platform: &str, op: &str, args: &Value) -> Result<Value, String> {
    let key = match platform {
        "bili" => "bvid",
        "douyin" => "itemId",
        _ => return Err("不支持的平台".into()),
    };
    let option = match op {
        "current_audio_text" => "seconds",
        "current_frame" => "maxWidth",
        "current_subtitles" => "language",
        "video_seek" => "atSec",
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
    if op == "current_audio_text" {
        out[option] = match args.get(option) {
            Some(n) => json!(n.as_u64().filter(|v|(2..=8).contains(v)).ok_or("seconds 必须为 2..8 的整数")?),
            None => json!(5)
        };
    } else if op == "current_frame" {
        let width = match args.get(option) {
            None => 1024,
            Some(n) => n
                .as_u64()
                .filter(|n| (160..=1280).contains(n))
                .ok_or("maxWidth 须为 160..1280 的整数")?,
        };
        out[option] = json!(width);
    } else if op == "current_subtitles" {
        if let Some(v) = args.get(option) {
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
    } else if op == "video_seek" {
        let at = args.get("atSec").and_then(|v| v.as_f64()).ok_or("缺少 atSec（秒）")?;
        if !at.is_finite() || !(0.0..=86400.0).contains(&at) {
            return Err("atSec 须为 0..86400 的有限秒数".into());
        }
        out["atSec"] = json!((at * 1000.0).round() / 1000.0);
    }
    Ok(out)
}

pub fn prepare_watch(platform: &str, args: &Value) -> Result<Value, String> {
    let key = match platform {
        "bili" => "bvid",
        "douyin" => "itemId",
        _ => return Err("不支持的平台".into()),
    };
    let params = args.as_object().ok_or("参数必须是对象")?;
    let allowed = [key, "segments", "seconds", "maxWidth", "includeAudio"];
    if params.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(format!("只接受 {key}、segments、seconds、maxWidth、includeAudio"));
    }
    let id = args[key].as_str().ok_or_else(|| format!("缺少 {key}"))?;
    let valid = match platform {
        "bili" => id.len() == 12 && id.starts_with("BV") && id.bytes().all(|c| c.is_ascii_alphanumeric()),
        _ => (15..=22).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit()),
    };
    if !valid {
        return Err(format!("{key} 不是有效作品 ID"));
    }
    let segments = match args.get("segments") {
        None => 2,
        Some(n) => n.as_u64().filter(|v| (1..=6).contains(v)).ok_or("segments 须为 1..6 的整数")?,
    };
    let seconds = match args.get("seconds") {
        None => 5,
        Some(n) => n.as_u64().filter(|v| (2..=8).contains(v)).ok_or("seconds 须为 2..8 的整数")?,
    };
    let max_width = match args.get("maxWidth") {
        None => 480,
        Some(n) => n.as_u64().filter(|v| (160..=1280).contains(v)).ok_or("maxWidth 须为 160..1280 的整数")?,
    };
    let include_audio = match args.get("includeAudio") {
        None => true,
        Some(v) => v.as_bool().ok_or("includeAudio 须为布尔值")?,
    };
    Ok(json!({
        (key): id,
        "segments": segments,
        "seconds": seconds,
        "maxWidth": max_width,
        "includeAudio": include_audio,
    }))
}

pub fn prepare_clip(platform: &str, args: &Value) -> Result<Value, String> {
    let key = match platform {
        "bili" => "bvid",
        "douyin" => "itemId",
        _ => return Err("不支持的平台".into()),
    };
    let params = args.as_object().ok_or("参数必须是对象")?;
    let allowed = [key, "seconds", "audioOnly"];
    if params.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(format!("只接受 {key}、seconds、audioOnly"));
    }
    let id = args[key].as_str().ok_or_else(|| format!("缺少 {key}"))?;
    let valid = match platform {
        "bili" => id.len() == 12 && id.starts_with("BV") && id.bytes().all(|c| c.is_ascii_alphanumeric()),
        _ => (15..=22).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit()),
    };
    if !valid {
        return Err(format!("{key} 不是有效作品 ID"));
    }
    let seconds = match args.get("seconds") {
        None => 6,
        Some(n) => n.as_u64().filter(|v| (2..=15).contains(v)).ok_or("seconds 须为 2..15 的整数")?,
    };
    let audio_only = match args.get("audioOnly") {
        None => false,
        Some(v) => v.as_bool().ok_or("audioOnly 须为布尔值")?,
    };
    Ok(json!({ (key): id, "seconds": seconds, "audioOnly": audio_only }))
}

pub fn build_script(platform: &str, op: &str, params: &Value) -> Result<String, String> {
    if op == "video_clip" {
        let approved = prepare_clip(platform, params)?;
        let capture = include_str!("video_clip.js");
        return Ok(format!("(async () => {{ const p = {approved}; {SELECT_VIDEO} {capture} {END} }})()"));
    }
    let approved = prepare(platform, op, params)?;
    if op == "current_audio_text" {
        let capture = include_str!("current_audio.js");
        return Ok(format!("(async () => {{ const p = {approved}; {SELECT_VIDEO} {capture} {END} }})()"));
    }
    let (body, end) = match op {
        "current_frame" => (FRAME, END),
        "current_subtitles" => (SUBTITLES, END),
        "video_seek" => (SEEK, SEEK_END),
        _ => return Err("不支持的当前视频操作".into()),
    };
    Ok(format!(
        "(() => {{ const p = {approved}; {SELECT_VIDEO} {body} {end} }})()"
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
    const findPlayers = () => Array.from(document.querySelectorAll(selector)).filter(v => {
        const r = v.getBoundingClientRect();
        const style = getComputedStyle(v);
        if (style.visibility !== 'visible' || Number(style.opacity) === 0 ||
            Math.min(innerWidth, r.right) <= Math.max(0,r.left) ||
            Math.min(innerHeight,r.bottom) <= Math.max(0,r.top)) return false;
        const keys = bili ? ['data-bvid'] : ['data-item-id','data-aweme-id'];
        const ids = keys.map(k => v.closest('['+k+']')?.getAttribute(k)).filter(Boolean);
        return (ids.length > 0 || !modal) && ids.every(id => id === contentId);
    });
    const candidates = findPlayers();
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

/// 视频定位（受控交互，非只读）：只改当前页面播放器的 currentTime，不导航、不下载、不取流地址。
/// 未对真实站点验证：播放器可能拒绝 seek 或处于受限状态，一律按真实结果失败/返回实际时间。
const SEEK: &str = r##"
    const dur = video.duration;
    if (!Number.isFinite(dur) || dur <= 0) return fail('video-not-ready','播放器尚未给出有效时长');
    const target = Math.min(Math.max(p.atSec, 0), dur);
    if (video.seekable && video.seekable.length > 0) {
        const last = video.seekable.end(video.seekable.length - 1);
        if (target > last + 0.5) return fail('seek-out-of-range','目标时刻超出可播放区间');
    }
    const wait = (ev) => new Promise(resolve => {
        let done = false;
        const finish = (ok) => { if (done) return; done = true; video.removeEventListener(ev, onOk); video.removeEventListener('error', onErr); clearTimeout(timer); resolve(ok); };
        const onOk = () => finish(true);
        const onErr = () => finish(false);
        const timer = setTimeout(() => finish(false), 4000);
        video.addEventListener(ev, onOk, { once: true });
        video.addEventListener('error', onErr, { once: true });
    });
    const settled = wait('seeked');
    try { video.currentTime = target; } catch (e) { return fail('seek-rejected','播放器拒绝定位：' + String(e && e.message || e)); }
    const done = await settled;
    const atSec = video.currentTime;
    if (!done || !Number.isFinite(atSec) || Math.abs(atSec - target) > 1.5)
        return fail('seek-unconfirmed', '定位未在超时内确认（实际时间：' + String(atSec) + '）');
    return { ok: true, data: { contentId, atSec: Math.round(atSec * 1000) / 1000, requestedSec: target, durationSec: dur } };
"##;

const SEEK_END: &str = r###"
} catch (e) {
    return fail('seek-failed','浏览器无法定位当前视频：' + String(e && e.message || e));
}
"###;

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

    #[test]
    fn video_seek_validates_seconds_and_never_accepts_control_params() {
        let ok = prepare("bili", "video_seek", &json!({"bvid":"BV1xx411c7mD","atSec":36.85})).unwrap();
        assert_eq!(ok["atSec"], 36.85);
        let s = build_script("bili", "video_seek", &ok).unwrap();
        assert!(s.contains("video.currentTime = target"));
        assert!(s.contains("seeked"));
        assert!(s.contains("'https://www.bilibili.com'"));
        for bad in [
            json!({"bvid":"BV1xx411c7mD","atSec":-1}),
            json!({"bvid":"BV1xx411c7mD","atSec":86401}),
            json!({"bvid":"BV1xx411c7mD","atSec":"36"}),
            json!({"bvid":"BV1xx411c7mD","atSec":10,"seekTo":20}),
            json!({"itemId":"7123456789012345678","atSec":10}),
        ] {
            assert!(build_script("bili", "video_seek", &bad).is_err(), "{bad}");
        }
        assert!(build_script("douyin", "video_seek", &json!({"itemId":"7123456789012345678","atSec":12.5})).is_ok());
    }

    #[test]
    fn video_watch_validates_bounds_and_defaults() {
        let def = prepare_watch("bili", &json!({"bvid":"BV1xx411c7mD"})).unwrap();
        assert_eq!(def["segments"], 2);
        assert_eq!(def["seconds"], 5);
        assert_eq!(def["maxWidth"], 480);
        assert_eq!(def["includeAudio"], true);

        let custom = prepare_watch("douyin", &json!({"itemId":"7123456789012345678","segments":4,"seconds":8,"maxWidth":720,"includeAudio":false})).unwrap();
        assert_eq!(custom["segments"], 4);
        assert_eq!(custom["includeAudio"], false);

        for bad in [
            json!({"bvid":"BV1xx411c7mD","segments":0}),
            json!({"bvid":"BV1xx411c7mD","segments":7}),
            json!({"bvid":"BV1xx411c7mD","seconds":1}),
            json!({"bvid":"BV1xx411c7mD","maxWidth":100}),
            json!({"bvid":"BV1xx411c7mD","includeAudio":"yes"}),
            json!({"bvid":"BV1xx411c7mD","extra":1}),
        ] {
            assert!(prepare_watch("bili", &bad).is_err(), "{bad}");
        }
    }
}
