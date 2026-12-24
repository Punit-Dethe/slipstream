// node shoot.mjs <url> <outdir> <w> <h> <spec...>  spec: name=section@progress or name=Y ; name!js  runs js
import {spawn} from 'node:child_process';import fs from 'node:fs';import os from 'node:os';import path from 'node:path';
const [url,out,w,h,...specs]=process.argv.slice(2);fs.mkdirSync(out,{recursive:true});
const prof=fs.mkdtempSync(path.join(os.tmpdir(),'edge-'));const port=9300+Math.floor(Math.random()*500);
const extra=process.env.SOFT?['--disable-gpu']:['--use-angle=d3d11','--enable-gpu'];
const p=spawn('C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',['--headless=new',`--remote-debugging-port=${port}`,`--user-data-dir=${prof}`,'--no-first-run','--hide-scrollbars','--allow-file-access-from-files',...extra,`--window-size=${w},${h}`,'about:blank'],{stdio:'ignore'});
const sleep=ms=>new Promise(r=>setTimeout(r,ms));let t;for(let i=0;i<60&&!t;i++){await sleep(200);try{t=(await(await fetch(`http://127.0.0.1:${port}/json`)).json()).find(x=>x.type==='page')}catch{}}
const ws=new WebSocket(t.webSocketDebuggerUrl);await new Promise(r=>ws.onopen=r);let id=0;const wait=new Map();
ws.onmessage=e=>{const m=JSON.parse(e.data);if(m.id){wait.get(m.id)?.(m);wait.delete(m.id)}else if(m.method==='Runtime.exceptionThrown')console.log('EXC',m.params.exceptionDetails.exception?.description?.slice(0,600)||m.params.exceptionDetails.text);else if(m.method==='Runtime.consoleAPICalled')console.log('LOG',m.params.args.map(a=>a.value??a.description).join(' '));else if(m.method==='Log.entryAdded'&&m.params.entry.level==='error')console.log('ERR',m.params.entry.text,m.params.entry.url||'')};
const send=(method,params={})=>new Promise(r=>{const i=++id;wait.set(i,r);ws.send(JSON.stringify({id:i,method,params}))});
const ev=async x=>{const r=await send('Runtime.evaluate',{expression:x,awaitPromise:true,returnByValue:true});if(r.result?.exceptionDetails)console.log('EVAL',r.result.exceptionDetails.exception?.description);return r.result?.result?.value};
await send('Runtime.enable');await send('Log.enable');await send('Page.enable');
const mob=+w<700;await send('Emulation.setDeviceMetricsOverride',{width:+w,height:+h,deviceScaleFactor:mob?2:1,mobile:mob});if(mob)await send('Emulation.setTouchEmulationEnabled',{enabled:true});
if(process.env.CALM)await send('Emulation.setEmulatedMedia',{features:[{name:'prefers-reduced-motion',value:'reduce'}]});
await send('Page.navigate',{url});await sleep(2200);await ev('document.fonts.ready.then(()=>1)');
const mouse=(x,y,type='mouseMoved',b='none')=>send('Input.dispatchMouseEvent',{type,x,y,button:b,clickCount:type==='mouseMoved'?0:1});
for(const s of specs){let m=s.match(/^([\w-]+)=(.+)$/s);if(s.startsWith('js:')){const v=await ev(s.slice(3));if(v!==undefined)console.log('->',typeof v==='object'?JSON.stringify(v):v);continue}
 if(s.startsWith('wait:')){await sleep(+s.slice(5));continue}
 if(s.startsWith('move:')){const a=s.slice(5).split(',').map(Number);await mouse(a[0],a[1]);await sleep(30);continue}
 if(s.startsWith('click:')){const a=s.slice(6).split(',').map(Number);await mouse(a[0],a[1]);await mouse(a[0],a[1],'mousePressed','left');await mouse(a[0],a[1],'mouseReleased','left');continue}
 const [,name,spec]=m;let y;if(/@/.test(spec)){const [sel,pr]=spec.split('@');y=await ev(`(()=>{const e=document.querySelector(${JSON.stringify(sel)}),b=e.getBoundingClientRect();return b.top+scrollY+(b.height-innerHeight)*${pr}})()`)}else if(spec!=='.')y=+spec;
 if(y!==undefined){const from=await ev('scrollY');for(let i=1;i<=7;i++){await ev(`scrollTo({top:${from+(y-from)*i/7},behavior:'instant'})`);await sleep(30)}await sleep(+(process.env.SETTLE||1300))}
 const r=await send('Page.captureScreenshot',{format:'png'});fs.writeFileSync(path.join(out,name+'.png'),Buffer.from(r.result.data,'base64'));}
ws.close();p.kill();await sleep(400);try{fs.rmSync(prof,{recursive:true,force:true})}catch{};process.exit(0);
