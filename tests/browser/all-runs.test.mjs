import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// All agent runs: hub-side sorting over every page, selection across refreshes and bulk archive.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {activate,setValue} from './actions.mjs';
import {freePort,tempDir} from './fixture.mjs';
import {spawn} from 'node:child_process';
import {existsSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const dir=tempDir('dar-');
// Run i is "job i", newest last. Runs 0 and 1 are still running, so they carry warnings; the rest never started.
const runs=Array.from({length:60},(_,i)=>({id:'run_'+i,custom_name:'job '+i,workstream_id:'w',cli:'claude',cwd:dir,detail:'Retained run',herdr_session:'demo',created_ms:i+1,
  ...(i<2?{status:'running',pane_id:'w1:p'+i,terminal_id:'term_'+i,herdr_target:{backend:'tui',session:'demo'}}:{status:'failed',pane_id:null,terminal_id:null,no_herdr_launch_attempt:true})}));
writeFileSync(stateFile(dir),JSON.stringify({local_herdr_target:{backend:'tui',session:'demo'},projects:[{id:'p',name:'Bulk',priority:'now'}],workstreams:[{id:'w',project_id:'p',name:'Runs',priority:'now'}],runs,questions:[]}));
const panes=join(dir,'panes.json');
const snapshot=ids=>JSON.stringify({result:{panes:ids.map(id=>({pane_id:'w1:p'+id,terminal_id:'term_'+id,workspace_id:'w1',tab_id:'w1:t'+id,agent:'claude'}))}});
writeFileSync(panes,snapshot([]));
const port=await freePort();
const hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_PANES:panes}});
let browser;
try {
  for(let i=0;;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub failed');await new Promise(r=>setTimeout(r,100));}
  browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
  const page=await browser.newPage(),errors=[];
  await page.setViewport({width:1400,height:900});
  page.on('pageerror',e=>errors.push(String(e)));
  await page.goto(`http://127.0.0.1:${port}/#runs:`);
  await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());
  await page.waitForSelector('.all-runs-table [data-run="run_59"]');

  const rows=()=>page.$$eval('.all-runs-table tbody tr',trs=>trs.map(tr=>tr.dataset.run));
  const bar=()=>page.$eval('.run-selection',e=>e.textContent);
  const archived=()=>page.evaluate(async()=>(await api('/run-summaries/v1?limit=200')).runs.filter(r=>r.archived_ms).map(r=>r.id).sort());
  const waitFirstRow=id=>page.waitForFunction(id=>document.querySelector('.all-runs-table tbody tr')?.dataset.run===id,{},id);

  // Sorting covers runs the first page never loaded, and keeps paging.
  await activate(page,'[data-sort-runs="name"]');
  await waitFirstRow('run_0');
  assert.deepEqual((await rows()).slice(0,3),['run_0','run_1','run_2']);
  assert.equal(await page.$eval('th[aria-sort]',e=>e.getAttribute('aria-sort')),'ascending');
  await activate(page,'[data-load-more-runs]');
  await page.waitForFunction(()=>document.querySelectorAll('.all-runs-table tbody tr').length===60);
  assert.deepEqual(await rows(),runs.map(r=>r.id));
  await page.evaluate(()=>refresh(true));
  assert.deepEqual(await rows(),runs.map(r=>r.id),'the order was lost on refresh');
  await activate(page,'[data-sort-runs="name"]');
  await waitFirstRow('run_59');
  assert.equal(await page.$eval('th[aria-sort]',e=>e.getAttribute('aria-sort')),'descending');
  await activate(page,'[data-sort-runs="name"]');
  await page.waitForFunction(()=>!document.querySelector('th[aria-sort]')&&runPage.runs[0].id==='run_59');

  // The header box selects the shown runs; all matching is a separate, stated choice.
  await page.evaluate(()=>{runPageCount=1;return refresh(true);});
  await activate(page,'[data-select-shown]');
  await page.waitForSelector('[data-select-matching]');
  assert.match(await bar(),/50 selected\. All 50 shown runs selected\. Select all 60 matching runs/);
  await activate(page,'[data-select-matching]');
  await page.waitForFunction(()=>runSelection.size===60);
  assert.match(await bar(),/60 selected \(10 not shown\)\. All 60 matching unarchived runs are selected/);
  await activate(page,'[data-clear-selection]');
  for(const id of ['run_58','run_59']) await activate(page,`[data-select-run="${id}"]`);
  await page.focus('[data-select-run="run_59"]');
  await page.evaluate(()=>refresh(true));
  assert.equal(await page.evaluate(()=>document.activeElement.dataset.selectRun),'run_59');
  assert(await page.$eval('[data-select-run="run_58"]',e=>e.checked));
  assert(await page.$eval('[data-select-shown]',e=>e.indeterminate));

  // Selected runs stay selected when a search hides them.
  await setValue(page,'#filter','job 5');
  await page.waitForFunction(()=>runPage?.search==='job 5'&&!document.querySelector('[data-run="run_1"]'));
  await setValue(page,'#filter','job 1');
  await page.waitForFunction(()=>runPage?.search==='job 1'&&document.querySelector('[data-run="run_1"]'));
  assert.match(await bar(),/2 selected \(2 not shown\)/);
  await setValue(page,'#filter','');
  await page.waitForFunction(()=>runPage?.search==='');
  // The oldest two are on the second page of the newest-first order.
  await activate(page,'[data-load-more-runs]');
  await page.waitForSelector('[data-select-run="run_0"]');
  for(const id of ['run_0','run_1']) await activate(page,`[data-select-run="${id}"]`);

  // One summary, grouped by run, before anything changes.
  await activate(page,'[data-bulk-preview]');
  await page.waitForSelector('[data-bulk-confirm]');
  assert.deepEqual(await page.$$eval('[data-bulk-warnings]',e=>e.map(x=>x.dataset.bulkWarnings).sort()),['run_0','run_1']);
  assert.deepEqual(await page.$$eval('[data-bulk-warnings="run_0"] [data-warning]',e=>e.map(x=>x.dataset.warning)),['unfinished']);
  assert.match(await page.$eval('[data-bulk-archive]',e=>e.innerText),/No warnings \(2\)/);
  assert.deepEqual(await archived(),[]);

  // run_1's pane reappears after the summary: it is asked about again, the others are archived.
  writeFileSync(panes,snapshot([1]));
  await activate(page,'[data-bulk-confirm]');
  await page.waitForFunction(()=>document.querySelector('[data-bulk-archive] h3')?.textContent.startsWith('Warnings changed for 1 run'));
  assert.deepEqual(await page.$$eval('[data-bulk-warnings="run_1"] [data-warning]',e=>e.map(x=>x.dataset.warning)),['live_pane','unfinished']);
  assert.deepEqual(await archived(),['run_0','run_58','run_59']);
  await activate(page,'[data-bulk-close]');
  const result=await page.$eval('[data-bulk-archive]',e=>e.innerText);
  assert.match(result,/Archived \(3\)/);
  assert.match(result,/Not archived \(1\)[\s\S]*job 1 · Its warnings changed/);
  assert.match(await bar(),/1 selected/,'the run left behind stays selected');
  assert.deepEqual(await archived(),['run_0','run_58','run_59']);

  // Alone, a changed run is still visibly asked about again, and the selection is frozen meanwhile.
  writeFileSync(panes,snapshot([]));
  await activate(page,'[data-bulk-preview]');
  await page.waitForSelector('[data-bulk-confirm]');
  assert(await page.$eval('[data-select-run="run_1"]',e=>e.disabled));
  assert(await page.$eval('[data-clear-selection]',e=>e.disabled));
  writeFileSync(panes,snapshot([1]));
  await activate(page,'[data-bulk-confirm]');
  await page.waitForFunction(()=>document.querySelector('[data-bulk-archive] h3')?.textContent.startsWith('Warnings changed for 1 run'));
  assert.deepEqual(await archived(),['run_0','run_58','run_59']);

  // Confirming the new summary archives it.
  await activate(page,'[data-bulk-confirm]');
  await page.waitForFunction(()=>document.querySelector('[data-bulk-archive] h3')?.textContent==='Bulk archive result');
  assert.deepEqual(await archived(),['run_0','run_1','run_58','run_59']);
  assert.deepEqual(errors,[]);
  console.log(JSON.stringify({ok:true,checks:['sort','selection','bulk-archive']}));
} finally {
  await browser?.close();
  hub.kill();
  rmSync(dir,{recursive:true,force:true});
}
