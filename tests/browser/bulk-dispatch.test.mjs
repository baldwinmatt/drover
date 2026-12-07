// Slice 27 acceptance: sequential browser-driven batch end states, stop rules, per-row authentication,
// closing the tab, and owner-decision rows. Real hub binary, real Chrome, synthetic Markdown map, owned fake Herdr.
// Nothing here launches a real agent run; every proof is synthetic.
import assert from 'node:assert/strict';
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import {existsSync,mkdtempSync,realpathSync,mkdirSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {tmpdir} from 'node:os';
import net from 'node:net';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const binary=resolve(process.env.DROVER_BINARY??join(root,'target/debug/drover'));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=mkdtempSync(join(realpathSync(tmpdir()),'drover-bulk-dispatch-')),state=join(dir,'state'),checkout=join(dir,'checkout');
mkdirSync(state);mkdirSync(checkout);mkdirSync(join(checkout,'issues'));
const tools=join(dir,'tools');mkdirSync(tools);writeFileSync(join(tools,'claude'),`#!/bin/sh
if [ "$#" = 1 ] && [ "$1" = --version ]; then printf '2.1.336\\n'; exit 0; fi
if [ "$#" = 1 ] && [ "$1" = --help ]; then printf 'Commands:\\n  auth  Owned interface\\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = 'auth --help' ]; then printf 'Commands:\\n  status  Owned status\\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = 'auth status' ]; then printf '%s\\n' '{"loggedIn":true,"authMethod":"claude.ai"}'; exit 0; fi
exit 93
`,{mode:0o700});
writeFileSync(join(checkout,'map.md'),'# Synthetic bulk map\n\n## Decisions so far\n');
const file=n=>join(checkout,`issues/${String(n).padStart(2,'0')}-work.md`);
const ticket=(n,status='open',extra='',title=`Work ${n}`,type='build')=>writeFileSync(file(n),`# ${title}\nType: ${type}\nStatus: ${status}\n${extra}\n## Demo\nSynthetic work only.\n`);
for(let n=1;n<=40;n++)ticket(n);
const panes=join(dir,'panes.json'),calls=join(dir,'calls');
writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'claude',agent_session:'bulk-fixture',agent_status:'idle'}]}));
const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('HERDR_')&&!k.startsWith('FAKE_')&&!k.startsWith('DROVER_')));
env.PATH=tools+':/usr/bin:/bin';
const port=await new Promise(resolve=>{const server=net.createServer().listen(0,'127.0.0.1',()=>{const p=server.address().port;server.close(()=>resolve(p));});});
let lifecycle,browser,page,complete=false;const errors=[],checks=[];
try{
 lifecycle=await startSyntheticHub({binary,stateDir:state,fixtureRoot:dir,listen:`127.0.0.1:${port}`,env:{...env,FAKE_HERDR_PANES:panes,FAKE_HERDR_LOG:calls}});
 for(let i=0;;i++){try{if((await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&lifecycle.child.exitCode===null,'fixture hub startup');await new Promise(r=>setTimeout(r,100));}
 const token=readFileSync(join(state,'auth-token'),'utf8').trim();
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 // Test hooks live outside the product: request interception and a response-dropping fetch wrapper.
 const hooks={abortRow:null,unauthorizedRow:null,holdRow:null,launchPosts:{},rowPosts:{}};
 const intercept=h=>async request=>{
  const path=new URL(request.url()).pathname;
  if(request.method()==='POST'&&path==='/api/source-launches/batch-row'){
   const n=JSON.parse(request.postData()).expected.request.ticket;h.rowPosts[n]=(h.rowPosts[n]??0)+1;
   if(h.holdRow?.ticket===n)await h.holdRow.until;
   if(h.abortRow===n){await request.abort('failed').catch(()=>{});return;}
   if(h.unauthorizedRow===n){await request.respond({status:401,contentType:'application/json',body:JSON.stringify({error:'unauthorized'})}).catch(()=>{});return;}
  }
  if(request.method()==='POST'&&path==='/api/source-launches'){const id=JSON.parse(request.postData()).request_id;h.launchPosts[id]=(h.launchPosts[id]??0)+1;}
  try{await request.continue();}catch{}
 };
 // The synthetic owner answers each row's one-use authentication dialog from a queue: admit, cancel, or admit and lose the reply.
 const driveDialogs=async p=>p.evaluate(()=>{
  window.admission=[];window.authLog=[];window.confirmDropped=false;window.dropNext=false;
  const original=window.fetch.bind(window);
  window.fetch=async(input,options)=>{const response=await original(input,options);if(window.dropNext&&String(input).includes('/api/authentication/confirm')&&options?.method==='POST'){window.dropNext=false;window.confirmDropped=true;throw new TypeError('Failed to fetch');}return response;};
  setInterval(()=>{const d=document.getElementById('authentication-confirmation');if(!d||d.dataset.seen)return;d.dataset.seen='1';
   const action=window.admission.shift()??'admit';
   window.authLog.push({action,states:[...document.querySelectorAll('[data-batch-record] [data-batch-state]')].map(e=>e.dataset.batchState+':'+e.dataset.state)});
   if(action==='cancel')d.querySelector('[data-authentication-cancel]').click();
   else{if(action==='admit-drop')window.dropNext=true;d.querySelector('[data-authentication-anyway]').click();}
  },40);
 });
 page=await browser.newPage();await page.setViewport({width:1280,height:1600});page.on('pageerror',e=>errors.push(String(e)));
 await page.setRequestInterception(true);page.on('request',intercept(hooks));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,token);await driveDialogs(page);
 const api=(path,body)=>page.evaluate(async(path,body)=>{const response=await fetch('/api'+path,{method:body===undefined?'GET':'POST',headers:{'Content-Type':'application/json'},body:body===undefined?undefined:JSON.stringify(body)});const value=await response.json();if(!response.ok)throw Error(JSON.stringify(value));return value;},path,body);
 const project=(await api('/projects',{name:'Bulk dispatch'})).project.id,ws=(await api(`/projects/${project}/workstreams`,{name:'Bulk work'})).workstream.id;
 await api(`/projects/${project}/execution`,{default_host:'local',checkouts:{local:checkout}});
 const map=(await api(`/projects/${project}/maps`,{host:'local',path:'map.md',workstream_id:ws})).map.id;
 await page.evaluate(async id=>{await refresh(true);go('map:'+id);},map);
 const group=`details[data-panel-group="batch-dispatch:${map}"]`,pick=n=>`[data-batch-pick="${map}:${n}"]`;
 const openPanel=async(p,first)=>{await p.waitForSelector(group);if(!await p.$eval(group,e=>e.open))await p.click(group+' > summary');await p.waitForSelector(pick(first),{visible:true});};
 const picked=(p,n,on)=>p.evaluate((map,n,on)=>dispatchPicks.get(map)?.has(n)===on&&document.querySelector(`[data-batch-pick="${map}:${n}"]`)?.checked===on,map,n,on);
 const setPick=async(p,n,on)=>{for(let i=0;i<20&&!await picked(p,n,on);i++){await p.evaluate(sel=>document.querySelector(sel)?.click(),pick(n));await new Promise(r=>setTimeout(r,100));}assert(await picked(p,n,on),'pick '+n);};
 const preview=async(p,picks,ready)=>{for(const n of picks)await setPick(p,n,true);await p.$eval(`[data-batch-preview="${map}"]`,e=>e.click());await p.waitForSelector('[data-batch-confirmation]');await p.waitForFunction(n=>document.querySelectorAll('[data-batch-preview-row]').length===n,{},picks.length);return p.evaluate(()=>dispatchPreview.batch_id);};
 const settled=(p,id)=>p.waitForFunction(id=>dispatchRun===null&&!!document.querySelector(`[data-batch-record="${id}"]`)&&![...document.querySelectorAll(`[data-batch-record="${id}"] [data-batch-state]`)].some(e=>['pending','checking','starting'].includes(e.dataset.state)),{timeout:90000},id).catch(async e=>{console.error(await p.evaluate(()=>[document.getElementById('banner').textContent,[...document.querySelectorAll('[data-batch-state]')].map(e=>e.textContent),String(!!document.getElementById('authentication-confirmation'))]));throw e;});
 const ends=(p,id)=>p.$$eval(`[data-batch-record="${id}"] [data-batch-state]`,es=>Object.fromEntries(es.map(e=>[e.dataset.batchState,e.dataset.end])));
 const rawStates=(p,id)=>p.$$eval(`[data-batch-record="${id}"] [data-batch-state]`,es=>Object.fromEntries(es.map(e=>[e.dataset.batchState,e.dataset.state])));
 const available=p=>p.waitForFunction(()=>mutationsAvailable(),{timeout:30000});
 const runs=async()=>(await api('/run-summaries/v1')).runs;
 const status=n=>readFileSync(file(n),'utf8').match(/Status: (\w+)/)[1];
 const rid=(id,n)=>`${id}-${String(n).padStart(2,'0')}`;
 await openPanel(page,1);

 // Owner-decision rows: selectable, unchecked by default, a per-row warning, escaped text, launched only when picked.
 ticket(20,'open','Owner decision: yes\n','Decide <i id="ownerinj">x</i>','grilling');ticket(21,'open','Owner decision: yes\n','Decide second','grilling');
await page.evaluate(async id=>{await api('/maps/'+id+'/refresh',{method:'POST',body:'{}'});await refresh(true);},map);
 await openPanel(page,20);
 assert.equal(await page.$$eval('[data-batch-pick]:checked',es=>es.length),0,'nothing is checked by default');
 for(const n of [20,21])assert.equal(await page.$eval(pick(n),e=>e.disabled),false,'owner-decision rows are selectable');
 assert.match(await page.$eval('[data-batch-row="20"] [data-batch-owner-decision]',e=>e.textContent),/Owner-decision ticket.*cannot record it/);
 assert.equal(await page.$('[data-batch-row="22"] [data-batch-owner-decision]'),null,'ordinary rows carry no owner-decision warning');
 assert.equal(await page.$('#ownerinj'),null,'ticket title is escaped');
 await page.evaluate(()=>{window.admission=['admit','admit'];});
 const ownerBatch=await preview(page,[20,22]);
 assert.match(await page.$eval('[data-batch-preview-row="20"]',e=>e.textContent),/Owner-decision ticket/);
 assert.equal(await page.$('[data-batch-preview-row="22"] [data-batch-owner-decision]'),null);
 await page.$eval('[data-batch-confirm]',e=>e.click());await settled(page,ownerBatch);
 assert.deepEqual(await ends(page,ownerBatch),{20:'started',22:'started'});
 assert.equal(status(21),'open','the unpicked owner-decision ticket is untouched');
 const ownerPrompts={};for(const r of await runs())ownerPrompts[r.id]=(await api('/runs/'+r.id+'/detail/v1')).run.launch.final_prompt;
 assert.equal(Object.values(ownerPrompts).filter(p=>p.includes('This ticket is an owner decision')).length,1,'only the owner-decision row carries the owner-decision prompt');
 checks.push('owner-decision rows: selectable, unchecked by default, per-row warning in picker and preview, escaped, unpicked row untouched');

 // One batch that ends in every one of the seven states.
await openPanel(page,1);
 await page.evaluate(()=>{window.admission=['admit']; window.authLog.length=0;});
 for(const n of [1,2,3,4,5,6,7,8])await setPick(page,n,true);
 ticket(6,'claimed','Drover claim: external\n');
 await page.$eval(`[data-batch-preview="${map}"]`,e=>e.click());await page.waitForSelector('[data-batch-confirmation]');
 await page.waitForFunction(()=>document.querySelectorAll('[data-batch-preview-row]').length===8);
 const batch=await page.evaluate(()=>dispatchPreview.batch_id);
 assert.equal(await page.evaluate(()=>window.authLog.length),0,'previewing asks for no authentication');
 // Row 3's claim is refused after its admission; row 2 changes; row 5 is started elsewhere in between.
 mkdirSync(join(checkout,'.drover-planning/map.md'),{recursive:true});writeFileSync(join(checkout,'.drover-planning/map.md',`cancelled.${rid(batch,3)}`),'');
 writeFileSync(file(2),readFileSync(file(2),'utf8')+'\nOwner edit after preview.\n');
 await page.evaluate(async(map)=>{const pv=await post('/source-launches/preview',{request:{kind:'map',map_id:map,ticket:5},options:{}});await post('/source-launches',{request_id:crypto.randomUUID(),expected:pv.source_preview});},map);
 const outside=(await runs()).length;
 // Dialog queue for this batch: row 1 admit, row 3 admit, row 4 cancel (refused admission), row 7 admit then the reply is lost.
 await page.evaluate(()=>{window.authLog.length=0;window.admission=['admit','admit','cancel','admit-drop'];});
 await page.$eval('[data-batch-confirm]',e=>e.click());
 await page.waitForFunction(()=>window.confirmDropped===true,{timeout:60000});
 await page.evaluate(()=>document.getElementById('authentication-confirmation').dispatchEvent(new Event('cancel',{cancelable:true})));
 await settled(page,batch);
 const finals=await ends(page,batch);
 assert.deepEqual(finals,{1:'started',2:'changed since preview',3:'claim refused',4:'failed before launch',5:'already started',6:'not started',7:'outcome unknown',8:'not started'});
 assert.deepEqual(Object.values(finals).map(v=>v).filter((v,i,a)=>a.indexOf(v)===i).sort(),['already started','changed since preview','claim refused','failed before launch','not started','outcome unknown','started']);
 checks.push('one batch ends rows in all seven end states');
 // Continue after failed rows; stop only for the unknown outcome; just-in-time authentication per row.
 const log=await page.evaluate(()=>window.authLog);
 assert.deepEqual(log.map(l=>l.action),['admit','admit','cancel','admit-drop'],'only rows that reach launch ask for admission, one at a time');
 assert(log[0].states.includes('1:starting')&&log[0].states.includes('3:pending')&&log[0].states.includes('4:pending')&&log[0].states.includes('7:pending'),'later rows have not asked yet: '+log[0].states);
 assert(log[2].states.includes('4:starting')&&log[2].states.includes('3:claim refused')&&log[2].states.includes('7:pending'),'row 4 asks after row 3 finished: '+log[2].states);
 assert.equal(await page.$eval('[data-batch-state="8"]',e=>e.dataset.state),'not started');
 assert.match(await page.$eval(`[data-batch-record="${batch}"] [data-batch-state="8"]`,e=>e.textContent),/The batch stopped before this row/);
 checks.push('a failed or refused row never stops the batch; rows ask for authentication one at a time after the single confirmation');
 // A refused admission fails that row before launch: no run, ticket still open.
 assert.equal(status(4),'open');assert.match(await page.$eval(`[data-batch-record="${batch}"] [data-batch-state="4"]`,e=>e.textContent),/cancel|canceled|before confirmation/i);
 // Started runs are never rolled back; unknown launches are never repeated.
 assert.equal(status(1),'claimed');assert.equal(status(7),'claimed','the unknown launch was accepted and is not undone');assert.equal(status(3),'open');assert.equal(status(2),'open');assert.equal(status(8),'open');
 assert.equal(hooks.launchPosts[rid(batch,7)],1,'the unknown launch was never resent');
 for(const n of [2,5,6,8])assert.equal(hooks.launchPosts[rid(batch,n)]??0,0,'row '+n+' never reached launch');
 assert.equal((await runs()).length,outside+3,'rows 1, 3 (claim refused record) and 7 produced runs; nothing else');
 // The settled batch reconciles its unknown row on its own, read-only, and finds the accepted run.
 const before=Object.values(hooks.launchPosts).reduce((a,b)=>a+b,0);
 await available(page);
 await page.waitForFunction(id=>document.querySelector(`[data-batch-record="${id}"] [data-batch-state="7"]`)?.dataset.state==='started',{timeout:15000},batch);
 assert.equal(Object.values(hooks.launchPosts).reduce((a,b)=>a+b,0),before,'reconciliation sends no launch');
assert.match(await page.$eval(`[data-batch-record="${batch}"] [data-batch-state="7"]`,e=>e.textContent),/open run/);
 // batch_id is browser-only: it appears in no run field name and only inside the request ID.
 const keys=new Set();const walk=v=>{if(v&&typeof v==='object')for(const [k,x] of Object.entries(v)){keys.add(k);walk(x);}};
 for(const r of await runs()){walk(r);walk((await api('/runs/'+r.id+'/detail/v1')).run);}
 assert.equal(keys.has('batch_id'),false,'no run field carries a batch id');
 const claimedRun=(await runs()).find(r=>JSON.stringify(r).includes(rid(batch,1)));assert(claimedRun,'the request ID {batch_id}-{ticket:02} is on the run');
 checks.push('started runs never rolled back, unknown launch never repeated and reconciled read-only, batch_id browser-only');

 // Unreachable hub: the row's re-derive cannot reach the hub; that row and the rest are not started.
 await available(page);await page.evaluate(()=>{window.admission=['admit'];});
 await page.evaluate(async id=>{await refresh(true);render();},map);await openPanel(page,9);
 hooks.abortRow=10;
 const hubBatch=await preview(page,[9,10,11]);
 await page.$eval('[data-batch-confirm]',e=>e.click());await settled(page,hubBatch);hooks.abortRow=null;
 assert.deepEqual(await ends(page,hubBatch),{9:'started',10:'not started',11:'not started'});
 assert.match(await page.$eval(`[data-batch-record="${hubBatch}"] [data-batch-state="10"]`,e=>e.textContent),/could not be reached/);
 assert.equal(hooks.launchPosts[rid(hubBatch,10)]??0,0);assert.equal(hooks.launchPosts[rid(hubBatch,11)]??0,0);assert.equal(status(9),'claimed');assert.equal(status(10),'open');
 checks.push('unreachable hub stops the batch; remaining rows are not started and the started row stays started');

 // Lost authentication: a 401 stops the batch, the sign-in surface appears, nothing further launches.
 await available(page);await page.evaluate(()=>{window.admission=['admit'];});
 await openPanel(page,12);
 hooks.unauthorizedRow=13;
 const authBatch=await preview(page,[12,13,14]);
 await page.$eval('[data-batch-confirm]',e=>e.click());
 await page.waitForFunction(()=>dispatchRun===null,{timeout:60000});hooks.unauthorizedRow=null;
 const stored=await page.evaluate(id=>JSON.parse(localStorage.getItem('drover.batchLaunch:'+id)).rows.map(r=>[r.ticket,r.state,r.detail]),authBatch);
 assert.deepEqual(stored.map(r=>r.slice(0,2)),[[12,'started'],[13,'not started'],[14,'not started']]);
 assert.match(stored[1][2],/Authentication was lost/);
 assert.equal(hooks.launchPosts[rid(authBatch,13)]??0,0);assert.equal(hooks.launchPosts[rid(authBatch,14)]??0,0);assert.equal(status(13),'open');assert.equal(status(14),'open');
 checks.push('lost authentication stops the batch with remaining rows not started');
 await page.reload();await loginWhenReady(page,token);await driveDialogs(page);await page.waitForFunction(()=>authenticated&&D.projects.length>0);

 // Closing the tab stops the batch at once: rows it never attempted are recorded as not started and nothing more launches.
 const tab=await browser.newPage();tab.on('pageerror',e=>errors.push(String(e)));
 let release;const tabHooks={abortRow:null,unauthorizedRow:null,holdRow:{ticket:31,until:new Promise(r=>{release=r;})},launchPosts:hooks.launchPosts,rowPosts:{}};
 await tab.setRequestInterception(true);tab.on('request',intercept(tabHooks));
 await tab.goto(`http://127.0.0.1:${port}`);await loginWhenReady(tab,token);await driveDialogs(tab);await tab.waitForFunction(()=>authenticated&&D.projects.length>0);
 await tab.evaluate(id=>go('map:'+id),map);await openPanel(tab,30);
 const closeBatch=await preview(tab,[30,31,32]);
 await tab.$eval('[data-batch-confirm]',e=>e.click());
 await tab.waitForFunction(()=>[...document.querySelectorAll('[data-batch-state="31"]')].some(e=>e.dataset.state==='checking'),{timeout:60000});
 const runsBefore=(await runs()).length;
 await tab.close();release();
 await page.evaluate(id=>go('map:'+id),map);await openPanel(page,33);
 const seen=Date.now();
 await page.waitForFunction(id=>{render();return [...document.querySelectorAll(`[data-batch-record="${id}"] [data-batch-state]`)].map(e=>e.dataset.state).join()==='started,not started,not started';},{timeout:4500,polling:200},closeBatch);
 assert(Date.now()-seen<4500,'the stop is visible well inside the heartbeat staleness window');
 await new Promise(r=>setTimeout(r,3000));
 assert.equal((await runs()).length,runsBefore,'nothing launches after the tab closes');assert.equal(status(31),'open');assert.equal(status(32),'open');
 assert.equal(hooks.launchPosts[rid(closeBatch,31)]??0,0);assert.equal(hooks.launchPosts[rid(closeBatch,32)]??0,0);
 checks.push('closing the tab stops the batch at once; no row launches afterwards');
 // A failed run that was accepted is not "failed before launch"; the hub's claim wording drives the claim states.
 // Synthetic: real accepted runs, with the status reply rewritten in the page to the failure under test.
 const claimRefusedRun=(await runs()).find(r=>r.source_request_id===rid(batch,3));assert(claimRefusedRun,'the refused claim left a run record');
 const refusedDetail=(await api('/runs/'+claimRefusedRun.id+'/detail/v1')).run.detail;
 assert.equal(await page.evaluate(d=>batchHubWording.claimRefused.test(d),refusedDetail),true,'the UI constant matches the hub wording: '+refusedDetail);
 await page.evaluate(()=>{const o=window.fetch.bind(window);window.statusPatch={};window.fetch=async(i,opt)=>{const r=await o(i,opt);const m=String(i).match(/\/api\/source-launches\/([^/?]+)$/);if(m&&window.statusPatch[m[1]]){const b=await r.json();b.run={...b.run,...window.statusPatch[m[1]]};return new Response(JSON.stringify(b),{status:200,headers:{'content-type':'application/json'}});}return r;};});
 await page.evaluate((patches)=>{Object.assign(window.statusPatch,patches);},{
  [rid(hubBatch,9)]:{status:'failed',source_stage:'starting',detail:'Herdr started the agent and the pane then failed'},
  [rid(authBatch,12)]:{status:'failed',source_stage:'released',start_refused_before_input:true,detail:'Launch refused before any input reached the shell'},
  // The hub also releases the claim of a run that reached Herdr, so released alone proves nothing.
  [rid(ownerBatch,20)]:{status:'failed',source_stage:'released',detail:'Herdr reported the agent pane exited during startup'},
  // A pre-launch failure whose release was retained, with wording outside the three known phrases, is still proven by its fields.
  [rid(ownerBatch,22)]:{status:'failed',source_stage:'claimed',no_herdr_launch_attempt:true,detail:'Unrecognised wording. Ticket claim retained because release could not be confirmed: link lost'},
  [rid(closeBatch,30)]:{status:'failed',detail:'Ticket claim outcome unknown; nothing launched; reconciling own claim: link lost'},
  [rid(batch,1)]:{status:'failed',detail:'Ticket claim refused; nothing launched: tracker changed'}});
 const stale=page.evaluate((map,rows)=>{for(const k of Object.keys(localStorage))if(k.startsWith('drover.batchLaunch:'))localStorage.removeItem(k);localStorage.setItem('drover.batchLaunch:bclass',JSON.stringify({batch_id:'bclass',map_id:map,rows:rows.map(([ticket,request_id])=>({ticket,request_id,state:'starting',detail:''}))}));},map,[[1,rid(batch,1)],[9,rid(hubBatch,9)],[12,rid(authBatch,12)],[20,rid(ownerBatch,20)],[22,rid(ownerBatch,22)],[30,rid(closeBatch,30)]]);
 await stale;
 await page.evaluate(async id=>{go('map:'+id);render();},map);await openPanel(page,33);
 await page.waitForFunction(()=>![...document.querySelectorAll('[data-batch-record="bclass"] [data-batch-state]')].some(e=>['starting','pending'].includes(e.dataset.state)),{timeout:20000});
 assert.deepEqual(await ends(page,'bclass'),{1:'claim refused',9:'started',12:'failed before launch',20:'started',22:'failed before launch',30:'outcome unknown'});
 assert.match(await page.$eval('[data-batch-record="bclass"] [data-batch-state="9"]',e=>e.textContent),/failed.*open run/);
 checks.push('a run that failed after it was accepted is shown started with its failure and run link, never failed before launch');
 // "Already started" needs a live Drover run of this ticket holding the claim.
 const held=await page.evaluate(async map=>{
  await refresh(true);
  const t=mapOf(map).snapshot.tickets.find(x=>x.number===1),run=D.runs.find(r=>r.source_request_id===t.claim);
  const patched=(o,patch,fn)=>{const old={};for(const k in patch){old[k]=o[k];o[k]=patch[k];}try{return fn();}finally{Object.assign(o,old);}};
  const out={hasRun:!!run,claim:t.claim,drover:t.drover_claim,live:!!batchHeld(map,1)};
  out.archived=patched(run,{archived_ms:Date.now()},()=>!!batchHeld(map,1));
  out.finished=patched(run,{completed_ms:Date.now()},()=>!!batchHeld(map,1));
  out.external=patched(t,{claim:'external-claimant',drover_claim:false},()=>!!batchHeld(map,1));
  const row={ticket:1,state:'changed since preview',detail:'the ticket changed'};
  const old=run.source_request_id;run.source_request_id='unrelated';
  try{out.noRunHeld=!!batchHeld(map,1);await batchMarkHeld(map,row,false);}finally{run.source_request_id=old;}
  out.row=row.state;return out;},map);
 assert.deepEqual(held,{hasRun:true,claim:held.claim,drover:true,live:true,archived:false,finished:false,external:false,noRunHeld:false,row:'changed since preview'});
 checks.push('already started requires a live run holding Drover\'s own claim; archived, finished, external or run-less claims are not, and changed since preview is never overwritten');
 // Reload reconciliation through SourceLaunchStatus without resending is covered by batch-preview.test.mjs
 // ("reload reconciles through the launch status without resending"); Check again above exercised it with a real accepted run.
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({ok:true,proof:'synthetic: real hub binary and Chrome, synthetic map, owned fake Herdr; no live runs',checks,browser:await browser.version()}));complete=true;
}catch(error){console.error(error);process.exitCode=1;console.error(JSON.stringify({checks,fixture_root:dir,errors}));}
finally{await browser?.close();await lifecycle?.stop();if(complete)rmSync(dir,{recursive:true,force:true});}
