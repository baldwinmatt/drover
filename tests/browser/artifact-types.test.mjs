import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Ticket 15: real Chrome/hub/MCP; optional --live-herdr uses an isolated real TUI.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,readFileSync,writeFileSync,mkdirSync,rmSync,symlinkSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const live=process.argv.includes('--live-herdr'),dir=mkdtempSync(join(tmpdir(),'d15-types-')),session='drover-types-'+Date.now();
const checkout=join(dir,'checkout'),map=join(checkout,'.scratch/feature/map.md');mkdirSync(dirname(map),{recursive:true});mkdirSync(join(dirname(map),'issues'));
writeFileSync(map,'# Reported map\n\n## Decisions so far\n');writeFileSync(join(dirname(map),'issues/01-task.md'),'# First task\nType: build\nStatus: open\n');
const doc=join(checkout,'spec.md');writeFileSync(doc,'# A generic document\n');
const alias=join(dir,'checkout-alias');symlinkSync(checkout,alias);
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));let hub,browser,server,bridge;
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r)),killer=setTimeout(()=>hub.kill('SIGKILL'),3000);hub.kill();await done;clearTimeout(killer);}};
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',join(dir,'state'),'--herdr-session',live?session:'demo',...(live?[]:['--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh')]),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});for(let i=0;;i++){try{if(existsSync(authTokenPath(join(dir,'state')))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
try {
 if(live){server=spawn('herdr',['--session',session,'server'],{stdio:'ignore'});for(let i=0;;i++){try{execFileSync('herdr',['--session',session,'api','snapshot'],{stdio:'ignore'});break;}catch{}assert(i<100,'isolated Herdr startup');await pause(100);}execFileSync('herdr',['--session',session,'workspace','create','--cwd',checkout,'--label','Drover artifact demo','--no-focus'],{stdio:'ignore'});console.log(execFileSync('herdr',['--version'],{encoding:'utf8'}).trim());}
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage(),errors=[];page.setDefaultTimeout(15000);page.on('pageerror',e=>errors.push(String(e)));
 const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(join(dir,'state')),'utf8').trim());await page.waitForSelector('#project-name');};await login();console.log(await browser.version());
 const api=(path,body)=>page.evaluate(async(path,body)=>{const r=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});return {http_ok:r.ok,...await r.json()};},path,body);
 if(live)await page.waitForFunction(()=>D.hosts.find(h=>h.id==='local')?.state==='connected'&&!D.panes.error);
 const project=(await api('/projects',{name:'Artifact types'})).project.id,ws=(await api('/projects/'+project+'/workstreams',{name:'Report map'})).workstream.id;
 await api('/projects/'+project+'/execution',{default_host:'local',checkouts:{local:alias}});
 const launched=await api('/workstreams/'+ws+'/runs',{cwd:checkout,cli:'claude',host:'local'});assert.equal(launched.http_ok,true,JSON.stringify(launched));const run=launched.run.id;
 for(let i=0;;i++){const r=(await api('/run-summaries/v1')).runs.find(r=>r.id===run);if(r.pane_id){console.log(live?'Actual isolated Herdr pane created':'Fixture pane created');break;}assert(i<100&&r.status!=='failed','pane creation');await pause(100);}
 bridge=spawn(join(root,'target/debug/drover'),['mcp','--socket',hubSocket(join(dir,'state')),'--run',run],{stdio:['pipe','pipe','inherit']});let next=1,buffer='';const pending=new Map();bridge.stdout.on('data',d=>{buffer+=d;for(;;){const i=buffer.indexOf('\n');if(i<0)break;const msg=JSON.parse(buffer.slice(0,i));buffer=buffer.slice(i+1);pending.get(msg.id)?.(msg);pending.delete(msg.id);}});
 const tool=(args)=>new Promise((resolve,reject)=>{const id=next++,timer=setTimeout(()=>reject(Error('MCP report timeout')),10000);pending.set(id,msg=>{clearTimeout(timer);if(msg.result?.isError)reject(Error(JSON.stringify(msg)));else resolve(msg);});bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method:'tools/call',params:{name:'drover_report_artifact',arguments:args}})+'\n');});
 const report={report_id:'map1',reference:{kind:'file',host:'local',path:map},group:'doc',type:'doc',title:'Reported map'};await tool(report);await page.evaluate(id=>go('ws:'+id),ws);await page.waitForSelector('[data-artifact-type="map"]');
 const get=async()=> (await api('/artifacts')).artifact_data;const a=(await get()).artifacts.find(a=>a.title==='Reported map');assert.equal(a.classification.declared,'doc');assert.equal(a.classification.detected.artifact_type,'map');assert.equal((await api('/planning')).planning.maps.length,0);
 const card=`[data-artifact="${a.id}"]`;await page.select(card+' [data-artifact-type-form] select','doc');await page.$eval(card+' [data-artifact-type-form]',f=>f.requestSubmit());await page.waitForSelector(card+' [data-artifact-type="doc"]');await tool({...report,report_id:'map2',type:'map'});await page.evaluate(()=>refresh(true));assert.equal((await get()).artifacts.find(x=>x.id===a.id).classification.owner_override,'doc');
 await page.select(card+' [data-artifact-type-form] select','auto');await page.$eval(card+' [data-artifact-type-form]',f=>f.requestSubmit());await page.waitForSelector(card+' [data-artifact-type="map"]');
 page.once('dialog',d=>d.dismiss());await page.$eval(card+' [data-register-artifact-map]',e=>e.click());await pause(200);assert.equal((await api('/planning')).planning.maps.length,0);
 page.once('dialog',d=>{assert.match(d.message(),/does not start an agent or claim/);d.accept();});await page.$eval(card+' [data-register-artifact-map]',e=>e.click());await page.waitForFunction(()=>D.planning.maps.length===1);const registered=(await api('/planning')).planning.maps[0];assert.equal(registered.source.path,'.scratch/feature/map.md');assert.equal(registered.source.checkout,alias);
 assert.equal((await api('/run-summaries/v1')).runs.length,1);assert.match(readFileSync(join(dirname(map),'issues/01-task.md'),'utf8'),/Status: open/);assert(!readFileSync(join(dirname(map),'issues/01-task.md'),'utf8').includes('Drover claim:'));
 await tool(report);assert.equal((await get()).artifacts.find(x=>x.id===a.id).classification.declared,'map');await page.evaluate(id=>go('ws:'+id),ws);await page.waitForSelector(card+' [data-sel="map:'+registered.id+'"]');assert.equal((await get()).artifacts.length,1);assert.equal((await get()).attachments.length,1);
 const preview=await api('/artifacts/'+a.id+'/map-preview',{project_id:project});assert.equal((await api('/artifacts/'+a.id+'/register-map',preview)).map.id,registered.id);assert.equal((await api('/planning')).planning.maps.length,1);
 const notes=join(checkout,'.scratch/ancestor/map.md/notes');mkdirSync(join(notes,'issues'),{recursive:true});const descendant=join(notes,'spec.md');writeFileSync(descendant,'# Unmarked specification\n');await tool({report_id:'descendant',reference:{kind:'file',host:'local',path:descendant},group:'doc',type:'doc',title:'Descendant specification'});const descendantArtifact=(await get()).artifacts.find(x=>x.title==='Descendant specification');assert.equal(descendantArtifact.classification.detected.artifact_type,'doc');await page.evaluate(()=>refresh(true));await page.waitForSelector(`[data-artifact="${descendantArtifact.id}"] [data-artifact-type="doc"]`);assert.equal(await page.$(`[data-artifact="${descendantArtifact.id}"] [data-register-artifact-map]`),null);
 await tool({report_id:'doc',reference:{kind:'file',host:'local',path:doc},group:'doc',type:'map',title:'Actually generic'});await tool({report_id:'remote',reference:{kind:'file',host:'unreachable',path:map},group:'doc',type:'map',title:'Unavailable remote'});await page.evaluate(()=>refresh(true));
 const artifacts=(await get()).artifacts,plain=artifacts.find(a=>a.title==='Actually generic'),remote=artifacts.find(a=>a.title==='Unavailable remote');assert.equal(plain.classification.detected.artifact_type,'doc');assert.equal(remote.classification.detected,null);await page.waitForSelector(`[data-artifact="${remote.id}"] [data-artifact-type="doc"]`);assert.match(await page.$eval(`[data-artifact="${remote.id}"]`,e=>e.innerText),/Possible map/);
 await api('/artifacts/'+a.id+'/type',{owner_override:'doc'});bridge.kill();bridge=null;await stop();await start();await login();assert.equal((await get()).artifacts.find(x=>x.id===a.id).classification.owner_override,'doc');assert.equal((await api('/planning')).planning.maps.length,1);assert.deepEqual(errors,[]);
 console.log(`artifact types browser demo passed (${live?'real isolated Herdr':'synthetic Herdr'}): declaration disagreement, sticky override/restart, source-host isolation, possible-map fallback, explicit/cancelled/idempotent registration, tracked links and no dispatch/claims`);
} finally {bridge?.kill();await browser?.close();await stop();if(server?.exitCode===null)server.kill();rmSync(dir,{recursive:true,force:true});}
