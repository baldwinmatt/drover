import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Actual hub and Chrome, with synthetic native observations and transport faults.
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
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'d21-')),state=join(dir,'state'),panes=join(dir,'panes'),outage=join(dir,'outage');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Connection fixture',priority:'now'}],workstreams:[{id:'w',project_id:'p',name:'Recovery fixture',priority:'now'}],runs:[{id:'r',workstream_id:'w',cli:'claude',cwd:dir,status:'running',detail:'Synthetic live agent',herdr_session:'demo',pane_id:'w1:p1',terminal_id:'term-a',agent_session:'session-a',created_ms:1},{id:'stopped',workstream_id:'w',cli:'claude',cwd:dir,status:'running',detail:'Synthetic exited agent',herdr_session:'demo',pane_id:'w1:p2',terminal_id:'term-b',agent_session:'session-b',created_ms:1,exited_ms:2}]}));
writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p1',terminal_id:'term-a',agent:'claude',agent_session:'session-a',agent_status:'idle'}]}));
let hub,browser,page;
try {
 hub=spawn(process.env.DROVER_BINARY??join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_PANES:panes,FAKE_HERDR_OUTAGE:outage}});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[],posts=[];page.on('pageerror',e=>errors.push(String(e)));page.on('request',r=>{if(r.method()==='POST')posts.push(r.url());});
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');await page.evaluate(()=>go('proj:p'));
 await page.waitForFunction(()=>mutationsAvailable());
 await page.evaluate(()=>go('run:r'));await page.waitForFunction(()=>runObservations.has('r'));
 const nativeObservation=await page.evaluate(()=>runObservations.get('r'));
 await page.evaluate(async()=>{await refresh(true);go('proj:p');});
 assert.equal(await page.evaluate(()=>runObservations.get('r')),nativeObservation,'summary polling does not fabricate a new native detail observation');
 await page.evaluate(()=>{drafts['project-name']='Retained connection draft';document.querySelector('#project-name').value=drafts['project-name'];localStorage.setItem('drover.control:r',JSON.stringify({request_id:'unconfirmed-control'}));});
 const before=posts.length,needsBefore=await page.evaluate(()=>needs().map(n=>n.id));
 await page.setOfflineMode(true);await page.waitForFunction(()=>document.querySelector('#connection').dataset.scope==='browser');
 assert.match(await page.$eval('#connection',e=>e.innerText),/Host and agent state cannot currently be checked/);assert.equal(await page.$eval('#stale-since',e=>e.hidden),false);
 assert(await page.$eval('#connection time',e=>e.title.endsWith('Z')),'exact hub observation timestamp');
 assert(await page.$$eval('#shell button',buttons=>buttons.filter(b=>!b.matches(readOnlyButton)).every(b=>b.disabled)),'every mutation button is disabled');
 await page.evaluate(async()=>{document.querySelector('#project-form').dispatchEvent(new Event('submit',{bubbles:true,cancelable:true}));await changePriority(-1);await api('/projects',{method:'POST',body:JSON.stringify({name:'Should never send'})}).catch(error=>{window.preventedMutationOutcome=error.mutationOutcome;});go('run:r');});
 await page.waitForSelector('[data-run-observation]');assert.match(await page.$eval('[data-run-observation]',e=>e.textContent),/last-known observations/);
 // Render a synthetic grace snapshot while offline: neither auto-close action,
 // nor a future control unknown to today's UI, may bypass the shared barrier.
 await page.evaluate(()=>{const fixture=document.createElement('section');fixture.id='offline-auto-close-fixture';fixture.innerHTML=autoClosePanel({...runOf('r'),auto_close:{phase:'grace',started_ms:100,deadline_ms:Date.now()+60000,decision_count:0,exit_method:'Synthetic Exit'}})+'<button class="b" data-future-mutation>Future mutation</button>';$('detail').append(fixture);});
 await page.waitForFunction(()=>[...document.querySelectorAll('#offline-auto-close-fixture button')].every(b=>b.disabled));
 assert.equal(await page.$$eval('#offline-auto-close-fixture [data-auto-close-keep],#offline-auto-close-fixture [data-auto-close-now]',buttons=>buttons.length),2,'both auto-close mutations remain represented');
 await page.evaluate(()=>{for(const button of document.querySelectorAll('#offline-auto-close-fixture button'))button.dispatchEvent(new MouseEvent('click',{bubbles:true,cancelable:true}));});

 assert.equal(await page.evaluate(()=>runObservations.get('r')),nativeObservation,'outage retains the actual prior run observation');
 assert.equal(await page.evaluate(()=>window.preventedMutationOutcome),'not_sent','the pre-I/O gate classifies an action that was never sent separately');
 assert.equal(posts.length,before,'synthetic submission, keyboard action and direct API helper send no writes');assert.deepEqual(await page.evaluate(()=>needs().map(n=>n.id)),needsBefore,'outer failure adds no attention');
 assert.equal(await page.evaluate(()=>drafts['project-name']),'Retained connection draft');
 // Coming back online is not a failed read: hold the snapshot and see what is claimed meanwhile.
 await page.evaluate(()=>{const hubFetch=window.fetch,held=new Promise(resolve=>window.releaseReconnect=resolve);window.fetch=async(url,options)=>{if(String(url).startsWith('/api/snapshot')){window.reconnectReadHeld=true;await held;window.fetch=hubFetch;}return hubFetch(url,options);};});
 await page.setOfflineMode(false);await page.waitForFunction(()=>window.reconnectReadHeld);
 assert.deepEqual(await page.evaluate(()=>({scope:document.querySelector('#connection').dataset.scope,writes:mutationsAvailable()})),{scope:'browser',writes:false},'no hub failure is reported before the reconnect read settles');
 await page.evaluate(()=>window.releaseReconnect());await page.waitForFunction(()=>mutationsAvailable());await page.waitForFunction(()=>document.querySelector('#reconnect-notice').innerText.includes('nothing was resent'));
 await page.waitForFunction(previous=>runObservations.get('r')>previous,{},nativeObservation);
 assert.doesNotMatch(await page.$eval('#banner',e=>e.innerText),/Changes disabled:/,'a recovered connection must clear its obsolete blocking error');
 assert.match(await page.$eval('#reconnect-notice',e=>e.innerText),/1 action unconfirmed/);assert.equal(posts.length,before);assert(await page.evaluate(()=>!!localStorage.getItem('drover.control:r')),'uncertain control survives read reconciliation');
 // A 503 response is distinguished from an ambiguous fetch network failure.
 await page.evaluate(()=>{banner('Outcome unknown: inspect the original request before acting.');window.originalConnectionFetch=window.fetch;window.connectionFault='503';window.fetch=(url,options)=>String(url).startsWith('/api/snapshot')&&window.connectionFault?Promise.resolve(new Response(JSON.stringify({error:'Synthetic hub unavailable'}),{status:Number(window.connectionFault),headers:{'Content-Type':'application/json'}})):window.originalConnectionFetch(url,options);void refresh(true);});
 await page.waitForFunction(()=>document.querySelector('#connection').dataset.scope==='hub');assert.match(await page.$eval('#connection',e=>e.innerText),/restart the hub/);assert.equal(posts.length,before);
 await page.evaluate(()=>{window.connectionFault=null;void refresh(true);});await page.waitForFunction(()=>mutationsAvailable());assert.match(await page.$eval('#banner',e=>e.innerText),/Outcome unknown: inspect the original request/,'recovery retains a business uncertainty message');await page.evaluate(()=>banner(''));
 writeFileSync(outage,'Synthetic host outage');await page.waitForFunction(()=>document.querySelector('#connection').dataset.scope==='host');assert.match(await page.$eval('#connection',e=>e.innerText),/Run state on affected hosts is unknown/);assert(await page.evaluate(()=>needs().some(n=>n.kind==='host')),'host warning retains existing attention');
 await page.evaluate(()=>go('run:stopped'));assert.equal(await page.$eval('#connection',e=>e.dataset.scope),'host','host outranks previously stopped agent');
 rmSync(outage);await page.evaluate(()=>refresh(true));await page.waitForFunction(()=>document.querySelector('#connection').dataset.scope==='agent');assert.match(await page.$eval('#connection',e=>e.innerText),/Resume or Launch again/);
 await page.setViewport({width:390,height:844});assert(await page.$eval('#connection',e=>e.scrollWidth<=e.clientWidth),'recovery strip fits phone');
 if(process.env.DROVER_EVIDENCE_DIR){mkdirSync(process.env.DROVER_EVIDENCE_DIR,{recursive:true});await page.screenshot({path:join(process.env.DROVER_EVIDENCE_DIR,'connection-phone.png'),fullPage:true});}
 await page.evaluate(()=>{window.connectionFault='401';void refresh(true);});await page.waitForFunction(()=>!document.querySelector('#login').hidden);assert.equal(await page.$eval('#shell',e=>e.hidden),true,'expired auth returns to login');assert.equal(await page.$eval('#connection',e=>e.hidden),true);
 // Until a read settles, nothing has failed: hold the snapshot on a fresh load and on a second sign-in.
 await page.evaluateOnNewDocument(()=>{window.holdSnapshot=()=>{window.heldSnapshot=new Promise(resolve=>window.releaseSnapshot=resolve);};window.holdSnapshot();const hubFetch=window.fetch;window.fetch=async(url,options)=>{if(String(url).startsWith('/api/snapshot')){const failure=await window.heldSnapshot;if(failure)return new Response(JSON.stringify({error:'Synthetic hub unavailable'}),{status:failure,headers:{'Content-Type':'application/json'}});}return hubFetch(url,options);};});
 const unreadView=()=>page.evaluate(()=>{go('proj:p');return {strip:!document.querySelector('#connection').hidden,stale:!document.querySelector('#stale-since').hidden,writes:mutationsAvailable()};});
 const nothingReported={strip:false,stale:false,writes:false};
 await page.reload();await page.waitForFunction(()=>authenticated);assert.deepEqual(await unreadView(),nothingReported,'first load');
 await page.evaluate(()=>window.dispatchEvent(new Event('online')));assert.deepEqual(await unreadView(),nothingReported,'online before the first read');
 await page.evaluate(()=>act(async()=>{},'Refused'));assert.match(await page.$eval('#banner',e=>e.innerText),/still loading/);
 await page.evaluate(()=>window.releaseSnapshot(503));await page.waitForFunction(()=>!document.querySelector('#connection').hidden);assert.match(await page.$eval('#connection',e=>e.innerText),/Hub unavailable/,'a failed first read is reported');
 await page.evaluate(()=>{window.heldSnapshot=null;return refresh(true);});await page.waitForFunction(()=>mutationsAvailable());assert.equal(await page.$eval('#banner',e=>e.hidden),true,'the first successful read clears the blocked notice');
 await page.evaluate(()=>{showLogin();window.holdSnapshot();void start();});assert.deepEqual(await unreadView(),nothingReported,'signing in again');
 await page.evaluate(()=>window.releaseSnapshot());await page.waitForFunction(()=>mutationsAvailable());
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['offline and ambiguous outer scope','exact observations','all mutating buttons disabled','draft retention and navigation','keyboard/submission/API mutation blocking','auto-close and future controls blocked','read-only reconnect','uncertain count and no-repeat','503 hub recovery','host warning precedence','stopped guidance','phone','expired authentication','no outage report before the first read'],native:'synthetic Herdr observations; real native demonstration is separate'}));
} finally {await browser?.close();if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}rmSync(dir,{recursive:true,force:true});}
