import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Default: UI-only synthetic ownership fixture on a real hub/Chrome.
// --native-service: explicit opt-in actual manager, never run by npm test.
import puppeteer from 'puppeteer-core';
import {spawn,spawnSync,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {uninstallSuccessfulService} from './service-cleanup.mjs';
import {tierPath,authTokenPath,seedConfig,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const binary=process.env.DROVER_BINARY||join(root,'target/debug/drover');
const native=process.argv.includes('--native-service'),live=process.argv.includes('--live-herdr');
assert(!native||process.env.DROVER_NATIVE_SERVICE_TEST==='1','native service install requires explicit opt-in');
assert(!live||native,'live Herdr is part of the native service demo');
assert(!native||live,'native manager demo requires actual independently owned Herdr');
const selectedState=process.env.DROVER_SERVICE_TEST_STATE;
if(selectedState){assert(selectedState.startsWith('/')&&selectedState.split('/').at(-1).startsWith("dv24-'$web-"));mkdirSync(selectedState,{mode:0o700});}
const state=selectedState?realpathSync(selectedState):mkdtempSync(join(realpathSync(tmpdir()),"dv24-'$web-"));
const nativeEvidence=native?(process.env.DROVER_SERVICE_NATIVE_EVIDENCE||join(realpathSync(tmpdir()),'dv24-service-evidence-web-'+Date.now())):null;
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const session='drover-service24-'+Date.now(),env={...process.env};
for(const key of Object.keys(env))if(['HERDR_SESSION','HERDR_SOCKET_PATH','HERDR_MACHINE'].includes(key)||key.startsWith('FAKE_HERDR_'))delete env[key];
const herdr=process.env.HERDR_BINARY||'herdr';
seedConfig(state,{restart:{listen:'127.0.0.1:0',herdr_bin:live?herdr:join(root,'tests/fixtures/fake-herdr.sh'),herdr_session:session}});
writeFileSync(join(state,'fixture-owner'),'original synthetic browser service fixture\n',{mode:0o600});
const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));
const service=action=>JSON.parse(execFileSync(binary,['service',action,'--state-dir',state],{env,encoding:'utf8',timeout:45000}));
const mint=()=>execFileSync(binary,['open','--state-dir',state,'--no-browser'],{env,encoding:'utf8',timeout:40000}).split('\n').find(line=>line.startsWith('http://'));
const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
let hub,browser,page,server,installed=false,ownedPane,keep=false,failed=false,cleanupAttempted=false;
const redact=value=>String(value).replace(/https?:\/\/\S+/g,'[private URL]');
function nativeArtifacts(action){return JSON.parse(execFileSync('python3',[join(root,'tests/native_service_artifacts.py'),action,'--state-dir',state,'--binary',binary,'--service-source',join(root,'src/service.rs'),'--evidence-dir',nativeEvidence,...(action==='preflight'?['--state-created-exclusively']:[])],{env,encoding:'utf8',timeout:20000}));}
async function waitService(oldPid=null){for(let i=0;i<150;i++){const s=service('status');if(s.state==='running'&&s.pid&&s.pid!==oldPid)return s;await pause(150);}throw Error('native service readiness timeout');}
async function login(){await page.goto(mint());await page.waitForSelector('#project-name');}
async function settings(){await page.evaluate(()=>go('settings'));await page.waitForSelector('[data-service-panel]');await page.waitForFunction(()=>serviceView&&!serviceLoading);}
try{
 if(native){nativeArtifacts('preflight');service('install');installed=true;const parity=nativeArtifacts('capture');console.log(JSON.stringify({phase:'before-first-start',...parity,evidence_dir:nativeEvidence}));service('start');await waitService();}
 else {hub=spawn(binary,['hub','--state-dir',state],{env,stdio:'ignore'});for(let i=0;i<150&&!existsSync(tierPath(state,'state','login-control.json'));i++){assert.equal(hub.exitCode,null);await pause(100);}}
 if(live){assert.equal(process.env.HERDR_ENV,'1');const before=spawnSync(herdr,['--session',session,'pane','list'],{env,encoding:'utf8',timeout:10000});assert(before.status!==0&&before.stderr.includes('server_not_running'),'service must not start Herdr');server=spawn(herdr,['--session',session,'server'],{env,stdio:'ignore'});for(let i=0;i<100;i++){try{const w=JSON.parse(execFileSync(herdr,['--session',session,'workspace','create','--cwd',state,'--label','native-service-demo','--no-focus'],{env,encoding:'utf8',timeout:10000,stdio:['ignore','pipe','ignore']}));ownedPane=w.result.root_pane.pane_id;break;}catch{await pause(100);}}assert(ownedPane);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);page.on('dialog',dialog=>dialog.accept());
 await login();await settings();
 if(native){
  const initial=service('status');assert.equal(await page.evaluate(()=>serviceView.can_restart),true);
  assert.equal(await page.$eval('[data-key="settings:restart:herdr_bin"]',e=>e.readOnly),false);
  assert.equal(await page.$eval('[data-key="settings:restart:listen"]',e=>e.readOnly),false);
  const missing=join(state,'missing-herdr');
  await page.$eval('[data-key="settings:restart:herdr_bin"]',(e,value)=>{e.value=value;e.dispatchEvent(new Event('input',{bubbles:true}));},missing);
  await page.click('[data-settings-form] button[type="submit"], [data-settings-form] button.primary');
  await page.waitForFunction(()=>D.settings.pending_restart&&D.settings.revision===1);
  await page.click('[data-service-refresh]');await page.waitForFunction(()=>serviceView?.revision===1&&!serviceLoading);
  await page.click('[data-service-restart]');const restarted=await waitService(initial.pid);assert.notEqual(restarted.pid,initial.pid);
  await login();await settings();
  assert.equal(await page.evaluate(()=>D.settings.active_restart.herdr_bin),missing);
  assert.equal(await page.evaluate(()=>D.settings.pending_restart),false);
  assert.equal(await page.$eval('[data-key="settings:restart:herdr_bin"]',e=>e.readOnly),false);
  assert.equal(await page.evaluate(()=>serviceView.warnings.some(w=>w.includes('Herdr')&&w.includes('unavailable'))),true);
  if(evidence)await page.screenshot({path:join(evidence,'service-native-settings.png'),fullPage:true});
  service('stop');await pause(6000);assert.equal(service('status').pid,null);
  service('uninstall');installed=false;
  assert(existsSync(stateFile(state))&&existsSync(join(state,'config','config.toml'))&&existsSync(authTokenPath(state)));
  if(live){const panes=execFileSync(herdr,['--session',session,'pane','list'],{env,encoding:'utf8',timeout:10000});assert(panes.includes(ownedPane),'uninstall must not stop Herdr or its pane');}
 }else{
  assert.equal(await page.evaluate(()=>serviceView.installed),false);
  assert.equal(await page.$('[data-service-restart]'),null);
  const installCommand=await page.$eval('[data-service-panel] code',e=>e.textContent);
  const captured=execFileSync('/bin/sh',['-c',`drover() { printf '%s\\n' "$@"; }
${installCommand}`],{encoding:'utf8'}).trimEnd().split('\n');
  assert.deepEqual(captured,['service','install','--state-dir',state],'printed state argument must survive shell parsing');
  // A synthetic response tests client uncertainty only; no manager is invoked.
  assert.equal(await page.evaluate(async()=>{const r=await api('/service?request_id=never-admitted');return r.receipt;}),null,'missing receipt is a read-only unknown, not proof of not sent');
  let posts=0,statusResponse=null,holdRestart=false,heldRestart=null;
  await page.setRequestInterception(true);
  page.on('request',request=>{
   const url=new URL(request.url());
   if(url.pathname==='/api/service/restart'){posts++;if(holdRestart){heldRestart=request;return;}return request.respond({status:202,contentType:'application/json',body:JSON.stringify({receipt:{detail:'Synthetic UI request recorded; not a native restart'}})});}
   if(url.pathname==='/api/service'&&statusResponse)return request.respond({status:200,contentType:'application/json',body:JSON.stringify(statusResponse)});
   return request.continue();
  });
  await page.evaluate(()=>{serviceView={...serviceView,installed:true,manager:'synthetic UI fixture',state:'running',generation:'fixture',can_restart:true,pid:123,process:{pid:123,started:[1,2]},process_epoch:'fixture-epoch',warnings:[]};render();});
  await page.click('[data-service-restart]');await page.waitForFunction(()=>!serviceRestartBusy&&servicePending());assert.equal(posts,1);
  await page.evaluate(()=>render());await pause(500);assert.equal(posts,1,'render never repeats restart');
  assert.equal(await page.$eval('[data-service-restart]',e=>e.disabled),true);
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),1,'accepted restart intent remains one unconfirmed native action, not two');
  let pending=await page.evaluate(()=>servicePending()),view=await page.evaluate(()=>serviceView);
  statusResponse={service:view,receipt:null};
  await page.evaluate(()=>loadServiceStatus());
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),1,'missing receipt cannot authorize another restart');
  statusResponse={service:view,receipt:{request:{...pending.request,request_id:'unrelated'},outcome:'not_sent'}};
  await page.evaluate(()=>loadServiceStatus());
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),1,'another receipt cannot settle this immutable request');
  statusResponse={service:view,receipt:{request:{...pending.request,revision:pending.request.revision+1},outcome:'not_sent'}};
  await page.evaluate(()=>loadServiceStatus());
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),1,'same ID with a different immutable payload cannot settle');
  statusResponse={service:{state_dir:view.state_dir},receipt:{request:pending.request,outcome:'not_sent'}};
  await page.evaluate(()=>loadServiceStatus());
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),1,'incomplete status preserves recovery');
  assert.match(await page.evaluate(()=>serviceError),/incomplete/);
  for(const outcome of ['queued','attempted']){
   statusResponse={service:view,receipt:{request:pending.request,outcome}};
   await page.evaluate(()=>loadServiceStatus());
   assert.equal(await page.evaluate(()=>reconnectPendingCount()),1,'same-process '+outcome+' remains unconfirmed');
  }
  statusResponse={service:view,receipt:{request:pending.request,outcome:'not_sent'}};
  await page.evaluate(()=>loadServiceStatus());
  assert.equal(await page.evaluate(()=>servicePending()),null);
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),0,'authoritative not-sent retires the exact action');
  assert.equal(posts,1,'all receipt checks use GET only');
  // A held POST can finish after a manual GET has already settled its intent.
  holdRestart=true;await page.click('[data-service-restart]');
  await page.waitForFunction(()=>serviceRestartBusy&&servicePending());
  for(let i=0;i<100&&!heldRestart;i++)await pause(10);assert(heldRestart);
  pending=await page.evaluate(()=>servicePending());
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),1,'in-flight POST and durable recovery deduplicate by request ID');
  statusResponse={service:view,receipt:{request:pending.request,outcome:'not_sent'}};
  await page.evaluate(()=>loadServiceStatus());
  await heldRestart.abort('failed');await page.waitForFunction(()=>!serviceRestartBusy);
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),0,'late transport failure cannot resurrect authoritatively settled intent');
  assert.match(await page.evaluate(()=>serviceMessage),/recorded restart was not sent/);
  await page.evaluate(async()=>{await refresh(true);await reconcileConnection();});
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),0);
  assert.equal(posts,2,'reconnect did not repeat restart');
  holdRestart=false;await page.click('[data-service-restart]');await page.waitForFunction(()=>!serviceRestartBusy&&servicePending());
  pending=await page.evaluate(()=>servicePending());
  statusResponse={service:{...view,generation:'different-installation',process_epoch:'new-epoch'},receipt:{request:pending.request,outcome:'attempted'}};
  await page.evaluate(()=>loadServiceStatus());
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),1,'different installation does not settle an old intent');
  statusResponse={service:{...view,process_epoch:'new-epoch'},receipt:{request:pending.request,outcome:'attempted'}};
  await page.evaluate(()=>loadServiceStatus());
  assert.equal(await page.evaluate(()=>servicePending()),null);
  assert.equal(await page.evaluate(()=>reconnectPendingCount()),0);
  assert.match(await page.evaluate(()=>serviceMessage),/does not prove delivery/);
  assert.equal(posts,3);
  await page.evaluate(()=>connectionFailed('browser'));
  assert.equal(await page.$eval('[data-service-restart]',e=>e.disabled),true);
  assert.equal(await page.$eval('[data-service-refresh]',e=>e.disabled),false,'service check remains read-only');
  await page.evaluate(async()=>{await restartManagedService();await post('/service/restart',{request_id:'blocked'}).catch(()=>{});});
  assert.equal(posts,3,'UI and API barriers prevent offline restart');
  if(evidence)await page.screenshot({path:join(evidence,'service-ui-synthetic.png'),fullPage:true});
 }
 console.log(JSON.stringify({result:'passed',mode:native?'actual native manager + Chrome':'synthetic ownership UI only + actual hub/Chrome',browser:await browser.version(),checks:native?['native service ownership','mutable persisted settings','saved-setting restart through owner UI','missing dependency status','stop without respawn','data-preserving uninstall',...(live?['no Herdr auto-start','independent native pane survives uninstall']:[])]:['unmanaged status','no unmanaged restart','client immutable pending notice','exact receipt and action count','GET-only manual and reconnect settlement','missing/unrelated receipt stays unknown','late POST failure cannot resurrect settled intent','new process does not claim historical delivery','offline UI/API guards and read-only service check','no automatic resend']}));
}catch(error){
 failed=true;keep=true;process.exitCode=1;
 const failure={kind:error.name,message:redact(error.message),stack:String(error.stack??'').split('\n').filter(line=>line.trim().startsWith('at ')).map(redact)};
 writeFileSync(join(state,'fixture-failure.json'),JSON.stringify(failure,null,2),{flag:'wx',mode:0o600});
 console.log(JSON.stringify({result:'failed',kind:error.name,owned_state:state,native_evidence:nativeEvidence,screenshots:evidence??null}));
}finally{
 await browser?.close();
 installed=installed||existsSync(tierPath(state,'state','service.json'));
 try{installed=uninstallSuccessfulService(installed,failed,()=>{cleanupAttempted=true;service('uninstall');});}catch{keep=true;console.log(JSON.stringify({cleanup:'needs inspection',owned_state:state,service_still_installed:true}));}
 if(hub?.exitCode===null&&hub.signalCode===null){const exit=new Promise(r=>hub.once('exit',r));hub.kill('SIGTERM');await exit;}
 if(server?.exitCode===null&&server.signalCode===null){try{execFileSync(herdr,['--session',session,'server','stop'],{env,stdio:'ignore',timeout:10000});}finally{await Promise.race([new Promise(r=>server.once('exit',r)),pause(3000)]);if(server.exitCode===null&&server.signalCode===null)server.kill('SIGKILL');}}
 if(failed)console.log(JSON.stringify({cleanup:'failed-state-retained',owned_state:state,service_still_installed:installed,exact_owned_uninstall_attempted:cleanupAttempted,native_evidence:nativeEvidence}));
 if(!keep)rmSync(state,{recursive:true,force:true,maxRetries:10,retryDelay:100});
}
