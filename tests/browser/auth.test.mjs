import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real hub + Chrome: hold initial session discovery at the actual startup seam.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,dirname,resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found: set CHROME_PATH');
const dir=mkdtempSync(join(tmpdir(),'drover-auth-ready-'));
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Saved project'}],workstreams:[{id:'w',project_id:'p',name:'Saved workstream'}]}));
const port=await new Promise(r=>{const server=net.createServer().listen(0,'127.0.0.1',()=>{const port=server.address().port;server.close(()=>r(port));});});
const origin=`http://127.0.0.1:${port}`;
let hub,browser;
const stop=async()=>{if(hub?.exitCode===null){const exited=new Promise(r=>hub.once('exit',r));hub.kill();await exited;}};
const start=async()=>{
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){if(existsSync(authTokenPath(dir))&&await new Promise(r=>net.connect(port,'127.0.0.1').on('connect',function(){this.end();r(true);}).on('error',()=>r(false))))return;assert(i<100&&hub.exitCode===null,'hub did not start');await new Promise(r=>setTimeout(r,100));}
};
try {
 await start();const token=readFileSync(authTokenPath(dir),'utf8').trim();
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox'],userDataDir:join(dir,'chrome')});const page=await browser.newPage();page.setDefaultTimeout(5000);
 const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 let held,sessionFailure,sessionReleased=false,loginPosts=0,loginStatus=null,typingStarted=false;const metrics=[];
 let sessionSeen;const sessionRequest=new Promise(r=>sessionSeen=r);
 await page.setRequestInterception(true);
 page.on('request',async request=>{try {
  if(!held&&new URL(request.url()).pathname==='/api/session'&&request.method()==='GET'){
   const response=await fetch(request.url(),{headers:request.headers()});held={request,status:response.status,body:await response.text()};sessionSeen();
  }else{if(new URL(request.url()).pathname==='/api/login'&&request.method()==='POST')loginPosts++;await request.continue();}
 }catch(error){sessionFailure=error;sessionSeen();await request.abort().catch(()=>{});}});
 page.on('response',response=>{if(new URL(response.url()).pathname==='/api/login'&&response.request().method()==='POST')loginStatus=response.status();});
 const releaseSession=async()=>{if(sessionReleased)return;sessionReleased=true;await held.request.respond({status:held.status,contentType:'application/json',body:held.body});};
 const realType=page.type.bind(page);
 page.type=async(selector,text,...args)=>{
  if(selector!=='#token')return realType(selector,text,...args);
  typingStarted=true;const startedBeforeReply=!sessionReleased;
  const visibleAtType=await page.$eval(selector,e=>e.getClientRects().length>0&&getComputedStyle(e).visibility!=='hidden');
  await realType(selector,text,...args);
  metrics.push({visibleAtType,startedBeforeReply,typedLength:await page.$eval(selector,e=>e.value.length)});
  // A regressed caller that types before discovery types into the real hidden
  // input. Release afterwards so failure is bounded and token values stay private.
  if(startedBeforeReply)await releaseSession();
 };
 await page.goto(origin,{waitUntil:'load'});let discoveryTimer;try{await Promise.race([sessionRequest,new Promise((_,reject)=>{discoveryTimer=setTimeout(()=>reject(Error('initial session request was not intercepted')),5000);})]);}finally{clearTimeout(discoveryTimer);}if(sessionFailure)throw sessionFailure;
 assert.equal(await page.$eval('#token',e=>e.getClientRects().length),0,'startup field should still be hidden');
 const attempt=loginWhenReady(page,token).then(()=>null,error=>error);
 await page.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>r())));
 if(!typingStarted)await releaseSession();
 const error=await attempt;
 console.log('auth readiness probe',JSON.stringify({metrics,expectedLength:token.length,loginPosts,loginStatus,reachedApp:!error}));
 assert.equal(error,null,error?.message);
 assert.deepEqual(metrics,[{visibleAtType:true,startedBeforeReply:false,typedLength:token.length}]);
 assert.equal(loginPosts,1);assert.equal(loginStatus,200);
 // Existing authenticated pages, including a phone detail with a hidden rail,
 // must not type into the hidden token field or change the caller's route/layout.
 await page.setViewport({width:390,height:844});await page.evaluate(()=>go('ws:w'));
 assert.equal(await page.$eval('#project-name',e=>e.getClientRects().length),0);
 const route=page.url();await loginWhenReady(page,'unused-authenticated-token');
 assert.equal(page.url(),route);assert.equal(await page.$eval('#shell',e=>e.dataset.m),'detail');assert.equal(metrics.length,1);assert.equal(loginPosts,1);
 const authenticated=await browser.newPage();authenticated.setDefaultTimeout(5000);await authenticated.goto(origin+'/#ws:w');await loginWhenReady(authenticated,'unused-authenticated-token');await authenticated.waitForSelector('[data-launch="w"]');await authenticated.close();
 // A fresh browser context after restart exercises the same helper at the login
 // boundary while retaining the original hub state and selected workstream.
 await stop();await start();const context=await browser.createBrowserContext(),restarted=await context.newPage();restarted.setDefaultTimeout(5000);
 await restarted.goto(origin+'/#ws:w');await loginWhenReady(restarted,token);await restarted.waitForSelector('[data-launch="w"]');assert.match(await restarted.$eval('#detail',e=>e.innerText),/Saved workstream/);await context.close();
 assert.deepEqual(errors,[]);console.log('auth browser test passed: delayed discovery, visible typing, authenticated phone/tab and restart');
}finally{await browser?.close();await stop();rmSync(dir,{recursive:true,force:true});}
