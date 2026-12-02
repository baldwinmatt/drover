// Ticket 22: workflow revisions, preview and priority queue through real Chrome.
import puppeteer from 'puppeteer-core';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=mkdtempSync(join(tmpdir(),'d22-ui-'));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const run=(id,ws,extra={})=>({id,workstream_id:ws,cli:'claude',cwd:dir,status:'unknown',detail:'Synthetic run',herdr_session:'demo',pane_id:null,terminal_id:null,created_ms:1,...extra});
const question=(id,r,ms,status='waiting')=>({id,run_id:r,text:id,choices:[],asked_ms:ms,status,...(status==='answer_saved'?{answer:'saved',answered_ms:ms+1}:{})});
writeFileSync(join(dir,'state.json'),JSON.stringify({projects:[{id:'p',name:'Priority demo',priority:'parked',default_host:'local',checkouts:{local:dir}}],workstreams:[{id:'wnow',project_id:'p',name:'Now work',priority:'now'},{id:'wnext',project_id:'p',name:'Next work',priority:'next'},{id:'wpark',project_id:'p',name:'Parked work',priority:'parked'}],runs:[run('rnow','wnow'),run('rnext','wnext'),run('rpark','wpark'),run('runcertain','wnow',{attention_since_ms:100,launch_prompt_outcome:'delivery_unknown'})],questions:[question('qnow','rnow',200),question('qnext','rnext',300),question('qsaved','rnext',50,'answer_saved'),question('qpark','rpark',400)]}));
const hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
let browser;
try{
 for(let i=0;;i++){try{if(existsSync(join(dir,'auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null);await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage();const click=selector=>page.$eval(selector,e=>e.click());const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await page.type('#token',readFileSync(join(dir,'auth-token'),'utf8').trim());await click('#login-form button');await page.waitForSelector('#project-name');
 const queue=()=>page.$$eval('#rail .qrow',rows=>rows.map(r=>r.dataset.sel));
 assert.deepEqual(await queue(),['t:runcertain','q:qnow','q:qsaved','q:qnext']);assert.match(await page.$eval('#hidden-needs',e=>e.innerText),/1 items hidden/);
 // Project priority does not override the questions' workstream priority.
 if(!await page.$('#rail [data-sel="ws:wpark"]')) await click('[data-tog="p"]');await click('#rail [data-sel="ws:wpark"]');await click('[aria-label="Raise workstream priority"]');await page.waitForSelector('[data-priority="later"]');await click('[aria-label="Raise workstream priority"]');await page.waitForSelector('[data-priority="next"]');
 assert.deepEqual(await queue(),['t:runcertain','q:qnow','q:qsaved','q:qnext','q:qpark']);assert.match(await page.$eval('#queue-toast',e=>e.innerText),/5 in Needs you \(\+1\)/);
 await click('[aria-label="Lower workstream priority"]');await page.waitForSelector('[data-priority="later"]');assert.equal((await queue()).length,4);assert.match(await page.$eval('#hidden-needs',e=>e.innerText),/1 items hidden/);
 // Hidden questions stay accessible on their run, also on the phone layout.
 await page.setViewport({width:390,height:844});await page.evaluate(()=>go('run:rpark'));assert.match(await page.$eval('#questions',e=>e.innerText),/qpark/);await page.evaluate(()=>go('ws:wpark'));await click('[data-back]');assert.equal((await queue()).length,4);await page.setViewport({width:1200,height:850});
 await page.evaluate(()=>go('proj:p'));
 const set=async(selector,value)=>{await page.$eval(selector,(e,v)=>{e.value=v;e.dispatchEvent(new Event('input',{bubbles:true}));},value);};
 await set('[data-workflow="new"] [aria-label="Workflow name"]','Review');await set('[data-workflow="new"] [aria-label="Reusable instructions"]','First instructions');await set('[data-workflow="new"] [aria-label="Default CLI (optional)"]','claude');await set('[data-workflow="new"] [aria-label="Default model (optional)"]','sonnet');await click('[data-workflow="new"] button');
 await page.waitForFunction(()=>document.querySelectorAll('[data-workflow]').length===2);const fid=await page.$eval('[data-workflow]:not([data-workflow="new"])',e=>e.dataset.workflow);
 await page.evaluate(()=>go('ws:wnow'));await set('[aria-label="Task prompt"]','First task');await click('[data-workflow-preview] button');await page.waitForSelector('[data-preview]');assert.match(await page.$eval('[data-preview]',e=>e.innerText),/revision 1[\s\S]*claude[\s\S]*First instructions[\s\S]*First task/);await click('[data-confirm-launch]');await page.waitForFunction(async()=>{const r=await(await fetch('/api/runs')).json();return r.runs.some(x=>x.launch?.workflow_revision===1);});
 await page.evaluate(()=>go('proj:p'));await set(`[data-workflow="${fid}"] [aria-label="Reusable instructions"]`,'Second instructions');await set(`[data-workflow="${fid}"] [aria-label="Default CLI (optional)"]`,'codex');await set(`[data-workflow="${fid}"] [aria-label="Default model (optional)"]`,'gpt-5.4');await click(`[data-workflow="${fid}"] button`);await page.waitForFunction(()=>document.querySelector('[data-workflow]:not([data-workflow="new"])').innerText.includes('revision 2'));
 await page.evaluate(()=>go('ws:wnow'));await set('[aria-label="Task prompt"]','Second task');await click('[data-workflow-preview] button');await page.waitForSelector('[data-preview]');assert.match(await page.$eval('[data-preview]',e=>e.innerText),/revision 2[\s\S]*codex[\s\S]*Second instructions/);await click('[data-confirm-launch]');await page.waitForFunction(async()=>{const r=await(await fetch('/api/runs')).json();return r.runs.some(x=>x.launch?.workflow_revision===2);});
 const runs=await page.evaluate(async()=>{const r=await(await fetch('/api/runs')).json();return r.runs.filter(x=>x.launch);});assert.equal(runs.length,2);assert.equal(runs[0].launch.final_prompt,'First instructions\n\nFirst task');assert.equal(runs[1].launch.final_prompt,'Second instructions\n\nSecond task');await page.evaluate(id=>go('run:'+id),runs[0].id);assert.match(await page.$eval('[data-launch-settings]',e=>e.innerText),/revision 1[\s\S]*claude/);await page.reload();await page.waitForSelector('[data-launch-settings]');assert.match(await page.$eval('[data-final-prompt]',e=>e.innerText),/First instructions/);
 assert.deepEqual(errors,[]);console.log('workflow browser test passed: priority/age/gating, hidden count, phone, revisioned launches, immutable settings');
}finally{await browser?.close();hub.kill();rmSync(dir,{recursive:true,force:true});}
