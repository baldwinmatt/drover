import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import {activate,setValue} from './actions.mjs';
// Ticket 12: migration, independent names/slugs, scoped errors and defaults.
// Optional --live-herdr runs the same browser demo against an isolated real TUI.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const live=process.argv.includes('--live-herdr'),dir=mkdtempSync(join(tmpdir(),'d12-names-')),session='drover-names-'+Date.now();
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const historical={workstream_id:'w1',workflow_id:'f1',workflow_revision:1,workflow_name:'Original',host:'local',cwd:dir,cli:'claude',model:null,instructions:'Original instructions',prompt:'Original task',final_prompt:'Original instructions\n\nOriginal task'};
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p1',name:'Café'},{id:'p2',name:'Café'}],workstreams:[{id:'w1',project_id:'p1',name:'Task'}],runs:[{id:'r1',workstream_id:'w1',cli:'claude',cwd:dir,status:'failed',detail:'Synthetic historical run',herdr_session:session,pane_id:null,terminal_id:null,created_ms:1,launch:historical}]}));
let hub,browser,server;
const stop=async()=>{if(hub?.exitCode===null){const killer=setTimeout(()=>hub.kill('SIGKILL'),3000);const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;clearTimeout(killer);}};
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session',live?session:'demo',...(live?[]:['--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh')]),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});for(let i=0;;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
try {
 if(live){server=spawn('herdr',['--session',session,'server'],{stdio:'ignore'});for(let i=0;;i++){try{execFileSync('herdr',['--session',session,'api','snapshot'],{stdio:'ignore'});break;}catch{}assert(i<100,'isolated Herdr startup');await pause(100);}console.log(execFileSync('herdr',['--version'],{encoding:'utf8'}).trim());}
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage(),errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));
 const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());await page.waitForSelector('#project-name');};
 await login();
 if(live) await page.waitForFunction(()=>D.hosts.find(h=>h.id==='local')?.state==='connected'&&!D.panes.error,{polling:100});
 console.log(await browser.version());
 const api=(path,body)=>page.evaluate(async(path,body)=>{const r=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});return {ok:r.ok,...await r.json()};},path,body);
 const set=(selector,value)=>setValue(page,selector,value);
 const click=selector=>activate(page,selector);
 assert.equal(await page.evaluate(()=>proj('p1').slug),'cafe');assert.equal(await page.evaluate(()=>proj('p2').slug),'cafe-2');
 await page.evaluate(()=>go('proj:p1'));
 await set('[data-identity] [aria-label="Friendly name"]','Renamed café');await click('[data-identity] button');await page.waitForFunction(()=>proj('p1').name==='Renamed café');assert.equal(await page.evaluate(()=>proj('p1').slug),'cafe');
 await set('[data-identity] [aria-label="Slug"]','cafe-2');await click('[data-identity] button');await page.waitForFunction(()=>document.getElementById('banner').innerText.includes('already reserved'));assert.equal(await page.evaluate(()=>proj('p1').slug),'cafe');
 await set('[data-identity] [aria-label="Slug"]','renamed');await click('[data-identity] button');await page.waitForFunction(()=>proj('p1').slug==='renamed');
 assert.equal((await api('/references/resolve',{reference:'cafe'})).ok,false);assert.equal((await api('/references/resolve',{reference:'renamed/task'})).workstream.id,'w1');
 await set('#filter','renamed');assert(await page.$('#rail .desktop-tree [data-sel="proj:p1"]'));assert.equal(await page.$('#rail .desktop-tree [data-sel="proj:p2"]'),null);await set('#filter','');
 await set('[data-execution] [aria-label="Project default host"]','local');await set('[data-execution] [aria-label="Local project checkout"]',dir+'/new-checkout');await click('[data-execution] button');await page.waitForFunction(()=>proj('p1').checkouts.local?.endsWith('/new-checkout'),{polling:100});
 assert.deepEqual((await api('/runs/r1/detail/v1')).run.launch,{agent_kind:'none',...historical});
 await page.evaluate(()=>go('ws:w1'));await set('[data-identity] [aria-label="Friendly name"]','Renamed task');await set('[data-identity] [aria-label="Slug"]','new-task');await click('[data-identity] button');await page.waitForFunction(()=>wsOf('w1').slug==='new-task');
 await set('#filter','new-task');assert(await page.$('#rail .desktop-tree [data-sel="ws:w1"]'));await set('#filter','');
 await set('#project-name','Typed project');await set('[aria-label="New project slug"]','typed');await click('#project-form button');await page.waitForFunction(()=>D.projects.some(p=>p.slug==='typed'));
 assert.equal((await api('/projects',{name:'Duplicate',slug:'typed'})).ok,false);assert.equal((await api('/projects',{name:'Bad',slug:'UPPER'})).ok,false);
 await page.evaluate(()=>go('proj:p1'));await set('[aria-label="New workstream name"]','Typed task');await set('[aria-label="New workstream slug"]','typed-task');await click('[data-newws] button');await page.waitForFunction(()=>D.workstreams.some(w=>w.slug==='typed-task'));
 assert.equal((await api('/projects/p1/workstreams',{name:'Duplicate',slug:'typed-task'})).ok,false);assert.equal((await api('/projects/p2/workstreams',{name:'Other',slug:'typed-task'})).ok,true);
 await stop();await start();await login();assert.equal(await page.evaluate(()=>proj('p1').slug),'renamed');assert.equal(await page.evaluate(()=>proj('p1').name),'Renamed café');assert.equal(await page.evaluate(()=>wsOf('w1').slug),'new-task');assert.deepEqual((await api('/runs/r1/detail/v1')).run.launch,{agent_kind:'none',...historical});assert.deepEqual(errors,[]);
 console.log(`names browser demo passed (${live?'real isolated Herdr':'synthetic Herdr'}): deterministic upgrade, independent rename, stale reference refusal, typed creation/collisions, scoped slugs, filter, defaults, immutable historical launch and restart`);
}catch(e){console.error(e);throw e;}finally{await browser?.close();await stop();if(server?.exitCode===null)server.kill();rmSync(dir,{recursive:true,force:true});}
