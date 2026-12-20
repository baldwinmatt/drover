import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// SYNTHETIC proof: a real hub and Chrome read a seeded ledger through the Outcomes page.
import {loginWhenReady} from './login.mjs';
import {freePort,tempDir} from './fixture.mjs';
import puppeteer from 'puppeteer-core';
import {spawn} from 'node:child_process';
import {existsSync,mkdirSync,readFileSync,writeFileSync} from 'node:fs';
import {dirname,join,resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {authTokenPath,ledgerFile,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=tempDir('d-outcomes-');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const port=await freePort(),pause=ms=>new Promise(r=>setTimeout(r,ms));
const day=86400000,now=Date.now();
const event=(id,kind,at_ms,run_id,extra={})=>({id,kind,at_ms,actor:'drover',project_id:'p',project_name:'Outcomes demo',workstream_id:'w',workstream_name:'Ledger stream',run_id,run_name:null,artifact_id:null,reference:null,outcome:null,...extra});
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Outcomes demo'}]}));
mkdirSync(dirname(ledgerFile(dir)),{recursive:true});
writeFileSync(ledgerFile(dir),[
 event('a1','run_launched',now-2*day,'run_recent',{run_name:'Recent run'}),
 event('a2','question_asked',now-2*day+60000,'run_recent'),
 event('a3','question_asked',now-2*day+120000,'run_recent'),
 event('a4','artifact_reported',now-2*day+180000,'run_recent',{artifact_id:'art_1',reference:'https://example.test/design.md'}),
 event('a5','push_reported',now-2*day+240000,'run_recent',{reference:'https://example.test/pull/1',push:{report_id:'report_1',repository:'example/repo',reference:'https://example.test/pull/1',sha:'0123456789abcdef'}}),
 event('a6','agent_exited',now-2*day+600000,'run_recent'),
 event('b1','run_launched',now-10*day,'run_old',{run_name:'Old run'}),
 event('b2','run_outcome',now-10*day+60000,'run_old',{outcome:'failed'}),
].map(e=>JSON.stringify(e)+'\n').join(''));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;i<100;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert.equal(hub.exitCode,null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage(),errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());
 await page.waitForSelector('#rail [data-sel="outcomes:"]');await page.evaluate(()=>document.querySelector('#rail [data-sel="outcomes:"]').click());
 await page.waitForSelector('[data-outcome-run="run_recent"]');
 const recent=await page.$eval('[data-outcome-run="run_recent"]',e=>({text:e.innerText,finished:e.querySelector('[data-outcome-finished]').dataset.outcomeFinished,cells:[...e.children].map(c=>c.innerText)}));
 assert.equal(recent.finished,'exited');
 assert.deepEqual(recent.cells.slice(0,4),['Recent run','Exited','10m','2']);assert(recent.text.includes('https://example.test/design.md'));assert(recent.text.includes('01234567'));
 assert.equal(await page.$('[data-outcome-run="run_old"]'),null,'a run from 10 days ago is outside the 7 day default');
 assert.equal(await page.$eval('[data-outcomes-window="7"]',e=>e.getAttribute('aria-pressed')),'true');
 assert.equal(await page.$eval('[data-outcome-run="run_recent"] a[href^="https://example.test/design"]',e=>e.rel),'noopener noreferrer');
 await page.evaluate(()=>document.querySelector('[data-outcomes-window="30"]').click());
 await page.waitForSelector('[data-outcome-run="run_old"]');
 assert.equal(await page.$eval('[data-outcome-run="run_old"] [data-outcome-finished]',e=>e.dataset.outcomeFinished),'failed');
 assert.equal(await page.$eval('[data-outcomes-window="30"]',e=>e.getAttribute('aria-pressed')),'true');
 await page.evaluate(()=>document.querySelector('[data-outcomes-window="1"]').click());
 await page.waitForSelector('[data-outcomes-empty]');
 assert.deepEqual(errors,[]);
 console.log('outcomes-page: synthetic OK');
} finally {
 await browser?.close();
 if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill('SIGKILL');await done;}
}
