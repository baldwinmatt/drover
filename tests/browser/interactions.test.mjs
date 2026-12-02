// End-to-end owner controls with synthetic panes and real Chrome.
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
const dir=mkdtempSync(join(tmpdir(),'d21-ui-'));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const panes=join(dir,'panes.json'),trust=join(dir,'trust');
const snapshot=(cli,status='idle')=>writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:cli,agent_session:'session-'+cli,agent_status:status}]}));
snapshot('claude','blocked');writeFileSync(trust,'Directory: '+dir+'\n');
const hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_PANES:panes,FAKE_HERDR_TRUST:trust}});
let browser;const bridges=[];
try{
 for(let i=0;;i++){try{if(existsSync(join(dir,'auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null);await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage();const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await page.type('#token',readFileSync(join(dir,'auth-token'),'utf8').trim());await page.click('#login-form button');await page.waitForSelector('#project-name',{visible:true});await page.type('#project-name','Interactions');await page.click('#project-form button');await page.waitForSelector('#rail .proj');await page.click('#rail .proj');await page.type('[placeholder="New workstream name"]','adapters');await page.click('[data-newws] button');await page.waitForSelector('#rail .ws');const ws=await page.$eval('#rail .ws',e=>e.dataset.sel);await page.click('#rail .ws');
 const click=async text=>page.evaluate(t=>[...document.querySelectorAll('button')].find(b=>b.textContent===t).click(),text);
 await page.type('[data-key="cwd"]',dir);await click('Launch agent');await page.waitForSelector('[data-run]');let run=await page.$eval('[data-run]',e=>e.dataset.run);await page.click(`[data-run="${run}"]`);await page.waitForSelector('[data-trust]',{timeout:15000});await page.click('#rail .qrow');await page.waitForSelector('[data-trust]');assert.match(await page.$eval('#detail',e=>e.innerText),/Trust folder[\s\S]*Exit/);await click('Trust folder');snapshot('claude');await page.waitForSelector('[data-status="running"]',{timeout:15000});assert.equal(await page.$$eval('[data-trust]',e=>e.length),0);
 for(const cli of ['codex','opencode']){
  snapshot(cli);await page.click(`#rail [data-sel="${ws}"]`);await page.waitForSelector('[aria-label="Agent CLI"]');await page.select('[aria-label="Agent CLI"]',cli);await click('Launch agent');await page.waitForFunction(c=>[...document.querySelectorAll('[data-run]')].some(e=>e.innerText.includes(c==='codex'?'Codex':'OpenCode')),{},cli);const ids=await page.$$eval('[data-run]',e=>e.map(e=>e.dataset.run));run=ids[0];await page.click(`[data-run="${run}"]`);await page.waitForSelector('[data-status="running"]',{timeout:15000});assert.match(await page.$eval('#detail',e=>e.innerText),new RegExp(cli));
  const bridge=spawn(join(root,'target/debug/drover'),['mcp','--socket',join(dir,'hub.sock'),'--run',run],{stdio:['pipe','pipe','inherit']});bridges.push(bridge);let buffer='';const replies=[];bridge.stdout.on('data',d=>{buffer+=d;for(;;){const i=buffer.indexOf('\n');if(i<0)break;replies.push(JSON.parse(buffer.slice(0,i)));buffer=buffer.slice(i+1);}});
  bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params:{name:'drover_report_status',arguments:{message:cli+' connected'}}})+'\n');bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id:2,method:'tools/call',params:{name:'drover_ask_question',arguments:{question:cli+' choice?',choices:['yes','no'],wait_seconds:0}}})+'\n');await page.waitForSelector('#questions [data-status="waiting"]',{timeout:15000});await click('yes');await page.waitForFunction(()=>/wake-up was submitted/.test(document.querySelector('#detail').innerText),{timeout:15000});const qid=await page.$eval('[data-question]',e=>e.dataset.question);bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id:3,method:'tools/call',params:{name:'drover_get_answer',arguments:{question_id:qid}}})+'\n');await page.waitForSelector('#questions [data-status="delivered"]',{timeout:15000});assert.match(await page.$eval('#detail',e=>e.innerText),new RegExp(cli+' connected'));
  snapshot(cli,'blocked');await page.waitForFunction(()=>/cannot be addressed safely/.test(document.querySelector('#detail').innerText),{timeout:15000});assert.match(await page.$eval('[data-focus]',e=>e.innerText),/Open pane/);bridge.kill();
 }
 assert.deepEqual(errors,[]);console.log('interaction browser test passed: trust, adapters, saved answers, wake, native fallback');
}finally{for(const b of bridges)b.kill();await browser?.close();hub.kill();rmSync(dir,{recursive:true,force:true});}
