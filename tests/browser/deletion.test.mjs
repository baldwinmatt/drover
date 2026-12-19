import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real hub/API/Chrome deletion boundaries with controlled native observations.
import puppeteer from 'puppeteer-core';
import {activate,clickStable} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {spawn,execFileSync,spawnSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket,readRegistry,stateFile,writeRegistry} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=mkdtempSync(join(realpathSync(tmpdir()),'d18-')),state=join(dir,'state'),panes=join(dir,'panes'),outage=join(dir,'outage'),log=join(dir,'calls'),checkout=join(dir,'checkout');mkdirSync(state);mkdirSync(checkout);mkdirSync(join(checkout,'issues'));
const mapPath=join(checkout,'map.md'),ticketPath=join(checkout,'issues/01-task.md');writeFileSync(mapPath,'# Synthetic deletion fixture\n\n## Decisions so far\n');writeFileSync(ticketPath,'# Claimed task\nType: build\nStatus: claimed\nDrover claim: existing-owner-claim\n');
const sourceBytes=[readFileSync(mapPath,'utf8'),readFileSync(ticketPath,'utf8')];
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const snapshot=live=>writeFileSync(panes,JSON.stringify({panes:live?[{pane_id:'w1:p1',terminal_id:'term_a',agent:'claude',agent_session:'sess-1',agent_status:'idle'}]:[]}));snapshot(true);
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Delete project',checkouts:{local:checkout},default_host:'local'},{id:'other',name:'Other project'}],workstreams:[{id:'w',project_id:'p',name:'Delete workstream'},{id:'w2',project_id:'p',name:'Second workstream'},{id:'other-w',project_id:'other',name:'Other workstream'}],runs:['one','two'].map((id,i)=>({id,workstream_id:i?'w2':'w',cli:'claude',cwd:checkout,status:'running',detail:'Fixture',herdr_session:'demo',pane_id:'w1:p1',terminal_id:'term_a',agent_session:'sess-1',created_ms:i+1,source_request_id:'existing-owner-claim'}))}));
let hub,browser,page,liveServer;
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const start=async(session='demo',real=false)=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session',session,...(real?[]:['--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh')]),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_PANES:panes,FAKE_HERDR_OUTAGE:outage,FAKE_HERDR_LOG:log}});for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});return {ok:r.ok,...await r.json()};},path,body);
const rpc=op=>new Promise((resolve,reject)=>{const socket=net.connect(hubSocket(state));let buffer='';socket.on('connect',()=>socket.write(JSON.stringify(op)+'\n'));socket.on('data',d=>{buffer+=d;if(buffer.includes('\n')){socket.end();resolve(JSON.parse(buffer.split('\n')[0]));}});socket.on('error',reject);});
const navigate=id=>page.evaluate(async id=>{await refresh(true);go(id);},id),click=s=>activate(page,s);
const target=(kind,id)=>({kind,id}),preview=async(kind,id)=>(await api('/deletions/preview',{target:target(kind,id)}));
const remove=p=>api('/deletions',{expected:p,confirmation:p.confirmation});
const archive=async(kind,id)=>{const body={scope:{kind,id},archived:true};const first=await api('/scopes/lifecycle',body);return first.ok?first:api('/scopes/lifecycle',{...body,acknowledged:first.warnings.map(w=>w.key)});};
try {
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(10000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));await login();
 const activeRefusal=await preview('project','p');assert.equal(activeRefusal.ok,false,'archive is required');for(const id of ['p','w','w2','one','two'])assert(activeRefusal.blockers.some(b=>b.target.id===id),JSON.stringify(activeRefusal));assert(activeRefusal.blockers.filter(b=>/live pane/i.test(b.reason)).length>=2,'all live descendants included alongside archive blockers');
 const report=(id,url)=>rpc({op:'report_artifact',run_id:'one',report_id:id,reference:{kind:'url',url},group:'doc',title:id,handoff:false});
 const shared=(await report('shared','https://example.test/shared')).artifact,unique=(await report('unique','https://example.test/unique')).artifact;
 assert(shared&&unique);
 assert((await api('/artifacts/attach',{scope:{kind:'project',id:'other'},artifact_id:shared.id,title:'Shared elsewhere'})).ok);
 assert((await api('/projects/p/maps',{host:'local',path:'map.md',workstream_id:'w'})).ok);
 snapshot(false);assert((await archive('project','p')).ok);
 let p=(await preview('project','p')).deletion_preview;assert(p);assert.equal(p.counts.runs,2);assert.equal(p.counts.workstreams,2);assert.equal(p.counts.maps,1);assert.equal(p.counts.tickets,1);assert.equal(p.counts.artifacts_forgotten,1);assert.equal(p.counts.shared_artifacts_retained,1);assert(p.checkout_paths_retained.local.includes(checkout));
 assert.equal((await api('/deletions',{expected:p,confirmation:'wrong'})).ok,false,'typed confirmation required');
 await navigate('proj:p');await click('[data-delete-preview="p"]');await page.waitForSelector('[data-deletion-preview]');
 snapshot(true);const liveRefusal=await remove(p);assert.equal(liveRefusal.ok,false,'live panes invalidate accepted preview');for(const id of ['one','two'])assert(liveRefusal.blockers.some(b=>b.target.id===id&&/live pane/i.test(b.reason)));
 // Reopen a deliberately inconsistent archived fixture to prove all blockers,
 // including unarchived descendants, survive the real preview/delete boundaries.
 await stop();const archivedData=JSON.parse(readFileSync(stateFile(state),'utf8')),changed=structuredClone(archivedData),archivedRegistry=readRegistry(state),restored=structuredClone(archivedRegistry);delete restored.workstreams.find(w=>w.id==='w2').archive;changed.runs.find(r=>r.id==='two').archived_ms=null;writeRegistry(state,restored);writeFileSync(stateFile(state),JSON.stringify(changed));await start();await login();
 const mixedPreview=await preview('project','p'),mixedConfirm=await remove(p);for(const response of [mixedPreview,mixedConfirm]){assert.equal(response.ok,false);assert(response.blockers.some(b=>b.target.kind==='workstream'&&b.target.id==='w2'&&/archive/i.test(b.reason)));for(const id of ['one','two'])assert(response.blockers.some(b=>b.target.id===id&&/live pane/i.test(b.reason)));assert(response.blockers.every(b=>b.name&&b.target.id&&b.reason));}
 await page.evaluate(p=>{deletionPreview=p;go('proj:p');},p);await page.evaluate(()=>{const e=document.querySelector('[aria-label="Confirm deletion"]');e.value=deletionPreview.confirmation;e.dispatchEvent(new Event('input',{bubbles:true}));document.querySelector('[data-delete-confirm]').requestSubmit();});
 await page.waitForSelector('[data-deletion-blockers] [data-sel="run:one"]');await page.waitForSelector('[data-deletion-blockers] [data-sel="run:two"]');await page.waitForSelector('[data-deletion-blockers] [data-sel="ws:w2"]');assert.match(await page.$eval('[data-deletion-blockers]',e=>e.innerText),/Second workstream/);
 if(evidence){await page.$eval('[data-deletion-blockers]',e=>e.scrollIntoView({block:'start'}));await page.screenshot({path:join(evidence,'delete-complete-blockers.png'),fullPage:true});}
 // Following a blocker opens the affected retained record; no deletion occurred.
 await click('[data-deletion-blockers] [data-sel="ws:w2"]');await page.waitForFunction(()=>sel==='ws:w2');
 snapshot(false);await navigate('proj:p');await click('[data-delete-preview="p"]');await page.waitForSelector('[data-deletion-blockers] [data-sel="run:two"]');await page.waitForSelector('[data-deletion-blockers] [data-sel="ws:w2"]');
 await stop();writeRegistry(state,archivedRegistry);writeFileSync(stateFile(state),JSON.stringify(archivedData));await start();await login();p=(await preview('project','p')).deletion_preview;assert(p);
 writeFileSync(outage,'offline');assert.equal((await remove(p)).ok,false,'unknown host refuses deletion');rmSync(outage);
 assert((await api('/runs/one/name',{agent_kind:'none',custom_name:'Renamed archived run'})).ok);assert.equal((await remove(p)).ok,false,'renaming a descendant invalidates preview');
 // A run can be deleted separately; its scoped workstream attachment remains.
 const runPreview=(await preview('run','one')).deletion_preview;assert(runPreview);assert.equal(runPreview.confirmation,'Renamed archived run');
 await navigate('run:one');await page.waitForSelector('[data-delete-preview="one"]');await click('[data-delete-preview="one"]');await page.waitForSelector('[data-deletion-preview]');
 await page.evaluate(()=>{const e=document.querySelector('[aria-label="Confirm deletion"]');e.value='Renamed archived run';e.dispatchEvent(new Event('input',{bubbles:true}));});
 await page.evaluate(()=>document.querySelector('[data-delete-confirm]').requestSubmit());
 await page.waitForFunction(()=>!D.runs.some(r=>r.id==='one'));
 assert.equal((await rpc({op:'report_status',run_id:'one',message:'late private status',completed:false})).ok,false);assert.equal((await rpc({op:'ask_question',run_id:'one',text:'late private question',choices:[]})).ok,false);
 assert.equal((await api('/runs/one/restore',{})).ok,false);
 await navigate('run:one');await page.waitForFunction(()=>!runOf('one'));assert(!await page.$('[data-delete-preview="one"]'),'stale cached detail is not resurrected');
 p=(await preview('project','p')).deletion_preview;assert.equal(p.counts.runs,1);
 // Shared attachments added after preview must be reflected before confirmation.
 assert((await api('/artifacts/attach',{scope:{kind:'project',id:'other'},artifact_id:unique.id,title:'New shared attachment'})).ok);assert.equal((await remove(p)).ok,false,'shared reference changes invalidate preview');
 await pause(5500);/* a run's exit now needs two monitor observations; let any settle before taking the baseline */p=(await preview('project','p')).deletion_preview;assert.equal(p.counts.artifacts_forgotten,0);assert.equal(p.counts.shared_artifacts_retained,2);await pause(5500);assert.equal((await preview('project','p')).deletion_preview.revision,p.revision,'unchanged background map refresh preserves preview');
 await navigate('proj:p');await click('[data-delete-preview="p"]');await page.waitForSelector('[data-deletion-preview]');assert.match(await page.$eval('[data-deletion-preview]',e=>e.innerText),/Checkout paths left in place/);
 await page.$eval('[data-deletion-preview]',e=>e.scrollIntoView({block:'start'}));if(evidence)await page.screenshot({path:join(evidence,'delete-project-desktop.png'),fullPage:true});
 await page.setViewport({width:390,height:844});await page.$eval('[aria-label="Confirm deletion"]',e=>e.scrollIntoView({block:'center'}));assert(await page.$eval('[data-deletion-preview]',e=>e.scrollWidth<=e.clientWidth),'phone preview does not clip long checkout paths');if(evidence)await page.screenshot({path:join(evidence,'delete-project-phone.png'),fullPage:true});
 await page.evaluate(()=>{const p=deletionPreview,e=document.querySelector('[aria-label="Confirm deletion"]');e.value=p.confirmation;e.dispatchEvent(new Event('input',{bubbles:true}));});await clickStable(page,'[data-delete-submit]');
 await page.waitForFunction(()=>!D.projects.some(p=>p.id==='p'));
 assert((await api('/overview')).projects.some(p=>p.id==='other'));
 const data=JSON.parse(readFileSync(stateFile(state),'utf8'));assert.equal(data.runs.length,0);assert.equal(data.planning.maps.length,0);assert(data.retired_runs.one&&data.retired_runs.two);assert(data.project_slug_tombstones.includes('delete-project'));assert(data.workstream_slug_tombstones.p.includes('delete-workstream'));
 assert.equal(data.artifact_data.artifacts.length,2);assert(data.artifact_data.artifacts.every(a=>a.source_runs.length===0));assert(data.artifact_data.attachments.every(a=>a.scope.id==='other'));assert.equal(data.artifact_data.reports.length,0);
 assert(!JSON.stringify(data).includes('late private'));
 assert.equal((await api('/projects',{name:'New',slug:'delete-project'})).ok,false,'deleted project slug remains reserved');
 assert.equal((await remove(p)).ok,false,'duplicate confirmation cannot reexecute deletion');
 await stop();await start();await login();assert.equal((await api('/overview')).projects.some(p=>p.id==='p'),false);assert.equal((await rpc({op:'report_status',run_id:'two',message:'after restart',completed:false})).ok,false);
 assert.deepEqual([readFileSync(mapPath,'utf8'),readFileSync(ticketPath,'utf8')],sourceBytes,'authoritative files and claim remain exact');
 assert(!/agent (start|prompt|send-keys)|tab create/.test(readFileSync(log,'utf8')),'delete sends no pane input');
 // Exercise deletion of a real source-dispatched claim, rather than only a seeded link.
 const dispatchedPath=join(checkout,'issues/02-dispatched.md');writeFileSync(dispatchedPath,'# Dispatched deletion task\nType: build\nStatus: open\n');
 assert((await api('/projects/other/execution',{default_host:'local',checkouts:{local:checkout}})).ok);
 const tracked=(await api('/projects/other/maps',{host:'local',path:'map.md',workstream_id:'other-w'})).map;assert(tracked);
 writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'claude',agent_status:'idle',agent_session:'dispatched-conversation'}]}));
 const source=(await api('/source-launches/preview',{request:{kind:'map',map_id:tracked.id,ticket:2},options:{}})).source_preview;assert(source);
 const launched=await api('/source-launches',{request_id:'deletion-dispatch-fixture',expected:source});assert(launched.ok,JSON.stringify(launched));const dispatched=launched.run.id;
 for(let i=0;;i++){const run=(await api('/runs/'+dispatched+'/detail/v1')).run;if(run.status==='running'&&run.launch_prompt_outcome==='submitted')break;assert(i<100,JSON.stringify(run));await pause(100);}
 const claimedBytes=readFileSync(dispatchedPath,'utf8'),claimedMap=readFileSync(mapPath,'utf8');assert.match(claimedBytes,/Status: claimed/);
 snapshot(false);const nativeBefore=readFileSync(log,'utf8').split('\n').filter(l=>/agent (start|prompt|send-keys)|tab create/.test(l));
 assert((await archive('workstream','other-w')).ok);const workstreamPreview=(await preview('workstream','other-w')).deletion_preview;assert(workstreamPreview);assert((await remove(workstreamPreview)).ok);
 assert.equal(readFileSync(dispatchedPath,'utf8'),claimedBytes);assert.equal(readFileSync(mapPath,'utf8'),claimedMap);assert.equal((await rpc({op:'report_status',run_id:dispatched,message:'late dispatched report',completed:false})).ok,false);
 assert.deepEqual(readFileSync(log,'utf8').split('\n').filter(l=>/agent (start|prompt|send-keys)|tab create/.test(l)),nativeBefore);
 const retainedMap=(await api('/planning')).planning.maps.find(m=>m.id===tracked.id);assert(retainedMap);assert.equal(retainedMap.default_workstream_id,null,'project map retains identity without a deleted default workstream');
 if(process.env.DROVER_LIVE_HERDR_SESSION) {
  assert.equal(process.env.HERDR_ENV,'1');const session=process.env.DROVER_LIVE_HERDR_SESSION,env={...process.env};delete env.HERDR_SOCKET_PATH;delete env.HERDR_SESSION;delete env.HERDR_MACHINE;
  const existing=spawnSync('herdr',['--session',session,'pane','list'],{env,encoding:'utf8',timeout:10000});assert(existing.status!==0&&/server_not_running/.test(existing.stderr),'requires new owned session');
  const herdr=(...args)=>JSON.parse(execFileSync('herdr',['--session',session,...args],{env,encoding:'utf8',timeout:10000}));
  await stop();liveServer=spawn('herdr',['--session',session,'server'],{env,stdio:'ignore'});let created;for(let i=0;i<100;i++){try{created=herdr('workspace','create','--cwd',checkout,'--label','isolated-deletion-demo','--no-focus');break;}catch{assert.equal(liveServer.exitCode,null);await pause(100);}}assert(created?.result?.root_pane);
  const pane=created.result.root_pane,tab=created.result.tab;
  writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'native-p',name:'Native deletion'}],workstreams:[{id:'native-w',project_id:'native-p',name:'Native deletion'}],runs:[{id:'native-r',workstream_id:'native-w',cli:'codex',cwd:checkout,status:'running',detail:'Synthetic record bound to actual shell pane',herdr_session:session,pane_id:pane.pane_id,terminal_id:pane.terminal_id,archived_ms:1,created_ms:1}]}));
  await start(session,true);await login();assert.equal((await preview('run','native-r')).ok,false,'actual shell pane cannot prove CLI absence');herdr('tab','close',tab.tab_id);
  const nativePreview=(await preview('run','native-r')).deletion_preview;assert(nativePreview);await navigate('run:native-r');await click('[data-delete-preview="native-r"]');await page.waitForSelector('[data-deletion-preview]');if(evidence)await page.screenshot({path:join(evidence,'delete-native-herdr.png'),fullPage:true});assert((await remove(nativePreview)).ok);
  assert.equal((await api('/runs/native-r/detail/v1')).ok,false);assert(existsSync(ticketPath));console.log(JSON.stringify({live:'passed',session,herdr:execFileSync('herdr',['--version'],{encoding:'utf8'}).trim(),checks:['actual shell identity refusal','fresh native absence','preview','delete','files retained'],limitation:'No agent native-control or SSH capability assertion'}));
 }
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['archived descendants','typed current name','changed descendants/shared references','complete linked native/unarchived blockers','live/unknown refusal','run and project deletion UI','desktop/phone','shared artifact retention','late reports','restart','slug reservations','actual dispatched claim retained','claims/files untouched','no native input']}));
} finally {await browser?.close();await stop();if(liveServer?.exitCode===null&&liveServer.signalCode===null){try{execFileSync('herdr',['--session',process.env.DROVER_LIVE_HERDR_SESSION,'server','stop'],{stdio:'ignore',timeout:10000});}finally{await Promise.race([new Promise(r=>liveServer.once('exit',r)),pause(3000)]);if(liveServer.exitCode===null&&liveServer.signalCode===null)liveServer.kill('SIGKILL');}}rmSync(dir,{recursive:true,force:true,maxRetries:10,retryDelay:100});}
