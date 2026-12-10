import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// P2 boundary: an untouched legacy Local target is not an explicit Automatic
// choice. Drive the actual form and restart with false Herdr; no agents start.
import puppeteer from 'puppeteer-core';
import {activate,setValue} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=mkdtempSync(join(realpathSync(tmpdir()),'d22-legacy-'));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms)),evidence=process.env.DROVER_EVIDENCE_DIR;
if(evidence)mkdirSync(evidence,{recursive:true});
const legacy={backend:'core',session:'legacy-local',socket:null,machine:null};
const pin={backend:'tui',session:'historical-run-target',socket:null,machine:null};
writeFileSync(stateFile(dir),JSON.stringify({local_herdr_target:legacy,projects:[{id:'p',name:'Legacy target'}],workstreams:[{id:'w',project_id:'p',name:'Historical run'}],runs:[{id:'historical',workstream_id:'w',cli:'codex',cwd:dir,status:'failed',detail:'Historical identity fixture',herdr_session:pin.session,herdr_target:pin,pane_id:null,terminal_id:null,created_ms:1}]}));
let hub,browser;
const stop=async()=>{if(hub?.exitCode===null&&hub.signalCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill('SIGKILL');await done;}};
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin','/usr/bin/false','--listen',`127.0.0.1:${port}`],{stdio:'ignore'});for(let i=0;i<100;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)return;}catch{}assert.equal(hub.exitCode,null,'isolated hub startup');await pause(100);}throw Error('hub startup timeout');};
try {
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage(),errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));
 const api=(path,body)=>page.evaluate(async(path,body)=>{const r=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});return {ok:r.ok,...await r.json()};},path,body);
 const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());await page.waitForSelector('#project-name');await activate(page,'[data-sel="settings:hub"]');await page.waitForSelector('[data-settings-form]');};
 const view=async()=>{const result=await api('/settings');assert(result.ok);return result.settings;};
 const field=key=>`[data-key="settings:${key}"]`;
 const historical=async()=>{const result=await api('/runs/historical/detail/v1');assert(result.ok);assert.deepEqual(result.run.herdr_target,pin);};
 await login();let settings=await view();assert.equal(settings.stored.local_target,null);assert.equal(settings.stored.local_target_selected,false);assert.deepEqual(settings.resolved_targets.local,legacy);assert.equal(await page.$eval(field('local:backend'),e=>e.value),'core');await historical();
 // An unrelated save must not materialize or clear the migrated target.
 await setValue(page,field('default-kind'),'research');await activate(page,'[data-settings-form] > button');await page.waitForFunction(()=>D.settings.revision===1);
 settings=await view();assert.equal(settings.stored.local_target,null);assert.equal(settings.stored.local_target_selected,false);assert.deepEqual(settings.resolved_targets.local,legacy);await historical();
 assert((await api('/projects',{name:'Intervening durable write'})).ok);await stop();await start();await login();
 settings=await view();assert.equal(settings.stored.local_target,null);assert.equal(settings.stored.local_target_selected,false);assert.deepEqual(settings.resolved_targets.local,legacy);assert.equal(await page.$eval(field('local:backend'),e=>e.value),'core');
 // Stored selector is already null: the real UI must send explicit intent.
 // The revision counter lives in memory and restarts at 0 with the hub (spec: no file stores revision).
 await setValue(page,field('local:backend'),'auto');await activate(page,'[data-settings-form] > button');await page.waitForFunction(()=>D.settings.revision===1);
 settings=await view();assert.equal(settings.stored.local_target,null);assert.equal(settings.stored.local_target_selected,true);assert.deepEqual(settings.resolved_targets.local,{backend:'tui',session:'demo',socket:null,machine:null});assert.equal(await page.$eval(field('local:backend'),e=>e.value),'auto');await historical();
 await stop();await start();await login();settings=await view();assert.equal(settings.stored.local_target,null);assert.equal(settings.stored.local_target_selected,true);assert.equal(settings.resolved_targets.local.backend,'tui');assert.equal(settings.resolved_targets.local.session,'demo');assert.equal(await page.$eval(field('local:backend'),e=>e.value),'auto');assert.equal(settings.effective.defaults.agent_kind,'research');await historical();
 if(evidence){await page.$eval(field('local:backend'),e=>e.scrollIntoView({block:'center'}));await page.screenshot({path:join(evidence,'settings-legacy-automatic.png')});}
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['untouched migrated Core displayed','unrelated form save retains null/unselected and legacy identity','intervening durable write and restart','explicit Automatic from stored-null via actual form','Automatic survives restart and stays selected','historical run pin unchanged','no agent execution']}));
} finally {await browser?.close();await stop();rmSync(dir,{recursive:true,force:true,maxRetries:10,retryDelay:100});}
