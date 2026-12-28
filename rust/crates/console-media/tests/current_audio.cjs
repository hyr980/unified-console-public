// Run with playwright-core, CHROME_BIN and UC_MEDIA_AUDIO_FIXTURE (a synthetic webm).
// Fulfill every browser request in memory. No installed account/profile is used.
const {chromium} = require("playwright-core");
const fs = require("node:fs"), path=require("node:path"),assert=require("node:assert/strict");
const read=n=>fs.readFileSync(path.join(__dirname,"../src",n),"utf8");
const rust=read("online.rs");
const fragment=n=>rust.split('const '+n+': &str = r#"')[1].split('"#;')[0];
const clip=fs.readFileSync(process.env.UC_MEDIA_AUDIO_FIXTURE).toString("base64");
(async()=>{
  const browser=await chromium.launch({executablePath:process.env.CHROME_BIN,headless:true,args:['--disable-background-networking','--mute-audio','--autoplay-policy=no-user-gesture-required']});
  try{
    for(const [site,tag,id,key] of [['www.bilibili.com','id="bilibili-player"','BV1xx411c7mD','bvid'],['www.douyin.com','data-e2e="video-detail"','7123456789123456789','itemId']]){
      const page=await browser.newPage({serviceWorkers:'block'});
      await page.route('**/*',r=>r.fulfill({contentType:'text/html',body:'<div '+tag+'><video src="data:video/webm;base64,'+clip+'" preload="auto"></video></div>'}));
      await page.goto('https://'+site+'/video/'+id);
      const run=target=>page.evaluate('(async()=>{const p='+JSON.stringify({[key]:target,seconds:5})+';'+fragment('SELECT_VIDEO')+read('current_audio.js')+fragment('END')+'})()');
      assert.equal((await run(id)).code,'audio-not-playing');
      assert.equal((await run(id+'9')).code,'wrong-video');
      await page.locator("video").evaluate(v=>v.play());
      const x=await run(id);
      assert.equal(x.ok,true,x.code);
      const pcm=Buffer.from(x.data.pcm,'base64');
      assert.equal(pcm.length,160000);
      assert.equal(x.data.contentId,id);
      assert.ok(x.data.endSec>x.data.atSec);
      if(process.env.UC_MEDIA_ASR_TEST_PCM)fs.writeFileSync(process.env.UC_MEDIA_ASR_TEST_PCM,pcm);
      await page.locator("video").evaluate(v=>{v.currentTime=0;return v.play()});
      await page.waitForFunction(()=>!document.querySelector("video").seeking);
      await page.evaluate(()=>setTimeout(()=>document.querySelector("video").pause(),300));
      assert.equal((await run(id)).code,'audio-source-changed');
      await page.locator("video").evaluate(v=>v.play());
      await page.evaluate(()=>setTimeout(()=>{document.querySelector("video").style.display="none"},300));
      assert.equal((await run(id)).code,'audio-source-changed');
      console.log(site,"PASS synthetic clip, mismatch, paused, interrupted, hidden player");
      await page.close();
    }
  } finally{await browser.close()}
})().catch(e=>{console.error(e);process.exitCode=1})
