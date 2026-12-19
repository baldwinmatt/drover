import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real hub, MCP and Chrome; controlled Herdr snapshots exercise lifecycle safety.
import puppeteer from 'puppeteer-core';
import {activate} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {spawn,spawnSync,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket,readRegistry,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=mkdtempSync(join(realpathSync(tmpdir()),'d17-')),state=join(dir,'state'),panes=join(dir,'panes'),outage=join(dir,'outage'),log=join(dir,'calls');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const snapshot=(live=true,status='blocked',keepPending=false)=>writeFileSync(panes,JSON.stringify({panes:[...(live?[{pane_id:'w1:p1',terminal_id:'term_a',agent:'claude',agent_session:'sess-1',agent_status:status}]:[]),...(live||keepPending?[{pane_id:'w1:p2',terminal_id:'term_pending',agent:'claude',agent_session:'sess-pending',agent_status:status}]:[])]}));snapshot();
const runs=['finished','unfinished','unknown','pending'].map((id,i)=>({id,workstream_id:'w',cli:'claude',cwd:dir,status:id==='unknown'?'unknown':'running',detail:'Fixture '+id,herdr_session:'demo',pane_id:id==='pending'?'w1:p2':'w1:p1',terminal_id:id==='pending'?'term_pending':'term_a',agent_session:id==='pending'?'sess-pending':'sess-1',created_ms:i+1,source_request_id:'preserved-claim-'+id}));
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Lifecycle'}],workstreams:[{id:'w',project_id:'p',name:'Run archive demo'}],runs}));
let hub,browser,page,liveServer;const bridges=[];
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_PANES:panes,FAKE_HERDR_OUTAGE:outage,FAKE_HERDR_LOG:log}});for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});return {ok:r.ok,...await r.json()};},path,body);
const rpc=(op)=>new Promise((resolve,reject)=>{const socket=net.connect(hubSocket(state));let buffer='';socket.on('connect',()=>socket.write(JSON.stringify(op)+'\n'));socket.on('data',d=>{buffer+=d;if(buffer.includes('\n')){socket.end();resolve(JSON.parse(buffer.split('\n')[0]));}});socket.on('error',reject);});
const mcp=(run,args)=>new Promise((resolve,reject)=>{const child=spawn(join(root,'target/debug/drover'),['mcp','--socket',hubSocket(state),'--run',run],{stdio:['pipe','pipe','inherit']});bridges.push(child);let buffer='';child.stdout.on('data',d=>{buffer+=d;if(buffer.includes('\n')){const response=JSON.parse(buffer.split('\n')[0]);child.kill();response.error||response.result?.isError?reject(Error(JSON.stringify(response))):resolve(response);}});child.on('error',reject);child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params:{name:'drover_report_status',arguments:args}})+'\n');});
const navigate=async id=>page.evaluate(async id=>{await refresh(true);go(id);},id);
const click=selector=>activate(page,selector);
try {
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(10000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));await login();
 page.on('dialog',d=>d.accept());
 // Archive lists warnings and changes nothing until the owner confirms the whole list in the same action.
 const lifecycle=(kind,id,archived=true)=>api('/scopes/lifecycle',{scope:{kind,id},archived});
 const lifecycleAll=async(kind,id)=>{const first=await lifecycle(kind,id);return first.ok?first:api('/scopes/lifecycle',{scope:{kind,id},archived:true,acknowledged:first.warnings.map(w=>w.key)});};
 const warnsOf=(r,run,code)=>{assert.equal(r.ok,false,'needs confirmation');assert((r.warnings??[]).some(w=>w.run_id===run&&w.code===code),run+' lists '+code+': '+JSON.stringify(r.warnings??r));};
 warnsOf(await lifecycle('project','p'),'finished','live_pane');
 assert.equal(readRegistry(state).projects[0].archive??null,null,'nothing archived before confirmation');
 // Resolve the native requests in the same pinned conversations before exit.
 // Unresolved requests intentionally survive disappearance in ticket 19.
 snapshot(true,'idle');await api('/run-summaries/v1');assert.equal(JSON.parse(readFileSync(stateFile(state),'utf8')).runs.some(r=>r.native_approval_pending),false,'same-conversation idle durably resolves descendant native requests before disappearance');
 // Keep the pending run's actual pinned conversation working until delivery;
 // an absent/exited agent cannot truthfully acknowledge a saved answer.
 snapshot(false,'working',true);
 warnsOf(await lifecycle('project','p'),'unknown','launch_unproven');
 // Make unknown outcome explicitly reconciled in a fresh isolated fixture.
 await stop();let data=JSON.parse(readFileSync(stateFile(state),'utf8'));data.runs.find(r=>r.id==='unknown').status='running';writeFileSync(stateFile(state),JSON.stringify(data));await start();await login();
 const q=await rpc({op:'ask_question',run_id:'pending',text:'Owner?',choices:[]});assert(q.ok);
 warnsOf(await lifecycle('project','p'),'pending','open_question');
 await api('/questions/'+q.question.id+'/answer',{answer:'Yes'});
 warnsOf(await lifecycle('project','p'),'pending','saved_answer');
 assert((await rpc({op:'ack_delivery',run_id:'pending',question_id:q.question.id})).ok);
 snapshot(false); // Delivery was acknowledged while live; now observe actual absence.

 {const first=await api('/runs/finished/archive',{});assert((first.ok?first:await api('/runs/finished/archive',{acknowledged:first.warnings.map(w=>w.key)})).ok);}
 const oldClaim=(await api('/runs/unfinished/detail/v1')).run.source_request_id;
 await navigate('ws:w');await click('[data-scope-lifecycle="w"]');await page.waitForFunction(()=>D.workstreams.find(w=>w.id==='w').archive);
 assert.equal(await page.$eval('[data-launch] button',e=>e.matches(':disabled')),true);
 assert.equal((await api('/workstreams/w/runs',{cli:'claude',cwd:dir})).ok,false,'direct launch refused');
 assert.equal((await api('/workstreams/w/adopt',{pane_id:'w1:p1'})).ok,false);
 assert.equal((await api('/runs/unfinished/restore',{})).ok,false,'child restore under archived parent');
 assert.equal((await rpc({op:'ask_question',run_id:'unfinished',text:'Late ask',choices:[]})).ok,false,'late asks cannot become hidden pending work');
 assert.equal(await page.$('.desktop-tree [data-sel="ws:w"]'),null,'archived hidden from rail');
 await click('[data-include-archived]');await page.evaluate(()=>{open.add('p');render();});await page.waitForSelector('.desktop-tree [data-sel="ws:w"]');
 const nested=readRegistry(state).workstreams[0].archive;
 // Prior independently archived workstream must survive a project archive/restore.
 const newWs=(await api('/projects/p/workstreams',{name:'Other'})).workstream;assert(newWs);
 assert((await lifecycleAll('project','p')).ok);
 assert.equal((await lifecycle('workstream','w',false)).ok,false);
 await navigate('proj:p');await page.waitForSelector('[data-scope-lifecycle="p"][data-archived="false"]');
 if(evidence)await page.screenshot({path:join(evidence,'project-archived.png'),fullPage:true});
 await stop();await start();await login();
 assert((await lifecycle('project','p',false)).ok);
 data=JSON.parse(readFileSync(stateFile(state),'utf8'));{const owned=readRegistry(state);assert.deepEqual(owned.workstreams.find(w=>w.id==='w').archive,nested);assert.equal(owned.workstreams.find(w=>w.id===newWs.id).archive??null,null);}
 assert(data.runs.every(r=>r.archived_ms));
 await navigate('ws:w');await click('[data-scope-lifecycle="w"]');await page.waitForFunction(()=>!D.workstreams.find(w=>w.id==='w').archive);
 data=JSON.parse(readFileSync(stateFile(state),'utf8'));assert(data.runs.find(r=>r.id==='finished').archived_ms,'individual archive retained');assert(!data.runs.find(r=>r.id==='unfinished').archived_ms);
 assert.equal((await api('/runs/unfinished/detail/v1')).run.source_request_id,oldClaim);
 assert(!/agent (start|prompt|send-keys)|tab create/.test(readFileSync(log,'utf8')),'lifecycle never executes native input');
 await page.setViewport({width:390,height:844});await navigate('proj:p');assert(await page.$('[data-scope-lifecycle="p"]'));if(evidence)await page.screenshot({path:join(evidence,'scope-phone.png'),fullPage:true});
 // Dispatch an actual synthetic tracker ticket and retain its exact source claim.
 const checkout=join(dir,'checkout');mkdirSync(join(checkout,'issues'),{recursive:true});
 const ticketPath=join(checkout,'issues/01-demo.md'),mapPath=join(checkout,'map.md');
 writeFileSync(mapPath,'# Isolated scope fixture\n\n## Decisions so far\n');
 writeFileSync(ticketPath,'# Synthetic task\nType: build\nStatus: open\n');
 writeFileSync(join(checkout,'issues/02-owner.md'),'# Owner choice\nType: grilling\nStatus: open\nOwner decision: yes\n');
 writeFileSync(join(checkout,'issues/03-ready.md'),'# Ready task\nType: build\nStatus: open\n');
 assert((await api('/projects/p/execution',{default_host:'local',checkouts:{local:checkout}})).ok);
 const registered=await api('/projects/p/maps',{host:'local',path:'map.md',workstream_id:'w'});assert(registered.ok,JSON.stringify(registered));
 writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'claude',agent_session:'scope-session',agent_status:'idle'}]}));
 const preview=await api('/source-launches/preview',{request:{kind:'map',map_id:registered.map.id,ticket:1},options:{}});assert(preview.ok,JSON.stringify(preview));
 const launch=await api('/source-launches',{request_id:'scope-ticket-demo',expected:preview.source_preview});assert(launch.ok,JSON.stringify(launch));
 for(let i=0;;i++){const run=(await api('/run-summaries/v1')).runs.find(r=>r.id===launch.run.id);if(run.status==='running'&&run.launch_prompt_outcome==='submitted')break;assert(i<100,JSON.stringify(run));await pause(100);}
 await mcp(launch.run.id,{message:'Synthetic task completed',completed:true});snapshot(false);
 const claim=readFileSync(ticketPath,'utf8'),mapText=readFileSync(mapPath,'utf8');assert.match(claim,/Status: claimed/);
 const nativeCalls=()=>readFileSync(log,'utf8').split('\n').filter(line=>/agent (start|prompt|send-keys)|tab create/.test(line));
 const nativeBefore=nativeCalls();
 assert((await lifecycleAll('project','p')).ok);
 const refused=await api('/source-launches/preview',{request:{kind:'map',map_id:registered.map.id,ticket:3},options:{}});assert.equal(refused.ok,false);assert.match(refused.error,/Restore.*archived/i);
 await navigate('proj:p');assert.equal(await page.evaluate(()=>allNeeds().some(n=>n.kind==='map')),false,'archived maps leave attention');
 assert((await lifecycle('project','p',false)).ok);
 await navigate('proj:p');assert(await page.evaluate(()=>allNeeds().some(n=>n.kind==='map')),'restore recomputes map eligibility');
 assert.equal(readFileSync(ticketPath,'utf8'),claim);assert.equal(readFileSync(mapPath,'utf8'),mapText);
 assert.deepEqual(nativeCalls(),nativeBefore,'cascade and restore send no native input');
 if(process.env.DROVER_LIVE_HERDR_SESSION) {
  assert.equal(process.env.HERDR_ENV,'1','live Herdr demo requires Herdr environment');
  const session=process.env.DROVER_LIVE_HERDR_SESSION;
  const env={...process.env};delete env.HERDR_SOCKET_PATH;delete env.HERDR_SESSION;delete env.HERDR_MACHINE;
  const existing=spawnSync('herdr',['--session',session,'pane','list'],{env,encoding:'utf8',timeout:10000,stdio:['ignore','pipe','pipe']});
  assert(existing.status!==0&&/server_not_running/.test(existing.stderr),'live demo requires a new, unused Herdr session');
  const herdr=(...args)=>JSON.parse(execFileSync('herdr',['--session',session,...args],{env,encoding:'utf8',timeout:10000}));
  await stop();
  liveServer=spawn('herdr',['--session',session,'server'],{env,stdio:'ignore'});
  let created;for(let i=0;i<100;i++){try{created=herdr('workspace','create','--cwd',dir,'--label','isolated-archive-demo','--no-focus');break;}catch{assert.equal(liveServer.exitCode,null,'owned Herdr server exited during startup');await pause(100);}}
  assert(created?.result?.root_pane,JSON.stringify(created));
  const live=created.result.root_pane,tab=created.result.tab;
  writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'live-p',name:'Real Herdr lifecycle'}],workstreams:[{id:'live-w',project_id:'live-p',name:'Isolated live demo'}],runs:[{id:'live-r',workstream_id:'live-w',cli:'codex',cwd:dir,status:'running',detail:'Synthetic record bound to actual shell pane; no CLI capability assertion',herdr_session:session,pane_id:live.pane_id,terminal_id:live.terminal_id,created_ms:1}]}));
  const startLive=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session',session,'--listen',`127.0.0.1:${port}`],{env,stdio:'ignore'});for(let i=0;i<100;i++){try{if((await fetch(`http://127.0.0.1:${port}/api/session`)).ok)return;}catch{}await pause(100);}throw Error('live hub startup timeout');};
  await startLive();await login();
  assert.equal((await lifecycle('project','live-p')).ok,false,'actual shell pane cannot prove agent absence');
  herdr('tab','close',tab.tab_id);
  assert((await lifecycleAll('project','live-p')).ok,'fresh real Herdr absence permits archive');
  await navigate('proj:live-p');await page.waitForSelector('[data-scope-lifecycle="live-p"][data-archived="false"]');
  if(evidence)await page.screenshot({path:join(evidence,'real-herdr-archive.png'),fullPage:true});
  assert((await lifecycle('project','live-p',false)).ok);
  const result=JSON.parse(readFileSync(stateFile(state),'utf8'));assert(!result.runs[0].archived_ms);assert(!readRegistry(state).projects[0].archive);
  console.log(JSON.stringify({live:'passed',session,herdr:execFileSync('herdr',['--version'],{encoding:'utf8'}).trim(),pane:live.pane_id,checks:['actual pane identity refusal','fresh native absence','project cascade','browser rendering','restore'],limitation:'No agent native-control capability asserted'}));
 }
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['live and unknown descendants','pending and saved questions','nested archive provenance','archive/restore UI','launch/adoption refusal','child restore refusal','default rail and Include archived','restart','actual dispatched Markdown claim preservation','project map attention suppression/restoration','no pane input','phone']}));
} catch(error) {console.error('Lifecycle demo failure:',error);throw error;} finally {for(const b of bridges)b.kill();await browser?.close();await stop();if(liveServer?.exitCode===null&&liveServer.signalCode===null){try{execFileSync('herdr',['--session',process.env.DROVER_LIVE_HERDR_SESSION,'server','stop'],{stdio:'ignore',timeout:10000});}finally{await Promise.race([new Promise(r=>liveServer.once('exit',r)),pause(3000)]);if(liveServer.exitCode===null&&liveServer.signalCode===null)liveServer.kill('SIGKILL');}}rmSync(dir,{recursive:true,force:true,maxRetries:10,retryDelay:100});}
