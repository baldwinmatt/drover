import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
import {authTokenPath,hubSocket,ledgerFile} from './tiers.mjs';
if(process.env.DROVER_REAL_HERDR!=='1'){assert(!process.env.HERDR_BIN&&process.env.DROVER_NATIVE_SERVICE_TEST!=='1'&&!process.argv.some(value=>/^--(?:live|native)(?:-|$)/.test(value)),'Synthetic batch fixture requires its owned authentication tools');installSyntheticAuthentication();}
import {activate,setValue} from './actions.mjs';
// Real Chrome and hub/MCP. Synthetic questions; opt in to an isolated real Herdr.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,rmSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=realpathSync(mkdtempSync(join(tmpdir(),'drover-batches-'))),state=join(dir,'state'),checkout=join(dir,'checkout');mkdirSync(state);mkdirSync(checkout);
const real=process.env.DROVER_REAL_HERDR==='1',session=real?'drover-batches-'+Date.now():'demo';
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));assert(chrome,'no Chrome found');
const port=await new Promise(resolve=>{const server=net.createServer().listen(0,'127.0.0.1',()=>{const p=server.address().port;server.close(()=>resolve(p));});});
const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));
const bounded=(promise,ms=15000)=>{let timer;return Promise.race([promise,new Promise((_,reject)=>{timer=setTimeout(()=>reject(Error('bounded operation timed out')),ms);})]).finally(()=>clearTimeout(timer));};
const herdr=(...args)=>execFileSync('herdr',['--session',session,...args],{encoding:'utf8',timeout:15000,stdio:['ignore','pipe','pipe']});
let hub,server,browser,page,bridge,buffer='',next=1;const pending=new Map();
const startHub=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session',session,...(real?[]:['--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh')]),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});for(let i=0;i<100;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)return;}catch{}assert(hub.exitCode===null,'hub exited');await pause(100);}throw Error('hub startup timeout');};
const stopHub=async()=>{if(hub?.exitCode===null){const done=new Promise(resolve=>hub.once('exit',resolve));hub.kill();await bounded(done);}};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});const v=await r.json();if(!r.ok)throw Error(v.error);return v;},path,body);
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());};
function startBridge(run){buffer='';bridge=spawn(join(root,'target/debug/drover'),['mcp','--socket',hubSocket(state),'--run',run],{stdio:['pipe','pipe','inherit']});bridge.stdout.on('data',data=>{buffer+=data;for(;;){const i=buffer.indexOf('\n');if(i<0)break;const message=JSON.parse(buffer.slice(0,i));buffer=buffer.slice(i+1);pending.get(message.id)?.(message);pending.delete(message.id);}});}
const tool=(name,args,decode=JSON.parse)=>bounded(new Promise((resolve,reject)=>{const id=next++;pending.set(id,message=>{if(message.result?.isError){reject(Error(JSON.stringify(message)));return;}try{resolve(decode(message.result.content[0].text));}catch(error){reject(error);}});bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method:'tools/call',params:{name,arguments:args}})+'\n');}));
const reportedStatus=text=>{assert.equal(text,'Status and artifacts reported to the owner.');return text;};
try {
 if(real){server=spawn('herdr',['--session',session,'server'],{stdio:'ignore'});for(let i=0;;i++){try{herdr('api','snapshot');break;}catch{}assert(i<100);await pause(100);}herdr('workspace','create','--cwd',checkout,'--label','Drover batch demo','--no-focus');}
 await startHub();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));await login();
 const p=(await api('/projects',{name:'Batch demo'})).project.id,w=(await api('/projects/'+p+'/workstreams',{name:'Batch review'})).workstream.id;
 await api('/workstreams/'+w+'/priority',{priority:'now'});
 const run=(await api('/workstreams/'+w+'/runs',{cwd:checkout,cli:'claude',host:'local'})).run.id;
 for(let i=0;;i++){const r=(await api('/run-summaries/v1')).runs.find(r=>r.id===run);if(real&&r.trust_request_id)await api('/runs/'+run+'/trust',{request_id:r.trust_request_id,allow:true});if(r.status==='running')break;assert(i<120&&r.status!=='failed',r.detail);await pause(500);}
 startBridge(run);
 const input={request_id:'synthetic-batch',questions:[{text:'Synthetic: choose a color',choices:['blue','green'],recommendation:'blue'},{text:'Synthetic: deployment note',recommendation:'Review tomorrow'},{text:'Synthetic: no recommendation'}]};
 const {view}=await tool('drover_ask_question_batch',input),id=view.batch.id,[a,b,c]=view.questions.map(q=>q.id);
 const batch=`[data-batch="${id}"]`,field=(qid,type='answer')=>`[data-key="batch-${type}:${qid}"]`;
 const expectControlFocus=async(selector,refresh,label)=>{
  // Query and focus together: a refresh can detach a $eval handle before its callback.
  const focused=await page.evaluate(selector=>{const element=document.querySelector(selector);if(!element||element.matches(':disabled'))throw Error('focus regression requires an enabled control');element.dataset.batchFocusWitness='original';element.focus();return document.activeElement===element;},selector);
  assert.equal(focused,true,label+' starts focused');
  await refresh();
  const after=await page.evaluate(selector=>{const element=document.querySelector(selector);return {focused:document.activeElement===element,replaced:element.dataset.batchFocusWitness!=='original',enabled:!element.matches(':disabled')};},selector);
  assert.equal(after.replaced,true,label+' actually replaced the old detail control');
  assert.equal(after.enabled,true,label+' remains enabled');assert.equal(after.focused,true,label+' retains focus on the same batch action');
 };
 await page.evaluate(async run=>{await refresh(true);go('run:'+run);},run);await page.waitForSelector(batch);
 assert.equal(await page.$eval(field(c),e=>e.value),'');await activate(page,'[data-batch-recommended]');assert.equal(await page.$eval(field(a),e=>e.value),'blue');assert.equal(await page.$eval(field(b),e=>e.value),'Review tomorrow');assert.equal(await page.$eval(field(c),e=>e.value),'');
 const own=`[data-key="batch-own:${a}"]`,both=()=>Promise.all([field(a),own].map(q=>page.$eval(q,e=>e.value)));
 await setValue(page,own,'teal');assert.deepEqual(await both(),['','teal'],'typing replaces the picked choice');
 await activate(page,'[data-batch-recommended]');assert.deepEqual(await both(),['blue',''],'the recommendation replaces the typed answer');
 await setValue(page,own,'teal');await setValue(page,field(a,'note'),'PRIVATE_INDIVIDUAL');await setValue(page,field(c,'note'),'draft for later');await setValue(page,`[data-key="batch-shared:${id}"]`,'PRIVATE_SHARED');
 // Query and focus in one evaluation: page.focus resolves a handle first, and a render between the two focuses a detached node.
 assert.equal(await page.evaluate(selector=>{const element=document.querySelector(selector);element.focus();return document.activeElement===element;},field(a,'note')),true);await page.evaluate(()=>refresh(true));assert.equal(await page.$eval(field(a,'note'),e=>document.activeElement===e),true);assert.equal(await page.$eval(field(a,'note'),e=>e.value),'PRIVATE_INDIVIDUAL');
 await page.reload();await page.waitForSelector(batch);assert.deepEqual(await both(),['','teal']);assert.equal(await page.$eval(field(c,'note'),e=>e.value),'draft for later');
 const saveControl=`[data-batch-form="${id}"] .primary`;
 await expectControlFocus(saveControl,()=>page.evaluate(()=>refresh(true)),'Save after unchanged forced refresh');
 await page.evaluate(()=>clearInterval(timer));await page.waitForFunction(()=>refreshing===0);
 await expectControlFocus(saveControl,async()=>{const before=await page.evaluate(()=>sig);await tool('drover_report_status',{message:'Synthetic batch save focus refresh'},reportedStatus);await page.evaluate(()=>refresh(false));assert.notEqual(await page.evaluate(()=>sig),before,'passive status change reaches a new detail snapshot');},'Save after passive changed-detail refresh');
 await page.evaluate(()=>start());
 let submissions=0;page.on('request',r=>{if(r.url().endsWith('/question-batches/'+id+'/answer'))submissions++;});
 await activate(page,'[data-batch-form] .primary');await page.waitForSelector(`[data-question="${a}"][data-status="answer_saved"]`);assert.equal(submissions,1);
 let data=await api('/questions');assert.equal(data.questions.find(q=>q.id===c).status,'waiting');assert.equal(data.questions.find(q=>q.id===a).note,'PRIVATE_INDIVIDUAL');assert.equal(await page.$eval(field(c,'note'),e=>e.value),'draft for later');
 const receipt=data.batches.find(b=>b.id===id).submissions[0];await api('/question-batches/'+id+'/answer',receipt);data=await api('/questions');assert.equal(data.batches.find(b=>b.id===id).version,2);
 bridge.kill();bridge=null;await stopHub();await startHub();await login();startBridge(run);
 const received=await tool('drover_get_question_batch',{batch_id:id});assert.equal(received.questions[0].text,input.questions[0].text);assert.equal(received.questions[0].answer,'teal');assert.equal(received.questions[0].note,'PRIVATE_INDIVIDUAL');assert.equal(received.questions[0].shared_note,'PRIVATE_SHARED');assert.equal(received.questions[1].shared_note,'PRIVATE_SHARED');assert.equal(received.questions[2].status,'waiting');
 await page.evaluate(async run=>{await refresh(true);go('run:'+run);},run);await page.waitForSelector(`[data-question="${a}"][data-status="delivered"]`);await setValue(page,field(c),'Finish later');await activate(page,'[data-batch-form] .primary');await page.waitForSelector(`[data-question="${c}"][data-status="answer_saved"]`);
 const remaining=await tool('drover_get_question_batch',{batch_id:id});assert.equal(remaining.questions[2].answer,'Finish later');assert.equal(remaining.questions[2].note,'draft for later');assert.equal(remaining.questions[2].shared_note,null);assert.equal(remaining.questions[0].shared_note,'PRIVATE_SHARED');
 // Existing receipt snapshots reconcile an accepted reply without replay, even before the POST finishes.
 const recovery=(await tool('drover_ask_question_batch',{request_id:'synthetic-recovery',questions:[{text:'Synthetic: accepted recovery'}]})).view;
 const recoveryId=recovery.batch.id,recoveryQ=recovery.questions[0].id;let recoveryPosts=0;
 page.on('request',r=>{if(r.method()==='POST'&&r.url().endsWith('/question-batches/'+recoveryId+'/answer'))recoveryPosts++;});
 await page.evaluate(async({run,id,qid})=>{await refresh(true);go('run:'+run);clearInterval(timer);const draft=batchDraft(id);draft.answers[qid]='Saved exactly once';draft.shared='PRIVATE_RECOVERY';const original=window.fetch.bind(window);window.fetch=async(...args)=>{const response=await original(...args);if(String(args[0])==='/api/question-batches/'+id+'/answer'&&args[1]?.method==='POST'){window.recoveryAccepted=(await response.clone().json()).view.batch;await new Promise((_,reject)=>{window.releaseBatchFailure=()=>reject(new TypeError('Synthetic late batch reply loss'));});}return response;};window.batchWrite=submitBatch(id);},{run,id:recoveryId,qid:recoveryQ});
 await page.waitForFunction(()=>window.recoveryAccepted&&window.releaseBatchFailure);
 const recoveryRequest=await page.evaluate(id=>batchDraft(id).pending.request_id,recoveryId);
 await page.evaluate(()=>refresh(true));assert.equal(await page.evaluate(id=>!!batchDraft(id).pending,recoveryId),false);assert.equal(await page.evaluate(id=>settledRequestIds.has(id),recoveryRequest),true);
 await page.evaluate(async()=>{window.releaseBatchFailure();await window.batchWrite;await refresh(true);start();});
 assert.equal(await page.evaluate(id=>unconfirmedMutations.has(id),recoveryRequest),false);assert.equal(recoveryPosts,1,'accepted recovery sends no second POST');assert.doesNotMatch(await page.$eval('#banner',e=>e.textContent),/outcome unknown/i);
 const recovered=(await api('/questions')).batches.find(b=>b.id===recoveryId);assert.equal(recovered.submissions.length,1);assert.equal(recovered.submissions[0].shared_note,'PRIVATE_RECOVERY');
 // A failed-before-forwarding attempt remains unknown until a full read proves no receipt.
 const missing=(await tool('drover_ask_question_batch',{request_id:'synthetic-not-sent',questions:[{text:'Synthetic: explicit not-sent retry'}]})).view;
 const missingId=missing.batch.id,missingQ=missing.questions[0].id;
 await page.evaluate(async({id,qid})=>{await refresh(true);clearInterval(timer);batchDraft(id).answers[qid]='Explicit retry';const original=window.fetch.bind(window);let fail=true;window.fetch=async(...args)=>{if(String(args[0])==='/api/question-batches/'+id+'/answer'&&args[1]?.method==='POST'&&fail){fail=false;throw new TypeError('Synthetic batch request never reached the hub');}return original(...args);};await submitBatch(id);},{id:missingId,qid:missingQ});
 const missingRequest=await page.evaluate(id=>batchDraft(id).pending.request_id,missingId);
 assert.equal(await page.evaluate(id=>!!batchDraft(id).checked_missing,missingId),false,'failed response alone does not establish not-sent');assert.equal(await page.$(`[data-batch-retry="${missingId}"]`),null);
 const privateCount=await page.evaluate(id=>{const draft=batchDraft(id),payload=draft.pending,attempt=unconfirmedMutations.get(payload.request_id);unconfirmedMutations.delete(payload.request_id);const pending=reconnectPendingCount();delete draft.pending;const absent=reconnectPendingCount();draft.pending=payload;if(attempt)unconfirmedMutations.set(payload.request_id,attempt);return {pending,absent};},missingId);assert.equal(privateCount.pending,privateCount.absent+1,'private pending intent remains counted when client metadata is unavailable');
 await page.evaluate(id=>submitBatch(id),missingId);assert.equal((await api('/questions')).batches.find(b=>b.id===missingId).submissions.length,0,'unknown UI intent cannot resend before a settled not-sent read');
 await page.evaluate(async()=>{const original=window.fetch.bind(window);let incomplete=true;window.fetch=async(...args)=>{const response=await original(...args);if(incomplete&&String(args[0]).startsWith('/api/snapshot')&&response.status===200){incomplete=false;const value=await response.clone().json();delete value.questions.batches;return new Response(JSON.stringify(value),{status:200,headers:{'Content-Type':'application/json'}});}return response;};heldSnapshot=null;await refresh(true);});assert.equal(await page.evaluate(id=>!!batchDraft(id).checked_missing,missingId),false,'an incomplete question read cannot settle or discard batch intent');
 await page.evaluate(()=>refresh(true));assert.equal(await page.evaluate(id=>batchDraft(id).checked_missing,missingId),true);assert.equal(await page.evaluate(id=>settledRequestIds.has(id),missingRequest),false,'missing remains eligible for the same-ID explicit retry');
 const outcomeControl=`[data-check-batch="${missingId}"]`;
 await expectControlFocus(outcomeControl,()=>page.evaluate(()=>refresh(true)),'Check outcome after unchanged forced refresh');
 await page.waitForFunction(()=>refreshing===0);
 await expectControlFocus(outcomeControl,async()=>{const before=await page.evaluate(()=>sig);await tool('drover_report_status',{message:'Synthetic batch outcome focus refresh'},reportedStatus);await page.evaluate(()=>refresh(false));assert.notEqual(await page.evaluate(()=>sig),before,'passive outcome status change reaches a new detail snapshot');},'Check outcome after passive changed-detail refresh');
 await activate(page,`[data-batch-retry="${missingId}"]`);await page.waitForFunction(id=>!batchDraft(id).pending,{},missingId);
 const retried=(await api('/questions')).batches.find(b=>b.id===missingId);assert.equal(retried.submissions.length,1);assert.equal(retried.submissions[0].request_id,missingRequest);await page.evaluate(()=>start());
 const unwanted=(await tool('drover_ask_question_batch',{request_id:'synthetic-withdrawn',questions:[{text:'Synthetic: no longer needed'}]})).view;
 const needsBatch=()=>page.evaluate(async id=>{await refresh(true);return allNeeds().some(n=>n.q?.batch_id===id);},unwanted.batch.id);
 assert.equal(await needsBatch(),true);
 assert.match(await tool('drover_withdraw_question',{batch_id:unwanted.batch.id},text=>text),/^1 question/);
 assert.equal(await needsBatch(),false,'a withdrawn batch leaves Needs you');
 const card=`[data-batch="${unwanted.batch.id}"]`;await page.waitForSelector(card+' [data-status="withdrawn"]');
 const shown=await page.$eval(card,e=>e.textContent);assert.match(shown,/Withdrawn by the agent/);assert.match(shown,/Synthetic: no longer needed/);assert.doesNotMatch(shown,/Answer:|Saved\./);
 const ledger=readFileSync(ledgerFile(state),'utf8');assert(!ledger.includes('PRIVATE_'));assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',mode:real?'real Herdr + real Claude launch + synthetic batch through real MCP/Chrome':'synthetic Herdr + real MCP/hub/Chrome',session,checks:['grouped questions','explicit recommendation prefill','override','typed answer outside the choices','unanswered stays pending','individual/shared notes','draft/focus refresh','reload drafts','atomic partial save','duplicate receipt','hub restart','same-run retrieval','delivered states','second subset preserves prior notes','ledger privacy','read-only accepted receipt recovery','late POST cannot resurrect accepted submission','explicit same-ID retry only after authoritative not-sent','agent withdrawal leaves Needs you']}));
} finally {bridge?.kill();await bounded(browser?.close()??Promise.resolve());await stopHub();if(real){try{herdr('server','stop');}catch{}server?.kill();}rmSync(dir,{recursive:true,force:true});}
