import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import {clickStable} from './actions.mjs';
// Real Chrome + real hub + synthetic tracker, documents and panes.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {guardRequest} from './request-interception.mjs';
import {spawn} from 'node:child_process';
import {existsSync,realpathSync,mkdtempSync,readFileSync,writeFileSync,rmSync,mkdirSync,chmodSync,symlinkSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import {tmpdir} from 'node:os';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket} from './tiers.mjs';
const interceptionErrors=[];
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=mkdtempSync(join(realpathSync(tmpdir()),'d24-ui-')), checkout=join(dir,'checkout');mkdirSync(checkout);mkdirSync(join(checkout,'issues'));
writeFileSync(join(checkout,'map.md'),'# Browser map\n\n## Decisions so far\n');
for(const [number,status,extra] of [[1,'open',''],[2,'open',''],[3,'open','Blocked by: 1\nOwner decision: yes\n'],[4,'claimed',''],[5,'open','Owner decision: yes\n']])writeFileSync(join(checkout,`issues/0${number}-ticket.md`),`# Ticket ${number}\nType: build\nStatus: ${status}\n${extra}\n## Demo\nSynthetic task only.\n`);
const document=join(checkout,'proposal.md');writeFileSync(document,'# Release color\nThe old prose proposes blue.\n\n## Open comment thread\nOwner (open): blue is superseded; use green.\n');
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const panes=join(dir,'panes.json'),log=join(dir,'calls');writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'claude',agent_session:'planning-session',agent_status:'idle'}]}));
const hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',join(dir,'state'),'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_PANES:panes,FAKE_HERDR_LOG:log,FAKE_HERDR_CLAIM_CHECK:join(checkout,'issues/01-ticket.md')}});
let browser;const bridges=[];
try{
 for(let i=0;;i++){try{if(existsSync(authTokenPath(join(dir,'state')))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub did not start');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(String(e)));
 const click=async text=>page.evaluate(t=>{const b=[...document.querySelectorAll('button')].find(b=>b.textContent.trim()===t);if(!b)throw Error('button missing: '+t);b.click();},text);
 // Project setup sections are collapsed by default; this test works inside them.
await page.evaluateOnNewDocument(()=>{const g=Storage.prototype.getItem;Storage.prototype.getItem=function(k){return typeof k==='string'&&k.startsWith('drover.panelGroup:proj:')?'true':g.call(this,k);};});await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(join(dir,'state')),'utf8').trim());await page.waitForSelector('#project-name');
 const focusMapDecision=async selector=>{const disclosure=await page.$eval(selector,e=>{const d=e.closest('details[data-disclosure^="map-record:"]');return d&&!d.open?d.dataset.disclosure:null;});if(disclosure)await clickStable(page,`details[data-disclosure="${disclosure}"] > summary`);
  // A passive render can detach Puppeteer's queried handle before page.focus uses it.
  const focused=await page.evaluate(selector=>{const target=document.querySelector(selector);if(!target?.isConnected||target.disabled)return false;target.focus();return target===document.activeElement;},selector);
  assert(focused,'current connected decision field must actually receive focus');
  assert(await page.evaluate(selector=>document.querySelector(selector)===document.activeElement,selector),'decision field must actually retain focus');
 };
 const expandMapGroup=async group=>{const selector=`details[data-map-group="${group}"]`;if(!await page.$eval(selector,e=>e.open))await clickStable(page,selector+' > summary');await page.waitForFunction(group=>document.querySelector(`details[data-map-group="${group}"]`)?.open,{},group);};
 const api=async(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,{method:b===undefined?'GET':'POST',headers:{'Content-Type':'application/json'},body:b===undefined?undefined:JSON.stringify(b)});const v=await r.json();if(!r.ok)throw Error(JSON.stringify(v));return v;},path,body);
 const waitForRunning=async()=>page.waitForSelector('#detail [data-status="running"]').catch(async e=>{console.error('planning launch did not reach running',await page.$eval('#banner',e=>e.innerText),((await api('/run-summaries/v1')).runs??[]).map(({id,status,detail,awaiting_owner,source_stage,launch_prompt_outcome})=>({id,status,detail,awaiting_owner,source_stage,launch_prompt_outcome})));throw e;});
 // A map and its owner decisions can be tracked before any workstream exists.
 mkdirSync(join(checkout,'independent'));mkdirSync(join(checkout,'independent/issues'));
 writeFileSync(join(checkout,'independent/map.md'),'# Before destinations\n');writeFileSync(join(checkout,'independent/issues/01-choice.md'),'# Choose first\nType: task\nStatus: open\nOwner decision: yes\n');
 for(let n=6;n<=12;n++)writeFileSync(join(checkout,`independent/issues/${n}-context.md`),`# Context ${n}\nType: research\nStatus: resolved\n`);
 const empty=(await api('/projects',{name:'No workstream yet'})).project.id;
 await api('/projects/'+empty+'/execution',{default_host:'local',checkouts:{local:checkout}});await page.reload();await page.waitForSelector(`#rail [data-sel="proj:${empty}"]`);await clickStable(page, `#rail [data-sel="proj:${empty}"]`);
 assert.equal(await page.$eval('[data-register-map] button',b=>b.disabled),false);await page.type('input[placeholder^="Checkout-relative"]','independent/map.md');await click('Register map');await page.waitForSelector('#rail .map');
 const emptyMap=(await api('/planning')).planning.maps.find(m=>m.project_id===empty);assert.equal(emptyMap.default_workstream_id,null);
 // Map rows live in the collapsed Maps group: expand the group the way a user would, then use a real click.
 const openMapRow=async selector=>{await page.evaluate(sel=>{const group=document.querySelector(sel)?.closest('details[data-panel-group]');if(group&&!group.open)group.querySelector('summary').click();document.querySelector(sel)?.scrollIntoView({block:'nearest'});},selector);await clickStable(page,selector);};
 await openMapRow(`#rail [data-sel="map:${emptyMap.id}"]`);await page.waitForSelector('[data-map-decision] textarea');
 // Observation timestamps must not collapse the open map form or replace its focused input.
 await page.$eval('[data-update-map]',f=>f.closest('details').open=true);await page.focus('[data-update-map] input');
 const sameForm=await page.evaluate(async()=>{
  const input=document.activeElement, originalFetch=window.fetch;
  try {
   window.fetch=async(...args)=>{const response=await originalFetch(...args);if(args[0]==='/api/planning'){const body=await response.json();for(const map of body.planning.maps){map.last_checked_ms+=1000;if(map.snapshot)map.snapshot.read_ms+=1000;}return new Response(JSON.stringify(body),{status:response.status,headers:response.headers});}return response;};
   await refresh();return input===document.activeElement;
  }finally{window.fetch=originalFetch;}
 });
 assert(sameForm,'timestamp-only poll replaced the focused map input');
 assert(await page.$eval('[data-update-map]',f=>f.closest('details').open),'timestamp-only poll collapsed the map form');
 await page.evaluate(()=>render());
 assert(await page.$eval('[data-update-map]',f=>f.closest('details').open),'a meaningful rerender collapsed the map form');
 // A poll can render synchronously before the browser delivers a disclosure's toggle event.
 const groupRenders=await page.evaluate(()=>{
  const events=[],detail=document.getElementById('detail'),group='resolved',id=document.querySelector('[data-map-group="resolved"]').dataset.mapId,key=mapGroupKey(id,group);
  const listener=e=>{if(e.target.matches?.('[data-map-group]'))events.push({open:e.target.open,connected:e.target.isConnected});};document.addEventListener('toggle',listener,true);
  const state=()=>({open:document.querySelector('[data-map-group="resolved"]').open,preference:mapGroupPreferences.get(key)??null,stored:localStorage.getItem(key),events:events.length,rows:detail.querySelectorAll('[data-map-ticket]').length,scrollHeight:detail.scrollHeight,scrollTop:detail.scrollTop,focus:document.activeElement?.dataset.key??document.activeElement?.tagName});
  const results=[];try{for(const desired of [true,false]){const group=document.querySelector('[data-map-group="resolved"]');if(group.open!==desired)group.querySelector('summary').click();detail.scrollTop=detail.scrollHeight;const before=state();render();results.push({desired,before,after:state()});}}finally{document.removeEventListener('toggle',listener,true);}return results;
 });
 for(const result of groupRenders){assert.equal(result.after.open,result.desired,'a render lost the current disclosure state before toggle delivery: '+JSON.stringify(result));assert.equal(result.after.scrollTop,result.before.scrollTop,'a disclosure rerender moved the reading position');assert.equal(result.after.focus,result.before.focus,'a disclosure rerender changed focus');}
 // Expand the counted resolved group to retain an overflowing reading fixture.
 await page.$eval('[data-map-group="resolved"]',e=>e.open=true);
 // Restoring focus during a real render must preserve the owner's reading position.
 await focusMapDecision('[data-map-ticket="1"] [data-map-decision] textarea');
 const scroll=await page.evaluate(()=>{const detail=document.getElementById('detail');if(detail.scrollHeight<=detail.clientHeight)throw Error('scroll regression needs overflowing content');detail.scrollTop=detail.scrollHeight;const before=detail.scrollTop;if(before<500)throw Error('scroll fixture is too short');render();return {before,after:detail.scrollTop};});
 assert.equal(scroll.after,scroll.before,'restored focus scrolled the detail pane');
 if(process.env.MAP_GROUP_ONLY==='1'){assert.deepEqual(errors,[]);console.log('map disclosure immediate-render open/closed, focus and scroll regression passed');}
 else {
 await page.$eval('[data-update-map]',f=>f.closest('details').open=false);
 // Ordinary textarea blur must not release the pressed rail node early.
 await focusMapDecision('[data-map-ticket="1"] [data-map-decision] textarea');
 // Query and measure in one page turn: a polled rail can detach a Puppeteer $eval handle.
 const projectPoint=await page.evaluate(selector=>{const row=document.querySelector(selector);if(!row?.isConnected)return null;row.scrollIntoView({block:'center'});const r=row.getBoundingClientRect(),x=r.x+r.width/2,y=r.y+r.height/2;if(!r.width||!r.height||document.elementFromPoint(x,y)?.closest('[data-sel]')!==row)return null;return{x,y};},`#rail [data-sel="proj:${empty}"]`);assert(projectPoint,'the actual project press requires a connected visible hit-tested target');
 const pointerTrace=[];const tracePointer=async phase=>pointerTrace.push({phase,...await page.evaluate(({point,project})=>{const element=document.elementFromPoint(point.x,point.y),row=document.querySelector(`#rail [data-sel="proj:${project}"]`),rect=row?.getBoundingClientRect();return {sel,hit:element?.closest('[data-sel]')?.dataset.sel,hitTag:element?.tagName,rowConnected:row?.isConnected,rect:rect&&{x:rect.x,y:rect.y,width:rect.width,height:rect.height},railScroll:$('rail').scrollTop,held:pointerRenderHeld,pointers:[...renderingPointers],deferred:deferredRender,scope:connection.scope,mutations:mutationsAvailable(),refreshing};},{point:projectPoint,project:empty})});
 await tracePointer('before-move');await page.mouse.move(projectPoint.x,projectPoint.y);await tracePointer('before-down');await page.mouse.down();await tracePointer('after-down');await page.evaluate(()=>refresh(true));await tracePointer('after-refresh');await page.mouse.up();await tracePointer('after-up');await page.waitForSelector('[data-register-map]').catch(async error=>{await tracePointer('failure');console.log(JSON.stringify({phase:'planning-pointer-failure',point:projectPoint,pointerTrace}));throw error;});console.log(JSON.stringify({phase:'planning-pointer-success',point:projectPoint,pointerTrace}));
 await openMapRow(`#rail [data-sel="map:${emptyMap.id}"]`);await page.waitForSelector('[data-map-decision] textarea');
 // Every positive cancellation path must release a deferred render without a mouseup.
 for(const release of ['blur','pointercancel','lostpointercapture']) {
  await page.evaluate(mid=>go('map:'+mid),emptyMap.id);
  const point=await page.$eval(`#rail [data-sel="proj:${empty}"]`,e=>{const r=e.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2};});
  await page.mouse.move(point.x,point.y);await page.mouse.down();
  await page.evaluate(async selector=>{document.querySelector(selector).dataset.releaseProbe='held';await refresh(true);},`#rail [data-sel="proj:${empty}"]`);
  assert.equal(await page.$eval(`#rail [data-sel="proj:${empty}"]`,e=>e.dataset.releaseProbe),'held');
  await page.evaluate(release=>{if(release==='blur')window.dispatchEvent(new Event('blur'));else window.dispatchEvent(new PointerEvent(release,{pointerId:[...renderingPointers][0],bubbles:true}));},release);
  await page.waitForFunction(()=>!pointerRenderHeld&&!deferredRender,{timeout:1000}).catch(error=>{throw Error(release+' failed to release deferred rendering: '+error.message);});
  assert.equal(await page.$eval(`#rail [data-sel="proj:${empty}"]`,e=>e.dataset.releaseProbe),undefined,release+' failed to complete deferred rendering');
  await page.mouse.up();
 }
 await page.evaluate(mid=>go('map:'+mid),emptyMap.id);
 // Refresh observes revised wording during the press, but the owner still
 // sees the original form. Its displayed revision must authorize submission.
 await page.type('[data-map-decision] textarea','Outdated wording must not receive this answer');
 await page.$eval('[data-map-answer]',e=>e.scrollIntoView({block:'center'}));
 const decisionPoint=await page.$eval('[data-map-answer]',e=>{const r=e.getBoundingClientRect();return{x:r.x+r.width/2,y:r.y+r.height/2};});
 assert(await page.evaluate(({x,y})=>x>=0&&x<innerWidth&&y>=0&&y<innerHeight&&!!document.elementFromPoint(x,y)?.closest('[data-map-answer]'),decisionPoint),'the stale-answer gesture must target the visible owner action');
 await page.mouse.move(decisionPoint.x,decisionPoint.y);await page.mouse.down();
 writeFileSync(join(checkout,'independent/issues/01-choice.md'),'# Revised owner decision wording\nType: task\nStatus: open\nOwner decision: yes\n');
 await api('/maps/'+emptyMap.id+'/refresh',{});await page.evaluate(()=>refresh(true));
 assert(!await page.$eval('#detail',e=>e.innerText.includes('Revised owner decision wording')),'pressed form changed before release');
 const staleDecisionReply=page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname===`/api/maps/${emptyMap.id}/decisions/1/prepare`);
 await page.mouse.up();assert.equal((await staleDecisionReply).status(),400,'an answer must bind the displayed wording revision before admission');await page.waitForFunction(()=>document.getElementById('banner').innerText.includes('No decision files were written'));
 assert.match(readFileSync(join(checkout,'independent/issues/01-choice.md'),'utf8'),/Status: open/);assert(!readFileSync(join(checkout,'independent/map.md'),'utf8').includes('Outdated wording'));
 await page.waitForSelector('[data-map-decision] textarea');await page.$eval('[data-map-decision] textarea',e=>{e.value='';e.dispatchEvent(new Event('input',{bubbles:true}));});
 await page.type('[data-map-decision] textarea','Choose green before a destination');await page.$eval('[data-map-decision]',f=>f.requestSubmit());await page.waitForFunction(()=>!document.querySelector('[data-map-decision]'));
 symlinkSync(join(checkout,'independent/map.md'),join(checkout,'independent/alias.md'));
 await page.$eval('[data-update-map]',f=>f.closest('details').open=true);await page.$eval('[data-update-map] input',e=>{e.value='independent/alias.md';e.dispatchEvent(new Event('input',{bubbles:true}));});await page.$eval('[data-update-map]',f=>f.requestSubmit());
 await page.waitForFunction(async mid=>(await(await fetch('/api/planning')).json()).planning.maps.find(m=>m.id===mid).source.path==='independent/alias.md',{},emptyMap.id);
 assert.equal((await api('/planning')).planning.maps.find(m=>m.id===emptyMap.id).default_workstream_id,null);
 // Preserve unknown old answers while relocation permits only explicitly entered new-source decisions.
 writeFileSync(join(checkout,'independent/issues/02-pending.md'),'# Original pending choice\nType: task\nStatus: open\nOwner decision: yes\n');writeFileSync(join(checkout,'independent/issues/03-absent.md'),'# Original absent choice\nType: task\nStatus: open\nOwner decision: yes\n');await click('Refresh map');
 await page.waitForSelector('[data-map-ticket="2"]');const oldAuthorityMap=(await api('/planning')).planning.maps.find(m=>m.id===emptyMap.id);
 await page.type('[data-map-ticket="2"] [data-map-decision] textarea:not([readonly])','Unsent original text');
 // Hold a definitive old-authority refusal until a new-authority draft exists.
 await page.setRequestInterception(true);let heldRefusal;
 const holdRefusal=guardRequest(interceptionErrors,async req=>{if(req.url().endsWith('/decisions/2')&&req.method()==='POST'&&!heldRefusal){writeFileSync(join(checkout,'independent/map.md'),readFileSync(join(checkout,'independent/map.md'),'utf8')+'\nExternal update after preparation\n');const r=await fetch(req.url(),{method:'POST',headers:req.headers(),body:req.postData()}),body=await r.json();assert.equal(body.outcome.kind,'refused');heldRefusal={req,body};return;}await req.continue();});page.on('request',holdRefusal);
 await page.$eval('[data-map-ticket="2"] [data-decision-authority]',f=>f.requestSubmit());
 for(let i=0;!heldRefusal;i++){assert(i<100,'old refusal not received');await new Promise(r=>setTimeout(r,50));}
 const originalPending=await page.evaluate(map=>{const request_id=crypto.randomUUID(),storage_key='drover.mapDecision:'+map.id+':2:'+request_id,p={request_id,storage_key,answer:'Answer for original authority',revision:map.snapshot.revision,authority:{registration:map.source,registration_revision:map.registration_revision,checkout:map.snapshot.checkout,location:map.snapshot.location}};localStorage.setItem(storage_key,JSON.stringify(p));const orphan_id=crypto.randomUUID(),orphan_key='drover.mapDecision:'+map.id+':3:'+orphan_id;localStorage.setItem(orphan_key,JSON.stringify({...p,request_id:orphan_id,storage_key:orphan_key,answer:'Answer for absent original ticket'}));return p;},oldAuthorityMap);
 mkdirSync(join(checkout,'replacement'));mkdirSync(join(checkout,'replacement/issues'));writeFileSync(join(checkout,'replacement/map.md'),'# Replacement source\n');writeFileSync(join(checkout,'replacement/issues/02-new-choice.md'),'# Replacement choice\nType: task\nStatus: open\nOwner decision: yes\n');
 await page.$eval('[data-update-map] input',e=>{e.value='replacement/map.md';e.dispatchEvent(new Event('input',{bubbles:true}));});await page.$eval('[data-update-map]',f=>f.requestSubmit());
 await page.waitForFunction(()=>document.getElementById('detail').innerText.includes('The original ticket is not in the current map'));
 assert.equal(await page.$eval(`[data-frozen-decision="${originalPending.request_id}"]`,e=>e.value),'Answer for original authority');
 // The replacement contains the same open number while original ticket 3 remains absent.
 await page.waitForSelector('[data-map-ticket="2"] [data-decision-authority] textarea:not([readonly])');
 assert.equal(await page.$eval('[data-map-ticket="2"] [data-decision-authority] textarea',e=>e.value),'');await page.type('[data-map-ticket="2"] [data-decision-authority] textarea','Draft on new authority');
 await heldRefusal.req.respond({status:200,contentType:'application/json',body:JSON.stringify(heldRefusal.body)});await page.waitForFunction(()=>document.getElementById('banner').innerText.includes('No decision files were written'));page.off('request',holdRefusal);await page.setRequestInterception(false);
 assert.equal(await page.$eval('[data-map-ticket="2"] [data-decision-authority] textarea',e=>e.value),'Draft on new authority');
 assert.equal(await page.$eval(`[data-frozen-decision="${originalPending.request_id}"]`,e=>e.value),'Answer for original authority');
 // An independent tab reloads with a blank current draft and explicitly records only the new answer.
 const relocated=await browser.newPage();await relocated.goto(page.url());await relocated.waitForSelector('[data-map-ticket="2"] [data-decision-authority] textarea');assert.equal(await relocated.$eval('[data-map-ticket="2"] [data-decision-authority] textarea',e=>e.value),'');await relocated.type('[data-map-ticket="2"] [data-decision-authority] textarea','Answer for replacement only');await relocated.$eval('[data-map-ticket="2"] [data-decision-authority]',f=>f.requestSubmit());await relocated.waitForFunction(()=>!document.querySelector('[data-map-ticket="2"] [data-decision-authority]'));await relocated.close();
 await page.reload();await page.waitForSelector(`[data-frozen-decision="${originalPending.request_id}"]`);assert.equal(await page.$eval(`[data-frozen-decision="${originalPending.request_id}"]`,e=>e.value),'Answer for original authority');
 assert.equal(await page.evaluate(key=>JSON.parse(localStorage.getItem(key)).answer,originalPending.storage_key),'Answer for original authority');assert.doesNotMatch(readFileSync(join(checkout,'independent/issues/02-pending.md'),'utf8'),/## Answer/);assert.equal(readFileSync(join(checkout,'replacement/issues/02-new-choice.md'),'utf8').match(/Answer for replacement only/g).length,1);
 await page.$eval(`[data-decision-request="${originalPending.request_id}"]`,f=>f.requestSubmit());await page.waitForFunction(()=>document.getElementById('banner').innerText.includes('Only a settled not-sent'));
 const discard=`[data-decision-request="${originalPending.request_id}"] [data-discard-decision]`;
 assert(await page.$(discard),'obsolete authority must offer explicit local recovery discard');
 page.once('dialog',dialog=>dialog.dismiss());await page.$eval(discard,e=>e.click());
 assert(await page.evaluate(key=>!!localStorage.getItem(key),originalPending.storage_key));
 const unrelatedKey=await page.evaluate(key=>Object.keys(localStorage).find(k=>k!==key&&k.startsWith('drover.mapDecision:')),originalPending.storage_key);
 page.once('dialog',dialog=>dialog.accept());await page.$eval(discard,e=>e.click());
 assert.equal(await page.evaluate(key=>localStorage.getItem(key),originalPending.storage_key),null);
 assert(await page.evaluate(key=>!!localStorage.getItem(key),unrelatedKey),'discard must remove only the selected record');
 assert.doesNotMatch(readFileSync(join(checkout,'independent/issues/02-pending.md'),'utf8'),/Answer for original authority/);
 const project=(await api('/projects',{name:'Planning project'})).project.id,ws=(await api('/projects/'+project+'/workstreams',{name:'Source work'})).workstream.id;
 await api('/projects/'+project+'/execution',{default_host:'local',checkouts:{local:checkout}});await page.reload();await page.waitForSelector(`#rail [data-sel="proj:${project}"]`);await clickStable(page, `#rail [data-sel="proj:${project}"]`);if(await page.$eval(`#rail [data-sel="proj:${project}"]`,e=>e.getAttribute('aria-expanded')==='false'))await clickStable(page, `#rail [data-sel="proj:${project}"] [data-tog]`);
 await page.waitForSelector('[data-register-map]');await page.type('input[placeholder^="Checkout-relative"]','map.md');await click('Register map');await page.waitForFunction(()=>[...document.querySelectorAll('#rail .map')].some(e=>{const group=e.closest('details[data-panel-group]');if(group&&!group.open)group.querySelector('summary').click();return e.innerText.includes('Browser map');}));const map=(await api('/planning')).planning.maps.find(m=>m.project_id===project).id;
 await page.waitForSelector(`#workspace-attention .qrow[data-sel="map:${map}"]`);await click('−');await page.waitForFunction(()=>!document.querySelector('#workspace-attention .qrow[data-sel^="map:"]'));assert.equal(await page.evaluate(()=>allNeeds().filter(n=>!admitted(n)).length),1);await click('+');await page.waitForSelector(`#workspace-attention .qrow[data-sel="map:${map}"]`);
 await openMapRow(`#rail [data-sel="map:${map}"]`);await page.waitForSelector('[data-map-ticket="3"]');assert.equal(await page.$eval('[data-map-ticket="3"]',e=>e.dataset.ticketState),'blocked by unresolved tickets');await expandMapGroup('claimed');assert.match(await page.$eval('[data-map-ticket="4"]',e=>e.innerText),/claimed/);
 // Restore the build ticket for the later dispatch-frontier scenario.
 writeFileSync(join(checkout,'issues/03-ticket.md'),'# Ticket 3\nType: build\nStatus: open\nBlocked by: 1\n\n## Demo\nSynthetic task only.\n');
 await api('/maps/'+map+'/refresh',{});await page.evaluate(()=>refresh(true));
 const form='[data-map-ticket="1"] [data-source-preview]';await page.waitForSelector(form);await page.$eval(form,f=>f.closest('details[data-panel-group]').open=true);await page.$eval(form,f=>f.requestSubmit());await page.waitForSelector('[data-confirm-source]');assert.match(await page.$eval('[data-source-confirmation]',e=>e.innerText),/exact ticket 01[\s\S]*drover_ask_question/);
 // Hub accepts dispatch, browser loses reply. Reload must retain a recovery action even though tracker is now claimed.
 await page.setRequestInterception(true);let dropped=false;
 const intercept=guardRequest(interceptionErrors,async req=>{if(!dropped&&req.url().endsWith('/api/source-launches')&&req.method()==='POST'){dropped=true;const response=await fetch(req.url(),{method:'POST',headers:req.headers(),body:req.postData()});assert(response.ok);await response.json();await req.abort('failed');}else await req.continue();});page.on('request',intercept);
 await click('Claim and dispatch');await page.waitForSelector('[data-check-source]');assert(dropped);await page.reload();await page.waitForSelector('[data-check-source]');await click('Check accepted run');await waitForRunning();page.off('request',intercept);await page.setRequestInterception(false);
 const runs=(await api('/run-summaries/v1')).runs;assert.equal(runs.length,1);const run=runs[0].id;assert.equal(readFileSync(log,'utf8').match(/tab create/g).length,1);assert.match(readFileSync(join(checkout,'issues/01-ticket.md'),'utf8'),/Status: claimed/);assert.match(await page.$eval('#detail',e=>e.innerText),/From map ticket 1/);
 // The map's dependency graph links ticket 1 to the real run holding its claim.
 await page.evaluate(async()=>{await refresh(true);go('map:'+D.planning.maps.find(m=>m.source.path==='map.md').id);});await page.waitForSelector('[data-graph-node="1"]');await page.waitForSelector('[data-graph-node="1"] [data-graph-run]');assert.equal(await page.$eval('[data-graph-node="1"] [data-graph-run]',e=>e.getAttribute('href')),'#run:'+run);
 // The graph is one Tab stop; the arrow keys move between its nodes and Home returns to the first.
 const graphStops=()=>page.$$eval('[data-graph-node]',e=>e.filter(n=>n.tabIndex===0).map(n=>n.dataset.graphNode));
 assert.deepEqual(await graphStops(),['1']);await page.focus('[data-graph-node="1"]');await page.keyboard.press('ArrowDown');
 const arrived=await page.evaluate(()=>document.activeElement.dataset.graphNode);assert.notEqual(arrived,'1');assert.deepEqual(await graphStops(),[arrived]);
 await page.keyboard.press('Home');assert.equal(await page.evaluate(()=>document.activeElement.dataset.graphNode),'1');assert.deepEqual(await graphStops(),['1']);await page.evaluate(id=>go('run:'+id),run);
 // A structured question from the exact run can be answered and delivered while the map keeps the claim.
 const bridge=spawn(join(root,'target/debug/drover'),['mcp','--socket',hubSocket(join(dir,'state')),'--run',run],{stdio:['pipe','pipe','inherit']});bridges.push(bridge);let buffer='';const reply=new Promise(resolve=>bridge.stdout.on('data',d=>{buffer+=d;const line=buffer.split('\n').find(l=>l.includes('"id":1'));if(line)resolve(JSON.parse(line));}));bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params:{name:'drover_ask_question',arguments:{question:'Which fixture option?',choices:['blue','green'],wait_seconds:30}}})+'\n');await page.waitForSelector('#questions [data-status="waiting"]');await click('green');assert.match((await reply).result.content[0].text,/green/);bridge.kill();
 // Explicit decisions use project priority, resolve through source and add map context exactly once.
 await clickStable(page, `#workspace-attention .qrow[data-sel="map:${map}"]`);await page.type('[data-map-ticket="5"] [data-map-decision] textarea','Use the fixture choice');
 // A structured no-write stale refusal restores an editable answer and permits a fresh ID.
 const staleIds=[];const observeDecision=req=>{if(/\/decisions\/5(?:\/prepare)?$/.test(req.url())&&req.method()==='POST')staleIds.push(JSON.parse(req.postData()).request_id);};page.on('request',observeDecision);
 const staleResponse=page.waitForResponse(r=>r.url().endsWith('/decisions/5/prepare')&&r.request().method()==='POST');await page.evaluate(()=>banner(''));
 writeFileSync(join(checkout,'issues/02-ticket.md'),'# Other ticket changed\nType: build\nStatus: open\n');await page.$eval('[data-map-ticket="5"] [data-map-decision]',f=>f.requestSubmit());
 await staleResponse;
 await page.waitForFunction(()=>document.getElementById('banner').innerText.includes('No decision files were written')&&document.querySelector('[data-map-ticket="5"] [data-map-decision] textarea')?.readOnly===false&&document.querySelector('[data-map-ticket="5"] [data-map-decision] textarea')?.value==='Use the fixture choice');
 assert.equal(staleIds.length,1);assert.doesNotMatch(readFileSync(join(checkout,'issues/05-ticket.md'),'utf8'),/## Answer/);
 await page.reload();await page.waitForSelector('[data-map-ticket="5"] [data-map-decision] textarea:not([readonly])');await page.type('[data-map-ticket="5"] [data-map-decision] textarea','Use the fixture choice');
 // Commit the ticket Answer, fail the map pointer, lose that response, then reload.
 writeFileSync(join(checkout,'map.md.drover-lock'),'');chmodSync(checkout,0o500);
 await page.setRequestInterception(true);let decisionReplyLost=false;const decisionIds=[];
 const decisionIntercept=guardRequest(interceptionErrors,async req=>{if(req.url().endsWith('/decisions/5')&&req.method()==='POST'){decisionIds.push(JSON.parse(req.postData()).request_id);if(!decisionReplyLost){decisionReplyLost=true;const r=await fetch(req.url(),{method:'POST',headers:req.headers(),body:req.postData()});assert.equal(r.status,200);assert.equal((await r.json()).outcome.kind,'uncertain');await req.abort('failed');return;}}await req.continue();});page.on('request',decisionIntercept);
 // The uncertain write resolves the ticket before showing its saved-answer recovery in Resolved.
 await expandMapGroup('resolved');
 await page.$eval('[data-map-ticket="5"] [data-map-decision]',f=>f.requestSubmit());await page.waitForFunction(()=>document.querySelector('[data-map-ticket="5"] [data-map-decision]')?.innerText.includes('Retry saved decision'));
 assert.equal(await page.$eval('[data-frozen-decision]',e=>e.value),'Use the fixture choice');assert.notEqual(staleIds[0],decisionIds[0]);
 assert.match(readFileSync(join(checkout,'issues/05-ticket.md'),'utf8'),/Status: resolved/);assert.doesNotMatch(readFileSync(join(checkout,'map.md'),'utf8'),/Use the fixture choice/);
 const partialAuthority=(await api('/planning')).planning.maps.find(m=>m.id===map).registration_revision;
 const alternative=(await api('/projects/'+project+'/workstreams',{name:'Alternative destination'})).workstream.id;await page.waitForSelector(`[data-update-map] option[value="${alternative}"]`);
 await page.$eval('[data-update-map]',f=>f.closest('details').open=true);await page.select('[data-update-map] select[data-key$=":workstream"]',alternative);await page.$eval('[data-update-map]',f=>f.requestSubmit());await page.waitForFunction(async ([mid,ws])=>(await(await fetch('/api/planning')).json()).planning.maps.find(m=>m.id===mid).default_workstream_id===ws,{},[map,alternative]);
 await page.$eval('[data-update-map]',f=>f.closest('details').open=true);await page.select('[data-update-map] select[data-key$=":workstream"]','');await page.$eval('[data-update-map]',f=>f.requestSubmit());await page.waitForFunction(async mid=>(await(await fetch('/api/planning')).json()).planning.maps.find(m=>m.id===mid).default_workstream_id===null,{},map);
 assert.equal((await api('/planning')).planning.maps.find(m=>m.id===map).registration_revision,partialAuthority);
 chmodSync(checkout,0o700);await page.reload();await page.waitForSelector('[data-frozen-decision]');assert.equal(await page.$eval('[data-frozen-decision]',e=>e.value),'Use the fixture choice');await click('Refresh map');await page.waitForSelector('[data-frozen-decision]');assert.equal(await page.$eval('[data-frozen-decision]',e=>e.value),'Use the fixture choice');
 // An independent legacy recovery record has no authoritative admission receipt.
 const partialBytes=[readFileSync(join(checkout,'issues/05-ticket.md'),'utf8'),readFileSync(join(checkout,'map.md'),'utf8')];
 const second=await browser.newPage();await second.goto(page.url());await second.waitForSelector('[data-frozen-decision]');
 const competing=await second.evaluate(mid=>{const key=Object.keys(localStorage).find(k=>k.startsWith('drover.mapDecision:'+mid+':5:')),p=JSON.parse(localStorage.getItem(key)),request_id=crypto.randomUUID(),storage_key=key.slice(0,key.lastIndexOf(':')+1)+request_id;localStorage.setItem(storage_key,JSON.stringify({...p,request_id,storage_key,answer:'Competing tab answer'}));return request_id;},map);
 await second.reload();await second.waitForSelector(`[data-decision-request="${competing}"]`);assert(await second.$eval(`[data-decision-request="${competing}"] [data-map-answer]`,button=>button.disabled));await second.$eval(`[data-decision-request="${competing}"]`,form=>form.requestSubmit());
 await second.$eval(`[data-decision-request="${competing}"] [data-check-decision]`,button=>button.click());await second.waitForFunction(()=>document.getElementById('banner').innerText.includes('Outcome unknown or partial'));assert(await second.$eval(`[data-decision-request="${competing}"] [data-map-answer]`,button=>button.disabled));
 second.once('dialog',dialog=>dialog.accept());await second.$eval(`[data-decision-request="${competing}"] [data-discard-decision]`,button=>button.click());await second.close();
 assert.equal(await page.$eval('[data-frozen-decision]',e=>e.value),'Use the fixture choice');assert(await page.$eval('[data-decision-request] [data-map-answer]',button=>button.disabled));await page.$eval('[data-decision-request] [data-check-decision]',button=>button.click());await page.waitForFunction(()=>document.getElementById('banner').innerText.includes('Outcome unknown or partial'));
 assert.deepEqual([readFileSync(join(checkout,'issues/05-ticket.md'),'utf8'),readFileSync(join(checkout,'map.md'),'utf8')],partialBytes,'read-only checks cannot finish the partial source write');assert.equal(decisionIds.length,1);
 // Explicit external fixture repair represents manual source reconciliation, never a UI replay.
 const marker=partialBytes[0].match(/<!-- drover-decision:5:[^>]+-->/)[0];writeFileSync(join(checkout,'map.md'),partialBytes[1]+'\n- Use the fixture choice '+marker+'\n');const repairedBytes=[readFileSync(join(checkout,'issues/05-ticket.md'),'utf8'),readFileSync(join(checkout,'map.md'),'utf8')];
 await page.$eval('[data-decision-request] [data-check-decision]',button=>button.click());await page.waitForFunction(()=>!document.querySelector('[data-map-ticket="5"] [data-map-decision]'));page.off('request',observeDecision);
 page.off('request',decisionIntercept);await page.setRequestInterception(false);assert.equal(decisionIds.length,1);assert.deepEqual([readFileSync(join(checkout,'issues/05-ticket.md'),'utf8'),readFileSync(join(checkout,'map.md'),'utf8')],repairedBytes);assert.equal(readFileSync(join(checkout,'issues/05-ticket.md'),'utf8').match(/Use the fixture choice/g).length,1);assert.equal(readFileSync(join(checkout,'map.md'),'utf8').match(/Use the fixture choice/g).length,1);
 await api('/artifacts/attach',{scope:{kind:'workstream',id:ws},reference:{kind:'file',host:'local',path:document},group:'doc',title:'Proposal'});
 // Resolve an actual background refresh while the owner is pressing the row.
 // The original node must survive through click dispatch, not just pointerup.
 await page.$eval(`#rail [data-sel="ws:${ws}"]`,e=>e.scrollIntoView({block:'center'}));
 const workstreamPoint=await page.$eval(`#rail [data-sel="ws:${ws}"]`,e=>{const r=e.getBoundingClientRect();return{x:r.x+r.width/2,y:r.y+r.height/2};});
 assert(await page.evaluate(({point,ws})=>document.elementFromPoint(point.x,point.y)?.closest('[data-sel]')?.dataset.sel==='ws:'+ws,{point:workstreamPoint,ws}),'the workstream gesture must target its visible row');
 await page.mouse.move(workstreamPoint.x,workstreamPoint.y);await page.mouse.down();await page.evaluate(()=>refresh(true));await page.mouse.up();await page.waitForSelector('[data-read-document]');await clickStable(page, '[data-read-document]');await page.waitForSelector('[data-source-preview]');await page.$eval('[data-source-preview]',f=>f.requestSubmit());await page.waitForSelector('[data-source-confirmation]');assert.match(await page.$eval('[data-source-confirmation]',e=>e.innerText),/open threads[\s\S]*Ready for instructions/);await click('Confirm document launch');await waitForRunning();assert.match(await page.$eval('#detail',e=>e.innerText),/From document Proposal/);assert(await page.evaluate(async()=>{const result=await(await fetch('/api/runs/'+sel.slice(4)+'/detail/v1')).json();return settledRequestIds.has(result.run.source_request_id);}),'a normal accepted source POST settles its request terminally');
 // Resolved dependencies no longer appear as blockers on an eligible frontier ticket.
 writeFileSync(join(checkout,'issues/01-ticket.md'),'# Ticket 1\nType: build\nStatus: resolved\n');
 await openMapRow(`#rail [data-sel="map:${map}"]`);await click('Refresh map');
 await page.waitForSelector('[data-map-ticket="3"][data-ticket-state="frontier"] [data-source-preview]');
 assert.doesNotMatch(await page.$eval('[data-map-ticket="3"]',e=>e.innerText),/blocked by/);
 // Synthetic proof: one ticket over the 128 KiB source limit is identified and never dispatchable; its dependent stays blocked; an eligible ticket stays dispatchable.
 writeFileSync(join(checkout,'issues/06-oversized.md'),'# Oversized\nType: build\nStatus: open\n\n## Body\n'+'x'.repeat(200*1024));writeFileSync(join(checkout,'issues/07-dependent.md'),'# Dependent\nType: task\nStatus: open\nBlocked by: 6\n');
 await openMapRow(`#rail [data-sel="map:${map}"]`);await click('Refresh map');
 await page.waitForSelector('[data-map-ticket="6"]');
 assert.match(await page.$eval('[data-map-ticket="6"]',e=>e.getAttribute('data-ticket-state')),/^unreadable: .*128 KiB/);
 assert.equal(await page.$$eval('[data-map-ticket="6"] [data-source-preview]',e=>e.length),0);
 assert.match(await page.$eval('[data-map-ticket="7"]',e=>e.getAttribute('data-ticket-state')),/unreadable ticket 6/);
 assert.equal(await page.$$eval('[data-map-ticket="7"] [data-source-preview]',e=>e.length),0);
 assert.equal(await page.$$eval('[data-map-ticket="3"][data-ticket-state="frontier"] [data-source-preview]',e=>e.length),1);
 assert.equal(readFileSync(join(checkout,'issues/06-oversized.md'),'utf8').length,'# Oversized\nType: build\nStatus: open\n\n## Body\n'.length+200*1024,'authoritative content is never truncated');
 rmSync(join(checkout,'issues/06-oversized.md'));rmSync(join(checkout,'issues/07-dependent.md'));await click('Refresh map');
 await page.waitForFunction(()=>!document.querySelector('[data-map-ticket="6"]'));
 // Synthetic proof: one ticket with Status: closed is named with its rejected value and the supported values, and never dispatchable; its dependent stays blocked; the rest of the map stays usable and is not marked unavailable.
 writeFileSync(join(checkout,'issues/06-restore-candidate-ci.md'),'# Restore candidate CI\nType: build\nStatus: closed\n');writeFileSync(join(checkout,'issues/07-dependent.md'),'# Dependent\nType: task\nStatus: open\nBlocked by: 6\n');
 await openMapRow(`#rail [data-sel="map:${map}"]`);await click('Refresh map');
 await page.waitForSelector('[data-map-ticket="6"]');
 assert.match(await page.$eval('[data-map-ticket="6"]',e=>e.getAttribute('data-ticket-state')),/^unreadable: ticket 06-restore-candidate-ci\.md: invalid ticket status "closed"; supported statuses are open, claimed, resolved$/);
 assert.equal(await page.$$eval('[data-map-ticket="6"] [data-source-preview], [data-map-ticket="6"] [data-map-decision]',e=>e.length),0);
 assert.match(await page.$eval('[data-map-ticket="7"]',e=>e.getAttribute('data-ticket-state')),/unreadable ticket 6/);
 assert.equal(await page.$$eval('[data-map-ticket="7"] [data-source-preview]',e=>e.length),0);
 assert.equal(await page.$$eval('[data-map-ticket="3"][data-ticket-state="frontier"] [data-source-preview]',e=>e.length),1);
 assert.doesNotMatch(await page.$eval('#detail',e=>e.innerText),/Source unavailable/);
 assert.equal(readFileSync(join(checkout,'issues/06-restore-candidate-ci.md'),'utf8'),'# Restore candidate CI\nType: build\nStatus: closed\n','the source is never edited');
 writeFileSync(join(checkout,'issues/06-restore-candidate-ci.md'),'# Restore candidate CI\nType: build\nStatus: resolved\n');await click('Refresh map');
 await page.waitForFunction(()=>document.querySelector('[data-map-ticket="7"]')?.getAttribute('data-ticket-state')==='frontier');
 rmSync(join(checkout,'issues/06-restore-candidate-ci.md'));rmSync(join(checkout,'issues/07-dependent.md'));await click('Refresh map');
 await page.waitForFunction(()=>!document.querySelector('[data-map-ticket="6"]'));
 // Clearing a configured default sends null and retains the registered map.
 await page.$eval('[data-update-map]',f=>f.closest('details').open=true);await page.select('[data-update-map] select[data-key$=":workstream"]','');await page.$eval('[data-update-map]',f=>f.requestSubmit());
 await page.waitForFunction(async mid=>(await(await fetch('/api/planning')).json()).planning.maps.find(m=>m.id===mid).default_workstream_id===null,{},map);
 // A readable alias retarget before a destination-only edit requires an explicit source choice.
 symlinkSync(join(checkout,'map.md'),join(checkout,'main-alias.md'));
 const updateSource=async path=>{await page.$eval('[data-update-map]',f=>f.closest('details').open=true);await page.$eval('[data-update-map] input',(e,path)=>{e.value=path;e.dispatchEvent(new Event('input',{bubbles:true}));},path);await page.$eval('[data-update-map]',f=>f.requestSubmit());await page.waitForFunction(async ([id,path])=>(await(await fetch('/api/planning')).json()).planning.maps.find(m=>m.id===id).source.path===path,{},[map,path]);};
 await updateSource('main-alias.md');const pinned=(await api('/planning')).planning.maps.find(m=>m.id===map);
 mkdirSync(join(checkout,'ui-retarget'));mkdirSync(join(checkout,'ui-retarget/issues'));writeFileSync(join(checkout,'ui-retarget/map.md'),'# Explicit replacement source\n');
 for(const name of ['01-ticket.md','02-ticket.md','03-ticket.md','04-ticket.md','05-ticket.md'])writeFileSync(join(checkout,'ui-retarget/issues',name),readFileSync(join(checkout,'issues',name)));
 rmSync(join(checkout,'main-alias.md'));symlinkSync(join(checkout,'ui-retarget/map.md'),join(checkout,'main-alias.md'));
 // An unavailable-source banner can predate the destination update. Hold
 // that exact POST to prove the old UI predicate is not completion evidence.
 await click('Refresh map');await page.waitForFunction(()=>document.getElementById('detail').innerText.includes('Source unavailable'));
 const destinationBefore=(await api('/planning')).planning.maps.find(m=>m.id===map).default_workstream_id;
 const destinationRequest=req=>req.method()==='POST'&&new URL(req.url()).pathname===`/api/projects/${project}/maps`&&JSON.parse(req.postData()||'{}').map_id===map&&JSON.parse(req.postData()||'{}').workstream_id===alternative;
 const holdDestination=req=>{if(!destinationRequest(req))req.continue();};
 await page.setRequestInterception(true);page.on('request',holdDestination);const heldDestination=page.waitForRequest(destinationRequest);
 await page.$eval('[data-update-map]',f=>f.closest('details').open=true);await page.select('[data-update-map] select[data-key$=":workstream"]',alternative);await page.$eval('[data-update-map]',f=>f.requestSubmit());
 const destinationPost=await heldDestination;
 assert(await page.$eval('#detail',e=>e.innerText.includes('Source unavailable')));
 assert.equal((await api('/planning')).planning.maps.find(m=>m.id===map).default_workstream_id,destinationBefore);
 await destinationPost.continue();page.off('request',holdDestination);await page.setRequestInterception(false);
 await page.waitForFunction(async({map,alternative})=>(await(await fetch('/api/planning')).json()).planning.maps.find(m=>m.id===map).default_workstream_id===alternative,{}, {map,alternative});
 await page.waitForFunction(()=>document.getElementById('detail').innerText.includes('Source unavailable'));
 const blockedAlias=(await api('/planning')).planning.maps.find(m=>m.id===map);assert.equal(blockedAlias.default_workstream_id,alternative);assert.equal(blockedAlias.location_binding,pinned.location_binding);assert.equal(blockedAlias.registration_revision,pinned.registration_revision);assert.equal(blockedAlias.snapshot.location,pinned.snapshot.location);assert.equal(await page.$$eval('[data-source-preview]',forms=>forms.length),0);
 await updateSource('ui-retarget/map.md');await page.waitForFunction(()=>!document.getElementById('detail').innerText.includes('Source unavailable'));const accepted=(await api('/planning')).planning.maps.find(m=>m.id===map);assert.notEqual(accepted.location_binding,pinned.location_binding);assert.equal(accepted.registration_revision,pinned.registration_revision+1);
 await updateSource('map.md');await page.waitForFunction(()=>!document.getElementById('detail').innerText.includes('Source unavailable'));
 // Unavailable source retains the last known view but no dispatch button.
 rmSync(join(checkout,'map.md'));await openMapRow(`#rail [data-sel="map:${map}"]`);await click('Refresh map');await page.waitForFunction(()=>/Source unavailable/.test(document.getElementById('detail').innerText));assert.equal(await page.$$eval('[data-source-preview]',e=>e.length),0);assert.match(readFileSync(join(checkout,'issues/04-ticket.md'),'utf8'),/Status: claimed/);
 assert.deepEqual(errors,[]);console.log('planning browser test passed: map source, project decision priority, claim before launch, lost reply/reload replay, structured answer, document seed, inaccessible source');
 }
}finally{chmodSync(checkout,0o700);for(const b of bridges)b.kill();await browser?.close();hub.kill();rmSync(dir,{recursive:true,force:true});assert.deepEqual(interceptionErrors,[],'request interception failed');}
