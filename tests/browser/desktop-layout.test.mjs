import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import {activate,setValue} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import {guardRequest} from './request-interception.mjs';
import puppeteer from 'puppeteer-core';
import assert from 'node:assert/strict';
import {existsSync,mkdtempSync,mkdirSync,writeFileSync,readFileSync,realpathSync,rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import {authTokenPath,stateFile} from './tiers.mjs';

const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=realpathSync(mkdtempSync(join(tmpdir(),'drover-desktop-'))),state=join(dir,'state'),checkout=join(dir,'checkout');
for(const path of [state,checkout,join(checkout,'issues')])mkdirSync(path);
writeFileSync(join(checkout,'map.md'),'# Desktop delivery\n');
writeFileSync(join(checkout,'issues/01-ready.md'),'# Review desktop\nType: build\nStatus: open\n');
writeFileSync(join(checkout,'issues/02-done.md'),'# Previous work\nType: build\nStatus: resolved\n');
writeFileSync(join(checkout,'issues/03-blocked.md'),'# Verify desktop\nType: build\nStatus: open\nBlocked by: 01\n');
const run=(id,workstream_id)=>({id,workstream_id,cli:'claude',cwd:checkout,status:'failed',detail:'Synthetic retained run',herdr_session:'demo',pane_id:null,terminal_id:null,created_ms:1});
const questions=[{id:'desktop-q1',run_id:'run-a',batch_id:'desktop-batch',text:'Which layout?',choices:['Compact','Roomy'],recommendation:'Compact',status:'waiting',asked_ms:1},{id:'desktop-q2',run_id:'run-a',batch_id:'desktop-batch',text:'Any review notes?',choices:[],status:'waiting',asked_ms:2}];
writeFileSync(stateFile(state),JSON.stringify({
 projects:[{id:'pa',name:'Atlas',slug:'atlas',priority:'now',default_host:'local',checkouts:{local:checkout}},{id:'pb',name:'Beacon',slug:'beacon',priority:'next'}],
 workstreams:[{id:'wa',project_id:'pa',name:'Implementation',slug:'implementation',priority:'now'},{id:'wb',project_id:'pb',name:'Research',slug:'research',priority:'next'}],
 runs:[run('run-a','wa'),run('run-b','wb')],questions,
 question_batches:[{id:'desktop-batch',run_id:'run-a',request_id:'desktop-question-batch',input:questions.map(q=>({text:q.text,choices:q.choices,recommendation:q.recommendation??null})),question_ids:questions.map(q=>q.id),version:1,submissions:[]}],
 artifact_data:{reports:[],attention:[],watches:[],artifacts:[{id:'desktop-link',identity:{kind:'url',url:'https://example.com/reference'},group:'link',title:'Design reference',access:'URL access unverified',source_runs:[],github:null}],attachments:[{id:'desktop-attachment',artifact_id:'desktop-link',scope:{kind:'workstream',id:'wa'},active:true,revision:1,changed_ms:1,actor:'owner'}]}
}));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));assert(chrome,'no Chrome found');
const port=await new Promise(resolve=>{const server=net.createServer().listen(0,'127.0.0.1',()=>{const port=server.address().port;server.close(()=>resolve(port));});});
const origin=`http://127.0.0.1:${port}`,errors=[],metrics=[],evidence=process.env.DROVER_34_EVIDENCE;
if(evidence)mkdirSync(evidence,{recursive:true});
let lifecycle,browser,page,complete=false;
const api=(path,body)=>page.evaluate(async(path,body)=>{const response=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)});const value=await response.json();if(!response.ok)throw Error(value.error);return value;},path,body);
const settled=()=>page.waitForFunction(()=>refreshing===0);
// Set a details element's state and wait for the toggle event the page remembers it by, so a render cannot run first. The element is found in the same task that changes it: page.$eval takes two round trips, and a render between them leaves the change on a detached node.
const toggled=(selector,open)=>page.evaluate((selector,open)=>new Promise(resolve=>{const e=document.querySelector(selector);if(e.open===open){resolve();return;}e.addEventListener('toggle',resolve,{once:true});e.open=open;}),selector,open);
const capture=async name=>{if(evidence)await page.screenshot({path:join(evidence,name+'.png')});};
try {
 lifecycle=await startSyntheticHub({binary:join(root,'target/debug/drover'),stateDir:state,fixtureRoot:dir,listen:`127.0.0.1:${port}`});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(origin+'/api/session')).ok)break;}catch{}assert(i<100&&lifecycle.child.exitCode===null,'synthetic hub startup');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,userDataDir:join(dir,'chrome'),args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(10000);await page.setViewport({width:1512,height:1050,deviceScaleFactor:1});
 page.on('pageerror',error=>errors.push(String(error.stack??error)));
 await page.setRequestInterception(true);page.on('request',guardRequest(errors,async request=>{const url=request.url();if(!url.startsWith('data:')&&new URL(url).origin!==origin){errors.push('Unexpected external request');await request.abort();return;}await request.continue();}));
 await page.goto(origin+'/#ws:wa');await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('.workspace-grid');
 // The page's own two-second poll renders in between the steps below and, on a loaded machine, lands between a programmatic change and its check. Every refresh here is explicit, so stop the poll and drain the read in flight. Deliberately not covered: focus and open-state survival is checked across `refresh(true)`, not across a poll-driven render.
 await page.evaluate(()=>clearInterval(timer));await page.waitForFunction(()=>refreshing===0);
 const map=(await api('/projects/pa/maps',{host:'local',path:'map.md',workstream_id:'wa'})).map.id;
 await page.evaluate(()=>refresh(true));
 for(const theme of ['light','dark']){
  await page.emulateMediaFeatures([{name:'prefers-color-scheme',value:theme}]);
  await page.evaluate(()=>go('ws:wa'));await page.waitForSelector('.workspace-grid');
  assert.equal(await page.$eval('html',e=>getComputedStyle(e).getPropertyValue('--accent').trim()),theme==='light'?'#4a53d6':'#f2b84b');
  assert(await page.$eval('#workspace-attention',e=>e.getBoundingClientRect().height>0));assert.equal(await page.$$eval('#workspace-attention .qrow[data-sel^="q:"]',els=>els.length),1,'batch remains one attention item');
  assert.equal(await page.$$eval('#workspace-attention .qrow[data-sel^="q:"]',els=>els.length),1,'workspace shows the real batch queue');
  assert.equal(await page.$eval('.workspace-heading h2',e=>e.textContent),'Implementation');await page.waitForFunction(()=>runPage?.scope===runListScope()&&refreshing===0);assert.equal(await page.$('#rail [data-reading-key="navigation:runs"] .meta'),null,'a scoped run total is never presented as the global count');
  assert.equal(await page.$eval('[data-artifact="desktop-link"] a',e=>e.href),'https://example.com/reference');
  const mapsSelector='[data-panel-group="map-tree:workstream:wa"]';assert.match(await page.$eval(mapsSelector,e=>e.textContent),/1 frontier.*1\/3 resolved/s);
  const links='[data-panel-group="artifacts:workstream:wa:link"]',summary=links+' > summary';
  await settled();await page.focus(summary);await page.keyboard.press('Enter');assert.equal(await page.$eval(links,e=>e.open),false,'Enter closes the focused group');await page.evaluate(()=>refresh(true));assert.equal(await page.$eval(summary,e=>document.activeElement===e),true,'group summary focus survives refresh');assert.equal(await page.$eval(links,e=>e.open),false);await page.keyboard.press('Space');assert.equal(await page.$eval(links,e=>e.open),true,'Space reopens the focused group');
  await capture(theme+'-workstream');
  const runDrilldown='#detail [data-reading-key="workspace-run:run-a"]';await settled();await page.focus(runDrilldown);assert.equal(await page.$eval(runDrilldown,e=>e.tabIndex),0);await page.keyboard.press('Enter');await page.waitForFunction(()=>sel==='run:run-a');await page.evaluate(()=>go('ws:wa'));await page.waitForSelector('.workspace-grid');
  const mapDrilldown=`#detail [data-reading-key="workspace-map:${map}"]`;await settled();await page.focus(mapDrilldown);assert.equal(await page.$eval(mapDrilldown,e=>e.tabIndex),0);await page.keyboard.press('Enter');await page.waitForFunction(map=>sel==='map:'+map,{},map);await page.evaluate(()=>go('ws:wa'));await page.waitForSelector('.workspace-grid');
  await toggled(links,false);await page.evaluate(()=>refresh(true));assert.equal(await page.$eval(links,e=>e.open),false,'collapsed groups survive refresh');await toggled(links,true);
  await page.waitForFunction(()=>refreshing===0);
  const pendingScope=await page.evaluate(()=>{window.desktopOriginalApi=api;let held=false;api=async(path,...rest)=>{if(!held&&path.startsWith('/snapshot?')&&!path.includes('workstream_id=')){held=true;await new Promise(resolve=>window.releaseDesktopGlobalRead=resolve);}return window.desktopOriginalApi(path,...rest);};go('runs:');return {tableVisible:!!document.querySelector('.all-runs-table'),loading:document.querySelector('#detail').textContent.includes('Loading the global run list')};});
  assert.deepEqual(pendingScope,{tableVisible:false,loading:true},'do not label old workstream rows as the global list');
  await page.waitForFunction(()=>typeof window.releaseDesktopGlobalRead==='function');await page.evaluate(()=>{api=window.desktopOriginalApi;window.releaseDesktopGlobalRead();delete window.releaseDesktopGlobalRead;});await page.waitForSelector('.all-runs-table');
  assert.deepEqual(await page.$$eval('.all-runs-table thead th',els=>els.map(e=>e.textContent)),['','Agent run','Project','Workstream','State','Latest report','CLI']);
  assert.deepEqual(await page.$$eval('.all-runs-table tbody tr',rows=>rows.map(row=>[row.dataset.run,row.querySelectorAll('td')[1].textContent,row.querySelectorAll('td')[2].textContent]).sort()),[['run-a','Atlas','Implementation'],['run-b','Beacon','Research']]);
  assert.equal(await page.$eval('#rail [data-reading-key="navigation:runs"] .meta',e=>e.textContent),'2');await capture(theme+'-all-runs');
  for(const [column,target] of [['project','proj:pa'],['workstream','ws:wa'],['run','run:run-a']]){const selector=`[data-reading-key="all-runs:run-a:${column}"]`;await settled();await page.focus(selector);assert.equal(await page.$eval(selector,e=>e.tabIndex),0);await page.keyboard.press('Enter');await page.waitForFunction(target=>sel===target,{},target);await page.evaluate(()=>go('runs:'));await page.waitForSelector('.all-runs-table');await settled();}
  await page.setViewport({width:1050,height:900,deviceScaleFactor:1});
  const cell='[data-reading-key="all-runs:run-a:workstream"]';await settled();await page.focus(cell);const tableLeft=await page.$eval('.all-runs-scroll',e=>{e.scrollLeft=140;return e.scrollLeft;});assert(tableLeft>0);await page.evaluate(()=>refresh(true));assert.equal(await page.$eval(cell,e=>document.activeElement===e),true,'the exact table cell keeps focus');assert.equal(await page.$eval('.all-runs-scroll',e=>e.scrollLeft),tableLeft,'table horizontal reading position survives refresh');
  await settled();await page.focus('.all-runs-scroll');await page.evaluate(()=>refresh(true));assert.equal(await page.$eval('.all-runs-scroll',e=>document.activeElement===e),true,'table region keeps keyboard focus');assert.equal(await page.$eval('.all-runs-scroll',e=>e.scrollLeft),tableLeft);await page.keyboard.press('ArrowRight');assert.equal(await page.evaluate(()=>sel),'runs:');await capture(theme+'-narrow-table-focus');await page.setViewport({width:1512,height:1050,deviceScaleFactor:1});
  await activate(page,'#workspace-attention [data-sel="attention:"]');await page.waitForSelector('#detail .qrow');assert.match(await page.$eval('#detail',e=>e.textContent),/Needs you/);
  await page.evaluate(map=>go('map:'+map),map);await page.waitForSelector('[data-map-summary]');assert.match(await page.$eval('[data-map-summary]',e=>e.textContent),/1\/3 resolved.*01/);await capture(theme+'-map');
  assert.match(await page.$eval('[data-map-frontier-count]',e=>e.textContent),/1 frontier/);const density=await page.$eval('[data-map-ticket="1"]',e=>{const heading=e.querySelector('h3').getBoundingClientRect(),meta=e.querySelector('.map-ticket-meta').getBoundingClientRect(),action=e.querySelector('.ticket-launch > summary').getBoundingClientRect();return {height:e.getBoundingClientRect().height,headingMeta:Math.abs(heading.top-meta.top),headingAction:Math.abs(heading.top-action.top)};});assert(density.height<80&&density.headingMeta<12&&density.headingAction<15,'frontier title, type/state and actions form a dense row');
  const frontierSummary=`[data-reading-key="map-group-summary:${map}:frontier"]`;await settled();await page.focus(frontierSummary);await page.keyboard.press('Space');await page.evaluate(()=>refresh(true));assert.equal(await page.$eval(frontierSummary,e=>document.activeElement===e),true);assert.equal(await page.$eval('[data-map-group="frontier"]',e=>e.open),false);await page.keyboard.press('Enter');
  const recordSummary=`[data-reading-key="map-record-summary:${map}:1"]`;await settled();await page.focus(recordSummary);await page.keyboard.press('Enter');await page.evaluate(()=>refresh(true));assert.equal(await page.$eval(recordSummary,e=>document.activeElement===e),true);assert.equal(await page.$eval(recordSummary,e=>e.parentElement.open),true);await page.keyboard.press('Space');
  // Missing/long-blocker models are explicitly synthetic viewing states. Drain
  // the real poll first so it cannot replace these fixtures between assertions.
  await page.evaluate(()=>clearInterval(timer));await page.waitForFunction(()=>refreshing===0);
  const missing=await page.evaluate(map=>{const entry=mapOf(map);entry.snapshot=null;entry.unavailable='Synthetic missing first snapshot';render();return {summary:document.querySelector('[data-map-summary]').textContent,warning:document.querySelector('#detail .perr').textContent,row:document.querySelector(`#rail .row.map[data-sel="map:${map}"] .meta`).textContent,groups:document.querySelectorAll('[data-map-group]').length};},map);assert.match(missing.summary,/Source unavailable.*frontier unverified/);assert.match(missing.warning,/Dispatch is disabled; no valid snapshot is available/);assert(!missing.warning.includes('last valid state is shown'));assert(!/0\/0|0 frontier/.test(missing.row),'unknown first snapshot must not fabricate zero counts');assert.equal(missing.groups,0);await capture(theme+'-map-missing-snapshot-fixture');await page.evaluate(()=>refresh(true));
  await page.evaluate(map=>{const entry=mapOf(map),numbers=Array.from({length:120},(_,i)=>1000+i),ticket=entry.snapshot.tickets.find(t=>t.number===1);entry.snapshot.title='Synthetic long-blocker layout fixture';ticket.blockers=numbers;ticket.reason='blocked by unresolved tickets';entry.snapshot.tickets.push(...numbers.map(number=>({number,title:'Synthetic blocker '+number,kind:'build',status:'claimed',claim:null,blockers:[],reason:'claimed'})));render();document.querySelector('[data-map-group="blocked"]').open=true;},map);await page.setViewport({width:1050,height:900,deviceScaleFactor:1});const blockerLayout=await page.$eval('[data-map-ticket="1"]',e=>{const meta=e.querySelector('.map-ticket-meta');return {pageWidth:document.documentElement.scrollWidth,viewport:innerWidth,metaWidth:meta.clientWidth,metaExtent:meta.scrollWidth,text:meta.textContent};});assert.match(blockerLayout.text,/1000.*1119/);assert(blockerLayout.pageWidth<=blockerLayout.viewport+1&&blockerLayout.metaExtent<=blockerLayout.metaWidth+1,'long blockers wrap within the dense row');await capture(theme+'-map-long-blockers-fixture');await page.setViewport({width:1512,height:1050,deviceScaleFactor:1});await page.evaluate(async()=>{await refresh(true);timer=setInterval(()=>refresh(false),2000);});
  const launchGroup=`[data-panel-group="ticket-launch:${map}:1"]`;assert.equal(await page.$eval(launchGroup,e=>e.open),false,'frontier launch settings start collapsed');
  const beforeRuns=(await api('/run-summaries/v1')).total;await activate(page,launchGroup+' > summary');assert.equal(await page.$eval(launchGroup,e=>e.open),true);assert.equal((await api('/run-summaries/v1')).total,beforeRuns,'opening launch settings never dispatches');
  await toggled(launchGroup,false);
  await page.evaluate(()=>go('q:desktop-q1'));await page.waitForSelector('[data-batch="desktop-batch"]');
  const note='[data-key="batch-note:desktop-q1"]';await setValue(page,note,'Keep this owner note');
  const held=await page.evaluate(selector=>{const e=document.querySelector(selector);e.focus();e.setSelectionRange(4,9);const queue=document.querySelector('#workspace-attention');queue.scrollTop=18;return {top:queue.scrollTop};},note);
  await page.evaluate(()=>refresh(true));assert.deepEqual(await page.$eval(note,e=>({value:e.value,focused:document.activeElement===e,start:e.selectionStart,end:e.selectionEnd})),{value:'Keep this owner note',focused:true,start:4,end:9});
  assert.equal(await page.$eval('#workspace-attention',e=>e.scrollTop),held.top);await capture(theme+'-batch');
  metrics.push({theme,palette:true,workspace:true,queue:true,groups:true,all_run_bindings:2,map_summary:true,note_caret:true});
 }
 await page.evaluate(()=>go('runs:'));await page.setViewport({width:1050,height:900,deviceScaleFactor:1});assert(await page.$eval('.all-runs-scroll',e=>e.scrollWidth>e.clientWidth));assert(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1));await capture('narrow-all-runs');
 assert.deepEqual(errors,[],'page/request errors');
 if(evidence)writeFileSync(join(evidence,'desktop-result.json'),JSON.stringify({ok:true,metrics,fixture_root:dir},null,2)+'\n',{mode:0o600});
 console.log('desktop layout: PASS (both themes, persistent queue/groups, actual bindings, map counts, draft focus/caret)');complete=true;
}catch(error){
 if(evidence){writeFileSync(join(evidence,'desktop-first-failure.json'),JSON.stringify({name:error.name,message:error.message,stack:error.stack,metrics,errors,fixture_root:dir},null,2)+'\n',{flag:'wx',mode:0o600});if(page){try{await page.screenshot({path:join(evidence,'desktop-first-failure.png')});}catch{}}}
 console.error(JSON.stringify({first_failure:true,fixture_root_retained:dir}));throw error;
}finally{
 try{await browser?.close();}finally{await lifecycle?.stop();}
 if(complete)rmSync(dir,{recursive:true,force:true});
}
