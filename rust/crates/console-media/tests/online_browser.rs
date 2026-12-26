use base64::{engine::general_purpose::STANDARD, Engine};
use console_media::online::build_script;
use serde_json::json;
use std::{fs, process::Command};

#[test]
#[ignore = "build local browser fixture via tests/online_browser.ps1"]
fn build_online_browser_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let video = dir.join("clip.webm");
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=red:s=320x180:d=2",
            "-an",
            "-c:v",
            "libvpx",
            "-threads",
            "1",
        ])
        .arg(&video)
        .status()
        .unwrap();
    assert!(status.success());
    let script = |bvid: &str, op: &str| {
        let mut args = json!({"bvid":bvid});
        if op == "current_frame" {
            args["maxWidth"] = json!(160);
        }
        // file:// 本地夹具，生产脚本不能接收任意来源。
        build_script("bili", op, &args)
            .unwrap()
            .replace("'https://www.bilibili.com'", "location.origin")
            .replace("location.pathname", "'/video/BV1xx411c7mD'")
    };
    let dy = build_script(
        "douyin",
        "current_subtitles",
        &json!({"itemId":"7123456789123456789","language":"zh-CN"}),
    )
    .unwrap()
    .replace("'https://www.douyin.com'", "location.origin")
    .replace("location.pathname", "'/video/7123456789123456789'");
    let original =
        build_script("bili", "current_subtitles", &json!({"bvid":"BV1xx411c7mD"})).unwrap();
    let html = r#"<!doctype html><meta charset="utf-8">
        <body><div id="bilibili-player" data-e2e="video-detail" data-item-id="7123456789123456789"><video muted preload="auto" width="320" height="180"
        src="data:video/webm;base64,VIDEO_BYTES"></video></div>
        <output id="status">LOADING</output>
        <script>
        const v=document.querySelector('video'), out=document.getElementById('status');
        const fail=e=>out.textContent='FAIL '+String(e);
        v.onerror=()=>fail('video');
        v.onloadeddata=async()=>{
            try{
                const before=v.currentTime;
                const missing=SUB_SCRIPT, badOrigin=ORIGIN_SCRIPT;
                if(missing.code!=='subtitle-missing'||badOrigin.code!=='wrong-page-origin') throw 'origin/track';
                const track=v.addTextTrack('subtitles','demo','zh-CN');
                track.mode='hidden';
                track.addCue(new VTTCue(0,1,'test cue'));
                const frame=FRAME_SCRIPT, subs=SUB_SCRIPT, wrong=WRONG_SCRIPT;
                const dy=DOUYIN_SCRIPT;
                if (!dy.ok || dy.data.cues[0].text!=='test cue') throw 'douyin subtitle';
                v.parentElement.setAttribute('data-item-id','1234567890123456789');
                const mismatch=DOUYIN_SCRIPT;
                if (mismatch.code!=='video-missing') throw 'douyin inactive player';
                if (!frame.ok || !subs.ok || wrong.code!=='wrong-video')
                    throw [frame.code,subs.code,wrong.code].join(',');
                const d=frame.data,cue=subs.data.cues[0];
                if (d.width!==160 || d.height!==90 || d.atSec!==before ||
                    cue.text!=='test cue' || cue.startSec!==0 || cue.endSec!==1)
                    throw 'metadata';
                if (!v.paused || v.currentTime!==before || track.mode!=='hidden') throw 'mutated';
                const image=new Image();
                image.src='data:'+d.mimeType+';base64,'+d.dataBase64;
                await image.decode();
                const ctx=document.createElement('canvas').getContext('2d');
                ctx.drawImage(image,0,0);
                const [r,g,b]=ctx.getImageData(30,20,1,1).data;
                if (r<220 || g>30 || b>30) throw 'pixels';
                out.textContent='PASS';
            }catch(e){fail(e)}
        };
        </script>"#
        .replace("ORIGIN_SCRIPT", &original)
        .replace("DOUYIN_SCRIPT", &dy)
        .replace("VIDEO_BYTES", &STANDARD.encode(fs::read(&video).unwrap()))
        .replace("FRAME_SCRIPT", &script("BV1xx411c7mD", "current_frame"))
        .replace("SUB_SCRIPT", &script("BV1xx411c7mD", "current_subtitles"))
        .replace("WRONG_SCRIPT", &script("BV1xx411c7mE", "current_frame"));
    let path = std::env::var_os("UC_MEDIA_TEST_FIXTURE").expect("run tests/online_browser.ps1");
    fs::write(path, html).unwrap();
}
