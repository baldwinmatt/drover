import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real hub/spoke protocol + Chrome; synthetic SSH/Herdr, never a live host.
// Association must use current checkout + verified spoke/session, not host labels.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,realpathSync,mkdirSync,writeFileSync,readFileSync,rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),bin=join(root,'target/debug/drover');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=realpathSync(mkdtempSync(join(tmpdir(),'d15-context-'))),checkout=join(dir,'checkout'),socket=join(dir,'spoke.sock'),hubDir=join(dir,'hub');
mkdirSync(join(checkout,'.scratch/effort/issues'),{recursive:true});mkdirSync(hubDir);
const mapPath=join(checkout,'.scratch/effort/map.md');writeFileSync(mapPath,'# Context map\nLabel: wayfinder:map\n');writeFileSync(join(checkout,'.scratch/effort/issues/01-task.md'),'# Work\nType: build\nStatus: open\n');
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms)),children=[];let browser,bridge,hub;
const stop=async child=>{if(!child||child.exitCode!==null||child.signalCode!==null)return;const done=new Promise(r=>child.once('exit',r)),killer=setTimeout(()=>child.kill('SIGKILL'),3000);child.kill();await done;clearTimeout(killer);};
const startSpoke=async(label,session='demo')=>{const state=join(dir,label);mkdirSync(state,{recursive:true});const child=spawn(bin,['spoke','--state-dir',state,'--socket',socket,'--herdr-session',session,'--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh')],{stdio:'ignore'});children.push(child);for(let i=0;;i++){if(existsSync(join(state,'spoke-id')))return {child,id:readFileSync(join(state,'spoke-id'),'utf8').trim()};assert(i<100&&child.exitCode===null,'spoke startup');await pause(100);}};
try {
 const a=await startSpoke('spoke-a');
 hub=spawn(bin,['hub','--state-dir',hubDir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`,'--host','linux=fakehost','--ssh-bin',join(root,'tests/fixtures/fake-ssh.sh'),'--remote-drover',bin,'--spoke-socket',socket],{stdio:'ignore'});children.push(hub);
 for(let i=0;;i++){try{if(existsSync(authTokenPath(hubDir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage(),errors=[];page.setDefaultTimeout(20000);page.on('pageerror',e=>errors.push(String(e)));await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(hubDir),'utf8').trim());await page.waitForSelector('#project-name');
 const api=(path,body)=>page.evaluate(async(path,body)=>{const r=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});const v=await r.json();if(!r.ok)throw Error(v.error);return v;},path,body);
 const waitHost=async(state,id)=>{for(let i=0;;i++){const h=(await api('/hosts')).hosts.find(h=>h.id==='linux');if(h?.state===state&&(!id||h.spoke_id===id))return h;assert(i<150,'host observation '+state);await pause(100);}};
 await waitHost('connected',a.id);
 const project=(await api('/projects',{name:'Source contexts'})).project.id,ws=(await api('/projects/'+project+'/workstreams',{name:'Map artifacts'})).workstream.id;
 await api('/projects/'+project+'/execution',{default_host:'local',checkouts:{local:checkout,linux:checkout}});
 const old=(await api('/projects/'+project+'/maps',{host:'linux',path:'.scratch/effort/map.md',workstream_id:ws})).map;assert.equal(old.source.spoke_id,a.id);
 const run=(await api('/workstreams/'+ws+'/runs',{cwd:checkout,cli:'claude',host:'local'})).run;for(let i=0;;i++){const r=(await api('/run-summaries/v1')).runs.find(r=>r.id===run.id);if(r.pane_id)break;assert(i<100&&r.status!=='failed');await pause(100);}
 bridge=spawn(bin,['mcp','--socket',hubSocket(hubDir),'--run',run.id],{stdio:['pipe','pipe','inherit']});children.push(bridge);let buffer='',next=1;const pending=new Map();bridge.stdout.on('data',d=>{buffer+=d;for(;;){const end=buffer.indexOf('\n');if(end<0)break;const reply=JSON.parse(buffer.slice(0,end));buffer=buffer.slice(end+1);pending.get(reply.id)?.(reply);pending.delete(reply.id);}});
 const report=(id,title)=>new Promise((resolve,reject)=>{const request=next++,timer=setTimeout(()=>reject(Error('MCP report timeout')),20000);pending.set(request,msg=>{clearTimeout(timer);if(msg.result?.isError)reject(Error(JSON.stringify(msg)));else resolve(msg);});bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id:request,method:'tools/call',params:{name:'drover_report_artifact',arguments:{report_id:id,title,type:'map',group:'doc',reference:{kind:'file',host:'linux',path:mapPath}}}})+'\n');});
 await stop(a.child);const b=await startSpoke('spoke-b');assert.notEqual(a.id,b.id);await waitHost('identity_mismatch',b.id);await api('/hosts/linux/rebind',{spoke_id:b.id});await waitHost('connected',b.id);
 // A real report inspected by spoke B must never link the old A map.
 await report('on-b','Map on replacement spoke');await page.evaluate(async id=>{await refresh(true);go('ws:'+id);},ws);
 const artifact=(await api('/artifacts')).artifact_data.artifacts.find(a=>a.title==='Map on replacement spoke');assert.equal(artifact.classification.detected.verified,true);
 const card=`[data-artifact="${artifact.id}"]`;await page.waitForSelector(card);
 assert.equal(await page.$(card+' [data-sel="map:'+old.id+'"]'),null,'replacement spoke B linked stale map registered on spoke A');
 await page.waitForSelector(card+' [data-register-artifact-map]');
 // Explicit registration can establish a distinct map on B without changing A.
 const preview=await api('/artifacts/'+artifact.id+'/map-preview',{project_id:project});const current=(await api('/artifacts/'+artifact.id+'/register-map',preview)).map;assert.notEqual(current.id,old.id);assert.equal(current.source.spoke_id,b.id);await page.evaluate(()=>refresh(true));await page.waitForSelector(card+' [data-sel="map:'+current.id+'"]');
 assert.equal((await api('/planning')).planning.maps.find(m=>m.id===old.id).source.spoke_id,a.id);
 // The same host and absolute file do not override a changed checkout context.
 await api('/projects/'+project+'/execution',{default_host:'local',checkouts:{local:checkout,linux:dir}});await page.evaluate(()=>refresh(true));assert.equal(await page.$(card+' [data-sel="map:'+current.id+'"]'),null,'old checkout remained associated');await page.waitForSelector(card+' [data-register-artifact-map]');
 const updated=(await api('/projects/'+project+'/maps',{map_id:current.id,host:'linux',path:'checkout/.scratch/effort/map.md',workstream_id:ws})).map;assert.equal(updated.source.checkout,dir);await page.evaluate(()=>refresh(true));await page.waitForSelector(card+' [data-sel="map:'+current.id+'"]');
 assert.equal((await api('/planning')).planning.maps.length,2);assert.equal((await api('/run-summaries/v1')).runs.length,1);assert.match(readFileSync(join(checkout,'.scratch/effort/issues/01-task.md'),'utf8'),/Status: open/);assert.deepEqual(errors,[]);
 console.log('artifact map context browser regression passed: actual spoke A→B rebind, B report, no stale A link, explicit B registration, changed checkout exclusion and validated context restoration');
} finally {await browser?.close();await stop(bridge);await stop(hub);for(const child of children)await stop(child);rmSync(dir,{recursive:true,force:true});}
