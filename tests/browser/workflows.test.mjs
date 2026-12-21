import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import {activate,setValue} from './actions.mjs';
// Ticket 22: workflow revisions, preview and priority queue through real Chrome.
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
import {authTokenPath,stateFile} from './tiers.mjs';
const interceptionErrors=[];
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=mkdtempSync(join(tmpdir(),'d22-ui-'));const outagePath=join(dir,'host-outage');const setOutage=active=>active?writeFileSync(outagePath,'offline'):rmSync(outagePath,{force:true});
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const run=(id,ws,extra={})=>({id,workstream_id:ws,cli:'claude',cwd:dir,status:'unknown',detail:'Synthetic run',herdr_session:'demo',pane_id:null,terminal_id:null,created_ms:1,...extra});
const question=(id,r,ms,status='waiting')=>({id,run_id:r,text:id,choices:[],asked_ms:ms,status,...(status==='answer_saved'?{answer:'saved',answered_ms:ms+1}:{})});
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Priority demo',priority:'parked',default_host:'local',checkouts:{local:dir}},{id:'p2',name:'Other project',priority:'later'}],workstreams:[{id:'wnow',project_id:'p',name:'Now work',priority:'now'},{id:'wnext',project_id:'p',name:'Next work',priority:'next'},{id:'wpark',project_id:'p',name:'Parked work',priority:'parked'},{id:'wbnow',project_id:'p2',name:'Other now',priority:'now'}],runs:[run('rnow','wnow'),run('rnext','wnext'),run('rpark','wpark'),run('runcertain','wnow',{attention_since_ms:100,launch_prompt_outcome:'delivery_unknown'}),run('rfailed','wnow',{status:'failed'}),run('rforeign','wnow',{herdr_session:'other-session'})],questions:[question('qnow','rnow',200),question('qnext','rnext',300),question('qsaved','rnext',50,'answer_saved'),question('qpark','rpark',400)]}));
const hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_OUTAGE:outagePath}});
let browser;
try{
 for(let i=0;;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null);await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage();const click=selector=>activate(page,selector);const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 let delayPreview=false, loseConfirmation=false, dropConfirmation=false;
 const heldPreviews=[],confirmationAttempts=[],postedRequests=[];let lostRun=null,droppedRequest=null;
 await page.setRequestInterception(true);
 page.on('request',guardRequest(interceptionErrors,async request=>{
  const url=new URL(request.url());
  if(request.method()==='POST')postedRequests.push(url.pathname);
  if(url.pathname.endsWith('/workflow-runs')) confirmationAttempts.push(JSON.parse(request.postData()));
  if(dropConfirmation && url.pathname.endsWith('/workflow-runs')) {dropConfirmation=false;droppedRequest=JSON.parse(request.postData());return request.abort('failed');}
  if((delayPreview && url.pathname.endsWith('/preview')) || (loseConfirmation && url.pathname.endsWith('/workflow-runs'))) {
   const cookies=await page.cookies();const response=await fetch(request.url(),{method:request.method(),headers:{'Content-Type':'application/json',Cookie:cookies.map(c=>c.name+'='+c.value).join(';')},body:request.postData()});const body=await response.text();
   if(url.pathname.endsWith('/preview')) {heldPreviews.push({request,status:response.status,body});return;}
   loseConfirmation=false;lostRun=JSON.parse(body).run;return request.abort('failed');
  }
  await request.continue();
 }));
 const releasePreview=async()=>{const held=heldPreviews.shift();const response=page.waitForResponse(r=>r.url()===held.request.url());await held.request.respond({status:held.status,contentType:'application/json',body:held.body});await response;await page.evaluate(()=>refresh(true));};
 const waitHeld=async()=>{const deadline=Date.now()+10000;while(!heldPreviews.length){assert(Date.now()<deadline);await new Promise(r=>setTimeout(r,10));}};
 // Project setup sections are collapsed by default; this test works inside them.
await page.evaluateOnNewDocument(()=>{const g=Storage.prototype.getItem;Storage.prototype.getItem=function(k){return typeof k==='string'&&k.startsWith('drover.panelGroup:proj:')?'true':g.call(this,k);};});await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim(),{submit:()=>click('#login-form button')});await page.waitForSelector('#project-name');
 const queue=()=>page.evaluate(()=>queue().map(n=>n.id));
 assert.deepEqual(await queue(),['t:runcertain','q:qnow','q:qsaved','q:qnext']);assert.equal(await page.evaluate(()=>allNeeds().filter(n=>!admitted(n)).length),1);
 // Project priority does not override the questions' workstream priority.
 if(!await page.$('#rail [data-sel="ws:wpark"]')) await click('[data-tog="p"]');await click('#rail [data-sel="ws:wpark"]');await click('[aria-label="Raise workstream priority"]');await page.waitForSelector('[data-priority="later"]');await click('[aria-label="Raise workstream priority"]');await page.waitForSelector('[data-priority="next"]');
 assert.deepEqual(await queue(),['t:runcertain','q:qnow','q:qsaved','q:qnext','q:qpark']);assert.match(await page.$eval('#queue-toast',e=>e.innerText),/5 in Needs you \(\+1\)/);
 await click('[aria-label="Lower workstream priority"]');await page.waitForSelector('[data-priority="later"]');assert.equal((await queue()).length,4);assert.equal(await page.evaluate(()=>allNeeds().filter(n=>!admitted(n)).length),1);
 // Phone cards are globally ordered and do not depend on desktop expansion.
 await page.setViewport({width:390,height:844});await page.evaluate(()=>{open.clear();render();});
 assert.deepEqual(await page.$$eval('.phone-workstream',rows=>rows.map(r=>r.dataset.sel)),['ws:wnow','ws:wbnow','ws:wnext','ws:wpark']);
 await click('.phone-workstream[data-sel="ws:wbnow"]');assert.match(await page.$eval('#detail',e=>e.innerText),/Other project[\s\S]*Other now/);await click('[data-back]');
 await page.evaluate(()=>go('run:rpark'));assert.match(await page.$eval('#questions',e=>e.innerText),/qpark/);await page.evaluate(()=>go('ws:wpark'));await click('[data-back]');assert.equal((await queue()).length,4);await page.setViewport({width:1200,height:850});
 // Local host outages are one ungated item, always last, and have an outage lifecycle.
 setOutage(true);await page.evaluate(()=>refresh(true));assert.equal((await queue()).at(-1),'host:local');assert.equal((await queue()).filter(x=>x==='host:local').length,1);
 await page.evaluate(async()=>{for(const w of D.workstreams) await post('/workstreams/'+w.id+'/priority',{priority:'parked'});await refresh(true);});assert.deepEqual(await queue(),['host:local']);
 await click('#rail [data-sel="host:local"]');assert.match(await page.$eval('#detail',e=>e.innerText),/4 runs affected/);const firstOutage=await page.evaluate(()=>D.panes.outage);assert.deepEqual(await page.$$eval('#detail a[data-sel^="run:"]',e=>e.map(x=>x.dataset.sel).sort()),['run:rnow','run:rnext','run:rpark','run:runcertain'].sort());await click('[data-dismiss-host]');await page.waitForFunction(()=>D.panes.outage.dismissed);await page.reload();await page.waitForSelector('#project-name');assert.deepEqual(await queue(),[]);assert.equal(await page.evaluate(()=>D.panes.outage.id),firstOutage.id);
 const otherView=await browser.newPage();await otherView.goto(`http://127.0.0.1:${port}/#host:local`);await otherView.waitForSelector('#project-name');assert.equal(await otherView.$('#workspace-attention .qrow[data-sel="host:local"]'),null);assert.equal(await otherView.evaluate(()=>D.panes.outage.id),firstOutage.id);assert.equal(await otherView.evaluate(()=>D.panes.outage.dismissed),true);await otherView.close();
 setOutage(false);await page.evaluate(()=>refresh(true));setOutage(true);await page.evaluate(()=>refresh(true));assert.deepEqual(await queue(),['host:local']);assert.notEqual(await page.evaluate(()=>D.panes.outage.id),firstOutage.id);setOutage(false);await page.evaluate(()=>refresh(true));assert.deepEqual(await queue(),[]);
 await page.evaluate(async()=>{for(const [id,priority] of [['wnow','now'],['wnext','next'],['wpark','later'],['wbnow','now']]) await post('/workstreams/'+id+'/priority',{priority});await refresh(true);});
 await page.evaluate(()=>go('proj:p'));
 const set=(selector,value)=>setValue(page,selector,value);
 await set('[data-workflow="new"] [aria-label="Workflow name"]','Unsaved A');await set('[data-workflow="new"] [aria-label="Reusable instructions"]','Private instructions A');await page.evaluate(()=>go('proj:p2'));assert.equal(await page.$eval('[data-workflow="new"] [aria-label="Workflow name"]',e=>e.value),'');assert.equal(await page.$eval('[data-workflow="new"] [aria-label="Reusable instructions"]',e=>e.value),'');
 await set('[data-workflow="new"] [aria-label="Workflow name"]','Only B');await set('[data-workflow="new"] [aria-label="Reusable instructions"]','Instructions B');await click('[data-workflow="new"] button');await page.waitForFunction(()=>D.workflows.some(f=>f.project_id==='p2'));assert.equal(await page.evaluate(()=>D.workflows.find(f=>f.project_id==='p2').instructions),'Instructions B');await page.evaluate(()=>go('proj:p'));assert.equal(await page.$eval('[data-workflow="new"] [aria-label="Workflow name"]',e=>e.value),'Unsaved A');assert.equal(await page.$eval('[data-workflow="new"] [aria-label="Reusable instructions"]',e=>e.value),'Private instructions A');
 await set('[data-workflow="new"] [aria-label="Workflow name"]','Review');await set('[data-workflow="new"] [aria-label="Reusable instructions"]','First instructions');await set('[data-workflow="new"] [aria-label="Default CLI (optional)"]','claude');await set('[data-workflow="new"] [aria-label="Default model (optional)"]','sonnet');await click('[data-workflow="new"] button');
 await page.waitForFunction(()=>document.querySelectorAll('[data-workflow]').length===2);const fid=await page.$eval('[data-workflow]:not([data-workflow="new"])',e=>e.dataset.workflow);
 await page.evaluate(()=>go('ws:wnow'));await set('[aria-label="Task prompt"]','Old pending task');delayPreview=true;await click('[data-workflow-preview] button');await waitHeld();await set('[aria-label="Task prompt"]','Changed task');await releasePreview();assert.equal(await page.$('[data-preview]'),null,'old response restored a changed preview');
 await click('[data-workflow-preview] button');await waitHeld();await page.evaluate(()=>go('ws:wnext'));await releasePreview();assert.equal(await page.evaluate(()=>launchPreview),null,'old response survived navigation');delayPreview=false;
 await page.evaluate(()=>go('ws:wnow'));await set('[aria-label="Task prompt"]','First task');await click('[data-workflow-preview] button');await page.waitForSelector('[data-preview]');assert.match(await page.$eval('[data-preview]',e=>e.innerText),/Workstream: Now work[\s\S]*revision 1[\s\S]*claude[\s\S]*First instructions[\s\S]*First task/);
 loseConfirmation=true;await click('[data-confirm-launch]');await page.waitForSelector('[data-pending-launch]');await page.waitForFunction(()=>document.getElementById('banner').innerText.includes('Launch outcome unknown'));assert(lostRun?.id,'fault injection did not accept backend launch');assert.equal(await page.$('[data-confirm-launch]'),null);assert.equal(await page.$('[data-workflow-preview]'),null);
 await page.reload();await page.waitForSelector('[data-pending-launch]');await click('[data-reconcile-launch]');await page.waitForSelector('[data-launch-settings]');assert.equal(await page.evaluate(()=>D.runs.filter(r=>r.workflow_request_id).length),1);assert.equal(await page.evaluate(()=>sel),'run:'+lostRun.id);
 await page.evaluate(()=>go('proj:p'));await set(`[data-workflow="${fid}"] [aria-label="Reusable instructions"]`,'Second instructions');await set(`[data-workflow="${fid}"] [aria-label="Default CLI (optional)"]`,'codex');await set(`[data-workflow="${fid}"] [aria-label="Default model (optional)"]`,'gpt-5.4');await click(`[data-workflow="${fid}"] button`);await page.waitForFunction(()=>document.querySelector('[data-workflow]:not([data-workflow="new"])').innerText.includes('revision 2'));
 await page.evaluate(()=>go('ws:wnow'));await set('[aria-label="Task prompt"]','Second task');await click('[data-workflow-preview] button');await page.waitForSelector('[data-preview]');assert.match(await page.$eval('[data-preview]',e=>e.innerText),/revision 2[\s\S]*codex[\s\S]*Second instructions/);dropConfirmation=true;await click('[data-confirm-launch]');await page.waitForFunction(()=>document.getElementById('banner').innerText.includes('Launch outcome unknown'));assert(droppedRequest?.request_id);assert.equal(await page.evaluate(async()=>(await(await fetch('/api/run-summaries/v1')).json()).runs.filter(r=>r.workflow_request_id).length),1,'dropped outgoing request reached the hub');await page.reload();await page.waitForSelector('[data-pending-launch]');assert.match(await page.$eval('[data-approved-prompt]',e=>e.innerText),/Second instructions[\s\S]*Second task/);await click('[data-reconcile-launch]');await page.waitForSelector('[data-retry-confirmation]');await click('[data-retry-confirmation]');await page.waitForSelector('[data-launch-settings]');assert.deepEqual(confirmationAttempts.at(-1),droppedRequest,'retry changed the confirmation ID or frozen payload');assert.equal(await page.evaluate(async()=>(await(await fetch('/api/run-summaries/v1')).json()).runs.filter(r=>r.workflow_request_id).length),2);
 const runs=await page.evaluate(async()=>{const r=await(await fetch('/api/run-summaries/v1')).json();return Promise.all(r.runs.filter(x=>x.workflow_request_id).sort((a,b)=>a.created_ms-b.created_ms||a.id.localeCompare(b.id)).map(async x=>(await(await fetch('/api/runs/'+encodeURIComponent(x.id)+'/detail/v1')).json()).run));});assert.equal(runs.length,2);assert.equal(runs[0].launch.final_prompt,'First instructions\n\nFirst task');assert.equal(runs[1].launch.final_prompt,'Second instructions\n\nSecond task');await page.evaluate(id=>go('run:'+id),runs[0].id);await page.waitForSelector('[data-launch-settings]');assert.match(await page.$eval('[data-launch-settings]',e=>e.textContent),/revision 1[\s\S]*claude/);await page.reload();await page.waitForSelector('[data-launch-settings]');assert.match(await page.$eval('[data-final-prompt]',e=>e.textContent),/First instructions/);
 await page.evaluate(()=>go('ws:wnow'));await set('[aria-label="Task prompt"]','Stale unaccepted task');await click('[data-workflow-preview] button');await page.waitForSelector('[data-preview]');await page.evaluate(()=>clearInterval(timer));dropConfirmation=true;await click('[data-confirm-launch]');await page.waitForFunction(()=>document.getElementById('banner').innerText.includes('Launch outcome unknown'));
 // The dropped request leaves the browser disconnected until a fresh read.
 const postsBeforeRecovery=postedRequests.length,confirmationsBeforeRecovery=confirmationAttempts.length;
 const blockedMutation=await page.evaluate(async fid=>{try{const f=D.workflows.find(f=>f.id===fid);await post('/projects/p/workflows',{workflow_id:fid,name:f.name,instructions:'Must not send while disconnected',cli:f.cli,model:f.model,host:f.host});return null;}catch(error){return error.message;}},fid);
 assert.match(blockedMutation,/Changes disabled:/);assert.equal(postedRequests.length,postsBeforeRecovery,'disconnected intervening edit made no POST');
 await page.evaluate(()=>refresh(true));await page.waitForFunction(()=>mutationsAvailable());await page.evaluate(()=>{timer=setInterval(()=>refresh(false),2000);});assert.equal(confirmationAttempts.length,confirmationsBeforeRecovery,'read-only recovery resent no workflow confirmation');assert.equal(postedRequests.length,postsBeforeRecovery,'read-only recovery made no mutation');
 await page.evaluate(async fid=>{const f=D.workflows.find(f=>f.id===fid);await post('/projects/p/workflows',{workflow_id:fid,name:f.name,instructions:'Third instructions',cli:f.cli,model:f.model,host:f.host});},fid);await click('[data-reconcile-launch]');await page.waitForSelector('[data-retry-confirmation]');await click('[data-retry-confirmation]');await page.waitForSelector('[data-workflow-preview]');assert.match(await page.$eval('#banner',e=>e.innerText),/Launch refused/);await click('[data-workflow-preview] button');await page.waitForSelector('[data-preview]');assert.match(await page.$eval('[data-preview]',e=>e.innerText),/revision 3[\s\S]*Third instructions/);
 // Acknowledgement clears only the reminder, retaining an unknown outcome.
 await page.evaluate(()=>go('run:runcertain'));
 assert(await page.$('[data-ack-uncertain]'),'uncertain input needs an explicit owner acknowledgement');
 page.once('dialog',dialog=>dialog.accept());await click('[data-ack-uncertain]');
 await page.waitForFunction(()=>!allNeeds().some(n=>n.run?.id==='runcertain'));
 assert.equal(await page.evaluate(()=>runOf('runcertain').launch_prompt_outcome),'delivery_unknown');
 await page.reload();await page.waitForSelector('[data-run-id]');
 assert.equal(await page.$('[data-ack-uncertain]'),null);
 assert.equal(await page.evaluate(()=>allNeeds().some(n=>n.run?.id==='runcertain')),false);
 assert.equal(await page.evaluate(()=>runOf('runcertain').launch_prompt_outcome),'delivery_unknown');
 assert.deepEqual(errors,[]);console.log('workflow browser test passed: durable host lifecycle, dropped-request/reply recovery, global phone order, draft isolation, stale preview races, lost-response reconciliation, priority queue and immutable revisions');
}finally{await browser?.close();hub.kill();rmSync(dir,{recursive:true,force:true});assert.deepEqual(interceptionErrors,[],'request interception failed');}
