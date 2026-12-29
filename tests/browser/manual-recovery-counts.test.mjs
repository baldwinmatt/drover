import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real hub + Chrome: manual checks settle saved recovery attempts after failed automatic reads.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'d21-outcome-')),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
// Original synthetic durable receipts and browser metadata model a reply lost before reload.
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Manual recovery'}],workstreams:[{id:'w',project_id:'p',name:'Journal fixture'}],runs:[{id:'accepted',workstream_id:'w',cli:'claude',cwd:dir,status:'running',detail:'Durable accepted fixture',herdr_session:'demo',created_ms:1,exited_ms:2,completed_ms:2,workflow_request_id:'accepted-workflow',source_request_id:'accepted-source'}],continuation_receipts:{'accepted-continuation':{confirmation_hash:'synthetic-fixture-hash',result_run_id:'accepted'}}}));
let hub,browser,page;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[],posts=[];page.on('pageerror',error=>errors.push(String(error)));page.on('requestfailed',request=>console.log(JSON.stringify({phase:'request_failed',path:new URL(request.url()).pathname,error:request.failure()?.errorText})));page.on('request',request=>{if(request.method()==='POST')posts.push(new URL(request.url()).pathname);});
 // Puppeteer can miss the reply to a request made just after a reload, and waitForNetworkIdle then waits on it until it times out. The page counts its own requests instead, each until its body has arrived.
 await page.evaluateOnNewDocument(()=>{const send=window.fetch.bind(window);window.fetchesInFlight=0;window.lastFetchDoneMs=0;window.fetch=async(...args)=>{fetchesInFlight++;try{const response=await send(...args);await response.clone().arrayBuffer();return response;}finally{fetchesInFlight--;lastFetchDoneMs=performance.now();}};});
 const fetchesDone=()=>page.waitForFunction(()=>fetchesInFlight===0&&performance.now()-lastFetchDoneMs>=100);
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');await page.waitForFunction(()=>mutationsAvailable());await page.evaluate(()=>{clearInterval(timer);trackMutation({id:'unrelated-unknown',path:'/projects',outcome:'unknown'});});const writes=posts.length;
 // A timed-out wait prints the page's connection state, so a failing run says which step stalled.
 const waitLogged=(what,predicate)=>page.waitForFunction(predicate).catch(async error=>{console.log(JSON.stringify({phase:'wait_timeout',what,state:await page.evaluate(()=>({connection,epoch:connectionEpoch,generation:refreshGeneration,refreshing,online:navigator.onLine,authenticated,unconfirmed:[...unconfirmedMutations.keys()],notice:$('reconnect-notice').textContent,hidden:$('reconnect-notice').hidden,banner:$('banner').textContent}))}));throw error;});
 // A run list older than the controls view must cost one more read, not a read per render.
 await page.evaluate(()=>go('run:accepted'));await page.waitForSelector('[data-native-controls]');await fetchesDone();
 let controlReads=0;const countRead=request=>{if(request.url().endsWith('/runs/accepted/controls'))controlReads++;};page.on('request',countRead);
 await page.evaluate(()=>{runOf('accepted').auto_close.decision_count+=5;render();});await pause(500);await fetchesDone();await page.waitForSelector('[data-native-controls]');page.off('request',countRead);
 assert.equal(controlReads,1,'a stale run list rereads controls once');
 for(const recoveryMode of ['manual','automatic']){
  await page.reload();await page.waitForSelector('#project-name');await page.waitForFunction(()=>mutationsAvailable());
 for(const shape of ['workflow','source','continuation'])for(const accepted of [true,false]){
  await page.evaluate(()=>clearInterval(timer));await fetchesDone();
  const requestId=(accepted?'accepted-':'missing-')+shape;
  const observation=await page.evaluate(async({shape,requestId})=>{
   const route=(shape==='workflow'?'/workflow-launches/':shape==='source'?'/source-launches/':'/continuation-requests/')+requestId;
   const key=shape==='workflow'?pendingKey(requestId):shape==='source'?sourcePendingPrefix+requestId:'drover.continuation:accepted';
   localStorage.setItem(key,JSON.stringify({request_id:requestId,checked_missing:false,origin_id:'w',expected:{run_id:'accepted'}}));trackMutation({id:requestId,path:'/synthetic-attempt',outcome:'unknown'});
   const original=window.fetch.bind(window),invalid=[];
   for(const payload of [null,{}, {run:{}}]){
    for(const mode of ['automatic','manual']){
     localStorage.setItem(key,JSON.stringify({request_id:requestId,checked_missing:false,origin_id:'w',expected:{run_id:'accepted'}}));trackMutation({id:requestId,path:'/synthetic-attempt',outcome:'unknown'});
     window.fetch=async(...args)=>String(args[0])==='/api'+route?new Response(JSON.stringify(payload),{status:200,headers:{'Content-Type':'application/json'}}):original(...args);
     if(mode==='automatic')await reconcileConnection();else if(shape==='workflow')await reconcileWorkflow(requestId);else if(shape==='source')await checkSource(requestId);else await checkContinuation('accepted');
     invalid.push({mode,payload,unknown:unconfirmedMutations.has(requestId),pending:JSON.parse(localStorage.getItem(key)),count:reconnectPendingCount()});
    }
   }
   window.fetch=original;localStorage.setItem(key,JSON.stringify({request_id:requestId,checked_missing:false,origin_id:'w',expected:{run_id:'accepted'}}));trackMutation({id:requestId,path:'/synthetic-attempt',outcome:'unknown'});
   let failed=0;window.fetch=async(...args)=>{if(String(args[0])==='/api'+route){failed++;return new Response(JSON.stringify({error:'Synthetic transient automatic status failure'}),{status:503,headers:{'Content-Type':'application/json'}});}return original(...args);};
   try{await reconcileConnection();}finally{window.fetch=original;}
   return {invalid,failed,unknown:unconfirmedMutations.has(requestId),pending:JSON.parse(localStorage.getItem(key)),count:reconnectPendingCount(),key};
  },{shape,requestId});
  if(observation.invalid.some(value=>!value.unknown))console.log(JSON.stringify({phase:'invalid_status_evidence',shape,observations:observation.invalid}));
  for(const invalid of observation.invalid){assert.equal(invalid.unknown,true,`${shape} ${invalid.mode} invalid status ${JSON.stringify(invalid.payload)} must retain uncertainty`);assert.equal(invalid.pending?.checked_missing,false,'invalid status must not enable retry');assert.equal(invalid.count,2,'invalid status retains this request and unrelated uncertainty');}
  assert.equal(observation.failed,1);assert.equal(observation.unknown,true);assert.equal(observation.pending.checked_missing,false);assert.equal(observation.count,2,'failed lookup retains this request and unrelated uncertainty');
  await page.evaluate(async({shape,requestId,recoveryMode})=>{if(recoveryMode==='automatic')await reconcileConnection();else if(shape==='workflow')await reconcileWorkflow(requestId);else if(shape==='source')await checkSource(requestId);else await checkContinuation('accepted');},{shape,requestId,recoveryMode});
  const settled=await page.evaluate(({key,requestId})=>({unknown:unconfirmedMutations.has(requestId),terminal:settledRequestIds.has(requestId),pending:JSON.parse(localStorage.getItem(key)),count:reconnectPendingCount()}),{key:observation.key,requestId});
  assert.equal(settled.unknown,false,`${shape} ${accepted?'accepted':'settled-missing'} manual GET must settle its own client attempt`);assert.equal(settled.count,1,'settlement retains exactly the unrelated unknown');assert.equal(settled.terminal,accepted,'only accepted receipts are terminal; missing remains retryable');if(accepted)assert.equal(settled.pending,null);else assert.equal(settled.pending.checked_missing,true);
  // Restore production polling for real reconnect; only injected checks pause it.
  await page.evaluate(()=>start());await fetchesDone();await page.setOfflineMode(true);await waitLogged('browser scope',()=>$('connection').dataset.scope==='browser');await fetchesDone();await page.setOfflineMode(false);await page.waitForFunction(()=>mutationsAvailable()).catch(async error=>{console.log(JSON.stringify({phase:'reconnect_timeout',shape,accepted,state:await page.evaluate(()=>({connection,epoch:connectionEpoch,generation:refreshGeneration,refreshing,online:navigator.onLine,authenticated,unconfirmed:[...unconfirmedMutations.keys()],notice:$('reconnect-notice').textContent,banner:$('banner').textContent}))}));throw error;});
  await waitLogged('reconnected notice',()=>!$('reconnect-notice').hidden&&$('reconnect-notice').textContent.startsWith('Reconnected.'));assert.equal(await page.evaluate(()=>reconnectPendingCount()),1);assert.match(await page.$eval('#reconnect-notice',e=>e.textContent),/Reconnected\. 1 action unconfirmed; nothing was resent/);assert.equal(posts.length,writes,'all automatic and manual recovery operations are GET-only');
  if(!accepted)await page.evaluate(key=>localStorage.removeItem(key),observation.key);
 }
 }
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['actual-hub durable accepted workflow/source/continuation receipts','authoritative missing results for all shapes','null/missing/invalid-run envelopes retain unknown and forbid retry in automatic/manual checks','failed automatic lookup preserves unknown','all six accepted GET paths settle terminally; missing results remain retryable','later reconnect exact count','unrelated unknown retained','no mutation replay']}));
} finally {await browser?.close();if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}rmSync(dir,{recursive:true,force:true});}
