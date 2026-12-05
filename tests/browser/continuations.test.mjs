import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Actual hub and Chrome; synthetic Herdr observations never claim native resume support.
import puppeteer from 'puppeteer-core';
import {activate} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'d20-')),state=join(dir,'state'),panes=join(dir,'panes'),calls=join(dir,'calls');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const settings={agent_kind:'review',workstream_id:'w',workflow_id:'old',workflow_revision:7,workflow_name:'Old revision',host:'local',cwd:dir,cli:'claude',model:'sonnet',instructions:'Old instructions',prompt:'Old task',final_prompt:'Old instructions\n\nOld task'};
const base={workstream_id:'w',cli:'claude',cwd:dir,status:'running',detail:'Stopped fixture',herdr_session:'demo',pane_id:'w1:p1',terminal_id:'old-terminal',agent_session:'01234567-89ab-cdef-0123-456789abcdef',created_ms:1,exited_ms:2,completed_ms:2,launch:settings};
writeFileSync(join(state,'state.json'),JSON.stringify({projects:[{id:'p',name:'Continuations'}],workstreams:[{id:'w',project_id:'p',name:'Same or new'}],runs:[{...base,id:'old'},{...base,id:'unknown',status:'unknown',exited_ms:null}]}));
writeFileSync(join(state,'config.json'),JSON.stringify({revision:1,config:{defaults:{cli:'codex',model:'gpt-5',instructions:'Changed defaults'}}}));
writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'claude',agent_session:'new-native-session',agent_status:'idle'}]}));
let hub,hubLifecycle,browser,page,preserveRoot=false;
const stop=async()=>{await hubLifecycle?.stop();};
const start=async()=>{try{hubLifecycle=await startSyntheticHub({binary:join(root,'target/debug/drover'),stateDir:state,fixtureRoot:dir,listen:`127.0.0.1:${port}`,env:{...process.env,FAKE_HERDR_PANES:panes,FAKE_HERDR_LOG:calls}});hub=hubLifecycle.child;}catch(error){preserveRoot=true;throw error;}for(let i=0;;i++){try{if(existsSync(join(state,'auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(join(state,'auth-token'),'utf8').trim());await page.waitForSelector('#project-name');};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});return {ok:r.ok,...await r.json()};},path,body);
const navigate=async id=>page.evaluate(async id=>{await refresh(true);go(id);},id);
try {
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));await login();
 await navigate('run:unknown');await page.waitForSelector('[data-preview-continuation="unknown"]');assert.equal(await page.$eval('[data-preview-continuation="unknown"][data-action="launch_again"]',e=>e.disabled),true);
 await navigate('run:old');await page.waitForSelector('[data-preview-continuation="old"]');assert.equal(await page.$eval('[data-preview-continuation="old"][data-action="resume"]',e=>e.disabled),true,'missing process-bound native proof must not enable resume');
 await activate(page,'[data-preview-continuation="old"][data-action="launch_again"]');await page.waitForSelector('[data-continuation-preview]');assert.match(await page.$eval('[data-continuation-preview]',e=>e.innerText),/New conversation, linked to previous run/i);assert.match(await page.$eval('[data-continuation-preview]',e=>e.innerText),/sonnet/);assert.match(await page.$eval('[data-continuation-preview]',e=>e.innerText),/revision 7/);assert.match(await page.$eval('[data-continuation-prompt]',e=>e.innerText),/Old instructions/);
 const expected=(await api('/runs/old/continuations/preview',{action:'launch_again'})).continuation_preview;
 const changed=structuredClone(expected);changed.settings.model='opus';assert.equal((await api('/continuation-requests',{request_id:'stale',expected:changed})).ok,false);
 await page.evaluate(()=>{const original=window.fetch.bind(window);window.fetch=async(...args)=>{const response=await original(...args);if(String(args[0])==='/api/continuation-requests'&&args[1]?.method==='POST'){window.acceptedContinuation=await response.clone().json();throw new TypeError('Synthetic lost reply after real hub acceptance');}return response;};});
 await activate(page,'[data-confirm-continuation="old"]');await page.waitForFunction(()=>localStorage.getItem('drover.continuation:old'));await page.waitForFunction(()=>window.acceptedContinuation?.run?.id);
 const request=await page.evaluate(()=>JSON.parse(localStorage.getItem('drover.continuation:old')));const accepted=await page.evaluate(()=>window.acceptedContinuation.run);assert.notEqual(accepted.id,'old');
 await page.reload();await page.waitForSelector('[data-check-continuation="old"]');await activate(page,'[data-check-continuation="old"]');await page.waitForFunction(id=>sel==='run:'+id,{},accepted.id);
 for(let i=0;;i++){const run=(await api('/runs/'+accepted.id+'/detail/v1')).run;if(run.status==='running'&&run.launch_prompt_outcome==='submitted')break;assert(i<100,JSON.stringify(run));await pause(100);}
 const run=(await api('/runs/'+accepted.id+'/detail/v1')).run;assert.deepEqual(run.launch,settings);assert.equal(run.predecessor_run_id,'old');assert.equal(run.agent_session,'new-native-session');assert.equal((await api('/runs/old/detail/v1')).run.agent_session,base.agent_session);
 const before=(readFileSync(calls,'utf8').match(/tab create/g)||[]).length;assert.equal((await api('/continuation-requests',request)).run.id,accepted.id);assert.equal((readFileSync(calls,'utf8').match(/tab create/g)||[]).length,before);assert.match(readFileSync(calls,'utf8'),/--model sonnet/);
 await stop();await start();await login();assert.equal((await api('/continuation-requests',request)).run.id,accepted.id);assert.equal((readFileSync(calls,'utf8').match(/tab create/g)||[]).length,before,'restart retry never creates another native tab');
 await page.setViewport({width:390,height:844});await navigate('run:'+accepted.id);await page.waitForSelector('[data-continuations]');assert.match(await page.$eval('[data-continuations]',e=>e.innerText),/linked to previous run/);
 if(process.env.DROVER_EVIDENCE_DIR){mkdirSync(process.env.DROVER_EVIDENCE_DIR,{recursive:true});await page.screenshot({path:join(process.env.DROVER_EVIDENCE_DIR,'continuation-phone.png'),fullPage:true});}
 const normal=await page.evaluate(async()=>{const expected=(await post('/runs/old/continuations/preview',{action:'launch_again'})).continuation_preview,value={request_id:crypto.randomUUID(),expected};await confirmContinuation(value);return {terminal:settledRequestIds.has(value.request_id),pending:pendingContinuation('old'),selected:sel};});assert.equal(normal.terminal,true,'normal accepted continuation POST is terminal');assert.equal(normal.pending,null);assert.match(normal.selected,/^run:/);
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['unsupported resume reason','unknown launch refusal','frozen CLI/model/host/checkout/workflow revision','new identity and predecessor','preview mismatch refusal','actual lost reply after acceptance','reload reconciliation','duplicate and restart no-repeat','phone controls','normal accepted continuation POST terminal receipt'],native:'synthetic observations; no upstream resume capability claimed'}));
}finally{try{await browser?.close();}finally{await stop();}if(!preserveRoot)rmSync(dir,{recursive:true,force:true});}
