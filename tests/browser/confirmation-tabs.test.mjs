import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Two owner tabs must not erase each other's uncertain workflow confirmation.
import puppeteer from 'puppeteer-core';
import {activate,setValue} from './actions.mjs';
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
const dir=mkdtempSync(join(tmpdir(),'d22-tabs-'));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Tabs',default_host:'local',checkouts:{local:dir}}],workstreams:[{id:'wa',project_id:'p',name:'Work A'},{id:'wb',project_id:'p',name:'Work B'}],workflows:[{id:'f',project_id:'p',revision:1,name:'Template',instructions:'Read only'}]}));
const hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
let browser;
try {
 for(let i=0;;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null);await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const a=await browser.newPage(),errors=[];a.on('pageerror',e=>errors.push(String(e)));
 await a.goto(`http://127.0.0.1:${port}/#ws:wa`);await loginWhenReady(a,readFileSync(authTokenPath(dir),'utf8').trim());await a.waitForSelector('[data-workflow-preview]');
 // B loads before A writes anything: this is the stale-array interleaving from review.
 const b=await browser.newPage();b.on('pageerror',e=>errors.push(String(e)));await b.goto(`http://127.0.0.1:${port}/#ws:wb`);await loginWhenReady(b,readFileSync(authTokenPath(dir),'utf8').trim());await b.waitForSelector('[data-workflow-preview]');
 const prepare=async(page,text)=>{await page.bringToFront();await setValue(page,'[aria-label="Task prompt"]',text);await activate(page,'[data-workflow-preview] button');await page.waitForSelector('[data-preview]');};
 await prepare(b,'Task B');await prepare(a,'Task A');
 let acceptedA=null;
 await a.setRequestInterception(true);a.on('request',guardRequest(interceptionErrors,async request=>{
  if(request.url().endsWith('/workflow-runs')) {const cookies=await a.cookies();const response=await fetch(request.url(),{method:'POST',headers:{'Content-Type':'application/json',Cookie:cookies.map(c=>c.name+'='+c.value).join(';')},body:request.postData()});acceptedA=(await response.json()).run;return request.abort('failed');}
  await request.continue();
 }));
 await activate(a,'[data-confirm-launch]');await a.waitForFunction(()=>document.getElementById('banner').innerText.includes('Launch outcome unknown'),{polling:100});assert(acceptedA?.id);const keyA='drover.pendingConfirmation:'+acceptedA.workflow_request_id;
 assert(await a.evaluate(key=>!!localStorage.getItem(key),keyA));
 // B creates and then removes only B's registry entry. A must remain intact.
 await b.bringToFront();await activate(b,'[data-confirm-launch]');await b.waitForSelector('[data-launch-settings]');assert(await b.evaluate(key=>!!localStorage.getItem(key),keyA));
 await a.bringToFront();await a.reload();await a.waitForSelector('[data-pending-launch]');assert.equal(await a.$('[data-workflow-preview]'),null);assert.match(await a.$eval('[data-approved-prompt]',e=>e.innerText),/Task A/);await activate(a,'[data-reconcile-launch]');await a.waitForSelector('[data-launch-settings]');assert.equal(await a.evaluate(()=>sel),'run:'+acceptedA.id);
 const runs=await a.evaluate(async()=>(await(await fetch('/api/run-summaries/v1')).json()).runs);assert.equal(runs.filter(r=>r.workstream_id==='wa').length,1);assert.equal(runs.filter(r=>r.workstream_id==='wb').length,1);assert.equal(await a.evaluate(key=>localStorage.getItem(key),keyA),null);
 // Updating one pending key also leaves unrelated entries untouched. Legacy data
 // migrates to per-request keys instead of being discarded by an application update.
 const existing={request_id:'other-pending',origin_id:'wb',workstream_id:'wb',checked_missing:false};await b.evaluate(p=>localStorage.setItem('drover.pendingConfirmation:'+p.request_id,JSON.stringify(p)),existing);
 const legacy={request_id:'legacy-pending',origin_id:'wa',workstream_id:'wa',checked_missing:false};await a.evaluate(p=>localStorage.setItem('drover.pendingConfirmations',JSON.stringify([p])),legacy);await a.evaluate(()=>go('ws:wa'));await a.reload();await a.waitForSelector('[data-pending-launch]');assert.equal(await a.evaluate(()=>JSON.parse(localStorage.getItem('drover.pendingConfirmation:other-pending')).request_id),'other-pending');assert.equal(await a.evaluate(()=>JSON.parse(localStorage.getItem('drover.pendingConfirmation:legacy-pending')).request_id),'legacy-pending');assert.equal(await a.evaluate(()=>localStorage.getItem('drover.pendingConfirmations')),null);
 await activate(a,'[data-reconcile-launch]');await a.waitForFunction(()=>document.getElementById('banner').innerText.includes('No accepted run'));assert.equal(await a.evaluate(()=>JSON.parse(localStorage.getItem('drover.pendingConfirmation:other-pending')).checked_missing),false);assert.equal(await a.evaluate(()=>JSON.parse(localStorage.getItem('drover.pendingConfirmation:legacy-pending')).checked_missing),true);
 assert.deepEqual(errors,[]);console.log('confirmation tabs test passed: unrelated successful launch preserves uncertain request, reload reconciliation, per-key updates and legacy migration');
} finally {await browser?.close();hub.kill();rmSync(dir,{recursive:true,force:true});assert.deepEqual(interceptionErrors,[],'request interception failed');}
