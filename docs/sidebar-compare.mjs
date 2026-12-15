// Run from the checkout root. Node 20+, Chrome, Python with Pillow and NumPy.
import {spawn, execFileSync} from 'node:child_process';
import {copyFileSync, mkdtempSync, mkdirSync, writeFileSync, rmSync} from 'node:fs';
import {resolve, join} from 'node:path';
import {pathToFileURL} from 'node:url';

const parent = resolve('target/sidebar-comparison');
mkdirSync(parent, {recursive:true});
const out = mkdtempSync(join(parent,'run-'));
console.log(`Output: ${out}`);
execFileSync('cargo', ['test','--locked','-p','mdfile','--bin','mdfile',
  'app::navigation_tests::joined_look_a','--','--exact'], {
  stdio:'inherit',
  env:{...process.env, MDFILE_NO_STATE:'1', MDFILE_SKIP_NET_TESTS:'1',
    MDFILE_SIDEBAR_RENDERS:out},
});

// cargo test exits successfully even if a renamed filter matches zero tests.
// Check all six fresh images before launching Chrome.
execFileSync('python',['-c',`
from PIL import Image
for theme in ("light","dark"):
    for pct in (100,125,150):
        path=f"app-{theme}-{pct}.png"
        with Image.open(path) as img:
            if img.format!="PNG" or img.size!=(1280*pct//100,800*pct//100):
                raise ValueError(f"Wrong fixture format or dimensions: {path}")
            img.verify()
`],{cwd:out,stdio:'inherit'});
if (process.env.MDFILE_MOCKUP_REFS) {
  for (const theme of ['light','dark']) for (const pct of [100,125,150]) {
    const file = `ref-${theme}-${pct}.png`;
    copyFileSync(join(process.env.MDFILE_MOCKUP_REFS,file),join(out,file));
  }
} else {
  await capture();
}

async function capture() {
const profile = mkdtempSync(join(out,'profile-'));
const browser = spawn(process.env.CHROME ?? 'C:/Program Files/Google/Chrome/Application/chrome.exe',
  ['--headless',`--user-data-dir=${profile}`, '--remote-debugging-pipe',
    '--no-first-run','--disable-background-networking','--disable-sync','--disable-extensions',
    '--no-default-browser-check','--disable-gpu','--force-device-scale-factor=1','about:blank'],
  {stdio:['ignore','ignore','inherit','pipe','pipe']});
const closed = new Promise(resolve => browser.once('exit',resolve));
let id = 0, buffer = '';
const replies = new Map();
function send(method, params = {}, sessionId) {
  return new Promise((resolve,reject) => {
    const serial = ++id;
    const timeout = setTimeout(() => reject(Error(`Timeout: ${method}`)), 15000);
    replies.set(serial, msg => {
      clearTimeout(timeout);
      if (msg.error) reject(Error(`${method}: ${msg.error.message}`));
      else resolve(msg.result);
    });
    browser.stdio[3].write(JSON.stringify({id:serial,method,params,sessionId})+'\0');
  });
}
browser.stdio[4].setEncoding('utf8').on('data', data => {
  buffer += data;
  let end;
  while ((end=buffer.indexOf('\0')) >= 0) {
    const msg = JSON.parse(buffer.slice(0,end));
    buffer = buffer.slice(end+1);
    replies.get(msg.id)?.(msg);
    replies.delete(msg.id);
  }
});
try {
  const {targetId} = await send('Target.createTarget',{url:'about:blank'});
  const {sessionId} = await send('Target.attachToTarget',{targetId,flatten:true});
  const call = (method,params) => send(method,params,sessionId);
  await call('Network.enable');
  await call('Network.setBlockedURLs',{urls:['http://*','https://*']});
  const url = pathToFileURL('docs/mockups/03-details.html').href+'?thumb=1&look=a&theme=light&icons=own';
  await call('Page.navigate',{url});
  for (const theme of ['light','dark']) for (const pct of [100,125,150]) {
    await call('Emulation.setDeviceMetricsOverride',
      {width:1280,height:800,deviceScaleFactor:pct/100,mobile:false});
    const {result,exceptionDetails} = await call('Runtime.evaluate',{awaitPromise:true,
      returnByValue:true,expression:`(async()=>{
        if(document.readyState!=='complete') await new Promise(r=>addEventListener('load',r,{once:true}));
        document.querySelector('.win').dataset.theme='${theme}';
        await document.fonts.ready;
        await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
        const {x,y,width,height}=document.querySelector('.side').getBoundingClientRect();
        return [x,y,width,height];
      })()`});
    if (exceptionDetails || String(result.value)!=='0,84,240,690')
      throw Error(`Unexpected mockup ${JSON.stringify(result)}`);
    const shot = await call('Page.captureScreenshot',{format:'png'});
    writeFileSync(join(out,`ref-${theme}-${pct}.png`),Buffer.from(shot.data,'base64'));
  }
} finally {
  await send('Browser.close').catch(()=>browser.kill());
  await closed;
  rmSync(profile,{recursive:true,force:true,maxRetries:5});
}
}

execFileSync('python',['-c',`
from PIL import Image
import numpy as np
for theme in ("light","dark"):
    for pct in (100,125,150):
        s=pct/100
        name=f"{theme}-{pct}"
        pair=[]
        for source in ("ref","app"):
            img=Image.open(f"{source}-{name}.png").convert("RGB")
            assert img.size==(1280*s,800*s)
            pair.append(np.asarray(img,dtype=np.int16))
        def crop(a,regions):
            return np.vstack([a[round(y*s):round(z*s)] for y,z in regions])
        def compare(which,regions,x=0,end=240):
            left,right=[crop(a,regions)[:,round(x*s):round(end*s)] for a in pair]
            diff=np.abs(left-right)
            print(f"{name} {which}: MAE {diff.mean():.3f}, exact {100*(diff.max(axis=2)==0).mean():.2f}%")
            Image.fromarray(np.hstack((left,right)).astype("uint8")).save(f"{which}-{name}.png")
        compare("full",[(84,476)])
        compare("matching",[(84,260),(318,476)])
        compare("details",[(84,774)],240,1280)
        compare("joined",[(84,800)],0,1280)
`],{cwd:out,stdio:'inherit'});
