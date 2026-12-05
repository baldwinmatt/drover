// F4 UI findings: group order/archive gating, adopt picker order, trust attention
// predicate, cursor-error recovery and polling cost with many runs.
import {activate} from './actions.mjs';
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
// F4_COLLECT=1 reports every failed check instead of stopping at the first.
const soft=[];const must=(ok,message)=>{if(ok)return;if(process.env.F4_COLLECT)soft.push(message);else assert.fail(message);};
const dir=mkdtempSync(join(tmpdir(),'f4-'));
const base=(i,extra={})=>({id:'run_'+i,workstream_id:'w',cli:'claude',cwd:dir,status:'failed',detail:'Retained',herdr_session:'demo',pane_id:null,terminal_id:null,created_ms:i+1,...extra});
// 0-119 plain failed; 120-124 finished (completed); 125-127 archived; 128 completed
// run awaiting a trust dialog whose pane cannot be verified.
const runs=Array.from({length:130},(_,i)=>base(i,i>=120&&i<125?{completed_ms:i+100}:i>=125&&i<128?{archived_ms:i+100,completed_ms:i+100}:{}));
runs.push(base(130,{status:'launching',awaiting_owner:'trust_folder',completed_ms:500,workstream_id:'w2',detail:'Trust dialog'}));
writeFileSync(join(dir,'state.json'),JSON.stringify({projects:[{id:'p',name:'History',priority:'now'}],workstreams:[{id:'w',project_id:'p',name:'All runs',priority:'now'},{id:'w2',project_id:'p',name:'Trust',priority:'now'}],runs,questions:[]}));
// History entries that reference runs far outside the first page.
const ledger=Array.from({length:6},(_,i)=>JSON.stringify({id:'ref-'+i,at_ms:Date.now()-i,kind:'run_launched',actor:'owner',project_id:'p',project_name:'History',workstream_id:'w',workstream_name:'All runs',run_id:'run_'+i,artifact_id:null,reference:null,outcome:null})).join('\n')+'\n';
writeFileSync(join(dir,'ledger.jsonl'),ledger);
const panes=join(dir,'panes.json');
writeFileSync(panes,JSON.stringify({result:{panes:[]}}));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_PANES:panes}});
let browser;
try {
 for(let i=0;;i++){try{if(existsSync(join(dir,'auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub failed');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage(),requests=[],errors=[];
 await page.bringToFront();
 let failNext=0;
 await page.setRequestInterception(true);
 page.on('request',r=>{
  const url=new URL(r.url());requests.push(url.pathname+(url.search.includes('search=')?'?search':''));
  if(failNext>0&&url.pathname==='/api/run-summaries/v1'){failNext--;return r.respond({status:400,contentType:'application/json',body:JSON.stringify({ok:false,error:'run source or cursor changed; restart pagination'})});}
  r.continue();
 });
 page.on('pageerror',e=>errors.push(String(e)));
  // The hub clears a stale trust request on start-up, so mark one in the summaries the page reads;
 // also record every banner text so a transient "Hub unreachable" cannot slip by.
 await page.evaluateOnNewDocument(()=>{
  const real=window.fetch;
  window.fetch=async(input,init)=>{
   const response=await real(input,init);
   if(!/\/api\/run-summaries\/v1/.test(String(input?.url??input)))return response;
   const body=await response.clone().json();
   for(const run of body.runs??[])if(run.id==='run_130')run.awaiting_owner='trust_folder';
   return new Response(JSON.stringify(body),{status:response.status,headers:response.headers});
  };
  window.__banners=[];
  addEventListener('DOMContentLoaded',()=>new MutationObserver(()=>window.__banners.push(document.querySelector('#banner').textContent)).observe(document.querySelector('#banner'),{childList:true,characterData:true,subtree:true}));
 });
 await page.goto(`http://127.0.0.1:${port}/#ws:w`);await loginWhenReady(page,readFileSync(join(dir,'auth-token'),'utf8').trim());
 await page.waitForSelector('[data-run="run_129"]');

 // #7: every group lists newest first.
 await activate(page,'#detail [data-run-group="ws:w:Finished"]');
 await page.waitForSelector('#detail [data-run="run_124"]');
 const finished=await page.$$eval('#detail [data-run]',els=>els.map(e=>e.dataset.run));
 const at=id=>finished.indexOf(id);
 must(at('run_124')<at('run_120'),'Finished must list the newest run first: '+finished.slice(0,8));
 // #8: with Include archived off, no panel expands Archived.
 must(await page.$eval('#detail [data-run-group="ws:w:Archived"]',e=>e.disabled)===true,'workstream Archived must follow Include archived');
 must(await page.$('#detail [data-run="run_127"]')===null,'archived run shown while Include archived is off');
 // #9: the kind picker follows the Adopt heading.
 const order=await page.$eval('#detail',d=>{const h=[...d.querySelectorAll('h3')].find(e=>/Adopt a live pane/.test(e.textContent)),k=d.querySelector('[data-key="adopt-kind:w"]');return h&&k?!!(h.compareDocumentPosition(k)&Node.DOCUMENT_POSITION_FOLLOWING):null;});
 must(order===true,'Agent kind picker must sit below the Adopt heading');

 // #5: an awaiting_owner run without a verified pane is neither queued nor "needs attention".
 must(await page.$('#rail [data-sel="t:run_130"]')===null,'unverified trust request must not be queued');
 await activate(page,'#rail .desktop-tree [data-sel="ws:w2"]');
 await page.waitForSelector('#detail [data-run-group="ws:w2:Finished"]');
 must(/Finished \(1\)/.test(await page.$eval('#detail [data-run-group="ws:w2:Finished"]',e=>e.textContent)),'Needs-you and run grouping must use one predicate');
 await activate(page,'#rail .desktop-tree [data-sel="ws:w"]');await page.waitForSelector('[data-run="run_129"]');

 // #2: history references to runs outside the first page are fetched once, not every poll.
 const measure=async()=>{const a=requests.length;await new Promise(r=>setTimeout(r,6500));const slice=requests.slice(a);return {polls:slice.filter(p=>p==='/api/overview').length,summaries:slice.filter(p=>p==='/api/run-summaries/v1').length,linked:slice.filter(p=>/^\/api\/runs\/[^/]+\/summary\/v1$/.test(p)).length};};
 await page.waitForSelector('[data-workstream-history] [data-run-reference]',{timeout:5000});
 const linkedCost=await measure();
 assert(linkedCost.polls>=2,'no polls observed '+JSON.stringify(linkedCost));
 must(linkedCost.linked<=6,'linked run summaries refetched every poll: '+JSON.stringify(linkedCost));

 // #3: polling cost stays flat in the number of loaded pages.
 while(await page.$('[data-load-more-runs]')){await activate(page,'[data-load-more-runs]');await new Promise(r=>setTimeout(r,400));}
 assert.equal(await page.$$eval('#detail [data-run]',e=>e.length)>=100,true);
 const cost=await measure();
 must(cost.summaries<=cost.polls*2,'each poll re-reads too many summary pages: '+JSON.stringify(cost));

 // #4: a cursor error while polling reloads instead of claiming the hub is down.
 failNext=1;
 await new Promise(r=>setTimeout(r,3500));
 const banner=(await page.evaluate(()=>window.__banners)).join(' | ');
 must(!/Hub unreachable/.test(banner),'cursor change reported as an outage: '+banner);
 assert.equal(await page.$$eval('#detail [data-run]',e=>e.length)>0,true);
 assert.deepEqual(errors,[]);
 if(soft.length){console.log('FAILED CHECKS:\n'+soft.join('\n'));process.exitCode=1;}
 else console.log('f4 ui browser passed');
} finally {if(browser)await browser.close();if(hub.exitCode===null){const exited=new Promise(r=>hub.once('exit',r));hub.kill();await exited;}rmSync(dir,{recursive:true,force:true});}
