// Real Chrome and hub, synthetic history responses: passive refresh continuity.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import {guardRequest} from './request-interception.mjs';
import {existsSync,mkdtempSync,realpathSync,readFileSync,writeFileSync,rmSync,mkdirSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const binary=process.env.DROVER_BINARY||join(root,'target/debug/drover');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'Chrome required');
const dir=realpathSync(mkdtempSync(join(tmpdir(),'drover-reading-')));
const state=join(dir,'state');mkdirSync(state);
const port=await new Promise(resolve=>{const server=net.createServer().listen(0,'127.0.0.1',()=>{const port=server.address().port;server.close(()=>resolve(port));});});
const url=`http://127.0.0.1:${port}`;
let hub,hubLifecycle,browser,page,complete=false;
const failures=[],errors=[];
const evidence=process.env.DROVER_EVIDENCE_DIR;
const bounded=(promise,ms)=>{let timer;return Promise.race([promise,new Promise((_,reject)=>{timer=setTimeout(()=>reject(Error('failure snapshot deadline')),ms);})]).finally(()=>clearTimeout(timer));};
const check=(label,actual,expected,tolerance=1)=>{const pass=Math.abs(actual-expected)<=tolerance;console.log(JSON.stringify({label,actual,expected,pass}));if(!pass)failures.push(label);};
try {
 const env={...process.env};for(const key of Object.keys(env))if(key.startsWith('FAKE_HERDR_')||key.startsWith('HERDR_')||['DROVER_REAL_HERDR','DROVER_LIVE_HERDR_SESSION','LIVE_HERDR'].includes(key))delete env[key];
 hubLifecycle=await startSyntheticHub({binary,stateDir:state,fixtureRoot:dir,listen:`127.0.0.1:${port}`,env});hub=hubLifecycle.child;
 for(let i=0;;i++){try{if(existsSync(join(state,'auth-token'))&&(await fetch(url+'/api/session')).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub start failed');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 page=await browser.newPage();await page.setViewport({width:1280,height:800});
 page.on('pageerror',error=>errors.push(String(error.stack??error)));
 let entries=Array.from({length:45},(_,i)=>({id:'reading-'+i,at_ms:1700000000000-i,label:'History item '+i,run_ids:[],artifact_ids:[]}));
 await page.setRequestInterception(true);
 page.on('request',guardRequest(errors,async request=>{if(new URL(request.url()).pathname.endsWith('/history'))await request.respond({status:200,contentType:'application/json',body:JSON.stringify({history:{entries,status:'available'}})});else await request.continue();}));
 await page.goto(url);await loginWhenReady(page,readFileSync(join(state,'auth-token'),'utf8').trim());
 const api=(path,body)=>page.evaluate(async(path,body)=>{const response=await fetch('/api'+path,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});const value=await response.json();if(!response.ok)throw Error(JSON.stringify(value));return value;},path,body);
 const project=(await api('/projects',{name:'Reading fixture'})).project.id;
 const ws=(await api('/projects/'+project+'/workstreams',{name:'Reading fixture'})).workstream.id;
 await page.evaluate(async ws=>{await refresh(true);go('ws:'+ws);},ws);
 await page.waitForSelector('[data-history-entry="reading-44"]');
 const original=entries.slice();
 const update=async(full=false)=>page.evaluate(async({ws,full})=>{
  if(full) {const value=await api('/workstreams/'+ws+'/history');historyView={workstream_id:ws,history:value.history};render();}
  else await refreshHistory();
 },{ws,full});
 const top=id=>page.evaluate(id=>{const element=document.querySelector(`[data-history-entry="${CSS.escape(id)}"]`);if(!element)throw Error('reading anchor missing');return element.getBoundingClientRect().top;},id);
 const scrollTo=()=>page.evaluate(()=>{const element=document.querySelector('[data-history-entry="reading-20"]');if(!element)throw Error('reading anchor missing');element.scrollIntoView({block:'start'});});
 const probe=async(mode)=>{
  await page.setViewport(mode==='desktop'?{width:1280,height:800}:{width:390,height:844});
  if(mode==='phone-document')await page.addStyleTag({content:'html,body{height:auto;min-height:100%}.body{display:block}#detail,#rail{overflow:visible}'});
  // The page's own two-second poll can fetch the previous entries and render them after a later update, which grows a clamped page again. Stop it, drain the read in flight, and run it again only for the polling check.
  await page.evaluate(()=>clearInterval(timer));await page.waitForFunction(()=>refreshing===0);
  entries=original.slice();await update();await scrollTo();
  const scroller=await page.evaluate(()=>{const d=document.querySelector('#detail');return {detail:d.scrollTop,document:document.scrollingElement.scrollTop};});
  if(mode==='phone-document')assert(scroller.document>0&&scroller.detail===0,'fixture must scroll document');
  else assert(scroller.detail>0,'fixture must scroll detail');
  const before=await top('reading-20');
  await page.evaluate(()=>render());
  check(mode+' unchanged full refresh',await top('reading-20'),before);
  // Focus and caret restoration must not scroll away from the reading anchor.
  await page.evaluate(()=>{const input=document.querySelector('#detail [data-key="cwd"]');input.value='reading draft';input.dispatchEvent(new Event('input',{bubbles:true}));input.focus({preventScroll:true});input.setSelectionRange(2,5);render();});
  assert.deepEqual(await page.evaluate(()=>[document.activeElement.value,document.activeElement.selectionStart,document.activeElement.selectionEnd]),['reading draft',2,5]);
  check(mode+' focus restoration',await top('reading-20'),before);
  entries=[{...original[0],id:'insert-'+mode,label:'Inserted above'},...entries];await update();
  check(mode+' inserted above nested refresh',await top('reading-20'),before);
  entries=[{...original[0],id:'full-'+mode,label:'Full-render insertion'},...entries];await update(true);
  check(mode+' inserted above full refresh',await top('reading-20'),before);
  entries=entries.filter(e=>!['reading-1','reading-2','reading-3'].includes(e.id));await update();
  check(mode+' removed above nested refresh',await top('reading-20'),before);
  const neighbor=await top('reading-21');entries=entries.filter(e=>e.id!=='reading-20');await update();
  check(mode+' removed visible anchor',await top('reading-21'),neighbor);
  entries=original.slice(0,5);await update();
  const extent=await page.evaluate(()=>{const pane=document.querySelector('#detail');let scroller=pane;while(scroller!==document.body&&!/^(auto|scroll|overlay)$/.test(getComputedStyle(scroller).overflowY))scroller=scroller.parentElement;if(scroller===document.body)scroller=document.scrollingElement;return {top:scroller.scrollTop,max:Math.max(0,scroller.scrollHeight-scroller.clientHeight)};});
  check(mode+' shorter content clamps',extent.top,extent.max);
  entries=original.slice();await update();await scrollTo();
  // Exercise an interval-driven history poll rather than invoking render directly. This re-arms a COPY of the product's 2 s timer (same callback, same period), so it does not prove the product's own timer is the one armed; that wiring is deliberately not covered here.
  await page.evaluate(()=>{clearInterval(timer);timer=setInterval(()=>refresh(false),2000);});
  const pollBefore=await top('reading-20');entries=[{...original[0],id:'poll-'+mode,label:'Polling insertion'},...entries];
  await page.waitForSelector(`[data-history-entry="poll-${mode}"]`,{timeout:15000});
  check(mode+' polling',await top('reading-20'),pollBefore);
  if(evidence){mkdirSync(evidence,{recursive:true});await page.screenshot({path:join(evidence,mode+'.png')});}
  await page.evaluate(project=>go('proj:'+project),project);
  check(mode+' intentional navigation',await page.evaluate(()=>Math.max(document.querySelector('#detail').scrollTop,document.scrollingElement.scrollTop)),0);
  await page.evaluate(ws=>go('ws:'+ws),ws);await page.waitForSelector('[data-history-entry="reading-20"]');
 };
 // Original synthetic project rows exercise independent rail/detail offsets.
 const railPositions=await page.evaluate(()=>{
  const project=D.projects[0],railSelector='#rail [data-sel="proj:reading-project-35"]',detailSelector='[data-history-entry="reading-20"]';
  const measure=()=>{const rail=document.querySelector(railSelector),detail=document.querySelector(detailSelector);if(!rail||!detail)throw Error('reading fixture anchor missing');return {rail:rail.getBoundingClientRect().top,detail:detail.getBoundingClientRect().top};};
  D.projects.push(...Array.from({length:70},(_,i)=>({...project,id:'reading-project-'+i,name:'Reading project '+i})));render();document.querySelector(railSelector).scrollIntoView({block:'start'});document.querySelector(detailSelector).scrollIntoView({block:'start'});const before=measure();
  D.projects.unshift({...D.projects[0],id:'inserted-rail',name:'Inserted rail'});render();return {before,after:measure()};
 });
 check('independent rail insertion',railPositions.after.rail,railPositions.before.rail);
 check('rail insertion retains detail',railPositions.after.detail,railPositions.before.detail);
 // Both nodes come from the real rail renderer and deliberately share navigation
 // identity. Their reading/focus identity must keep each presentation independent.
 const duplicateMap=await page.evaluate(({project,ws})=>{
  const p=proj(project),map={id:'reading-duplicate-map',project_id:project,default_workstream_id:ws,source:{host:'local',path:'reading-map.md'},snapshot:{title:'Reading presentation map',tickets:[{number:1,title:'Synthetic ticket',kind:'build',status:'open',blockers:[]}]},attention_since_ms:1,unavailable:null};
  const filler=(side,i)=>({...p,id:'duplicate-'+side+'-'+i,name:'Reading '+side+' '+i});D.projects=[...Array.from({length:35},(_,i)=>filler('before',i)),p,...Array.from({length:35},(_,i)=>filler('after',i))];D.planning.maps.push(map);open.add(project);panelGroupPreferences.set('map-tree:workstream:'+ws,true);render();
  const semantic='map:'+map.id,treeSelector='#rail .desktop-tree .row.map[data-sel="'+semantic+'"]',attentionSelector='#rail .qrow[data-sel="'+semantic+'"]',rail=document.querySelector('#rail');
  const locate=()=>{const tree=document.querySelector(treeSelector),attention=document.querySelector(attentionSelector);if(!tree||!attention)throw Error('both actual map presentations required');return {tree,attention};};
  const first=locate();first.tree.scrollIntoView({block:'start'});first.tree.focus({preventScroll:true});const before={top:first.tree.getBoundingClientRect().top,scrollTop:rail.scrollTop,occurrences:document.querySelectorAll('#rail [data-sel="'+semantic+'"]').length,attentionTop:first.attention.getBoundingClientRect().top};
  render();let current=locate();const unchanged={top:current.tree.getBoundingClientRect().top,focused:document.activeElement===current.tree};
  D.projects.unshift(filler('insert',0));render();current=locate();const changed={top:current.tree.getBoundingClientRect().top,focused:document.activeElement===current.tree};
  map.snapshot.tickets[0].status='resolved';render();const remaining=document.querySelector(treeSelector),withoutAttention={top:remaining.getBoundingClientRect().top,focused:document.activeElement===remaining,attentionAbsent:!document.querySelector(attentionSelector)};
  map.snapshot.tickets[0].status='open';render();current=locate();const returned={top:current.tree.getBoundingClientRect().top,focused:document.activeElement===current.tree};
  current.attention.scrollIntoView({block:'start'});current.attention.focus({preventScroll:true});const attentionBefore=current.attention.getBoundingClientRect().top;render();current=locate();
  return {before,unchanged,changed,withoutAttention,returned,attentionBefore,attentionAfter:current.attention.getBoundingClientRect().top,attentionFocused:document.activeElement===current.attention,semanticIds:[current.tree.dataset.sel,current.attention.dataset.sel],semantic};
 },{project,ws});
 assert.equal(duplicateMap.before.occurrences,2);assert(duplicateMap.before.scrollTop>500);assert(duplicateMap.before.attentionTop<0);
 check('lower map occurrence unchanged refresh',duplicateMap.unchanged.top,duplicateMap.before.top);assert(duplicateMap.unchanged.focused,'lower map occurrence retains focus');
 check('lower map occurrence insertion above',duplicateMap.changed.top,duplicateMap.before.top);assert(duplicateMap.changed.focused,'changed lower map occurrence retains focus');
 check('lower map occurrence attention removal',duplicateMap.withoutAttention.top,duplicateMap.before.top);assert(duplicateMap.withoutAttention.attentionAbsent&&duplicateMap.withoutAttention.focused,'removing attention keeps tree presentation focus');
 check('lower map occurrence attention return',duplicateMap.returned.top,duplicateMap.before.top);assert(duplicateMap.returned.focused,'returning attention keeps tree presentation focus');
 check('attention map occurrence unchanged refresh',duplicateMap.attentionAfter,duplicateMap.attentionBefore);assert(duplicateMap.attentionFocused,'attention map occurrence retains focus');assert.deepEqual(duplicateMap.semanticIds,[duplicateMap.semantic,duplicateMap.semantic],'navigation identity remains shared');
 await page.evaluate(()=>refresh(true));
 await probe('desktop');await probe('phone');await probe('phone-document');
 assert.deepEqual(errors,[],'guarded request or page errors');assert.deepEqual(failures,[],'reading position changed');
 console.log('reading position: PASS');
 complete=true;
} catch(error) {
 if(evidence){mkdirSync(evidence,{recursive:true});writeFileSync(join(evidence,'reading-position-first-failure.json'),JSON.stringify({name:error.name,message:error.message,stack:error.stack,fixture_root:dir,failed_checks:failures,request_errors:errors},null,2)+'\n',{flag:'wx',mode:0o600});}
 if(evidence&&page){try{
  const snapshot=await bounded(page.evaluate(()=>{const detail=document.querySelector('#detail'),target=document.querySelector('[data-history-entry="reading-20"]');return {authenticated:typeof authenticated!=='undefined'&&authenticated,viewport:{width:innerWidth,height:innerHeight},mode:typeof m==='undefined'?null:m,selection:typeof sel==='undefined'?null:sel,renderedSelection:typeof renderedSelection==='undefined'?null:renderedSelection,refreshing:typeof refreshing==='undefined'?null:refreshing,detail:detail?{top:detail.scrollTop,height:detail.clientHeight,extent:detail.scrollHeight,display:getComputedStyle(detail).display,overflow:getComputedStyle(detail).overflowY}:null,documentTop:document.scrollingElement?.scrollTop,railAnchorPresent:!!document.querySelector('#rail [data-sel="proj:reading-project-35"]'),historyAnchor:target?{connected:target.isConnected,top:target.getBoundingClientRect().top,height:target.getBoundingClientRect().height}:null};}),2000);
  writeFileSync(join(evidence,'reading-position-failure-dom.json'),JSON.stringify(snapshot,null,2)+'\n',{flag:'wx',mode:0o600});if(snapshot.authenticated)await bounded(page.screenshot({path:join(evidence,'reading-position-first-failure.png')}),2000);
 }catch(snapshotError){writeFileSync(join(evidence,'reading-position-failure-diagnostics-error.json'),JSON.stringify({name:snapshotError.name,message:snapshotError.message})+'\n',{flag:'wx',mode:0o600});}}
 console.error(JSON.stringify({first_failure:true,fixture_root_retained:dir}));throw error;
} finally {
 try{await browser?.close();}finally{await hubLifecycle?.stop();}
 if(complete)rmSync(dir,{recursive:true,force:true});
}
