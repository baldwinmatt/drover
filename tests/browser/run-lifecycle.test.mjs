import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real hub, MCP and Chrome; controlled Herdr snapshots exercise lifecycle safety.
import puppeteer from 'puppeteer-core';
import {activate,openRunMenu} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=mkdtempSync(join(realpathSync(tmpdir()),'d16-')),state=join(dir,'state'),panes=join(dir,'panes'),outage=join(dir,'outage'),log=join(dir,'calls');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
let clearedSession='sess-c1';
const snapshot=(live=true,status='blocked')=>writeFileSync(panes,JSON.stringify({panes:[...(live?[{pane_id:'w1:p1',terminal_id:'term_a',agent:'claude',agent_session:'sess-1',agent_status:status}]:[]),{pane_id:'w1:p2',terminal_id:'term_c',agent:'claude',agent_session:clearedSession,agent_status:'idle',cwd:dir}]}));snapshot();
const runs=['finished','unfinished','unknown','pending','failed'].map((id,i)=>({id,workstream_id:'w',cli:'claude',cwd:dir,status:id==='unknown'?'unknown':id==='failed'?'failed':'running',detail:'Fixture '+id,herdr_session:'demo',pane_id:'w1:p1',terminal_id:'term_a',agent_session:'sess-1',created_ms:i+1,source_request_id:'preserved-claim-'+id}));
runs.push({id:'cleared',workstream_id:'w2',agent_kind:'review',cli:'claude',cwd:dir,status:'running',detail:'Fixture cleared',herdr_session:'demo',pane_id:'w1:p2',terminal_id:'term_c',agent_session:'sess-c1',created_ms:9,source_request_id:'preserved-claim-cleared'});
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Lifecycle'}],workstreams:[{id:'w',project_id:'p',name:'Run archive demo'},{id:'w2',project_id:'p',name:'Cleared pane'}],runs}));
let hub,browser,page;const bridges=[];
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_PANES:panes,FAKE_HERDR_OUTAGE:outage,FAKE_HERDR_LOG:log}});for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});return {ok:r.ok,...await r.json()};},path,body);
const rpc=(op)=>new Promise((resolve,reject)=>{const socket=net.connect(hubSocket(state));let buffer='';socket.on('connect',()=>socket.write(JSON.stringify(op)+'\n'));socket.on('data',d=>{buffer+=d;if(buffer.includes('\n')){socket.end();resolve(JSON.parse(buffer.split('\n')[0]));}});socket.on('error',reject);});
const mcp=(run,args)=>new Promise((resolve,reject)=>{const child=spawn(join(root,'target/debug/drover'),['mcp','--socket',hubSocket(state),'--run',run],{stdio:['pipe','pipe','inherit']});bridges.push(child);let buffer='';child.stdout.on('data',d=>{buffer+=d;if(buffer.includes('\n')){const response=JSON.parse(buffer.split('\n')[0]);child.kill();response.error||response.result?.isError?reject(Error(JSON.stringify(response))):resolve(response);}});child.on('error',reject);child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params:{name:'drover_report_status',arguments:args}})+'\n');});
const navigate=async id=>page.evaluate(async id=>{await refresh(true);go(id);},id);
const click=selector=>activate(page,selector);
const runOfState=id=>JSON.parse(readFileSync(stateFile(state),'utf8')).runs.find(r=>r.id===id&&r.archived_ms)??null;
const warned=async(id,code)=>{const r=await api('/runs/'+id+'/archive',{});assert.equal(r.ok,false,id+' needs confirmation');assert((r.warnings??[]).some(w=>w.code===code),id+' lists '+code+': '+JSON.stringify(r.warnings??r));return r.warnings;};
const archiveAll=async id=>{const first=await api('/runs/'+id+'/archive',{});return first.ok?first:api('/runs/'+id+'/archive',{acknowledged:first.warnings.map(w=>w.key)});};
try {
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(10000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));await login();
 await mcp('finished',{message:'Task complete',completed:true});assert((await api('/run-summaries/v1')).runs.find(r=>r.id==='finished').completed_ms);
 await navigate('run:finished');await warned('finished','live_pane');
 // Completion does not hide a live pane: the confirmation lists it and cancelling changes nothing.
 let shown=[];page.on('dialog',async d=>{shown.push(d.message());await d.dismiss();});await click('[data-archive-run="finished"]');await pause(300);assert.equal(shown.length,1);assert.match(shown[0],/live pane/i);assert.match(shown[0],/closes no pane/);assert.equal(runOfState('finished'),null);page.removeAllListeners('dialog');
 assert((await rpc({op:'ask_question',run_id:'pending',text:'Owner choice?',choices:[]})).ok);
 // Resolve the native request in the same verified conversation before it exits.
 // Ticket 19 retains unresolved native requests after disappearance.
 snapshot(true,'idle');await api('/run-summaries/v1');assert.equal(JSON.parse(readFileSync(stateFile(state),'utf8')).runs.some(r=>r.native_approval_pending),false,'same-conversation idle durably resolves native requests before disappearance');
 snapshot(false);await navigate('run:finished');await page.waitForSelector('[data-archive-run="finished"]');
 assert.equal(await page.$eval('#detail details.run-menu',e=>e.open),false,'run menu starts closed');
 assert.equal(await page.$eval('#detail details.run-menu',e=>e.querySelector('[data-archive-run]').checkVisibility()),false,'archive is inside the closed menu');
 await openRunMenu(page);await page.evaluate(()=>render());assert.equal(await page.$eval('#detail details.run-menu',e=>e.open),true,'run menu stays open across a re-render');
 for(const width of [760,390]){await page.setViewport({width,height:844});const box=await page.$eval('#detail .run-menu-panel',e=>{const r=e.getBoundingClientRect();return {left:r.left,right:r.right};});assert(box.left>=0&&box.right<=width,`run menu fits at ${width}px`);}
 await page.setViewport({width:1200,height:850});
 // The authoritative server refuses even if a client retained an enabled control.
 // A host outage is a warning, not a refusal: the host's state cannot be read.
 writeFileSync(outage,'down');await warned('finished','host_unreachable');rmSync(outage);
 await warned('unknown','launch_unproven');
 await warned('pending','open_question');
 const q=(await api('/questions')).questions[0];await api('/questions/'+q.id+'/answer',{answer:'Yes'});await warned('pending','saved_answer');
 await warned('failed','launch_unproven');
 await navigate('run:unfinished');assert.match(await page.$eval('#detail',e=>e.textContent),/Archive changes Drover.s records only/);await warned('unfinished','unfinished');
 let dialogs=0;page.on('dialog',async dialog=>{dialogs++;assert.match(dialog.message(),/not reported completion/);await dialog.accept();});await click('[data-archive-run="unfinished"]');await page.waitForSelector('[data-restore-run="unfinished"]');assert.equal(dialogs,1);
 await rpc({op:'report_artifact',run_id:'finished',report_id:'preserved-doc',reference:{kind:'url',url:'https://example.com/result'},group:'doc',title:'Preserved result',handoff:false});
 const before=(await api('/run-summaries/v1')).runs.find(r=>r.id==='finished');const artifacts=JSON.stringify((await api('/artifacts')).artifact_data);
 await navigate('run:finished');await click('[data-archive-run="finished"]');await page.waitForSelector('[data-restore-run="finished"]');assert.equal(dialogs,1,'a finished, gone run has nothing to confirm');
 await navigate('ws:w');assert.equal(await page.$('#detail [data-run="finished"]'),null);assert.equal(await page.$('#detail [data-run="unfinished"]'),null);assert(await page.$('#detail [data-run="pending"]'));assert.match(await page.$eval('#detail',e=>e.innerText),/Archived \(2\)/);
 await click('#detail [data-run-group="ws:w:Archived"]');await page.waitForSelector('#detail [data-run="finished"]');if(evidence){await page.$eval('#detail [data-run-group="ws:w:Archived"]',e=>e.scrollIntoView({block:'center'}));await page.screenshot({path:join(evidence,'archive-desktop.png')});}
 await page.reload();await page.waitForSelector('#detail [data-run="finished"]');
 await page.setViewport({width:390,height:844});await navigate('ws:w');await page.waitForSelector('#detail [data-restore-run="finished"]');if(evidence){await page.$eval('#detail [data-run-group="ws:w:Archived"]',e=>e.scrollIntoView({block:'center'}));await page.screenshot({path:join(evidence,'archive-phone.png')});}await page.setViewport({width:1200,height:850});
 await page.evaluate(()=>{drafts.filter=runName(runOf('finished'));render();});assert.equal(await page.$('.desktop-tree [data-sel="ws:w"]'),null,'archived names excluded from rail filtering');
 await click('[data-include-archived]');await page.waitForSelector('.desktop-tree [data-sel="ws:w"]');await click('[data-run-group="rail:w:Archived"]');await page.waitForSelector('.desktop-tree [data-restore-run="finished"]');assert.match(await page.$eval('.desktop-tree [data-sel="run:finished"]',e=>e.innerText),/Archived/);
 await page.evaluate(()=>{drafts.filter='';drafts.includeArchived=false;render();});
 await stop();await start();await login();await navigate('ws:w');await page.waitForSelector('#detail [data-run="finished"]');
 assert.equal(JSON.stringify((await api('/artifacts')).artifact_data),artifacts);const archived=(await api('/run-summaries/v1')).runs.find(r=>r.id==='finished');for(const key of ['id','source_request_id','pane_id','terminal_id','agent_session','reported_status','completed_ms'])assert.deepEqual(archived[key],before[key],key);
 await click('#detail [data-restore-run="finished"]');await page.waitForFunction(()=>!D.runs.find(r=>r.id==='finished').archived_ms);await page.waitForSelector('#detail [data-run-group="ws:w:Finished"]');assert.equal(await page.$('#detail [data-run="finished"]'),null,'finished defaults collapsed');
 await click('#detail [data-run-group="ws:w:Finished"]');await page.waitForSelector('#detail [data-run="finished"]');
 await page.waitForFunction(()=>document.querySelector('[data-workstream-history]')?.innerText.includes('Run restored'));assert.match(await page.$eval('[data-workstream-history]',e=>e.innerText),/Run archived/);
 const dismissSelector = '[data-dismiss-question="'+q.id+'"]';
 // An exit needs two consecutive absent observations from the background monitor; summary GETs never record one.
 for(let i=0;!(await api('/runs/pending/summary/v1')).run.exited_ms;i++){assert(i<100,'pending run has a durable exit');await pause(100);}
 writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p1',terminal_id:'term_a',workspace_id:'w1'}]}));
 await navigate('run:pending');
 await page.waitForFunction(()=>runOf('pending')?.verification.state==='gone'&&!runOf('pending').verification.terminal_absent);
 assert.equal(await page.$(dismissSelector),null,'the same terminal shell cannot offer question dismissal');
 assert.equal((await api('/questions/'+q.id+'/dismiss',{})).ok,false,'the endpoint requires actual terminal disappearance');
 const asked=await rpc({op:'ask_question_batch',run_id:'pending',request_id:'lifecycle-batch',questions:[{text:'Batch one?',choices:[]},{text:'Batch two?',choices:[]}]});assert(asked.ok,JSON.stringify(asked));const batchId=asked.view.batch.id;
 await navigate('run:pending');await page.waitForSelector('[data-batch="'+batchId+'"]');
 assert.equal(await page.$('[data-dismiss-batch]'),null,'no batch dismissal while the same terminal shell remains');
 assert.equal((await api('/question-batches/'+batchId+'/dismiss',{})).ok,false,'batch dismissal requires actual terminal disappearance');
 snapshot(false);
 await navigate('run:pending');
 await page.waitForSelector(dismissSelector);
 await click(dismissSelector);
 await page.waitForSelector('[data-question-dismissal]');
 await click('[data-cancel-question-dismissal]');
 assert.equal(await page.$('[data-question-dismissal]'),null);
 await click(dismissSelector);
 await click('[data-confirm-question-dismissal="'+q.id+'"]');
 await page.waitForSelector('[data-question="'+q.id+'"][data-status="dismissed"]');
 assert.match(await page.$eval('[data-question="'+q.id+'"]',e=>e.innerText),/Answer: Yes/);
 await warned('pending','open_question');
 const batchDismiss='[data-dismiss-batch="'+batchId+'"]';await navigate('run:pending');await page.waitForSelector(batchDismiss);
 await click(batchDismiss);await page.waitForSelector('[data-batch-dismissal]');await click('[data-cancel-question-dismissal]');assert.equal(await page.$('[data-batch-dismissal]'),null);
 await click(batchDismiss);await click('[data-confirm-batch-dismissal="'+batchId+'"]');
 await page.waitForFunction(id=>D.questions.filter(q=>q.batch_id===id).every(q=>q.status==='dismissed'),{},batchId);
 assert.equal(await page.$(batchDismiss),null,'no control once the batch is closed');
 await stop();await start();await login();assert((await api('/questions')).questions.filter(q=>q.batch_id===batchId).every(q=>q.status==='dismissed'),'batch dismissal persists across restart');
 {const listed=await warned('pending','unfinished');assert(!listed.some(w=>['open_question','saved_answer'].includes(w.code)),'dismissed questions are not listed');assert((await archiveAll('pending')).ok);}
 await mcp('finished',{message:'Follow-up work'});assert.equal((await api('/run-summaries/v1')).runs.find(r=>r.id==='finished').completed_ms,null,'new progress clears completion');
 assert(!/agent (start|prompt|send-keys)|tab create/.test(readFileSync(log,'utf8')),'archive/restore executed native input');assert.deepEqual(errors,[]);
 // A cleared conversation in a Drover-owned pane is adopted in place (ADR 0006).
 {const inQueue=id=>page.evaluate(id=>queue().some(n=>JSON.stringify(n).includes('"'+id+'"')),id);
  assert((await rpc({op:'ask_question',run_id:'cleared',text:'Cleared run question?',choices:[]})).ok);
  await mcp('cleared',{message:'Cleared run finished',completed:true});await navigate('run:cleared');
  await page.waitForFunction(()=>queue().some(n=>JSON.stringify(n).includes('"cleared"')));
  clearedSession='sess-c2';snapshot();
  let old;for(let i=0;!(old=(await api('/runs/cleared/detail/v1')).run).replaced_by;i++){assert(i<150,'the cleared conversation is replaced');await pause(100);}
  assert(old.archived_ms,'the old run is archived');const next=(await api('/runs/'+old.replaced_by+'/detail/v1')).run;
  assert.equal(next.replaces,'cleared');assert.equal(next.workstream_id,'w2');assert.equal(next.agent_kind,'review');assert(next.adopted);assert.equal(next.agent_session,'sess-c2');assert.equal(next.source_request_id??null,null);
  assert.equal((await api('/questions')).questions.find(q=>q.run_id==='cleared').status,'waiting','the open question stays on the archived run');
  assert.equal(JSON.parse(readFileSync(stateFile(state),'utf8')).runs.find(r=>r.id==='cleared').source_request_id,'preserved-claim-cleared','the claim stays on the archived run');
  {const listed=(await api('/run-summaries/v1')).runs;assert.equal(listed.find(r=>r.id==='cleared').replaced_by,next.id,'the run list carries the link');assert.equal(listed.find(r=>r.id===next.id).replaces,'cleared');}
  await navigate('run:'+next.id);await page.waitForSelector('[data-focus="'+next.id+'"]');await page.waitForSelector('[data-replaces-run="cleared"]');
  assert.equal(await inQueue('cleared'),false,'the replaced run left the queue');assert.equal(await inQueue(next.id),false,'the new run starts with nothing to acknowledge');
  await navigate('run:cleared');await page.waitForSelector('[data-conversation-replaced="'+next.id+'"]');assert.match(await page.$eval('#detail',e=>e.innerText),/Conversation replaced by/);
  await mcp('cleared',{message:'Late report from the cleared conversation'});assert((await api('/runs/cleared/detail/v1')).run.archived_ms,'a late report does not restore the archived run');
  assert.equal((await api('/run-summaries/v1')).runs.filter(r=>r.id===next.id||r.id==='cleared').length,2,'repeated polls add no run');
  assert(!/pane close|agent (start|prompt|send-keys)/.test(readFileSync(log,'utf8')),'the replacement sent no input and closed no pane');
  assert((await api('/runs/cleared/restore',{})).ok);await navigate('run:cleared');await page.waitForSelector('[data-archive-run="cleared"]');
  assert.doesNotMatch(await page.$eval('[data-conversation-replaced]',e=>e.innerText),/archived/,'a restored run is not called archived');}
 // Dispatch one synthetic tracker ticket to prove real ticket links/claims survive.
 const checkout=join(dir,'checkout');mkdirSync(checkout);mkdirSync(join(checkout,'issues'));
 const ticketPath=join(checkout,'issues/01-demo.md'),mapPath=join(checkout,'map.md');
 writeFileSync(mapPath,'# Isolated lifecycle fixture\n\n## Decisions so far\n');writeFileSync(ticketPath,'# Synthetic archive task\nType: build\nStatus: open\n');
 await api('/projects/p/execution',{default_host:'local',checkouts:{local:checkout}});
 const registration=await api('/projects/p/maps',{host:'local',path:'map.md',workstream_id:'w'});assert(registration.ok,JSON.stringify(registration));
 writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'claude',agent_session:'ticket-session',agent_status:'idle'}]}));
 const preview=await api('/source-launches/preview',{request:{kind:'map',map_id:registration.map.id,ticket:1},options:{}});assert(preview.ok,JSON.stringify(preview));
 const launched=await api('/source-launches',{request_id:'lifecycle-ticket-demo',expected:preview.source_preview});assert(launched.ok,JSON.stringify(launched));const dispatched=launched.run.id;
 for(let i=0;;i++){const run=(await api('/run-summaries/v1')).runs.find(r=>r.id===dispatched);if(run.status==='running'&&run.launch_prompt_outcome==='submitted')break;assert(i<100,JSON.stringify(run));await pause(100);}
 await mcp(dispatched,{message:'Synthetic task finished',completed:true});
 const claim=readFileSync(ticketPath,'utf8'),mapText=readFileSync(mapPath,'utf8');assert.match(claim,/Status: claimed/);
 const source=(await api('/runs/'+dispatched+'/detail/v1')).run.source_preview;snapshot(false);
 assert((await archiveAll(dispatched)).ok);assert((await api('/runs/'+dispatched+'/restore',{})).ok);
 await navigate('run:'+dispatched);assert.match(await page.$eval('#detail',e=>e.innerText),/From map ticket 1/);
 assert.deepEqual((await api('/runs/'+dispatched+'/detail/v1')).run.source_preview,source);
 if(evidence)await page.screenshot({path:join(evidence,'restored-ticket.png'),fullPage:true});
 assert.equal(readFileSync(ticketPath,'utf8'),claim);assert.equal(readFileSync(mapPath,'utf8'),mapText);assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['run overflow menu','explicit MCP completion','completion with live pane/native approval','gone unfinished confirmation','outage','unknown launch','pending/saved questions','one-click archive','counted groups','desktop and phone','durable browser preferences','hub restart','artifact and ticket identity preservation','actual isolated map dispatch claim/link preservation','restore history','no native execution']}));
} finally {for(const b of bridges)b.kill();await browser?.close();await stop();rmSync(dir,{recursive:true,force:true});}
