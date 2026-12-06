import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Actual Chrome and hub; synthetic Markdown and the fake Herdr fixture. No agent CLI starts.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,writeFileSync,readFileSync,renameSync,rmSync,realpathSync} from 'node:fs';
import {resolve,dirname,join} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import {tmpdir} from 'node:os';
import {randomUUID} from 'node:crypto';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),binary=resolve(process.env.DROVER_BINARY??join(root,'target/debug/drover')),dir=mkdtempSync(join(realpathSync(tmpdir()),'drover-maplife-')),checkout=join(dir,'checkout'),session='drover-maplife-'+randomUUID().replaceAll('-','').slice(0,12);
const childEnv=Object.fromEntries(Object.entries(process.env).filter(([key])=>!key.startsWith('HERDR_')&&!key.startsWith('FAKE_')));
const herdrBin=join(root,'tests/fixtures/fake-herdr.sh');
mkdirSync(join(checkout,'issues'),{recursive:true});
const mapText='# Lifecycle demo\n\n## Decisions so far\n',ticketText='# Work 1\nType: task\nStatus: open\n\n## Demo\nOriginal synthetic fixture.\n';
writeFileSync(join(checkout,'map.md'),mapText);writeFileSync(join(checkout,'issues/01-work.md'),ticketText);
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
let hub,browser;
const stop=async p=>{if(!p||p.exitCode!==null||p.signalCode!==null)return;const done=new Promise(r=>p.once('exit',r));p.kill();await done;};
try {
 hub=spawn(binary,['hub','--state-dir',join(dir,'state'),'--herdr-session',session,'--herdr-bin',herdrBin,'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:childEnv});
 for(let i=0;;i++){try{if(existsSync(join(dir,'state/auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p)),headless:true,args:['--no-sandbox'],env:childEnv});
 const page=await browser.newPage(),errors=[],dialogs=[];let answer=true;
 page.on('pageerror',e=>errors.push(String(e)));
 page.on('dialog',async d=>{dialogs.push(d.message());await (answer?d.accept():d.dismiss());});
 const act=async sel=>{const n=dialogs.length;for(let i=0;i<20&&dialogs.length===n;i++){const seen=new Promise(r=>page.once("dialog",()=>r(true)));await page.$eval(sel,e=>e.click()).catch(()=>{});await Promise.race([seen,new Promise(r=>setTimeout(r,1500,false))]);}assert(dialogs.length>n,"no confirmation for "+sel);};
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(join(dir,'state/auth-token'),'utf8').trim());await page.waitForSelector('#project-name');
 const api=(p,b)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});const v=await r.json();if(!r.ok)throw Error(v.error);return v;},p,b);
 const project=(await api('/projects',{name:'Lifecycle demo'})).project.id,ws=(await api('/projects/'+project+'/workstreams',{name:'Synthetic work'})).workstream.id;
 await api('/projects/'+project+'/execution',{default_host:'local',checkouts:{local:checkout}});
 const map=(await api('/projects/'+project+'/maps',{host:'local',path:'map.md',workstream_id:ws})).map.id;
 const show=async(sel)=>{await page.evaluate(async sel=>{await refresh(true);go(sel);},sel);};
 const mapNeeds=()=>page.evaluate(map=>allNeeds().filter(n=>n.kind==='map'&&n.map.id===map).length,map);
 const stored=()=>api('/planning').then(v=>v.planning);
 await show('map:'+map);await page.waitForSelector('[data-map-summary]');
 assert.equal(await mapNeeds(),1);
 // Cancelling the single confirmation changes nothing.
 answer=false;await act('[data-map-lifecycle][data-action="archive"]');await page.waitForFunction(()=>true);await new Promise(r=>setTimeout(r,300));
 assert.equal(dialogs.length,1);assert.equal((await stored()).maps[0].archive,null);
 // Archive: the preview shows counts and the source path and says the source is untouched.
 answer=true;await act('[data-map-lifecycle][data-action="archive"]');await page.waitForSelector('[data-map-archived]');
 assert.match(dialogs[1],/Archive this map\?/);assert.match(dialogs[1],/Linked runs: 0/);assert.match(dialogs[1],/Attachments: 0/);assert.match(dialogs[1],/Claims: 0/);assert.match(dialogs[1],/map\.md/);assert.match(dialogs[1],/source file is not touched/);
 assert.equal(await mapNeeds(),0,'archived map leaves Needs you');
 assert.equal(await page.$('[data-refresh-map]'),null,'refresh is off');
 assert.equal(await page.$('[data-map-ticket] [data-source-preview]'),null,'dispatch is off');
 assert.equal(await page.$eval('[data-map-ticket] [data-map-answer]',e=>e.disabled),true);
 assert.equal(await page.$('#rail .row.map[data-sel="map:'+map+'"]'),null,'archived map is hidden from default lists');
 // The registration form refuses a duplicate and points at Restore.
 const duplicate=await api('/projects/'+project+'/maps',{host:'local',path:'map.md',workstream_id:ws}).then(()=>null,e=>e.message);assert.match(duplicate,/archived map .*Restore/);
 await show('proj:'+project);await page.waitForSelector('[data-archived-maps]');
 assert.match(await page.$eval('[data-archived-maps] summary',e=>e.textContent),/Archived maps \(1\)/);
 await page.$eval('[data-archived-maps]',e=>{e.open=true;});
 await act('[data-archived-maps] [data-map-lifecycle][data-action="restore"]');await page.waitForFunction(()=>!document.querySelector('[data-archived-maps]'));
 assert.match(dialogs[2],/Restore this map\?/);assert.equal((await stored()).maps[0].archive,null);assert.equal(await mapNeeds(),1,'restored map returns to Needs you');
 // Detach, with the source missing: hub state only, the source is never read.
 renameSync(checkout,checkout+'.away');
 await show('map:'+map);await page.waitForSelector('[data-map-lifecycle][data-action="detach"]');
 await act('[data-map-lifecycle][data-action="detach"]');await page.waitForFunction(map=>!mapOf(map),{},map);
 renameSync(checkout+'.away',checkout);
 assert.match(dialogs[3],/Detach this map permanently\?/);assert.match(dialogs[3],/detached map: Lifecycle demo/);assert.match(dialogs[3],/source file is not touched/i);
 assert.equal(readFileSync(join(checkout,'map.md'),'utf8'),mapText);assert.equal(readFileSync(join(checkout,'issues/01-work.md'),'utf8'),ticketText);
 const planning=await stored();assert.deepEqual(planning.maps,[]);assert.equal(planning.detached[map].title,'Lifecycle demo');
 assert.equal(await page.evaluate(()=>sel),'proj:'+project,'selection leaves the detached map');
 // Synthetic proof: a run record that named the map now reads as a detached map.
 const crumb=await page.evaluate(map=>sourceCrumb({source_request_id:'req',source_preview:{source:{kind:'map',map_id:map,ticket:1}}}),map);
 assert.match(crumb,/detached map: Lifecycle demo/);assert.doesNotMatch(crumb,/data-sel|href/);
 // Re-registering the same source starts clean with a fresh id.
 const fresh=(await api('/projects/'+project+'/maps',{host:'local',path:'map.md',workstream_id:ws})).map;assert.notEqual(fresh.id,map);assert.equal(fresh.registration_revision,1);assert.deepEqual(fresh.retired_numbers,[]);
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',browser:await browser.version(),proof:'synthetic fixture and fake Herdr; real Chrome and hub; no agent CLI started',binary}));
} finally {await browser?.close();await stop(hub);rmSync(dir,{recursive:true,force:true});}
