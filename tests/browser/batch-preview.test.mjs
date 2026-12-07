// Actual UI + hub + Chrome; synthetic Markdown map and the owned fake Herdr only.
import assert from 'node:assert/strict';
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import {setValue} from './actions.mjs';
import {existsSync,mkdtempSync,realpathSync,mkdirSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {tmpdir} from 'node:os';
import net from 'node:net';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const binary=resolve(process.env.DROVER_BINARY??join(root,'target/debug/drover'));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=mkdtempSync(join(realpathSync(tmpdir()),'drover-batch-preview-')),state=join(dir,'state'),checkout=join(dir,'checkout');
mkdirSync(state);mkdirSync(checkout);mkdirSync(join(checkout,'issues'));
const tools=join(dir,'tools');mkdirSync(tools);writeFileSync(join(tools,'claude'),`#!/bin/sh
if [ "$#" = 1 ] && [ "$1" = --version ]; then printf '2.1.336\\n'; exit 0; fi
if [ "$#" = 1 ] && [ "$1" = --help ]; then printf 'Commands:\\n  auth  Owned interface\\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = 'auth --help' ]; then printf 'Commands:\\n  status  Owned status\\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = 'auth status' ]; then printf '%s\\n' '{"loggedIn":true,"authMethod":"claude.ai"}'; exit 0; fi
exit 93
`,{mode:0o700});
writeFileSync(join(checkout,'map.md'),'# Synthetic batch map\n\n## Decisions so far\n');
const file=n=>join(checkout,`issues/${String(n).padStart(2,'0')}-work.md`);
const ticket=(n,status='open',extra='')=>writeFileSync(file(n),`# Work ${n}${n===2?' <i id="injected">x</i>':''}\nType: build\nStatus: ${status}\n${extra}\n## Demo\nSynthetic work only.\n`);
for(let n=1;n<=12;n++)ticket(n);
const panes=join(dir,'panes.json'),calls=join(dir,'calls');
writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'claude',agent_session:'batch-fixture',agent_status:'idle'}]}));
const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('HERDR_')&&!k.startsWith('FAKE_')&&!k.startsWith('DROVER_')));
env.PATH=tools+':/usr/bin:/bin';
const port=await new Promise(resolve=>{const server=net.createServer().listen(0,'127.0.0.1',()=>{const p=server.address().port;server.close(()=>resolve(p));});});
let lifecycle,browser,page,complete=false;const errors=[],checks=[];
try{
 lifecycle=await startSyntheticHub({binary,stateDir:state,fixtureRoot:dir,listen:`127.0.0.1:${port}`,env:{...env,FAKE_HERDR_PANES:panes,FAKE_HERDR_LOG:calls}});
 for(let i=0;;i++){try{if((await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&lifecycle.child.exitCode===null,'fixture hub startup');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();await page.setViewport({width:1280,height:1400});page.on('pageerror',e=>errors.push(String(e)));
 let batchRowPosts=0,launchPosts=0,statusReads=0,failStatus=false,holdBatchRow=null;
 const intercept=async request=>{const path=new URL(request.url()).pathname;if(request.method()==='POST'&&path==='/api/source-launches/batch-row'){batchRowPosts++;if(holdBatchRow)await holdBatchRow;}if(request.method()==='POST'&&path==='/api/source-launches')launchPosts++;if(request.method()==='GET'&&path.startsWith('/api/source-launches/')){statusReads++;if(failStatus){await request.respond({status:503,contentType:'application/json',body:JSON.stringify({error:'Synthetic status outage'})});return;}}try{await request.continue();}catch{}};
 await page.setRequestInterception(true);page.on('request',intercept);
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(join(state,'auth-token'),'utf8').trim());
 // The synthetic owner consents to each row's one-use authentication warning when it appears.
 await page.evaluate(()=>{window.authClicks=0;setInterval(()=>{const b=document.querySelector('[data-authentication-anyway]');if(b&&!b.disabled){window.authClicks++;b.click();}},50);});
 const api=(path,body)=>page.evaluate(async(path,body)=>{const response=await fetch('/api'+path,{method:body===undefined?'GET':'POST',headers:{'Content-Type':'application/json'},body:body===undefined?undefined:JSON.stringify(body)});const value=await response.json();if(!response.ok)throw Error(JSON.stringify(value));return value;},path,body);
 const project=(await api('/projects',{name:'Batch preview'})).project.id,ws=(await api(`/projects/${project}/workstreams`,{name:'Batch work'})).workstream.id;
 await api(`/projects/${project}/execution`,{default_host:'local',checkouts:{local:checkout}});
 const map=(await api(`/projects/${project}/maps`,{host:'local',path:'map.md',workstream_id:ws})).map.id;
 await page.evaluate(async id=>{await refresh(true);go('map:'+id);},map);
 const group=`details[data-panel-group="batch-dispatch:${map}"]`,pick=n=>`[data-batch-pick="${map}:${n}"]`,state_=n=>`[data-batch-record] [data-batch-state="${n}"]`;
 const openPanel=async(first=1)=>{await page.waitForSelector(group);if(!await page.$eval(group,e=>e.open))await page.click(group+' > summary');await page.waitForSelector(pick(first),{visible:true});};
 // A poll render can replace the checkbox between lookup and click; a click on a detached node is a no-op, so retry until the state holds.
 const picked=(n,on)=>page.evaluate((map,n,on)=>dispatchPicks.get(map)?.has(n)===on&&document.querySelector(`[data-batch-pick="${map}:${n}"]`)?.checked===on,map,n,on);
 const setPick=async(n,on)=>{for(let i=0;i<20&&!await picked(n,on);i++){await page.evaluate(sel=>document.querySelector(sel)?.click(),pick(n));await new Promise(r=>setTimeout(r,100));}assert(await picked(n,on),'pick '+n);};
 const settled=()=>page.waitForFunction(()=>dispatchRun===null&&!!document.querySelector('[data-batch-record]'),{timeout:60000}).catch(async e=>{console.error(await page.evaluate(()=>[document.getElementById('banner').textContent,[...document.querySelectorAll('[data-batch-state]')].map(e=>e.textContent),String(!!document.querySelector('#authentication-confirmation'))]));throw e;});
 await openPanel();
 // 8-row cap, ascending order, no select-all.
 assert.equal(await page.evaluate(()=>/select all/i.test(document.querySelector('[data-batch-dispatch], .batch-dispatch')?.textContent??'')),false);
 for(let n=1;n<=8;n++)await setPick(n,true);
 assert.equal(await page.$eval(pick(9),e=>e.disabled),true,'the ninth ticket cannot be picked');
 assert.equal(await page.$$eval('[data-batch-pick]:checked',es=>es.length),8);
 for(let n=1;n<=8;n++)await setPick(n,false);
 assert.equal(await page.$eval(pick(9),e=>e.disabled),false);checks.push('8-row cap, no select-all');
 // Pick out of order, with a per-row prompt and an escaped title.
 for(const n of [4,3,2,1])await setPick(n,true);
 await setValue(page,`[data-key="dbatch:${map}:prompt:1"]`,'Only for one <b>bold</b>');
 // Ticket 3 is taken externally after the map was read: ineligible with its reason.
 ticket(3,'claimed','Drover claim: external\n');
 await page.$eval(`[data-batch-preview="${map}"]`,e=>e.click());await page.waitForSelector('[data-batch-confirmation]');
 const rows=await page.$$eval('[data-batch-preview-row]',es=>es.map(e=>[e.dataset.batchPreviewRow,e.hasAttribute('data-batch-ready'),e.textContent]));
 assert.deepEqual(rows.map(r=>r[0]),['1','2','3','4']);assert.deepEqual(rows.map(r=>r[1]),[true,true,false,true]);
 assert.match(rows[2][2],/will not launch: .*not eligible/);
 assert.match(rows[0][2],/Only for one <b>bold<\/b>/);assert.equal(await page.$('[data-batch-confirmation] b'),null,'prompt text is escaped');
 assert.match(rows[1][2],/Work 2 <i id="injected">x<\/i>/);assert.equal(await page.$('#injected'),null,'ticket text is escaped');
 assert.match(await page.$eval('[data-batch-hosts]',e=>e.textContent),/local: 0 live · 0 waiting for the owner.*no live-run limit/);
 assert.equal((await api('/run-summaries/v1')).runs.length,0);assert.match(readFileSync(file(1),'utf8'),/Status: open/);checks.push('ineligible reason shown, escaped text, previewing claims nothing');
 // Ticket 2 changes after the preview; its siblings are untouched.
 writeFileSync(file(2),readFileSync(file(2),'utf8')+'\nOwner edit after preview.\n');
 await page.$eval('[data-batch-confirm]',e=>e.click());await settled();
 const states=await page.$$eval('[data-batch-record] [data-batch-state]',es=>es.map(e=>[e.dataset.batchState,e.dataset.state]));
 assert.deepEqual(states,[['1','started'],['2','changed since preview'],['3','not eligible'],['4','started']]);
 assert.match(readFileSync(file(1),'utf8'),/Status: claimed/);assert.match(readFileSync(file(4),'utf8'),/Status: claimed/);assert.match(readFileSync(file(2),'utf8'),/Status: open/);
 assert.equal(batchRowPosts,3,'every row with a preview is re-derived; the ineligible row is not');assert.equal(launchPosts,2,'the changed row never reaches launch');
 const batchId=await page.$eval('[data-batch-record]',e=>e.dataset.batchRecord);
 const runs=(await api('/run-summaries/v1')).runs;assert.equal(runs.length,2);
 const prompts=[];for(const r of runs)prompts.push((await api('/runs/'+r.id+'/detail/v1')).run.launch.final_prompt);
 assert.equal(prompts.filter(p=>p.includes('Only for one <b>bold</b>')).length,1,'the override appends to exactly its own ticket');
 assert(prompts.every(p=>p.includes('exact ticket 0')));checks.push('changed own ticket does not launch while untouched siblings do; per-row prompt override');
 // Host counts are information only: eight more rows launch while runs are live.
 await page.evaluate(async()=>{await refresh(true);render();});await openPanel(5);
 for(let n=5;n<=12;n++)await setPick(n,true);
 await page.$eval(`[data-batch-preview="${map}"]`,e=>e.click());await page.waitForFunction(()=>document.querySelectorAll('[data-batch-ready]').length===8);
 assert.match(await page.$eval('[data-batch-hosts]',e=>e.textContent),/local: [1-9]\d* live/);
 assert.equal(await page.$eval('[data-batch-confirm]',e=>e.disabled),false,'live runs never block the batch');
 await page.$eval('[data-batch-confirm]',e=>e.click());
 await page.waitForFunction(id=>dispatchRun===null&&document.querySelectorAll('[data-batch-record]:not([data-batch-record="'+id+'"]) [data-batch-state]').length===8,{timeout:120000},batchId);
 const second=await page.$$eval('[data-batch-record]:not([data-batch-record="'+batchId+'"]) [data-batch-state]',es=>es.map(e=>[e.dataset.batchState,e.dataset.state]));
 assert.deepEqual(second.map(r=>r[1]),Array(8).fill('started'));assert.deepEqual(second.map(r=>r[0]),['5','6','7','8','9','10','11','12']);
 assert.equal((await api('/run-summaries/v1')).runs.length,10);checks.push('host counts shown, eight rows launch with no live-run ceiling');
 // Reload: unknown rows are reconciled read-only through SourceLaunchStatus.
 const real=await page.evaluate(id=>JSON.parse(localStorage.getItem('drover.batchLaunch:'+id)).rows[0].request_id,batchId);
 await page.evaluate((map,real)=>{for(const k of Object.keys(localStorage))if(k.startsWith('drover.batchLaunch:'))localStorage.removeItem(k);localStorage.setItem('drover.batchLaunch:bsyn',JSON.stringify({batch_id:'bsyn',map_id:map,rows:[{ticket:1,request_id:real,state:'starting',detail:''},{ticket:2,request_id:'bsyn-02',state:'starting',detail:''},{ticket:4,request_id:'bsyn-04',state:'pending',detail:''},{ticket:3,request_id:'bsyn-03',state:'changed since preview',detail:'x'}]}));},map,real);
 await page.reload();await page.waitForFunction(()=>authenticated&&D.projects.length>0);await page.evaluate(id=>go('map:'+id),map);await openPanel(2);
 await page.waitForFunction(()=>[...document.querySelectorAll('[data-batch-record="bsyn"] [data-batch-state]')].every(e=>!['starting','pending'].includes(e.dataset.state)),{timeout:20000});
 const after=await page.$$eval('[data-batch-record="bsyn"] [data-batch-state]',es=>es.map(e=>[e.dataset.batchState,e.dataset.state]));
 assert.deepEqual(after,[['1','started'],['2','not started'],['4','not started'],['3','changed since preview']]);
 assert.equal((await api('/run-summaries/v1')).runs.length,10,'reconciliation launches nothing');
 assert.equal(launchPosts,10,'reload never resends a launch');checks.push('reload reconciles through the launch status without resending');
 // A failing status check backs off, stops after bounded retries and offers a manual check.
 const record=(id,rows)=>({batch_id:id,map_id:map,rows});
 const seed=(id,rows,extra={})=>page.evaluate((id,value)=>localStorage.setItem('drover.batchLaunch:'+id,JSON.stringify(value)),id,{...record(id,rows),...extra});
 await page.evaluate(()=>{for(const k of Object.keys(localStorage))if(k.startsWith('drover.batchLaunch:'))localStorage.removeItem(k);});
 await seed('bloop',[{ticket:2,request_id:'bloop-02',state:'starting',detail:''}]);
 failStatus=true;statusReads=0;await page.reload();await page.waitForFunction(()=>authenticated&&D.projects.length>0);await page.evaluate(id=>go('map:'+id),map);await openPanel(2);
 await new Promise(r=>setTimeout(r,7000));const settledReads=statusReads;
 assert(settledReads>=1&&settledReads<=3,'bounded status retries: '+settledReads);
 await new Promise(r=>setTimeout(r,5000));assert.equal(statusReads,settledReads,'no further status reads without an explicit check');
 assert.equal(await page.$eval('[data-batch-record="bloop"] [data-batch-state="2"]',e=>e.dataset.state),'unknown outcome');
 failStatus=false;await page.$eval('[data-batch-check="bloop"]',e=>e.click());
 await page.waitForFunction(()=>document.querySelector('[data-batch-record="bloop"] [data-batch-state="2"]')?.dataset.state==='not started',{timeout:10000});
 checks.push('a failing status check backs off, stops and offers a manual check');
 // A second tab never rewrites another tab's live batch; a stale one is reconciled.
 await page.evaluate(()=>{for(const k of Object.keys(localStorage))if(k.startsWith('drover.batchLaunch:'))localStorage.removeItem(k);});
 ticket(3);await page.evaluate(async id=>{await api('/maps/'+id+'/refresh',{method:'POST',body:'{}'});await refresh(true);},map);
 await openPanel(2);await setPick(2,true);await setPick(3,true);
 await page.$eval(`[data-batch-preview="${map}"]`,e=>e.click());await page.waitForFunction(()=>document.querySelectorAll('[data-batch-ready]').length===2);
 let release;holdBatchRow=new Promise(r=>{release=r;});
 await page.$eval('[data-batch-confirm]',e=>e.click());
 await page.waitForFunction(()=>[...document.querySelectorAll('[data-batch-state]')].some(e=>e.dataset.state==='checking'));
 const live=()=>page.evaluate(()=>Object.fromEntries(Object.entries(localStorage).filter(([k])=>k.startsWith('drover.batchLaunch:')).map(([k,v])=>[k,JSON.parse(v).rows.map(r=>r.state)])));
 const before=await live();assert.deepEqual(Object.values(before)[0],['checking','pending']);
 const other=await browser.newPage();other.on('pageerror',e=>errors.push(String(e)));
 await other.goto(`http://127.0.0.1:${port}`);await other.waitForFunction(()=>authenticated&&D.projects.length>0);await other.evaluate(id=>go('map:'+id),map);
 await other.waitForSelector(group);if(!await other.$eval(group,e=>e.open))await other.click(group+' > summary');
 await other.waitForSelector('[data-batch-record]');await new Promise(r=>setTimeout(r,8000));
 assert.deepEqual(await live(),before,'another tab leaves a live batch alone');
 assert.match(await other.$eval('[data-batch-record]',e=>e.textContent),/running in another tab/i);
 // Closing the owner tab lets its heartbeat go stale; then the second tab reconciles it.
 await page.close();release();
 await other.waitForFunction(()=>[...document.querySelectorAll('[data-batch-state]')].every(e=>e.dataset.state==='not started'),{timeout:30000});
 checks.push('a second tab leaves a live batch alone and reconciles a stale one');
 await other.close();
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({ok:true,checks,browser:await browser.version()}));complete=true;
}catch(error){console.error(error);process.exitCode=1;console.error(JSON.stringify({checks,fixture_root:dir,errors}));}
finally{await browser?.close();await lifecycle?.stop();if(complete)rmSync(dir,{recursive:true,force:true});}
