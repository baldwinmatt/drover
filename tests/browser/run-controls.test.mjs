import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real hub, MCP and Chrome; controlled Herdr snapshots exercise lifecycle safety.
import puppeteer from 'puppeteer-core';
import {activate,clickStable,openRunMenu} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync,chmodSync,copyFileSync,renameSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=mkdtempSync(join(realpathSync(tmpdir()),'d19-')),state=join(dir,'state'),panes=join(dir,'panes'),outage=join(dir,'outage'),log=join(dir,'calls');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const targets={normal:['w1:p1','term_a'],adopted:['w1:p1','term_a'],lost:['w1:p2','term_lost'],delayed:['w1:p2','term_lost'],approval:['w1:p3','term_approval'],exec:['w1:p4','term_exec'],natural:['w1:p5','term_natural'],lost_interrupt:['w1:p6','term_interrupt'],unverified:['w1:p7','term_unverified']};
const snapshot=(status='idle',terminal,only,conversation)=>writeFileSync(panes,JSON.stringify({panes:Object.values(targets).filter((t,i,all)=>all.findIndex(x=>x[0]===t[0])===i).map(([pane_id,recorded])=>{const changed=!only||pane_id===only;return {pane_id,terminal_id:(changed?terminal:undefined)??recorded,agent:'codex',agent_session:(changed?conversation:undefined)??'sess-1',agent_status:status};})}));snapshot();
const setPane=pane=>{const live=JSON.parse(readFileSync(panes,'utf8'));live.panes=live.panes.filter(p=>p.pane_id!==pane.pane_id);live.panes.push(pane);writeFileSync(panes,JSON.stringify(live));};
const runs=Object.keys(targets).map((id,i)=>({id,workstream_id:'w',cli:'codex',cwd:dir,status:'running',detail:'Fixture '+id,herdr_session:'demo',pane_id:targets[id][0],terminal_id:targets[id][1],agent_session:'sess-1',created_ms:i+1,adopted:id==='adopted',source_request_id:'preserved-claim-'+id}));
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Controls'}],workstreams:[{id:'w',project_id:'p',name:'Controls demo'}],runs}));
const bin=join(dir,'bin'),lost=join(dir,'lost'),hold=join(dir,'hold'),wrapper=join(dir,'herdr.py');mkdirSync(bin);
writeFileSync(join(bin,'codex'),'#!/bin/sh\necho "codex-cli 0.173.0"\n');chmodSync(join(bin,'codex'),0o755);
writeFileSync(wrapper,`#!/usr/bin/env python3
import os,sys,json,subprocess
from pathlib import Path
args=sys.argv[1:]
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
let hub,browser,page;const bridges=[],nativeClients=[];
// A real PTY, native parent and Unix MCP transport exercise process admission.
// The native client is explicitly synthetic; measured upstream evidence is separate.
const nativeBin=join(dir,'native');mkdirSync(nativeBin);
execFileSync('cc',['-Wall','-Wextra','-Werror',join(root,'tests/fixtures/native-mcp-client.c'),'-o',join(nativeBin,'codex')]);
const startNative=async(ids,pane='w1:p1',extraEnv={})=>{
 const manager=spawn('python3',[join(root,'tests/fixtures/native-mcp-client.py'),join(nativeBin,'codex'),join(root,'target/debug/drover'),hubSocket(state),...ids],{stdio:['ignore','pipe','inherit'],env:{...process.env,HERDR_PANE_ID:pane,D19_CONTROL_DIR:dir,...extraEnv}});nativeClients.push(manager);
 return await new Promise((resolve,reject)=>{let line='';manager.on('error',reject);manager.stdout.on('data',chunk=>{line+=chunk;if(line.includes('\n'))resolve(JSON.parse(line.split('\n')[0]).pid);});});
};
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',wrapper,'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,PATH:bin+':'+process.env.PATH,CONTROL_LOST:lost,CONTROL_HOLD:hold,FAKE_HERDR_PANES:panes,FAKE_HERDR_OUTAGE:outage,FAKE_HERDR_LOG:log}});for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});return {ok:r.ok,...await r.json()};},path,body);
const rpc=(op)=>new Promise((resolve,reject)=>{const socket=net.connect(hubSocket(state));let buffer='';socket.on('connect',()=>socket.write(JSON.stringify(op)+'\n'));socket.on('data',d=>{buffer+=d;if(buffer.includes('\n')){socket.end();resolve(JSON.parse(buffer.split('\n')[0]));}});socket.on('error',reject);});
const mcp=(run,args)=>new Promise((resolve,reject)=>{const child=spawn(join(root,'target/debug/drover'),['mcp','--socket',hubSocket(state),'--run',run],{stdio:['pipe','pipe','inherit']});bridges.push(child);let buffer='';child.stdout.on('data',d=>{buffer+=d;if(buffer.includes('\n')){const response=JSON.parse(buffer.split('\n')[0]);child.kill();response.error||response.result?.isError?reject(Error(JSON.stringify(response))):resolve(response);}});child.on('error',reject);child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params:{name:'drover_report_status',arguments:args}})+'\n');});
const navigate=async id=>page.evaluate(async id=>{await refresh(true);go(id);},id);
const click=selector=>activate(page,selector);
try {
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(20000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));await login();const dialogs=[];page.on('dialog',d=>{dialogs.push(d.message());d.accept();});
 const controls=id=>api('/runs/'+id+'/controls');
 // An exit needs two consecutive absent observations from the background monitor; reads never record one.
 const exitedSummary=async id=>{let r;for(let i=0;i<150;i++){r=(await api('/runs/'+id+'/summary/v1')).run;if(r.exited_ms)break;await pause(100);}return r;};
 const exitedControls=async id=>{let v;for(let i=0;i<150;i++){v=await controls(id);if(v.controls.exited_ms)break;await pause(100);}return v;};
 const send=(id,request_id,action,expected)=>api('/runs/'+id+'/controls',{request_id,action,expected});
 if(process.platform!=='darwin'){
  const before=(await controls('normal')).controls;assert(!before.exit.enabled);assert.match(before.exit.reason,/operating system/);
  await startNative(['normal']);await pause(2200);const after=(await controls('normal')).controls;
  assert(!after.identity.process,'matching native metadata cannot authorize an unmeasured host OS');assert(!after.exit.enabled);assert(!after.interrupt.enabled);
  assert(!(await send('normal','unmeasured-os','exit',after.identity)).ok);assert(!existsSync(log)||!readFileSync(log,'utf8').includes('agent prompt'),'unmeasured OS sends no native input');
  assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',platform:process.platform,checks:['unmeasured operating system disabled despite real MCP/PTY metadata','no caller platform override or native input'],limitation:'macOS positive native methods are not claimed on this host'}));
 } else {
 await mcp('natural',{message:'Synthetic task completed before natural CLI exit',completed:true});
 setPane({pane_id:'w1:p5',terminal_id:'term_natural',agent_status:'unknown'});
 const natural=await exitedSummary('natural');assert(natural.exited_ms,'ordinary summary records natural exit without opening controls');assert.equal(natural.verification.state,'gone');assert.equal(JSON.parse(readFileSync(stateFile(state),'utf8')).runs.find(r=>r.id==='natural').exited_ms,natural.exited_ms);
  let view=(await controls('normal')).controls;assert(!view.exit.enabled,'tested executable on hub PATH cannot authorize an unverified running process');assert.match(view.exit.reason,/version.*verif/i);
 await mcp('normal',{message:'Version codex-cli 0.173.0'});snapshot();assert(!(await controls('normal')).controls.exit.enabled,'arbitrary tool text is not version proof');
 await startNative(['normal','adopted']);const nativePid=await startNative(['lost','delayed'],'w1:p2');await startNative(['approval'],'w1:p3');await startNative(['lost_interrupt'],'w1:p6');
 // A CLI whose major version is not trusted (Codex 1.x; the table trusts 0.x, any minor or patch).
 await startNative(['unverified'],'w1:p7',{D19_CLIENT_VERSION:'1.2.3'});
 {let reason='';for(let i=0;i<100&&!/1\.2\.3/.test(reason);i++){await pause(100);reason=(await controls('unverified')).controls.exit.reason;}
  const u=(await controls('unverified')).controls;
  assert(!u.exit.enabled&&!u.interrupt.enabled,'an untrusted major version enables nothing');
  assert.match(u.exit.reason,/reported version 1\.2\.3/,'names the reported version');assert.match(u.exit.reason,/trusts Codex 0\.x/,'names the trusted major version');
  assert.match(u.exit.reason,/Open the pane/,'remedy: open the pane');assert.match(u.exit.reason,/Archive the run/,'remedy: archive');assert.doesNotMatch(u.exit.reason,/acceptance run/,'no acceptance run is asked of the owner');
  assert(!u.identity.process,'no process proof is bound for an unverified version');
  assert(!(await send('unverified','unverified-exit','exit',u.identity)).ok,'Exit is refused');
  await navigate('run:unverified');
  await page.waitForSelector('[data-exit-reason]');
  const header=await page.$eval('[data-exit-reason]',e=>({text:e.innerText,insideControls:!!e.closest('[data-native-controls]'),beforeControls:!!(document.querySelector('[data-native-controls]')?e.compareDocumentPosition(document.querySelector('[data-native-controls]'))&Node.DOCUMENT_POSITION_FOLLOWING:true)}));
  const off=await page.$$eval('[data-controls-off]',els=>els.map(e=>e.innerText));assert.equal(off.length,1,'one line says controls are off');assert.match(off[0],/^Some controls are off: /);
  assert.equal(off[0].split('Exit is off:').length-1,1,'the Exit reason appears once');assert.equal(off[0].split('Interrupt is off:').length-1,1,'a distinct Interrupt reason is kept');
  const note=await page.evaluate(()=>({same:disabledControlsNote({interrupt:{enabled:false,reason:'Open the pane.'},exit:{enabled:false,reason:'Open the pane.'}}),mixed:disabledControlsNote({interrupt:{enabled:true},exit:{enabled:false,reason:'Busy.'}}),none:disabledControlsNote({interrupt:{enabled:true},exit:{enabled:true}})}));
  assert.equal(note.same.split('Open the pane.').length-1,1,'identical reasons are said once');assert.match(note.mixed,/Some controls are off: Busy\./);assert.equal(note.none,'');
  assert.equal(await page.$eval('[data-native-controls]',e=>e.querySelectorAll('button[data-control-run]:disabled').length),2,'both buttons disabled without per-button paragraphs');
  assert(!header.insideControls,'the reason is on the run header, not only inside Conversation controls');assert(header.beforeControls,'the header reason comes before the controls panel');
  assert.match(header.text,/Exit is off: Codex reported version 1\.2\.3/);
  assert(!existsSync(log)||!readFileSync(log,'utf8').includes('term_unverified'),'nothing was sent to the unverified run');
  await navigate('run:normal');}
 const attested=async id=>{for(let i=0;i<100;i++){const v=(await controls(id)).controls;if(v.identity.process)return v;await pause(100);}assert.fail('no process-bound proof for '+id);};
 view=await attested('normal');assert(view.exit.enabled,JSON.stringify(view));assert(!view.interrupt.enabled);
 assert(!(await controls('adopted')).controls.exit.enabled,'adopted conversations have no launch-bound proof');
 assert(!(await controls('delayed')).controls.exit.enabled,'no handshake stays disabled');
 snapshot('blocked');assert(!(await controls('normal')).controls.exit.enabled,'native approval blocks exit');
 snapshot('working');view=(await controls('normal')).controls;assert(!view.exit.enabled,'mid-turn exit blocked');assert(view.interrupt.enabled);
 let result=await send('normal','interrupt-once','interrupt',view.identity);assert(result.ok,JSON.stringify(result));assert.equal(result.controls.attempts[0].outcome,'confirmed');
 const calls=()=>readFileSync(log,'utf8').split('\n').filter(x=>/agent (prompt|send-keys)/.test(x));assert.equal(calls().length,1);
 assert((await send('normal','interrupt-once','interrupt',view.identity)).ok);assert.equal(calls().length,1,'duplicate never repeats');
 assert(!(await send('normal','interrupt-once','exit',view.identity)).ok,'immutable action');
 view=(await controls('normal')).controls;snapshot('idle','term_reused','w1:p1','sess-reused');assert(!(await send('normal','replaced','exit',view.identity)).ok);assert.equal(calls().length,1,'replacement never receives input');snapshot();
 const q=await rpc({op:'ask_question',run_id:'normal',text:'Owner choice remains?',choices:[]});assert(q.ok);
 writeFileSync(hold,'1');await navigate('run:normal');await page.waitForSelector('[data-control-run="normal"][data-action="exit"]:not(:disabled)');await click('[data-control-run="normal"][data-action="exit"]');
 await page.waitForFunction(()=>controlViews.get('normal')?.attempts.some(a=>a.action==='exit'&&a.outcome==='submitted'));rmSync(hold);setPane({pane_id:'w1:p1',terminal_id:'term_a',agent_status:'unknown'});await page.waitForSelector('[data-control-action="exit"][data-control-outcome="confirmed"]');assert.match(dialogs.at(-1),/waits up to 30 seconds for a verified exit, then closes its pane and archives/);await page.waitForSelector('[data-exit-closure="closed"]');assert.match(await page.$eval('[data-exit-closure]',e=>e.innerText),/Pane closed after a verified Exit.*Not archived: .*questions/);assert.match(readFileSync(log,'utf8'),/pane close w1:p1/);for(let i=0;i<100;i++){if((await controls('normal')).controls.exited_ms)break;await pause(50);}
 assert((await exitedControls('normal')).controls.exited_ms);assert.equal((await api('/questions')).questions.find(x=>x.id===q.question.id).status,'waiting');assert.match(await page.$eval('#detail',e=>e.innerText),/Agent exited/);
 await api('/questions/'+q.question.id+'/answer',{answer:'Retained while exited'});assert(!(await rpc({op:'wait_answer',run_id:'normal',question_id:q.question.id,wait_ms:0})).ok);assert(!(await rpc({op:'ack_delivery',run_id:'normal',question_id:q.question.id})).ok);assert.equal((await api('/questions')).questions.find(x=>x.id===q.question.id).status,'answer_saved');
 const data=JSON.parse(readFileSync(stateFile(state),'utf8'));assert.equal(data.runs.find(r=>r.id==='normal').source_request_id,'preserved-claim-normal');
 // Lost interrupt receipt + restart + verified absence must release cleanup
 // without claiming interrupt delivery or repeating input.
 snapshot('working');writeFileSync(lost,'1');const interrupted=(await controls('lost_interrupt')).controls;assert(interrupted.interrupt.enabled,JSON.stringify(interrupted));
 result=await send('lost_interrupt','interrupt-lost-ack','interrupt',interrupted.identity);assert(result.ok,JSON.stringify(result));assert.equal(result.controls.attempts[0].outcome,'uncertain');const interruptCalls=calls().length;
 rmSync(lost);rmSync(outage);await stop();await start();await login();
 snapshot('idle','replacement','w1:p6');let interruptSummary=(await api('/runs/lost_interrupt/summary/v1')).run;assert(interruptSummary.control_unsettled,'reused terminal cannot reconcile lost interrupt');assert(!interruptSummary.exited_ms);assert(!(await api('/runs/lost_interrupt/archive',{anyway:true})).ok);
 setPane({pane_id:'w1:p6',terminal_id:'term_interrupt',agent_status:'unknown'});interruptSummary=await exitedSummary('lost_interrupt');assert(interruptSummary.exited_ms);assert(!interruptSummary.control_unsettled);assert.equal(interruptSummary.last_control.outcome,'uncertain');assert(interruptSummary.last_control.observed_absent_ms);assert.match(interruptSummary.last_control.detail,/delivery remains unconfirmed/);assert.equal(calls().length,interruptCalls);
 assert((await send('lost_interrupt','interrupt-lost-ack','interrupt',interrupted.identity)).ok,'duplicate retrieves absent observation without resending');assert.equal(calls().length,interruptCalls);
 await navigate('run:lost_interrupt');await page.waitForSelector('[data-control-action="interrupt"][data-control-outcome="uncertain"]');assert.equal(await page.$('[data-control-still-running="lost_interrupt"]'),null,'exited observation offers no impossible still-running confirmation');await page.waitForSelector('[data-archive-run="lost_interrupt"]');await openRunMenu(page);await clickStable(page,'[data-archive-run="lost_interrupt"]');await page.waitForFunction(()=>D.runs.find(r=>r.id==='lost_interrupt')?.archived_ms);
 const interruptDelete=await api('/deletions/preview',{target:{kind:'run',id:'lost_interrupt'}});assert(interruptDelete.ok,JSON.stringify(interruptDelete));assert((await api('/deletions',{expected:interruptDelete.deletion_preview,confirmation:interruptDelete.deletion_preview.confirmation})).ok,'absence-reconciled uncertain interrupt no longer permanently blocks deletion');assert.equal(calls().length,interruptCalls);
 // A restarted hub needs a fresh process-bound handshake for this still-live native.
 snapshot();writeFileSync(lost,'1');view=await attested('lost');result=await send('lost','lost-once','exit',view.identity);assert(result.ok,JSON.stringify({result,view}));assert.equal(result.controls.attempts[0].outcome,'uncertain');const n=calls().length;
 rmSync(lost);rmSync(outage);view=(await controls('lost')).controls;assert(!view.exit.enabled,'uncertain blocks another action');assert((await send('lost','lost-once','exit',view.identity)).ok);assert.equal(calls().length,n);
 await stop();await start();await login();await attested('lost');view=(await controls('lost')).controls;assert.equal(view.attempts[0].outcome,'uncertain');assert(!view.exit.enabled);assert.equal(calls().length,n,'restart never resends');
 await mcp('lost',{message:'Synthetic task reports completion while exit delivery remains uncertain',completed:true});await navigate('ws:w');await page.waitForSelector('#detail [data-run="lost"]');assert(await page.evaluate(()=>D.runs.find(r=>r.id==='lost').control_unsettled),'completed uncertain control remains active before Finished is expanded');
 result=await api('/runs/lost/controls/still-running',{request_id:'lost-once',expected:view.identity});assert(result.ok);assert(result.controls.attempts[0].owner_confirmed_running_ms);assert.equal(result.controls.attempts[0].outcome,'uncertain','acknowledgement never invents delivery');assert(result.controls.exit.enabled);
 assert((await send('lost','lost-once','exit',view.identity)).ok);assert.equal(calls().length,n,'even reconciled request never resends');
 // Native requests survive natural disappearance and are cleared only by a
 // verified continuing idle conversation or a record-only owner dismissal.
 snapshot('blocked');await api('/runs/approval/summary/v1');assert(JSON.parse(readFileSync(stateFile(state),'utf8')).runs.find(r=>r.id==='approval').native_approval_pending);
 snapshot('idle');await api('/runs/approval/summary/v1');assert(!JSON.parse(readFileSync(stateFile(state),'utf8')).runs.find(r=>r.id==='approval').native_approval_pending,'verified continuing idle clears resolved approval');
 snapshot('blocked');await controls('approval');
 // Another conversation too: the same one under a new terminal is a restored terminal, which the monitor follows.
 snapshot('idle','term_replaced','w1:p3','sess-replaced');view=(await controls('approval')).controls;assert(!view.exited_ms);assert(JSON.parse(readFileSync(stateFile(state),'utf8')).runs.find(r=>r.id==='approval').native_approval_pending,'unknown identity cannot clear marker');
 setPane({pane_id:'w1:p3',terminal_id:'term_approval',agent_status:'unknown'});view=(await exitedControls('approval')).controls;assert(view.exited_ms);assert(view.exited_approval_pending);assert(!(await api('/runs/approval/archive',{anyway:true})).ok);
 assert(!(await api('/runs/approval/exited-approval/dismiss',{expected_exited_ms:view.exited_ms+1})).ok,'dismissal bound to exited observation');
 const beforeDismiss=calls().length;await navigate('run:approval');await page.waitForSelector('[data-dismiss-exited-approval="approval"]');await click('[data-dismiss-exited-approval="approval"]');await page.waitForFunction(()=>!controlViews.get('approval')?.exited_approval_pending);assert.equal(calls().length,beforeDismiss,'record dismissal sends no native input');setPane({pane_id:'w1:p3',terminal_id:'term_reused',agent_status:'unknown'});await navigate('run:approval');{const listed=await api('/runs/approval/archive',{});assert.equal(listed.ok,false,'a reused shell is never archived without confirmation');assert(listed.warnings.some(w=>['pane_identity_unclear','live_pane'].includes(w.code)),'the reused shell is listed: '+JSON.stringify(listed.warnings));}
 setPane({pane_id:'w1:p3',terminal_id:'term_approval',agent_status:'unknown'});await navigate('run:approval');await page.waitForSelector('[data-archive-run="approval"]');await openRunMenu(page);await clickStable(page,'[data-archive-run="approval"]');await page.waitForFunction(()=>D.runs.find(r=>r.id==='approval')?.archived_ms);assert.equal(calls().length,beforeDismiss,'UI archive leaves native shell untouched');
 const deletion=(await api('/deletions/preview',{target:{kind:'run',id:'approval'}}));assert(deletion.ok,JSON.stringify(deletion));assert((await api('/deletions',{expected:deletion.deletion_preview,confirmation:deletion.deletion_preview.confirmation})).ok,'settled exited shell permits native-verified deletion');
 await pause(2200);await assert.rejects(mcp('approval',{message:'late deleted report'}));assert(!JSON.parse(readFileSync(stateFile(state),'utf8')).runs.some(r=>r.id==='approval'),'late MCP metadata/report cannot recreate deleted run');assert.equal(calls().length,beforeDismiss);

 // Real source dispatch proves the authoritative claim survives exit and the
 // attention reminder clears only after a refreshed resolution.
 const checkout=join(dir,'checkout');mkdirSync(checkout);mkdirSync(join(checkout,'issues'));
 const ticketPath=join(checkout,'issues/01-demo.md');writeFileSync(join(checkout,'map.md'),'# Control source fixture\n\n## Decisions so far\n');writeFileSync(ticketPath,'# Synthetic control task\nType: build\nStatus: open\n');
 assert((await api('/projects/p/execution',{default_host:'local',checkouts:{local:checkout}})).ok);
 const registration=await api('/projects/p/maps',{host:'local',path:'map.md',workstream_id:'w'});assert(registration.ok,JSON.stringify(registration));
 setPane({pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'codex',agent_session:'map-native',agent_status:'idle'});
 const sourcePreview=await api('/source-launches/preview',{request:{kind:'map',map_id:registration.map.id,ticket:1},options:{cli:'codex'}});assert(sourcePreview.ok,JSON.stringify(sourcePreview));
 const launched=await api('/source-launches',{request_id:'control-map-dispatch',expected:sourcePreview.source_preview});assert(launched.ok,JSON.stringify(launched));const dispatched=launched.run.id;
 for(let i=0;i<100;i++){const run=(await api('/runs/'+dispatched+'/detail/v1')).run;if(run.status==='running'&&run.launch_prompt_outcome==='submitted')break;assert(i<99,JSON.stringify(run));await pause(100);}
 const claim=readFileSync(ticketPath,'utf8');assert.match(claim,/Status: claimed/);
 await mcp(dispatched,{message:'Synthetic dispatched task reports done; source claim remains owned',completed:true});
 setPane({pane_id:'w1:p9',terminal_id:'term_new',agent_status:'unknown'});
 const naturallyExited=await exitedSummary(dispatched);assert(naturallyExited.exited_ms,'ordinary summary observes dispatched natural exit');assert(naturallyExited.exit_claim_attention,'claimed source immediately needs attention');assert.equal(naturallyExited.control_unsettled,false);assert.equal(naturallyExited.last_control,null);
 await navigate('ws:w');await page.waitForSelector('#detail [data-run="'+dispatched+'"]');assert(await page.evaluate(id=>allNeeds().some(n=>n.id==='control:'+id),dispatched),'natural exited claim is active/attention before any control sheet is opened');

 assert((await controls(dispatched)).controls.claimed_work);await navigate('run:'+dispatched);await page.waitForFunction(id=>allNeeds().some(n=>n.id==='control:'+id),{},dispatched);assert.equal(readFileSync(ticketPath,'utf8'),claim);
 writeFileSync(ticketPath,claim.replace('Status: claimed','Status: resolved')+'\n## Answer\nSynthetic completion recorded after exit.\n');assert((await api('/maps/'+registration.map.id+'/refresh',{})).ok);
 assert(!(await controls(dispatched)).controls.claimed_work);await navigate('run:'+dispatched);assert(!(await page.evaluate(id=>allNeeds().some(n=>n.id==='control:'+id),dispatched)),'resolved ticket clears exit reminder');
 // Old native process stays alive while a different foreground process takes
 // the same terminal. Neither hub PATH nor a delayed old initialize authorizes it.
 snapshot();process.kill(nativePid,'SIGUSR1');for(let i=0;i<100&&!existsSync(join(dir,'replacement.pid'));i++)await pause(50);assert(existsSync(join(dir,'replacement.pid')));process.kill(nativePid,0);
 assert(!(await controls('lost')).controls.exit.enabled,'background old proof cannot authorize current replacement');
 const beforeLate=calls().length;process.kill(nativePid,'SIGUSR2');await pause(2500);assert(!(await controls('delayed')).controls.exit.enabled,'delayed old handshake cannot authorize replacement');assert.equal(calls().length,beforeLate);
 // A separate current native is attested before its own same-path exec.
 const execPid=await startNative(['exec'],'w1:p4');const beforeExec=await attested('exec');
 // Atomic path replacement preserves the old running image until exec. The
 // same PID/start/path after exec cannot inherit that image's initialized version.
 copyFileSync(join(nativeBin,'codex'),join(nativeBin,'codex-next'));renameSync(join(nativeBin,'codex-next'),join(nativeBin,'codex'));process.kill(execPid,'SIGALRM');await pause(500);process.kill(execPid,0);
 const afterExec=(await controls('exec')).controls;assert(!afterExec.exit.enabled,'same PID/start/path replacement image cannot inherit old proof');assert(!afterExec.identity.process);assert(beforeExec.identity.process.pid===execPid);


 await navigate('run:lost');await page.waitForSelector('[data-native-controls]');if(evidence)await page.screenshot({path:join(evidence,'controls-desktop.png'),fullPage:true});await page.setViewport({width:390,height:844});await navigate('run:normal');await page.waitForSelector('[data-native-controls]');if(evidence)await page.screenshot({path:join(evidence,'controls-phone.png'),fullPage:true});
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['idle working and approval guards','interrupt confirmation','immutable request and duplicate suppression','pane replacement','native exit UI','pending question retention','claim identity preservation','lost reply','restart','explicit same-conversation reconciliation','no repeated uncertain input','phone controls','natural exit persisted by ordinary summary without controls','completed uncertain exit stays above Finished','lost interrupt ACK plus restart and bound absence preserves uncertainty and permits cleanup without resend','completed naturally exited claimed map stays active and needs attention','PATH/tool-text proof refusal','adopted and missing handshake refusal','actual Unix-peer and PTY process proof','same PID/path executable-image replacement refusal','still-live background old CLI and delayed initialization refusal']}));
 }
} finally {for(const manager of nativeClients){if(manager.exitCode===null){const done=new Promise(r=>manager.once('exit',r));manager.kill();await done;}}for(const b of bridges)b.kill();await browser?.close();await stop();rmSync(dir,{recursive:true,force:true});}
