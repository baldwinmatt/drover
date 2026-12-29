// Opt-in actual owned Herdr/Claude auto-close of a disposable map-ticket run, across a binary replacement and hub restart.
// The ticket has no work: the agent is told only to reply, and the test itself reports completion and resolves it. macOS only, where Exit is measured.
import puppeteer from 'puppeteer-core';
import {clickStable as activate} from './actions.mjs';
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
const dir=mkdtempSync(join(realpathSync(tmpdir()),'d27-native-')),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const session=process.env.DROVER_CONTROL_LIVE_SESSION;
assert(session,'Pass an explicitly created owned test session');assert.equal(process.env.HERDR_ENV,'1');
// Use an already trusted checkout. The test never answers native trust/approval.
// The disposable map checkout is created below it, so it inherits that trust.
const checkout=mkdtempSync(join(process.env.DROVER_CONTROL_LIVE_CWD||root,'.auto-close-live-')),ticket=join(checkout,'issues/01-disposable.md');
mkdirSync(join(checkout,'issues'));writeFileSync(join(checkout,'map.md'),'# Disposable auto-close map\n\n## Decisions so far\n');
writeFileSync(ticket,'# Disposable auto-close ticket\nType: build\nStatus: open\n\n## Demo\nSynthetic ticket with no work.\n');
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Native controls',default_host:'local',checkouts:{local:checkout}}],workstreams:[{id:'w',project_id:'p',name:'Owned native demo'}],runs:[]}));
// The hub runs from its own copy so that the test can replace it, as an upgrade does.
const drover=join(dir,'drover');
const installDrover=()=>{copyFileSync(join(root,'target/debug/drover'),drover+'.new');chmodSync(drover+'.new',0o755);renameSync(drover+'.new',drover);};
installDrover();
// The owner may configure unrelated MCP subprocesses. Keep them out of this
// proof demo rather than weakening the production foreground uniqueness rule.
// This adapter forwards to actual Herdr and adds only Claude's verified startup
// isolation flag; production launch arguments and owner config are unchanged.
const herdr=execFileSync('which',['herdr'],{encoding:'utf8'}).trim(),adapter=join(dir,'herdr-isolated.py');
writeFileSync(adapter,`#!/usr/bin/env python3
import os,sys
args=sys.argv[1:]
if args[2:4]==['agent','start']:
 if '--' not in args: args.append('--')
 args.append('--strict-mcp-config')
os.execv(${JSON.stringify(herdr)},[${JSON.stringify(herdr)}]+args)
`);chmodSync(adapter,0o755);
let native;
let hub,browser,page;
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const start=async()=>{hub=spawn(drover,['hub','--state-dir',state,'--herdr-session',session,'--herdr-bin',adapter,'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:process.env});for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});return {ok:r.ok,...await r.json()};},path,body);
const rpc=(op)=>new Promise((resolve,reject)=>{const socket=net.connect(hubSocket(state));let buffer='';socket.on('connect',()=>socket.write(JSON.stringify(op)+'\n'));socket.on('data',d=>{buffer+=d;if(buffer.includes('\n')){socket.end();resolve(JSON.parse(buffer.split('\n')[0]));}});socket.on('error',reject);});
const navigate=async id=>page.evaluate(async id=>{await refresh(true);go(id);},id);
const click=selector=>activate(page,selector);
const detail=async()=>(await api('/runs/'+native+'/detail/v1')).run;
const controls=async()=>(await api('/runs/'+native+'/controls')).controls;
const until=async(what,read,done,tries=600)=>{let value;for(let i=0;i<tries;i++){value=await read();if(done(value))return value;await pause(200);}assert.fail(what+': '+JSON.stringify(value));};
const herdrCall=(...args)=>execFileSync(herdr,['--session',session,...args],{encoding:'utf8'});
const agentIdle=()=>until('Agent did not become idle',async()=>{const run=await detail();assert(!run.awaiting_owner,'Native startup requests owner input; this demo never answers approvals');assert(run.status!=='failed',JSON.stringify(run));return JSON.parse(herdrCall('api','snapshot')).result.snapshot.panes.find(p=>p.pane_id===run.pane_id)?.agent_status;},status=>status==='idle'||status==='done');
const exitProof=()=>until('No current foreground process-bound native proof',controls,view=>view.identity.process&&view.exit.enabled);
const gracePhase=()=>until('No native auto-close grace',async()=>(await detail()).auto_close,autoClose=>autoClose.phase==='grace');
try {
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));await login();page.on('dialog',d=>d.accept());
 const map=await api('/projects/p/maps',{host:'local',path:'map.md',workstream_id:'w'});assert(map.ok,JSON.stringify(map));
 const preview=await api('/source-launches/preview',{request:{kind:'map',map_id:map.map.id,ticket:1},options:{model:'haiku',prompt:'This is a disposable test ticket with no work. Reply with the single word READY and stop. Do not call any tool, edit any file, report status or resolve the ticket.'}});assert(preview.ok,JSON.stringify(preview));
 // Whether the authentication status asks the owner first depends on this machine; post() waits on that dialog when it does.
 const launched=await page.evaluate(async body=>{const answer=setInterval(()=>document.querySelector('[data-authentication-anyway]')?.click(),100);try{return await post('/source-launches',body);}finally{clearInterval(answer);}},{request_id:crypto.randomUUID(),expected:preview.source_preview});
 assert(launched.run,JSON.stringify(launched));native=launched.run.id;
 const view=await exitProof();await agentIdle();const agent=await detail();
 assert.match(view.identity.cli_version,/^2\.\d+\.\d+ \(Claude Code\)$/);assert.equal(view.identity.process.pid,view.identity.process.group);
 const settings=(await api('/settings')).settings;const config=structuredClone(settings.stored);config.project_auto_close??={};config.project_auto_close.p=true;
 assert((await api('/settings',{revision:settings.revision,config})).ok);
 assert((await rpc({op:'report_status',run_id:native,message:'Synthetic completion for owned native auto-close acceptance',completed:true,completion_outcome:'succeeded'})).ok);
 await until('An unresolved ticket must hold the run open',async()=>(await detail()).auto_close,autoClose=>autoClose.reason==='Ticket still open or claimed');
 writeFileSync(ticket,readFileSync(ticket,'utf8').replace(/^Status: .*$/m,'Status: resolved')+'\n## Answer\n\nSynthetic answer written by the test.\n');
 await gracePhase();

 await stop();installDrover();await start();await login();
 const stale=await until('A replaced binary must disable Exit',controls,view=>/\/mcp reconnect drover/.test(view.exit.reason));
 assert.equal(stale.exit.enabled,false);
 // The restart records its own cancellation first; the next evaluation names the missing proof.
 await until('A replaced binary must cancel the grace',async()=>(await detail()).auto_close,autoClose=>autoClose.phase==='not_closed'&&/\/mcp reconnect drover/.test(autoClose.reason));
 assert.equal((await detail()).control_actions.length,0,'No exit without a current proof');
 // What the disabled reason tells the owner to do, typed into the run's own pane. The dialog it opens is closed by Claude Code itself.
 await agentIdle();herdrCall('pane','run',agent.pane_id,'/mcp reconnect drover');
 await exitProof();await agentIdle();
 const grace=await gracePhase();
 assert.equal(grace.deadline_ms-grace.started_ms,60000);assert.equal(grace.evaluation.identity.process.pid,view.identity.process.pid);
 await navigate('run:'+native);await page.waitForSelector('[data-auto-close-phase="grace"]');
 assert.match(await page.$eval('[data-auto-close]',e=>e.innerText),/Exit method:/);
 if(evidence)await page.screenshot({path:join(evidence,'native-auto-close-grace.png'),fullPage:true});
 const timed=process.argv.includes('--wait-grace');
 if(timed){await pause(Math.max(0,grace.deadline_ms-Date.now()-5000));const before=await detail();assert.equal(before.control_actions.length,0,'No exit before the full native grace expires');assert(!before.exited_ms);}
 else await click('[data-auto-close-now="'+native+'"]');
 const closed=await until('Native auto-close not confirmed',detail,run=>run.auto_close.phase==='closed');
 const after=await controls();assert(after.exited_ms);assert.equal(after.attempts.at(-1).outcome,'confirmed');
 if(timed)assert(closed.control_actions[0].at_ms>=grace.deadline_ms,'Native automatic exit waits for the full grace');assert.equal(closed.id,native);assert.equal(closed.agent_session,agent.agent_session);assert(closed.completed_ms);assert(!closed.archived_ms);
 const phases=closed.auto_close.decisions.map(d=>d.phase);assert(phases.includes('grace'));assert(phases.includes('closing'));assert.equal(phases.at(-1),'closed');assert.equal(closed.control_actions.length,1,'Native exit input is never repeated');
 await navigate('run:'+native);await page.waitForSelector('[data-auto-close-phase="closed"]');await page.waitForFunction(id=>controlViews.get(id)?.exited_ms,{},native);assert.equal(await page.$('[data-control-still-running="'+native+'"]'),null);assert.equal(await page.$('[data-control-outcome="submitted"]'),null);
 if(evidence)await page.screenshot({path:join(evidence,'native-auto-close-confirmed.png'),fullPage:true});
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),cli:agent.cli,cli_version:view.identity.cli_version,session,pane:agent.pane_id,checks:['map ticket dispatched through the real source launch','actual native process-bound admission','synthetic completion explicitly declared','unresolved ticket held open','binary replacement and hub restart disabled Exit and cancelled the grace','/mcp reconnect drover restored Exit',timed?'actual full sixty-second native grace':'explicit owner Close now (timed path not run)','verified native /exit through existing control intent','confirmed absence','same run/conversation history retained'],timed,proof:view.identity.process,limitation:'Actual fresh Claude launch through test-only Herdr adapter adding --strict-mcp-config; completion and the ticket answer are declared fixtures; no general-profile parity claimed'}));
} catch(error) {console.log(await page?.evaluate(id=>({selection:sel,controls:controlViews.get(id),detail:document.querySelector('#detail')?.innerText}),native));throw error;} finally {await browser?.close();await stop();rmSync(dir,{recursive:true,force:true});rmSync(checkout,{recursive:true,force:true});}
