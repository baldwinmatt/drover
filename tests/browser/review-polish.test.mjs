import {activate,setValue} from './actions.mjs';
// Pass B owner-action regressions through real Chrome and a real hub.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {guardRequest} from './request-interception.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
const interceptionErrors=[];
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=mkdtempSync(join(tmpdir(),'pass-b-polish-'));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
writeFileSync(join(dir,'state.json'),JSON.stringify({projects:[{id:'p',name:'Polish',default_host:'local',checkouts:{local:dir}}],workstreams:[{id:'wa',project_id:'p',name:'Work A'},{id:'wb',project_id:'p',name:'Work B'}],workflows:[{id:'f',project_id:'p',revision:1,name:'Template',instructions:'Read only'}]}));
const hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
let browser;
try {
 for(let i=0;;i++){try{if(existsSync(join(dir,'auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null);await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const a=await browser.newPage(),errors=[];a.on('pageerror',e=>errors.push(String(e)));const observedRequests=[];a.on('request',request=>observedRequests.push(request.url()));
 await a.goto(`http://127.0.0.1:${port}/#ws:wa`);await loginWhenReady(a,readFileSync(join(dir,'auth-token'),'utf8').trim());await a.waitForSelector('[data-workflow-preview]');
 await a.evaluate(()=>clearInterval(timer));
 const set=(selector,value)=>setValue(a,selector,value);
 const preview=async(text)=>{await set('[aria-label="Task prompt"]',text);await activate(a,'[data-workflow-preview] button');await a.waitForSelector('[data-preview]');};
 await preview('Storage quota task');
 await a.evaluate(()=>document.querySelector('[data-confirm-launch]').focus());await a.evaluate(()=>render());
 assert(await a.evaluate(()=>document.activeElement.hasAttribute('data-confirm-launch')),'confirmation focus survives rendering');
 const storageFailure=await a.evaluate(async()=>{
  const original=Storage.prototype.setItem;
  Storage.prototype.setItem=function(){throw new DOMException('Quota exceeded','QuotaExceededError');};
  try {await confirmWorkflow(launchPreview);} catch(error) {return {escaped:String(error),busy:launchConfirmBusy};}
  finally {Storage.prototype.setItem=original;}
  return {escaped:null,busy:launchConfirmBusy,banner:$('banner').textContent};
 });
 assert.equal(storageFailure.escaped,null,'storage refusal escaped the action handler');
 assert.equal(storageFailure.busy,false);
 assert.match(storageFailure.banner,/not attempted|cannot save/i);
 assert.equal(await a.evaluate(async()=>(await(await fetch('/api/run-summaries/v1?limit=1')).json()).total),0);
 await activate(a,'[data-confirm-launch]');await a.waitForSelector('[data-launch-settings]');
 // A pending cross-workstream confirmation protects its target too.
 await a.evaluate(()=>go('ws:wb'));await preview('Unrelated B draft');
 const staleB=await a.evaluate(()=>launchPreview);
 await a.evaluate(()=>go('ws:wa'));
 await set('[data-key="launch:wa:workstream"]','wb');await preview('Cross-workstream accepted task');
 let accepted=null,confirmationPosts=0;const heldLaunches=[];let holdPlainLaunch=false,holdOverview=false,heldOverview=null;
 await a.setRequestInterception(true);a.on('request',guardRequest(interceptionErrors,async request=>{
  if(holdOverview && new URL(request.url()).pathname==='/api/overview') {
   holdOverview=false;const cookies=await a.cookies();const response=await fetch(request.url(),{headers:{Cookie:cookies.map(c=>c.name+'='+c.value).join(';')}});
   heldOverview={request,body:await response.text()};return;
  }
  if(holdPlainLaunch && /\/workstreams\/[^/]+\/runs$/.test(new URL(request.url()).pathname)) {heldLaunches.push(request);return;}
  if(request.url().endsWith('/workflow-runs')) {
   confirmationPosts++;
   const cookies=await a.cookies();const response=await fetch(request.url(),{method:'POST',headers:{'Content-Type':'application/json',Cookie:cookies.map(c=>c.name+'='+c.value).join(';')},body:request.postData()});
   accepted=(await response.json()).run;return request.abort('failed');
  }
  await request.continue();
 }));
 await activate(a,'[data-confirm-launch]');await a.waitForFunction(()=>$('banner').textContent.includes('Launch outcome unknown'));
 assert(accepted?.id);
 await a.evaluate(()=>go('ws:wb'));
 assert(await a.$('[data-pending-launch]'),'target page must show its uncertain confirmation');
 await a.evaluate(()=>document.querySelector('[data-reconcile-launch]').focus());await a.evaluate(()=>render());
 assert(await a.evaluate(()=>document.activeElement.hasAttribute('data-reconcile-launch')),'reconciliation focus survives rendering');
 assert.equal(await a.$('[data-workflow-preview]'),null);
 await a.evaluate(async p=>{await confirmWorkflow(p);},staleB);
 assert.equal(confirmationPosts,1,'stale target preview must not create another run');
 await activate(a,'[data-reconcile-launch]');await a.waitForSelector('[data-launch-settings]');
 await a.evaluate(()=>go('ws:wa'));
 assert.equal(await a.$eval('[aria-label="Task prompt"]',e=>e.value),'','reconciliation must clear the accepted origin task');
 await a.evaluate(()=>go('ws:wb'));
 assert.equal(await a.$eval('[aria-label="Task prompt"]',e=>e.value),'Unrelated B draft','target drafts belong to their own form');
 // Double-submit of the plain form is one owner action while it is in flight.
 await set('[aria-label="Working directory"]',dir);holdPlainLaunch=true;
 await a.evaluate(async()=>{const form=document.querySelector('[data-launch]');form.requestSubmit();form.requestSubmit();await new Promise(r=>setTimeout(r,200));});
 assert.equal(heldLaunches.length,1,'duplicate plain launch was posted while the first was pending');
 holdPlainLaunch=false;await heldLaunches[0].continue();
 await a.waitForFunction(async()=>(await(await fetch('/api/run-summaries/v1?limit=1')).json()).total===3);
 await a.waitForFunction(()=>document.querySelectorAll('#detail [data-run]').length===2);
 // Browser cache failure after acceptance must not claim launch refusal.
 const cacheFailure=await a.evaluate(async()=>{
  const original=Storage.prototype.setItem;Storage.prototype.setItem=function(){throw new DOMException('blocked','SecurityError');};
  try {document.querySelector('[data-launch]').requestSubmit();await new Promise(r=>setTimeout(r,300));}
  finally {Storage.prototype.setItem=original;}
  await refresh(true);const page=await(await fetch('/api/run-summaries/v1?limit=1')).json();return {count:page.total,banner:$('banner').textContent};
 });
 assert.equal(cacheFailure.count,4);assert.doesNotMatch(cacheFailure.banner,/Launch refused/);
 // An old poll cannot overwrite the snapshot after an owner action.
 holdOverview=true;await a.evaluate(()=>{window.oldPoll=refresh(true);});
 for(let i=0;!heldOverview;i++){assert(i<100);await new Promise(r=>setTimeout(r,10));}
 await a.evaluate(async()=>{await post('/workstreams/wb/priority',{priority:'now'});await refresh(true);});
 assert.equal(await a.evaluate(()=>wsOf('wb').priority),'now');
 await heldOverview.request.respond({status:200,contentType:'application/json',body:heldOverview.body});
 await a.evaluate(()=>window.oldPoll);
 assert.equal(await a.evaluate(()=>wsOf('wb').priority),'now','older poll restored stale owner state');
 await a.evaluate(()=>{document.activeElement.blur();document.dispatchEvent(new KeyboardEvent('keydown',{key:'-',repeat:true,bubbles:true}));});
 await new Promise(r=>setTimeout(r,300));await a.evaluate(()=>refresh(true));
 assert.equal(await a.evaluate(()=>wsOf('wb').priority),'now','auto-repeat must not lower priority');
 for(const [button,ctrlKey,label] of [[2,false,'right'],[0,true,'control']]) {
  const text=await a.evaluate(({button,ctrlKey,label})=>{
   document.dispatchEvent(new PointerEvent('pointerdown',{pointerId:17,button,ctrlKey,bubbles:true}));
   D.projects[0].name='Updated '+label;render();return $('rail').textContent;
  },{button,ctrlKey,label});
  assert.match(text,new RegExp('Updated '+label),'non-primary interaction must not freeze rendering');
  await a.evaluate(()=>window.dispatchEvent(new PointerEvent('pointerup',{pointerId:17})));
 }
 await a.evaluate(()=>{
  document.dispatchEvent(new PointerEvent('pointerdown',{pointerId:18,button:0,bubbles:true}));
  D.projects[0].name='Updated context menu';render();
  document.dispatchEvent(new MouseEvent('contextmenu',{bubbles:true}));
 });
 await a.waitForFunction(()=>$('rail').textContent.includes('Updated context menu'));
 await a.evaluate(()=>{
  D.runs=D.runs.slice(0,1);D.panes={error:{message:'offline'},outage:{id:'singular',started_ms:1,dismissed:false},affected_run_ids:[D.runs[0].id]};
  go('host:local');
 });
 assert.match(await a.$eval('#rail [data-sel="host:local"]',e=>e.textContent),/1 run affected/);
 assert.match(await a.$eval('#detail',e=>e.textContent),/1 run affected/);
 await a.evaluate(()=>refresh(true));
 await a.evaluate(async()=>{go('ws:wb');await changePriority(1);});
 assert.match(await a.$eval('#queue-toast',e=>e.textContent),/Priority updated/);
 await a.evaluate(()=>go('ws:wa'));
 assert.equal(await a.$eval('#queue-toast',e=>e.textContent),'','navigation must clear stale queue announcements');
 await a.evaluate(()=>changePriority(1));await a.waitForFunction(()=>!$('queue-toast').textContent,{timeout:5000});
 const beforeHidden=observedRequests.length;
 await a.evaluate(async()=>{Object.defineProperty(document,'hidden',{configurable:true,get:()=>true});await refresh(false);});
 assert.equal(observedRequests.length,beforeHidden,'hidden tab continued polling the full run list');
 await a.evaluate(async()=>{delete document.hidden;await refresh(true);});
 assert.deepEqual(errors,[]);
 console.log('review polish browser regressions passed');
} finally {await browser?.close();hub.kill();rmSync(dir,{recursive:true,force:true});assert.deepEqual(interceptionErrors,[],'request interception failed');}
