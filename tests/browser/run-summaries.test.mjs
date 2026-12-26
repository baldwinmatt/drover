import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import {activate,setValue} from './actions.mjs';
// Real Chrome/hub: compact polling, explicit details, pagination, old attention.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,ledgerFile,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const dir=mkdtempSync(join(tmpdir(),'d37-'));
const prompt='PRIVATE_LAUNCH_TEXT_'.repeat(100);
const runs=Array.from({length:56},(_,i)=>({id:'run_'+i,custom_name:i===2?'Old audit':null,workstream_id:'w',cli:'claude',cwd:dir,status:i===0?'unknown':i===1?'running':'failed',detail:'Retained historical run',herdr_session:'demo',pane_id:null,terminal_id:null,no_herdr_launch_attempt:i===55,created_ms:i+1,launch_prompt_outcome:i===0?'delivery_unknown':null,launch:{workstream_id:'w',workflow_id:'wf',workflow_revision:1,workflow_name:'History',host:'local',cwd:dir,cli:'claude',model:null,instructions:prompt,prompt,final_prompt:prompt}}));
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'History',priority:'now'}],workstreams:[{id:'w',project_id:'p',name:'All runs',priority:'now'},{id:'old',project_id:'p',name:'Old workstream',priority:'now'}],runs:runs.map(r=>r.id==='run_1'?{...r,workstream_id:'old',pane_id:'w1:p1',terminal_id:'term_1',launch:{...r.launch,workstream_id:'old'}}:r),questions:[]}));
writeFileSync(ledgerFile(dir),JSON.stringify({id:'old-history-reference',at_ms:Date.now(),kind:'run_launched',actor:'owner',project_id:'p',project_name:'History',workstream_id:'w',workstream_name:'All runs',run_id:'run_3',artifact_id:null,reference:null,outcome:null})+'\n');
const panes=join(dir,'panes.json');
const snapshot=ids=>JSON.stringify({result:{panes:ids.map(id=>({pane_id:'w1:p'+id,terminal_id:'term_'+id,workspace_id:'w1',tab_id:'w1:t'+id,agent:'claude'}))}});
writeFileSync(panes,snapshot([1,2]));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_OUTAGE:join(dir,'outage'),FAKE_HERDR_PANES:panes}});
let browser;
const outage=join(dir,'outage');
try {
 for(let i=0;;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub failed');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage(),requests=[],errors=[];
 await page.bringToFront();
 page.on('request',r=>requests.push(new URL(r.url()).pathname));page.on('pageerror',e=>errors.push(String(e)));
 const api=(path,body)=>page.evaluate(async(path,body)=>{const response=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)});const value=await response.json();if(!response.ok)throw Error(value.error);return value;},path,body);
 const observePolling=async()=>{const before=requests.filter(path=>path==='/api/snapshot').length,deadline=Date.now()+10000;while(Date.now()<deadline){if(requests.filter(path=>path==='/api/snapshot').length>=before+2)return;await new Promise(resolve=>setTimeout(resolve,100));}assert.fail('visible page did not poll the snapshot');};
 await page.goto(`http://127.0.0.1:${port}/#ws:w`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());
 await page.waitForSelector('[data-run="run_55"]');
 await page.waitForSelector('[data-pane="w1:p2"]');
 assert.equal(await page.$('[data-pane="w1:p1"]'),null,'another workstream already tracks this pane');

 await page.waitForSelector('[data-workstream-history] [data-sel="run:run_3"]',{timeout:3000});
 await page.waitForFunction(()=>document.querySelector('[data-workstream-history] [data-sel="run:run_3"]')?.textContent==='Agent 3',{timeout:3000});
 assert(requests.includes('/api/snapshot'),'polling must request the snapshot');
 assert(!requests.includes('/api/overview'),'polling also read a part by itself');
 assert(!requests.includes('/api/runs'),'polling requested the legacy full list');
 assert(!requests.some(p=>p.endsWith('/detail/v1')),'unopened run details fetched eagerly');
 assert.equal(await page.$$eval('#workspace-attention [data-sel="t:run_0"]',e=>e.length),1,'older uncertainty vanished from attention');
 await observePolling();
 assert(!requests.some(p=>p.endsWith('/detail/v1')),'background polling fetched details');
 // An unchanged state comes back as a 304, and the page takes the new observation times from it.
 await page.waitForResponse(response=>response.url().includes('/api/snapshot')&&response.status()===304,{timeout:10000});
 assert.equal(await page.evaluate(async()=>{
  const original=window.fetch,kept=heldSnapshot;
  heldSnapshot={etag:'"held"',body:{volatile:['/hosts/a~1b/0/last_seen_ms'],hosts:{'a/b':[{last_seen_ms:1}]}}};
  window.fetch=async()=>new Response(null,{status:304,headers:{'x-drover-volatile':'[7]'}});
  try{return (await readSnapshot('')).hosts['a/b'][0].last_seen_ms;}finally{window.fetch=original;heldSnapshot=kept;}
 }),7);
 // The global page excludes old attention/reference cache rows until loaded.
 await page.evaluate(()=>go('runs:'));await page.waitForSelector('.all-runs-table');
 assert.equal(await page.$$eval('.all-runs-table tbody tr',rows=>rows.length),50);
 assert.equal(await page.$('.all-runs-table [data-run="run_0"]'),null,'old actionable cache row is outside this page');
 assert.equal(await page.$('.all-runs-table [data-run="run_3"]'),null,'history reference is outside this page');
 assert.equal(await page.$$eval('#workspace-attention [data-sel="t:run_0"]',rows=>rows.length),1,'old actionable row remains in the real queue');
 assert.match(await page.$eval('#detail',e=>e.innerText),/50 shown · 50 of 56 retained runs loaded/);
 {const first=await api('/runs/run_55/archive',{});if(!first.ok)await api('/runs/run_55/archive',{acknowledged:first.warnings.map(w=>w.key)});}await page.evaluate(()=>refresh(true));assert.equal(await page.$('.all-runs-table [data-run="run_55"]'),null);assert.match(await page.$eval('#detail',e=>e.innerText),/49 shown · 50 of 56 retained runs loaded/);await activate(page,'#rail [data-include-archived]');await page.waitForSelector('.all-runs-table [data-run="run_55"]');assert.equal(await page.$$eval('.all-runs-table tbody tr',rows=>rows.length),50,'Include archived preserves page membership');await api('/runs/run_55/restore',{});await activate(page,'#rail [data-include-archived]');await page.evaluate(()=>refresh(true));await page.waitForSelector('.all-runs-table [data-run="run_55"]');
 await activate(page,'#detail [data-load-more-runs]');await page.waitForSelector('.all-runs-table [data-run="run_0"]');
 assert.equal(await page.$$eval('.all-runs-table tbody tr',rows=>new Set(rows.map(r=>r.dataset.run)).size),56);
 assert.match(await page.$eval('#detail',e=>e.innerText),/56 shown · 56 of 56 retained runs loaded/);
 await setValue(page,'#filter','Old audit');await page.waitForFunction(()=>runPage?.search==='Old audit');
 assert.deepEqual(await page.$$eval('.all-runs-table tbody tr',rows=>rows.map(r=>r.dataset.run)),['run_2']);
 assert.match(await page.$eval('#detail',e=>e.innerText),/1 shown · 1 of 1 retained runs loaded/);
 assert.equal(await page.$eval('#rail [data-reading-key="navigation:runs"] .meta',e=>e.textContent),'56','global navigation count is independent of the search page');
 assert.equal(await page.$$eval('#workspace-attention [data-sel="t:run_0"]',rows=>rows.length),1);
 await setValue(page,'#filter','');await page.waitForFunction(()=>runPage?.search==='');
 // Preserve an actual server search page while observing a later real rename.
 // Its returned membership remains authoritative until the next search read.
 await page.evaluate(()=>clearInterval(timer));const projectSlug=await page.evaluate(()=>proj('p').slug);await api('/projects/p/edit',{name:'History search fixture',slug:projectSlug});await setValue(page,'#filter','History search fixture');await page.waitForFunction(()=>runPage?.search==='History search fixture');const searchIds=await page.$$eval('.all-runs-table tbody tr',rows=>rows.map(r=>r.dataset.run));assert.equal(searchIds.length,50);
 await api('/projects/p/edit',{name:'Renamed after search snapshot',slug:projectSlug});const renamed=(await api('/overview')).projects;await page.evaluate(projects=>{D.projects=projects;render();},renamed);assert.deepEqual(await page.$$eval('.all-runs-table tbody tr',rows=>rows.map(r=>r.dataset.run)),searchIds,'a later name observation cannot re-filter the authoritative search page');
 await api('/projects/p/edit',{name:'History',slug:projectSlug});await setValue(page,'#filter','');await page.evaluate(async()=>{await refresh(true);timer=setInterval(()=>refresh(false),2000);});await page.evaluate(()=>go('ws:w'));await page.waitForSelector('[data-run="run_55"]');
 await activate(page,'[data-run="run_55"]');await page.waitForSelector('[data-final-prompt]');
 assert.equal(await page.$eval('[data-final-prompt]',e=>e.textContent),prompt);
 const details=requests.filter(p=>p.endsWith('/detail/v1')).length;assert.equal(details,1);
 await observePolling();
 assert.equal(requests.filter(p=>p.endsWith('/detail/v1')).length,details,'polling refetched immutable launch payload');
 await page.type('#filter','Old audit');await page.waitForSelector('#rail .desktop-tree [data-sel="ws:w"]',{visible:true,timeout:3000});
 await setValue(page,'#filter','');
 await activate(page,'#rail .desktop-tree [data-sel="ws:old"]');await page.waitForSelector('[data-run="run_1"]',{timeout:3000});
 await activate(page,'#rail .desktop-tree [data-sel="ws:w"]');await page.waitForSelector('[data-load-more-runs]');await activate(page,'[data-load-more-runs]');await page.waitForSelector('[data-run="run_2"]');
 assert.equal(await page.$$eval('#detail [data-run]',e=>e.length),55,'pagination hid or duplicated retained history');
 await activate(page,'#workspace-attention [data-sel="t:run_0"]');await page.waitForSelector('[data-final-prompt]');
 await activate(page,'#rail .desktop-tree [data-sel="ws:w"]');await page.waitForSelector('[data-run="run_55"]');
 await activate(page,'#workspace-attention [data-sel="t:run_0"]');await page.waitForSelector('[data-final-prompt]',{timeout:3000});
 assert.equal(await page.$eval('[data-final-prompt]',e=>e.textContent),prompt,'cached attention details vanished on reopening');
 writeFileSync(outage,'offline');await observePolling();
 await activate(page,'#rail [data-sel="host:local"]');await page.waitForSelector('#detail [data-sel="run:run_1"]',{timeout:3000});
 assert.match(await page.$eval('#detail',e=>e.textContent),/2 runs affected/);
 assert.deepEqual(errors,[]);console.log('run summaries browser passed: compact polling, cached explicit details, complete pagination and old attention');
} finally {if(browser)await browser.close();if(hub.exitCode===null){const exited=new Promise(r=>hub.once('exit',r));hub.kill();await exited;}rmSync(dir,{recursive:true,force:true});}
