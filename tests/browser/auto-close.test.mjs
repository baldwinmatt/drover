import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Actual Chrome/hub/MCP and synthetic native PTY; controlled Herdr exercises auto-close policy, not upstream capability parity.
import puppeteer from 'puppeteer-core';
import {activate,clickStable} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync,chmodSync,copyFileSync,renameSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import os,{tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=mkdtempSync(join(realpathSync(tmpdir()),'d27-')),state=join(dir,'state'),panes=join(dir,'panes'),outage=join(dir,'outage'),log=join(dir,'calls');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const targets={off:['w1:p1','term_off'],keep:['w1:p2','term_keep'],close_now:['w1:p3','term_now'],timed:['w1:p4','term_timed'],late:['w1:p5','term_late'],replaced:['w1:p6','term_replaced'],uncertain:['w1:p7','term_uncertain'],restart:['w1:p8','term_restart'],disabled_override:['w1:p10','term_override'],late_at_send:['w1:p11','term_late_send']};
const snapshot=(status='idle',terminal)=>writeFileSync(panes,JSON.stringify({panes:Object.values(targets).filter((t,i,all)=>all.findIndex(x=>x[0]===t[0])===i).map(([pane_id,recorded])=>({pane_id,terminal_id:terminal??recorded,agent:'codex',agent_session:'sess-1',agent_status:status}))}));snapshot();
const setPane=pane=>{const live=JSON.parse(readFileSync(panes,'utf8'));live.panes=live.panes.filter(p=>p.pane_id!==pane.pane_id);live.panes.push(pane);writeFileSync(panes,JSON.stringify(live));};
const runs=Object.keys(targets).map((id,i)=>({id,workstream_id:id==='off'?'w_poff':id==='disabled_override'?'w_off':'w',cli:'codex',cwd:dir,status:'running',detail:'Fixture '+id,herdr_session:'demo',pane_id:targets[id][0],terminal_id:targets[id][1],agent_session:'sess-1',created_ms:i+1,adopted:id==='adopted'}));
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Auto-close'},{id:'p_off',name:'Default off'},{id:'p_arch',name:'Archived project'}],workstreams:[{id:'w_arch',project_id:'p_arch',name:'Archived project stream'},{id:'w_arch2',project_id:'p',name:'Archived stream'},{id:'w',project_id:'p',name:'Auto-close demo'},{id:'w_off',project_id:'p',name:'Explicit override off'},{id:'w_poff',project_id:'p_off',name:'Default project off'}],runs}));
const raceEnable=join(dir,'race-enable'),raceEntered=join(dir,'race-entered'),raceRelease=join(dir,'race-release');
const bin=join(dir,'bin'),lost=join(dir,'lost'),hold=join(dir,'hold'),wrapper=join(dir,'herdr.py');mkdirSync(bin);
writeFileSync(join(bin,'codex'),'#!/bin/sh\necho "codex-cli 0.173.0"\n');chmodSync(join(bin,'codex'),0o755);
writeFileSync(wrapper,`#!/usr/bin/env python3
import os,sys,json,subprocess,time
from pathlib import Path
args=sys.argv[1:]
if args[2:4]==['api','snapshot'] and Path(os.environ['AUTO_RACE_ENABLE']).exists():
 data=json.loads(Path(os.environ['AUTO_RACE_STATE']).read_text())
 if any(r['id']=='late_at_send' and any(a['outcome']=='sending' for a in r.get('control_actions',[])) for r in data['runs']):
  Path(os.environ['AUTO_RACE_ENTERED']).write_text('1')
  for _ in range(200):
   if Path(os.environ['AUTO_RACE_RELEASE']).exists(): break
   time.sleep(0.01)
result=subprocess.run([${JSON.stringify(join(root,'tests/fixtures/fake-herdr.sh'))}]+args)
if args[2:4] in [['agent','prompt'],['agent','send-keys']] and not Path(os.environ['CONTROL_HOLD']).exists():
 if Path(os.environ['CONTROL_LOST']).exists():
  Path(os.environ['FAKE_HERDR_OUTAGE']).write_text('down')
  sys.exit(1)
 data=json.loads(Path(os.environ['FAKE_HERDR_PANES']).read_text())
 target=next(p for p in data['panes'] if p['pane_id']==args[4])
 if args[2:4]==['agent','prompt'] and args[-1]=='/exit':
  target.pop('agent',None)
  target['agent_status']='unknown'
 else: target['agent_status']='idle'
 Path(os.environ['FAKE_HERDR_PANES']).write_text(json.dumps(data))
sys.exit(result.returncode)
`);chmodSync(wrapper,0o755);
let hub,browser,page;const bridges=[],nativeClients=[],hubs=[];
// Process groups are the cleanup unit. The hub and each native-client manager are spawned `detached`, so each leads its own group and a group kill reaches the Herdr stand-ins and bridges it spawned. The native fixture itself is NOT in its manager's group: the manager runs it under `pty.fork()`, which starts a new session, so its pid (printed by the manager) is recorded in `nativePids` and killed explicitly.
// A pid or group id is never signalled once its leader has exited, because the OS may then reuse it for an unrelated process. Two rules keep that true. (1) `track` registers a synchronous `exit` listener that kills the leader's group in the same tick the exit is reported, which is the only moment after exit that the group id is provably ours: POSIX does not reuse a process-group id while any member is alive, and if none is left the kill finds no group. (2) Everything later (`killAll`, from `finally` or a signal) kills only leaders whose `exitCode` and `signalCode` are still null, and a PTY fixture's pid is forgotten as soon as its manager exits.
const alive=child=>child.exitCode===null&&child.signalCode===null;
const kill=(pid,signal='SIGKILL')=>{try{process.kill(pid,signal);}catch{}};
const track=(child,list)=>{list.push(child);child.once('exit',()=>kill(-child.pid));return child;};
const fixtures=new Map();
// The fixture is the manager's own child, in a session of its own. If the manager dies first (SIGKILL, a crash) nothing reaps or signals it, so its `exit` listener kills the recorded pid, in the same tick the exit is reported. Bounds on pid reuse: pids are allocated sequentially, so reuse within milliseconds of the manager's death would need a full wrap, and the pid is killed only if `ps` still shows the fixture binary under it. Measured on macOS: a manager SIGKILLed with a SIGHUP-ignoring fixture still loses the fixture (the kernel hangs up the session), so this is belt and braces there; on Linux a fixture that ignores SIGHUP would otherwise survive.
const killFixture=pid=>{try{if(execFileSync('ps',['-o','command=','-p',String(pid)]).toString().includes(nativeBin))kill(pid);}catch{}};
let killedAll=false;
const killAll=()=>{if(killedAll)return;killedAll=true;for(const child of [...hubs,...nativeClients])if(alive(child))kill(-child.pid);for(const [manager,pid] of fixtures)if(alive(manager))kill(pid);};
// A detached group no longer receives the terminal's Ctrl-C, so a killed or interrupted runner must reap them itself, and report the signal as a shell does (128 + number).
process.on('exit',killAll);for(const signal of ['SIGINT','SIGTERM'])process.on(signal,()=>{killAll();process.exit(128+os.constants.signals[signal]);});
const leaderGone=(child,event,what)=>child.exitCode!==null||child.signalCode!==null?Promise.resolve():new Promise((resolve,reject)=>{const timer=setTimeout(()=>reject(Error('teardown: '+what+' did not exit within 10 s of SIGKILL')),10000);child.once(event,()=>{clearTimeout(timer);resolve();});});
// A real PTY, native parent and Unix MCP transport exercise process admission.
// The native client is explicitly synthetic; measured upstream evidence is separate.
const nativeBin=join(dir,'native');mkdirSync(nativeBin);
execFileSync('cc',['-Wall','-Wextra','-Werror',join(root,'tests/fixtures/native-mcp-client.c'),'-o',join(nativeBin,'codex')]);
const startNative=async(ids,pane='w1:p1')=>{
 const manager=spawn('python3',[join(root,'tests/fixtures/native-mcp-client.py'),join(nativeBin,'codex'),join(root,'target/debug/drover'),hubSocket(state),...ids],{detached:true,stdio:['ignore','pipe','inherit'],env:{...process.env,HERDR_PANE_ID:pane,D19_CONTROL_DIR:dir}});track(manager,nativeClients);
 return await new Promise((resolve,reject)=>{let line='';manager.on('error',reject);manager.stdout.on('data',chunk=>{line+=chunk;if(line.includes('\n')){const pid=JSON.parse(line.split('\n')[0]).pid;fixtures.set(manager,pid);manager.once('exit',()=>{fixtures.delete(manager);killFixture(pid);});resolve(pid);}});});
};
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',wrapper,'--listen',`127.0.0.1:${port}`],{detached:true,stdio:'ignore',env:{...process.env,PATH:bin+':'+process.env.PATH,CONTROL_LOST:lost,CONTROL_HOLD:hold,AUTO_RACE_ENABLE:raceEnable,AUTO_RACE_ENTERED:raceEntered,AUTO_RACE_RELEASE:raceRelease,AUTO_RACE_STATE:stateFile(state),FAKE_HERDR_PANES:panes,FAKE_HERDR_OUTAGE:outage,FAKE_HERDR_LOG:log}});track(hub,hubs);for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});return {ok:r.ok,...await r.json()};},path,body);
const archiveScope=async(kind,id)=>{const body={scope:{kind,id},archived:true};const first=await api('/scopes/lifecycle',body);return first.ok?first:api('/scopes/lifecycle',{...body,acknowledged:first.warnings.map(w=>w.key)});};
const rpc=(op)=>new Promise((resolve,reject)=>{const socket=net.connect(hubSocket(state));let buffer='';socket.on('connect',()=>socket.write(JSON.stringify(op)+'\n'));socket.on('data',d=>{buffer+=d;if(buffer.includes('\n')){socket.end();resolve(JSON.parse(buffer.split('\n')[0]));}});socket.on('error',reject);});
const mcp=(run,args)=>new Promise((resolve,reject)=>{const child=spawn(join(root,'target/debug/drover'),['mcp','--socket',hubSocket(state),'--run',run],{stdio:['pipe','pipe','inherit']});bridges.push(child);let buffer='';child.stdout.on('data',d=>{buffer+=d;if(buffer.includes('\n')){const response=JSON.parse(buffer.split('\n')[0]);child.kill();response.error||response.result?.isError?reject(Error(JSON.stringify(response))):resolve(response);}});child.on('error',reject);child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params:{name:'drover_report_status',arguments:args}})+'\n');});
const navigate=async id=>page.evaluate(async id=>{await refresh(true);go(id);},id);
const click=selector=>activate(page,selector);
try {
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(20000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));await login();page.on('dialog',d=>d.accept());
 const detail=async id=>(await api('/runs/'+id+'/detail/v1')).run;
 const until=async(read,what,timeoutMs=60000)=>{const end=Date.now()+timeoutMs;for(;;){const value=await read();if(value)return value;assert(Date.now()<end,'timed out waiting for '+what);await pause(50);}};
 const phase=(id,wanted)=>until(async()=>{const run=await detail(id);return run.auto_close?.phase===wanted&&run;},`${id} auto-close phase ${wanted}`);
 const complete=id=>mcp(id,{message:'Completed synthetic auto-close fixture',completed:true,completion_outcome:'succeeded'});
 const settings=(await api('/settings')).settings,config=structuredClone(settings.stored);config.project_auto_close??={};config.project_auto_close.p=true;config.workstream_auto_close??={};config.workstream_auto_close.w_off=false;assert((await api('/settings',{revision:settings.revision,config})).ok);
 {
  // R11 (synthetic fixture, real hub and Chrome): archived scopes are hidden from auto-close settings and keep their preference.
  const current=(await api('/settings')).settings,seeded=structuredClone(current.stored);seeded.project_auto_close.p_arch=true;seeded.workstream_auto_close.w_arch=false;seeded.workstream_auto_close.w_arch2=true;assert((await api('/settings',{revision:current.revision,config:seeded})).ok);
  assert((await archiveScope('project','p_arch')).ok);assert((await archiveScope('workstream','w_arch2')).ok);
  const openSettings=async()=>{await page.evaluate(async()=>{await refresh(true);go('settings:hub');});await page.waitForSelector('[data-settings-form]');};
  const listed=()=>page.$$eval('[data-key^="settings:auto-"]',e=>e.map(x=>x.dataset.key.slice(9)));
  await openSettings();let keys=await listed();
  assert(keys.includes('auto-project:p')&&keys.includes('auto-workstream:w'),'Active scopes stay configurable');
  assert(!keys.some(k=>/p_arch|w_arch/.test(k)),'Archived projects and workstreams are hidden: '+keys);
  assert(!(await page.$eval('[data-settings-form]',e=>/Archived project|Archived stream/.test(e.innerText))),'No archived scope names');
  await click('[data-settings-form] > button');await page.waitForFunction(r=>D.settings.revision>r,{},current.revision+1);
  let saved=(await api('/settings')).settings.stored;assert.equal(saved.project_auto_close.p_arch,true,'Hidden project preference preserved');assert.equal(saved.workstream_auto_close.w_arch,false);assert.equal(saved.workstream_auto_close.w_arch2,true,'Hidden workstream preference preserved');assert.equal(saved.project_auto_close.p,true);
  assert((await api('/scopes/lifecycle',{scope:{kind:'project',id:'p_arch'},archived:false,anyway:true})).ok);assert((await api('/scopes/lifecycle',{scope:{kind:'workstream',id:'w_arch2'},archived:false,anyway:true})).ok);
  await openSettings();keys=await listed();assert(keys.includes('auto-project:p_arch')&&keys.includes('auto-workstream:w_arch')&&keys.includes('auto-workstream:w_arch2'),'Restored scopes configurable again');
  const value=key=>page.$eval(`[data-key="settings:${key}"]`,e=>e.value);
  assert.equal(await value('auto-project:p_arch'),'true');assert.equal(await value('auto-workstream:w_arch'),'false');assert.equal(await value('auto-workstream:w_arch2'),'true','Restored scopes show prior preference');
 }
 const exitCalls=()=>existsSync(log)?readFileSync(log,'utf8').split('\n').filter(line=>line.includes('agent prompt')&&line.includes('/exit')):[];
 // Auto-close applies only to map-ticket runs, so the seeded runs are given a real map-ticket source:
// register a map whose ticket 1 is resolved with an Answer, then copy its source preview onto each run.
 const checkout=join(dir,'checkout');mkdirSync(checkout);mkdirSync(join(checkout,'issues'));writeFileSync(join(checkout,'map.md'),'# Auto-close source fixture\n');
 const shared=join(checkout,'issues/01-shared.md');writeFileSync(shared,'# Shared ticket\nType: build\nStatus: open\n');
 const ticket=join(checkout,'issues/02-fixture.md');writeFileSync(ticket,'# Synthetic source task\nType: build\nStatus: open\n');
 assert((await api('/projects/p/execution',{default_host:'local',checkouts:{local:checkout}})).ok);const registration=await api('/projects/p/maps',{host:'local',path:'map.md',workstream_id:'w'});assert(registration.ok,JSON.stringify(registration));
 const sharedPreview=await api('/source-launches/preview',{request:{kind:'map',map_id:registration.map.id,ticket:1},options:{cli:'codex'}});assert(sharedPreview.ok,JSON.stringify(sharedPreview));
 writeFileSync(shared,'# Shared ticket\nType: build\nStatus: resolved\n\n## Answer\nSynthetic shared result.\n');
 await stop();{const file=stateFile(state),data=JSON.parse(readFileSync(file,'utf8'));for(const r of data.runs)r.source_preview=sharedPreview.source_preview;writeFileSync(file,JSON.stringify(data));}
 await start();await login();
 for(const [id,[pane]] of Object.entries(targets))await startNative([id],pane);
 await complete('off');await complete('disabled_override');for(const id of ['off','disabled_override'])await until(async()=>/off/.test((await detail(id)).auto_close.reason),id+' evaluated as off');assert.equal(exitCalls().length,0);
 if(process.platform!=='darwin'){
  await complete('close_now');const run=await until(async()=>{const run=await detail('close_now');return run.auto_close.evaluation&&run;},'close_now evaluated');assert.equal(run.auto_close.phase,'not_closed');assert.match(run.auto_close.reason,/operating system|verified/i);assert.equal(exitCalls().length,0);assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',platform:process.platform,checks:['off/default overrides','unmeasured native method stays not closed','no native input'],limitation:'No macOS positive method parity claimed on this OS'}));
 } else {
  const attested=id=>until(async()=>{const view=(await api('/runs/'+id+'/controls')).controls;return view.identity.process&&view.exit.enabled&&view;},id+' attested with Exit enabled');
  await attested('keep');
  const blockedOutcome=async(message,outcome)=>{
   await mcp('keep',{message,completed:true,...(outcome?{completion_outcome:outcome}:{})});
   await until(async()=>{const run=await detail('keep');return run.auto_close.phase==='not_closed'&&run.auto_close.evaluation?.rules.some(r=>r.name==='completion_result'&&!r.passed);},'completion_result rule to fail');
   assert.equal(exitCalls().length,0,'Failed, blocked and unverified outcomes never dispatch Exit');
  };
  for(const [message,outcome] of [['The task failed: required tests are red','failed'],['Implementation finished; required tests failed','blocked']]){
   await blockedOutcome(message,outcome);await navigate('run:keep');await page.waitForSelector(`[data-completion-outcome="${outcome}"]`);
   assert(await page.evaluate(()=>runNeedsAttention(runOf('keep'))&&!finishedRun(runOf('keep'))&&needs().some(n=>n.id==='t:keep'&&n.kind==='reported')),'Explicit completed failure remains active and uses existing attention admission');
  }
  assert((await api('/workstreams/w/priority',{priority:'later'})).ok);await navigate('run:keep');assert(await page.evaluate(()=>allNeeds().some(n=>n.id==='t:keep')&&!needs().some(n=>n.id==='t:keep')),'Below-next priority hides reported outcome using existing admission');
  assert((await api('/workstreams/w/priority',{priority:'next'})).ok);
  for(const message of ['The task failed: required tests are red','Implementation finished; required tests failed','Finished'])await blockedOutcome(message);
  await blockedOutcome('Finished with outcome unknown','unknown');
  await complete('keep');const beforeFailure=await phase('keep','grace');await blockedOutcome('Required tests failed after completion','failed');assert(!(await api('/runs/keep/auto-close/close-now',{expected_started_ms:beforeFailure.auto_close.started_ms})).ok,'Explicit failure revokes existing grace');await complete('keep');const priorProgress=await phase('keep','grace');await mcp('keep',{message:'More required work started',completed:false});await phase('keep','not_closed');const progressed=await detail('keep');assert.equal(progressed.completion_outcome,null);assert.equal(progressed.completion_identity,null);assert(!(await api('/runs/keep/auto-close/close-now',{expected_started_ms:priorProgress.auto_close.started_ms})).ok,'New progress revokes old success');
  await complete('keep');let kept=await phase('keep','grace');assert.equal(kept.auto_close.deadline_ms-kept.auto_close.started_ms,60000);
  await navigate('run:keep');await page.waitForSelector('[data-auto-close-phase="grace"]');assert.match(await page.$eval('[data-auto-close]',e=>e.innerText),/Exit method:/);if(evidence)await page.screenshot({path:join(evidence,'auto-close-grace.png'),fullPage:true});await click('[data-auto-close-keep="keep"]');await phase('keep','kept_open');assert.equal(exitCalls().length,0);
  // Drover archives a run itself about a second after a verified Exit, so `archived_ms` is only asserted once that has happened.
  await complete('close_now');const now=await phase('close_now','grace');await navigate('run:close_now');await page.waitForSelector('[data-auto-close-now="close_now"]:not(:disabled)');await click('[data-auto-close-now="close_now"]');const closed=await phase('close_now','closed');assert(closed.exited_ms);await navigate('run:close_now');await page.waitForFunction(()=>controlViews.get('close_now')?.exited_ms);assert.equal(await page.$$eval('[data-control-still-running="close_now"]',e=>e.length),0,'Closed auto-close invalidates stale manual controls');assert.equal(closed.id,'close_now');assert.equal(closed.agent_session,'sess-1');assert.equal(closed.control_actions.length,1);assert.equal(exitCalls().length,1);assert(!(await api('/runs/close_now/auto-close/close-now',{expected_started_ms:now.auto_close.started_ms})).ok);assert.equal(exitCalls().length,1,'Duplicate owner confirmation never resends');await until(async()=>(await detail('close_now')).archived_ms,'the exited run to be archived');
  await complete('late');const late=await phase('late','grace');const q=await rpc({op:'ask_question',run_id:'late',text:'Synthetic late owner follow-up?',choices:[]});assert(q.ok);await phase('late','not_closed');assert(!(await api('/runs/late/auto-close/close-now',{expected_started_ms:late.auto_close.started_ms})).ok);assert.equal(exitCalls().length,1,'Late question cancels close');
  await complete('late_at_send');await phase('late_at_send','grace');writeFileSync(raceEnable,'1');await navigate('run:late_at_send');await page.waitForSelector('[data-auto-close-now="late_at_send"]');const beforeRace=exitCalls().length;await click('[data-auto-close-now="late_at_send"]');
  await until(()=>existsSync(raceEntered),'the final native snapshot held after durable Exit intent');const racedQuestion=await rpc({op:'ask_question',run_id:'late_at_send',text:'Synthetic question arriving after Exit intent?',choices:[]});assert(racedQuestion.ok);writeFileSync(raceRelease,'1');rmSync(raceEnable);const raced=await phase('late_at_send','not_closed');assert.equal(raced.control_actions.at(-1).outcome,'not_sent');assert.equal(raced.auto_close.decisions.findLast(d=>d.phase==='not_closed').evaluation.rules.find(r=>r.name==='questions').passed,false,'Not-sent decision records the final failed question rule');assert.equal(exitCalls().length,beforeRace,'Latest question is checked after final snapshot and before input');
  await complete('replaced');const replaced=await phase('replaced','grace');setPane({pane_id:targets.replaced[0],terminal_id:'replacement',agent:'codex',agent_session:'sess-1',agent_status:'idle'});await phase('replaced','not_closed');assert(!(await api('/runs/replaced/auto-close/close-now',{expected_started_ms:replaced.auto_close.started_ms})).ok);assert.equal(exitCalls().length,1,'Replacement never receives input');
  // Real source registration/dispatch exercises fresh Markdown evidence and leaves claims/files untouched.
  setPane({pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'codex',agent_session:'map-native',agent_status:'idle'});
  const preview=await api('/source-launches/preview',{request:{kind:'map',map_id:registration.map.id,ticket:2},options:{cli:'codex'}});assert(preview.ok,JSON.stringify(preview));const launched=await api('/source-launches',{request_id:'auto-close-source',expected:preview.source_preview});assert(launched.ok,JSON.stringify(launched));const dispatched=launched.run.id;
  await until(async()=>{const run=await detail(dispatched);return run.status==='running'&&run.launch_prompt_outcome==='submitted';},'the dispatched run to be running with its prompt submitted');await startNative([dispatched],'w1:p9');await attested(dispatched);await complete(dispatched);
  await until(async()=>(await detail(dispatched)).auto_close.reason.includes('Ticket still'),'the unresolved ticket to be named');assert.equal(exitCalls().length,1,'Claimed unresolved source stays open');
  const claim=readFileSync(ticket,'utf8');writeFileSync(ticket,claim.replace('Status: claimed','Status: resolved')+'\n## Answer\nSynthetic verified result.\n');let sourceGrace=await phase(dispatched,'grace');assert(sourceGrace.auto_close.evaluation.ticket.content_hash.startsWith('sha256:'));
  writeFileSync(ticket,readFileSync(ticket,'utf8').replace('Synthetic verified result.','Changed verified result.'));await until(async()=>(await detail(dispatched)).auto_close.decisions.some(d=>d.reason.includes('cancelled')),'the changed source to cancel the grace');assert(!(await api('/runs/'+dispatched+'/auto-close/close-now',{expected_started_ms:sourceGrace.auto_close.started_ms})).ok,'Changed source rejects stale close');
  sourceGrace=await phase(dispatched,'grace');assert(sourceGrace.auto_close.started_ms!==sourceGrace.auto_close.decisions.find(d=>d.phase==='grace').at_ms,'Changed source starts a full new grace');
  writeFileSync(ticket,readFileSync(ticket,'utf8').replace('Status: resolved','Status: resolved\nReview before close: yes'));const reviewBlocked=await phase(dispatched,'not_closed');assert.equal(reviewBlocked.auto_close.evaluation.rules.find(r=>r.name==='ticket_review').passed,false);assert.equal(exitCalls().length,1,'Required review excludes auto-close');writeFileSync(ticket,readFileSync(ticket,'utf8').replace('Review before close: yes\n',''));sourceGrace=await phase(dispatched,'grace');
  const sourceBytesAfterOwnerEdits=readFileSync(ticket,'utf8');renameSync(ticket,ticket+'.offline');await phase(dispatched,'not_closed');assert(!(await api('/runs/'+dispatched+'/auto-close/close-now',{expected_started_ms:sourceGrace.auto_close.started_ms})).ok);assert.equal(exitCalls().length,1,'Unavailable source cancels closing, no fallback');
  // Lost native transport reply is sticky across poll and hub restart.
  await complete('uncertain');await phase('uncertain','grace');writeFileSync(lost,'1');await navigate('run:uncertain');await page.waitForSelector('[data-auto-close-now="uncertain"]');await click('[data-auto-close-now="uncertain"]');await phase('uncertain','uncertain');const uncertainCalls=exitCalls().length,herdrCalls=()=>readFileSync(log,'utf8').split('\n').length,callsBefore=herdrCalls();rmSync(lost);rmSync(outage);await until(()=>herdrCalls()>callsBefore+2,'the hub to poll Herdr again after the outage');assert.equal(exitCalls().length,uncertainCalls);
  await complete('restart');const beforeRestart=await phase('restart','grace');const restartedAt=Date.now();await stop();await start();await login();const afterRestart=await phase('restart','grace');assert(afterRestart.auto_close.started_ms>=restartedAt);assert.equal(afterRestart.auto_close.deadline_ms-afterRestart.auto_close.started_ms,60000);assert(afterRestart.auto_close.decisions.some(d=>d.reason.includes('hub restart')));assert.equal((await detail('keep')).auto_close.phase,'kept_open');assert.equal((await detail('uncertain')).auto_close.phase,'uncertain');assert.equal(exitCalls().length,uncertainCalls,'Restart never repeats uncertain Exit');
  await navigate('run:restart');await page.waitForSelector('[data-auto-close-keep="restart"]');await click('[data-auto-close-keep="restart"]');await phase('restart','kept_open');assert(!(await api('/runs/restart/auto-close/close-now',{expected_started_ms:beforeRestart.auto_close.started_ms})).ok);
  await complete('timed');const timed=await phase('timed','grace'),beforeTimed=exitCalls().length;if(process.argv.includes('--timed')){await pause(Math.max(0,timed.auto_close.deadline_ms-Date.now()-5000));assert.equal(exitCalls().length,beforeTimed,'No automatic Exit before the full grace');}else{assert.equal(exitCalls().length,beforeTimed);await navigate('run:timed');await page.waitForSelector('[data-auto-close-now=\"timed\"]');await click('[data-auto-close-now=\"timed\"]');}const automatic=await phase('timed','closed');assert.equal(automatic.control_actions.length,1);if(process.argv.includes('--timed'))assert(automatic.control_actions[0].at_ms>=timed.auto_close.deadline_ms,'Automatic input waits for the full recorded grace');assert.equal(exitCalls().length,beforeTimed+1);assert.equal(readFileSync(ticket+'.offline','utf8'),sourceBytesAfterOwnerEdits,'Auto-close never releases or rewrites the source claim or bytes');assert.match(sourceBytesAfterOwnerEdits,/Drover claim:/);
  await page.setViewport({width:390,height:844});await navigate('run:uncertain');await page.waitForSelector('[data-auto-close-phase="uncertain"]');if(evidence)await page.screenshot({path:join(evidence,'auto-close-phone.png'),fullPage:true});assert.deepEqual(errors,[]);
  console.log(JSON.stringify({result:'passed',browser:await browser.version(),mode:'Controlled Herdr + actual Chrome/Unix MCP/native PTY fixture (not upstream capability proof)',timed:process.argv.includes('--timed'),checks:['explicit success attestation and legacy unknown refusal','non-prefix failed/blocked completed reports remain needs-attention','existing priority admission for reported outcomes','progress cancels attested success','closed controls cache refresh','default/project/workstream opt-in',process.argv.includes('--timed')?'actual sixty-second timed grace':'grace deadline and explicit Close now (timed path not run)','visible native Exit method','durable Keep open','explicit Close now','immutable duplicate confirmation','late question','question after durable Exit intent before input','pane replacement','fresh resolved Answer/hash','source change/new full grace','required review','source outage','restart cancellation/new full grace','lost reply no repeat','identity/history/claims/files retained','phone']}));
 }
} finally {
 // Kill every group first and fail loudly, not hang, if a leader will not die; then remove the directory. `browser.close()` cannot skip the kills.
 const leaders=[...hubs,...nativeClients];const gone=leaders.map(child=>leaderGone(child,'exit','pid '+child.pid));
 killAll();
 for(const child of bridges){if(child.exitCode===null&&child.signalCode===null)child.kill();}
 try{await browser?.close();}finally{await Promise.all(gone);}
 // The hub, its Herdr stand-ins, the native managers and fixtures were all killed above, so nothing can still write into the directory. The `ENOTEMPTY` this guards against was seen once in lane A and not reproduced since; the fix is reasoned, not shown red.
 rmSync(dir,{recursive:true,force:true});
}
