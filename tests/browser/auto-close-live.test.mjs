// Opt-in actual owned Herdr/Claude auto-close. Fixture completion is synthetic; no model work prompt.
import puppeteer from 'puppeteer-core';
import {clickStable as activate} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync,chmodSync} from 'node:fs';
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
const cwd=process.env.DROVER_CONTROL_LIVE_CWD||root;
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Native controls'}],workstreams:[{id:'w',project_id:'p',name:'Owned native demo'}],runs:[]}));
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
let native,agent;
let hub,browser,page;
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session',session,'--herdr-bin',adapter,'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:process.env});for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});return {ok:r.ok,...await r.json()};},path,body);
const rpc=(op)=>new Promise((resolve,reject)=>{const socket=net.connect(hubSocket(state));let buffer='';socket.on('connect',()=>socket.write(JSON.stringify(op)+'\n'));socket.on('data',d=>{buffer+=d;if(buffer.includes('\n')){socket.end();resolve(JSON.parse(buffer.split('\n')[0]));}});socket.on('error',reject);});
const navigate=async id=>page.evaluate(async id=>{await refresh(true);go(id);},id);
const click=selector=>activate(page,selector);
try {
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));await login();page.on('dialog',d=>d.accept());
 const launched=await api('/workstreams/w/runs',{cwd,cli:'claude',agent_kind:'none',host:'local'});assert(launched.ok,JSON.stringify(launched));native=launched.run.id;
 let view;
 for(let i=0;i<300;i++){
  view=(await api('/runs/'+native+'/controls')).controls;
  const run=(await api('/runs/'+native+'/detail/v1')).run;
  assert(!run.awaiting_owner,'Native startup requests owner input; this demo never answers approvals');
  assert(run.status!=='failed',JSON.stringify(run));
  if(view.identity.process&&view.exit.enabled){agent=run;break;}
  assert(i<299,'No current foreground process-bound native proof: '+JSON.stringify(view));await pause(200);
 }
 assert.equal(view.identity.cli_version,'2.1.336 (Claude Code)');assert.equal(view.identity.process.pid,view.identity.process.group);
 const settings=(await api('/settings')).settings;const config=structuredClone(settings.stored);config.project_auto_close??={};config.project_auto_close.p=true;
 assert((await api('/settings',{revision:settings.revision,config})).ok);
 assert((await rpc({op:'report_status',run_id:native,message:'Synthetic completion for owned native auto-close acceptance',completed:true,completion_outcome:'succeeded'})).ok);
 let grace;
 for(let i=0;i<100;i++){const run=(await api('/runs/'+native+'/detail/v1')).run;if(run.auto_close.phase==='grace'){grace=run.auto_close;break;}assert(i<99,'No native auto-close grace: '+JSON.stringify(run.auto_close));await pause(100);}
 assert.equal(grace.deadline_ms-grace.started_ms,60000);assert.equal(grace.evaluation.identity.process.pid,view.identity.process.pid);
 await navigate('run:'+native);await page.waitForSelector('[data-auto-close-phase="grace"]');
 assert.match(await page.$eval('[data-auto-close]',e=>e.innerText),/Exit method:/);
 if(evidence)await page.screenshot({path:join(evidence,'native-auto-close-grace.png'),fullPage:true});
 const timed=process.argv.includes('--wait-grace');
 if(timed){await pause(Math.max(0,grace.deadline_ms-Date.now()-5000));const before=(await api('/runs/'+native+'/detail/v1')).run;assert.equal(before.control_actions.length,0,'No exit before the full native grace expires');assert(!before.exited_ms);}
 else await click('[data-auto-close-now="'+native+'"]');
 let closed;
 for(let i=0;i<300;i++){const controls=(await api('/runs/'+native+'/controls')).controls;const run=(await api('/runs/'+native+'/detail/v1')).run;if(run.auto_close.phase==='closed'){closed=run;assert(controls.exited_ms);assert.equal(controls.attempts.at(-1).outcome,'confirmed');break;}assert(i<299,'Native auto-close not confirmed: '+JSON.stringify(run.auto_close));await pause(100);}
 if(timed)assert(closed.control_actions[0].at_ms>=grace.deadline_ms,'Native automatic exit waits for the full grace');assert.equal(closed.id,native);assert.equal(closed.agent_session,agent.agent_session);assert(closed.completed_ms);assert(!closed.archived_ms);
 const phases=closed.auto_close.decisions.map(d=>d.phase);assert.equal(phases[0],'grace');assert(phases.includes('closing'));assert.equal(phases.at(-1),'closed');assert.equal(closed.control_actions.length,1,'Native exit input is never repeated');
 await navigate('run:'+native);await page.waitForSelector('[data-auto-close-phase="closed"]');await page.waitForFunction(id=>controlViews.get(id)?.exited_ms,{},native);assert.equal(await page.$('[data-control-still-running="'+native+'"]'),null);assert.equal(await page.$('[data-control-outcome="submitted"]'),null);
 if(evidence)await page.screenshot({path:join(evidence,'native-auto-close-confirmed.png'),fullPage:true});
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),cli:agent.cli,session,pane:agent.pane_id,checks:['actual native process-bound admission','synthetic completion explicitly declared','project opt-in',timed?'actual full sixty-second native grace':'explicit owner Close now (timed path not run)','verified native /exit through existing control intent','confirmed absence','same run/conversation history retained','no archive or claim changes'],timed:process.argv.includes('--wait-grace'),proof:view.identity.process,limitation:'Actual fresh Claude launch through test-only Herdr adapter adding --strict-mcp-config; completion is a declared fixture report, no model work prompt or general-profile parity claimed'}));
} catch(error) {console.log(await page?.evaluate(id=>({selection:sel,controls:controlViews.get(id),detail:document.querySelector('#detail')?.innerText}),native));throw error;} finally {await browser?.close();await stop();rmSync(dir,{recursive:true,force:true});}
