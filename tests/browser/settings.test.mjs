import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Ticket22: real Chrome/HTTP/config persistence; --live-herdr adds an owned TUI.
import {activate,setValue} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import puppeteer from 'puppeteer-core';
import {spawn,spawnSync,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,seedConfig,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'d22-'));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const live=process.argv.includes('--live-herdr'),session=live?'drover-settings-'+Date.now():'demo';
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms)),evidence=process.env.DROVER_EVIDENCE_DIR;
if(evidence)mkdirSync(evidence,{recursive:true});
const env={...process.env};delete env.HERDR_SOCKET_PATH;delete env.HERDR_SESSION;delete env.HERDR_MACHINE;
const historical={workstream_id:'w',workflow_id:'old',workflow_revision:1,workflow_name:'Original',host:'local',cwd:dir,cli:'claude',model:null,instructions:'Original instructions',prompt:'Original task',final_prompt:'Original instructions\n\nOriginal task'};
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Settings demo'}],workstreams:[{id:'w',project_id:'p',name:'Defaults demo'}],runs:[{id:'historical',workstream_id:'w',cli:'claude',cwd:dir,status:'failed',detail:'Historical fixture',herdr_session:session,pane_id:null,terminal_id:null,created_ms:1,launch:historical}]}));
seedConfig(dir,{hosts:{linux:{target:'stored-linux',herdr_target:null},other:{target:'other-linux',herdr_target:null}},restart:{ssh_bin:'/usr/bin/false',herdr_session:'stored-session'}});
let hub,browser,server;
const stop=async()=>{if(hub?.exitCode===null&&hub.signalCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill('SIGKILL');await done;}};
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session',session,'--herdr-bin',live?'herdr':join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`,'--host','linux=flag-linux'],{env,stdio:'ignore'});for(let i=0;i<100;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)return;}catch{}assert.equal(hub.exitCode,null,'hub startup');await pause(100);}throw Error('hub startup timeout');};
try {
 if(live){assert.equal(process.env.HERDR_ENV,'1');const existing=spawnSync('herdr',['--session',session,'pane','list'],{env,encoding:'utf8',timeout:10000});assert(existing.status!==0&&/server_not_running/.test(existing.stderr),'requires unused isolated session');server=spawn('herdr',['--session',session,'server'],{env,stdio:'ignore'});let created;for(let i=0;i<100;i++){try{created=JSON.parse(execFileSync('herdr',['--session',session,'workspace','create','--cwd',dir,'--label','settings-demo','--no-focus'],{env,encoding:'utf8',timeout:10000,stdio:['ignore','pipe','ignore']}));break;}catch{await pause(100);}}assert(created?.result?.root_pane,'owned Herdr workspace');}
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage(),errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));page.on('dialog',d=>d.accept());
 const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());await page.waitForSelector('#project-name');};
 const api=(path,body)=>page.evaluate(async(path,body)=>{const r=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});return {ok:r.ok,...await r.json()};},path,body);
 const set=(key,value)=>setValue(page,`[data-key="settings:${key}"]`,value),click=selector=>activate(page,selector);
 await login();await click('[data-sel="settings:hub"]');await page.waitForSelector('[data-settings-form]');
 let view=(await api('/settings')).settings;assert.equal(view.effective.restart.herdr_session,session);assert.equal(view.stored.restart.herdr_session,'stored-session');assert.equal(view.effective.hosts.linux.target,'flag-linux');assert(view.effective.hosts.other);
 assert(await page.$eval('[data-key="settings:restart:herdr_session"]',e=>e.readOnly));assert.equal(await page.$eval('[data-key="settings:host:linux:target"]',e=>e.value),'flag-linux');
 await set('default-cli','codex');await set('default-kind','research');await set('default-model',live?'':'gpt-fixture');await set('default-instructions','Configured task instructions');await set('restart:remote_drover','drover-next');await set('auto-project:p','true');await set('auto-workstream:w','false');
 await click('[data-settings-form] > button');await page.waitForFunction(()=>D.settings.revision===1);
 view=(await api('/settings')).settings;assert(view.pending_restart);assert.equal(view.active_restart.remote_drover,'drover');assert.equal(view.effective.restart.remote_drover,'drover-next');assert.equal(view.stored.project_auto_close.p,true);assert.equal(view.stored.workstream_auto_close.w,false);
 assert.deepEqual((await api('/runs/historical/detail/v1')).run.launch,{agent_kind:'none',...historical});
 const launch=await api('/workstreams/w/runs',{cwd:dir});assert(launch.ok,JSON.stringify(launch));assert.equal(launch.run.cli,'codex');assert.equal(launch.run.agent_kind,'research');assert.equal(launch.run.launch.model,live?null:'gpt-fixture');assert.equal(launch.run.launch.final_prompt,'','blank direct launch must not send instructions as work');
 if(live){let observed;for(let i=0;i<100;i++){observed=(await api('/runs/'+launch.run.id+'/detail/v1')).run;if(observed.pane_id)break;await pause(100);}assert(observed?.pane_id,'actual Herdr tab was created for configured CLI');const panes=JSON.parse(execFileSync('herdr',['--session',session,'pane','list'],{env,encoding:'utf8',timeout:10000}));assert(JSON.stringify(panes).includes(observed.pane_id),'recorded pane exists in owned real session');console.log(JSON.stringify({herdr:execFileSync('herdr',['--version'],{encoding:'utf8'}).trim(),codex:execFileSync('codex',['--version'],{encoding:'utf8'}).trim(),pane:observed.pane_id,status:observed.status,native_scope:'actual configured launch and target; no conversation-readiness or native-control claim'}));}
 if(!live){const explicit=await api('/workstreams/w/runs',{cwd:dir,cli:'claude',agent_kind:'none'});assert(explicit.ok);assert.equal(explicit.run.agent_kind,'none');assert.equal(explicit.run.launch.model,null);}
 // Invalid input and stale revisions do not overwrite accepted config.
 view=(await api('/settings')).settings;const disk=readFileSync(join(dir,'config','config.toml'),'utf8'),bad=structuredClone(view.stored);bad.defaults.cli='not-supported';assert.equal((await api('/settings',{revision:view.revision,config:bad})).ok,false);assert.equal(readFileSync(join(dir,'config','config.toml'),'utf8'),disk);assert.equal((await api('/settings',{revision:0,config:view.stored})).ok,false);
 await set('new-host-id','new-host');await set('new-host-target','new-linux');await set('new-host:backend','core');await set('new-host:session','stored-core');await click('[data-settings-form] > button');await page.waitForFunction(()=>D.settings.revision===2);
 assert((await api('/hosts')).hosts.some(h=>h.id==='new-host'),'new route visible immediately');assert.equal((await api('/workstreams/w/runs',{cwd:dir,host:'new-host'})).ok,false,'Core target refuses execution');
 // Local target edits retain old run pins and refuse all fallback controls.
 await set('local:backend','core');await set('local:session','unsupported-local');await click('[data-settings-form] > button');await page.waitForFunction(()=>D.settings.revision===3);
 assert.equal((await api('/workstreams/w/runs',{cwd:dir})).ok,false);assert.equal((await api('/runs/'+launch.run.id+'/detail/v1')).run.herdr_target.session,session);
 if(evidence)await page.screenshot({path:join(evidence,live?'settings-native.png':'settings-desktop.png'),fullPage:true});
 // Explicit Automatic survives an intervening durable state write and restart.
 await set('local:backend','auto');await click('[data-settings-form] > button');await page.waitForFunction(()=>D.settings.revision===4);
 view=(await api('/settings')).settings;assert.equal(view.stored.local_target,null);assert.equal(view.stored.local_target_selected,true);assert.equal(view.resolved_targets.local.backend,'tui');
 assert((await api('/projects',{name:'Automatic target persistence'})).ok);
 await stop();await start();await login();await click('[data-sel="settings:hub"]');await page.waitForSelector('[data-settings-form]');view=(await api('/settings')).settings;assert.equal(view.resolved_targets.local.backend,'tui');assert.equal(await page.$eval('[data-key="settings:local:backend"]',e=>e.value),'auto');
 // A simultaneous writer makes the retained form stale even after polling.
 view=(await api('/settings')).settings;assert((await api('/settings',{revision:view.revision,config:view.stored})).ok);await page.evaluate(()=>refresh(true));await set('default-instructions','Stale overwrite');await click('[data-settings-form] > button');await page.waitForFunction(()=>document.querySelector('#banner').textContent.includes('settings changed'));
 await click('[data-reload-settings]');await page.waitForFunction(()=>settingsEditing.revision===D.settings.revision);assert.notEqual(await page.$eval('[data-key="settings:default-instructions"]',e=>e.value),'Stale overwrite');
 // Keep sources and historical defaults across restart; selected flags still win.
 await stop();await start();await login();view=(await api('/settings')).settings;assert.equal(view.effective.defaults.agent_kind,'research');assert.equal(view.active_restart.remote_drover,'drover-next');assert.equal(view.effective.restart.herdr_session,session);assert.equal(view.effective.hosts.linux.target,'flag-linux');assert.deepEqual((await api('/runs/historical/detail/v1')).run.launch,{agent_kind:'none',...historical});
 await page.setViewport({width:390,height:844});await click('[data-sel="settings:hub"]');await page.waitForSelector('[data-settings-form]');assert(await page.$('[data-settings-form] > button'));if(evidence)await page.screenshot({path:join(evidence,'settings-phone.png'),fullPage:true});assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',mode:live?'real isolated Herdr + Chrome':'synthetic Herdr + Chrome',browser:await browser.version(),session,checks:['stored/flag/default precedence','named host merge','read-only overrides','settings form','immediate launch defaults','explicit none','immutable historical launch','staged restart values','invalid/stale save','immediate new host','Core refusal','target pin preservation','stale tab retained revision','restart','phone']}));
} finally {await browser?.close();await stop();if(server?.exitCode===null&&server.signalCode===null){try{execFileSync('herdr',['--session',session,'server','stop'],{env,stdio:'ignore',timeout:10000});}finally{await Promise.race([new Promise(r=>server.once('exit',r)),pause(3000)]);if(server.exitCode===null&&server.signalCode===null)server.kill('SIGKILL');}}rmSync(dir,{recursive:true,force:true,maxRetries:10,retryDelay:100});}
