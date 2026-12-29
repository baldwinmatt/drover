import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Actual Chrome and hub; synthetic original Markdown. LIVE_HERDR=1 uses an isolated real session.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {evalNow,focus} from './actions.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {existsSync,appendFileSync,mkdtempSync,mkdirSync,writeFileSync,readFileSync,renameSync,rmSync,realpathSync,chmodSync} from 'node:fs';
import {resolve,dirname,join} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import {tmpdir} from 'node:os';
import {randomUUID} from 'node:crypto';
import assert from 'node:assert/strict';
import {authTokenPath,ledgerFile} from './tiers.mjs';
const live=process.env.LIVE_HERDR==='1';
assert(!live||process.env.HERDR_ENV==='1','LIVE_HERDR requires HERDR_ENV=1 inside a Herdr-managed pane');
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),binary=resolve(process.env.DROVER_BINARY??join(root,'target/debug/drover')),dir=mkdtempSync(join(realpathSync(tmpdir()),'drover-map28-')),checkout=join(dir,'checkout'),session='drover-map28-'+randomUUID().replaceAll('-','').slice(0,12);
const childEnv=Object.fromEntries(Object.entries(process.env).filter(([key])=>!key.startsWith('HERDR_')&&!key.startsWith('FAKE_')));
const herdrBin=live?(childEnv.PATH??'').split(process.platform==='win32'?';':':').map(p=>join(p,'herdr')).find(p=>existsSync(p)):join(root,'tests/fixtures/fake-herdr.sh');
assert(herdrBin,'Herdr executable not found');
const selector=args=>{assert(/^drover-map28-[a-f0-9]{12}$/.test(session)&&session!=='default');assert(!args.some(a=>['--session','--machine','--remote','--socket'].includes(a)));return ['--session',session,...args];};
const herdrLog=join(dir,'herdr-calls.jsonl'),readOnlyHerdr=join(dir,'read-only-herdr.mjs');
// The hub can only observe this owned session. A regression cannot start a paid CLI.
writeFileSync(readOnlyHerdr,`#!/usr/bin/env node
import {execFileSync} from 'node:child_process';
import {appendFileSync} from 'node:fs';
const args=process.argv.slice(2);appendFileSync(${JSON.stringify(herdrLog)},JSON.stringify(args)+String.fromCharCode(10));
if(JSON.stringify(args)!==JSON.stringify(['--session',${JSON.stringify(session)},'api','snapshot']))throw Error('Map fixture permits only owned-session snapshots');
process.stdout.write(execFileSync(${JSON.stringify(herdrBin)},args,{env:process.env,timeout:15000}));
`);chmodSync(readOnlyHerdr,0o755);
mkdirSync(join(checkout,'issues'),{recursive:true});writeFileSync(join(checkout,'map.md'),'# Frontier demo\n\n## Decisions so far\n');
const kinds=['build','task','research','prototype','grilling','task','build','research','prototype','grilling','task'];
const ticket=(n,status='open',extra='')=>writeFileSync(join(checkout,`issues/${String(n).padStart(2,'0')}-work.md`),`# Work ${n}\nType: ${kinds[n-1]}\nStatus: ${status}\n${extra}\n## Demo\nOriginal synthetic fixture.\n`);
for(let n=1;n<=11;n++)ticket(n,n===7?'claimed':n===9?'resolved':'open',n===6?'Owner decision: yes\n':n===8?'Blocked by: 7\n':n===10?'Drover claim: external\n':'');
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const herdr=(...args)=>execFileSync(herdrBin,selector(args),{encoding:'utf8',timeout:15000,stdio:['ignore','pipe','pipe'],env:childEnv});
const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
let server,hub,browser,ownedWorkspace,ownedPane,serverStderr='',probeError='';
const stop=async p=>{if(!p||p.exitCode!==null||p.signalCode!==null)return;const done=new Promise(r=>p.once('exit',r));p.kill();await done;};
try {
 if(live){server=spawn(herdrBin,selector(['server']),{stdio:['ignore','ignore','pipe'],env:childEnv});server.stderr.on('data',data=>{serverStderr=(serverStderr+data).slice(0,8192);});for(let i=0;;i++){try{herdr('api','snapshot');break;}catch(error){probeError=String(error.stderr??error.message).slice(0,4096);}assert(i<100&&server.exitCode===null,'owned Herdr server startup');await new Promise(r=>setTimeout(r,100));}const created=JSON.parse(herdr('workspace','create','--cwd',checkout,'--label','Map 28 synthetic demo','--no-focus')).result;ownedWorkspace=created.workspace.workspace_id;ownedPane=created.root_pane.pane_id;assert(ownedWorkspace&&ownedPane,'workspace creation must return its owned workspace and pane');}
 hub=spawn(binary,['hub','--state-dir',join(dir,'state'),'--herdr-session',session,'--herdr-bin',readOnlyHerdr,'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:childEnv});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(join(dir,'state')))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p)),headless:true,args:['--no-sandbox'],env:childEnv});const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(join(dir,'state')),'utf8').trim());await page.waitForSelector('#project-name');
 const api=(p,b)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});const v=await r.json();if(!r.ok)throw Error(v.error);return v;},p,b);
 if(live)assert((await api('/panes')).panes.some(p=>p.pane_id===ownedPane),'the real owned pane must be observed through the read-only hub');
 const project=(await api('/projects',{name:'Map frontier demo'})).project.id,ws=(await api('/projects/'+project+'/workstreams',{name:'Synthetic work'})).workstream.id;
 await api('/projects/'+project+'/execution',{default_host:'local',checkouts:{local:checkout}});
 const map=(await api('/projects/'+project+'/maps',{host:'local',path:'map.md',workstream_id:ws})).map.id;
 const open=async()=>{await page.evaluate(async map=>{await refresh(true);go('map:'+map);},map);await page.waitForSelector('[data-map-summary]');};
 const refresh=async()=>{await api('/maps/'+map+'/refresh',{});await open();};await open();
 const mapNeeds=()=>page.evaluate(map=>({all:allNeeds().filter(n=>n.kind==='map'&&n.map.id===map).map(n=>({id:n.id,count:n.count,ms:n.ms,unavailable:!!n.map.unavailable})),admitted:needs().filter(n=>n.kind==='map'&&n.map.id===map).length}),map);
 const originalAge=(await api('/planning')).planning.maps.find(m=>m.id===map).attention_since_ms;
 assert(originalAge>0);assert.deepEqual(await mapNeeds(),{all:[{id:'map:'+map,count:7,ms:originalAge,unavailable:false}],admitted:1});
 assert.equal(await page.$$eval('#workspace-attention .qrow[data-sel^="map:"]',es=>es.length),1,'one map item replaces all per-ticket decisions');
 assert.match(await page.$eval('#workspace-attention .qrow[data-sel^="map:"]',e=>e.textContent),/7 frontier tickets/);
 if(evidence)await page.screenshot({path:join(evidence,'map-attention-count.png'),fullPage:true});
 // Workstream priority cannot silence a project-owned map item.
 await api('/workstreams/'+ws+'/priority',{priority:'parked'});await open();assert.equal((await mapNeeds()).admitted,1);
 await api('/projects/'+project+'/priority',{priority:'parked'});await open();assert.equal((await mapNeeds()).admitted,0);assert.equal((await mapNeeds()).all[0].ms,originalAge);
 await api('/projects/'+project+'/priority',{priority:'now'});await open();assert.equal((await mapNeeds()).admitted,1);
 // Exercise ordering against ordinary questions and the unchanged host warning rule.
 const ordered=await page.evaluate(map=>{const saved=D;try {const m=structuredClone(mapOf(map));D={...D,planning:{...D.planning,maps:[m]},runs:[],questions:[{id:'older-question',status:'waiting',asked_ms:1,text:'Fixture'}],artifact_data:{attention:[]},hosts:[{id:'fixture-host',warning:true,down_since_ms:0}],panes:{}};return needs().map(n=>n.id);}finally{D=saved;}},map);
 assert.deepEqual(ordered,['q:older-question','map:'+map,'h:fixture-host'],'a waiting question outranks a map even in a now project; host warnings remain last');
 await api('/projects/'+project+'/priority',{priority:'next'});await open();
 {const body={scope:{kind:'project',id:project},archived:true},first=await api('/scopes/lifecycle',body);if(!first.ok)await api('/scopes/lifecycle',{...body,acknowledged:first.warnings.map(w=>w.key)});}await open();assert.equal((await mapNeeds()).all.length,0);
 await api('/scopes/lifecycle',{scope:{kind:'project',id:project},archived:false,anyway:true});await open();assert.equal((await mapNeeds()).all[0].ms,originalAge);
 await page.click('#workspace-attention .qrow[data-sel="map:'+map+'"]');await page.waitForSelector('[data-map-summary]');

 assert.equal(await page.$eval('[data-map-summary]',e=>e.textContent),'1/11 resolved · Frontier: 01, 02, 03, 04, 05, 06, 11');
 assert.deepEqual(await page.$$eval('[data-map-group]',es=>es.map(e=>[e.dataset.mapGroup,e.open,e.querySelector('summary').textContent])),[['frontier',true,'Frontier (7)'],['claimed',false,'Claimed (2)'],['blocked',false,'Blocked (1)'],['resolved',false,'Resolved (1)']]);
 for(let n=1;n<=5;n++){
  const form=`[data-map-ticket="${n}"] [data-source-preview]`;await evalNow(page,form,f=>{const group=f.closest('details[data-panel-group]');if(!group.open)group.querySelector('summary').click();});
  assert.equal(await page.$eval(form+' button',e=>e.textContent),'Start agent run');
  assert.equal(await page.$eval(`[data-map-ticket="${n}"] [data-map-answer]`,e=>e.classList.contains('primary')),false);
  await evalNow(page,form,f=>f.requestSubmit());await page.waitForFunction((map,n)=>sourcePreview?.origin===JSON.stringify({kind:'map',map_id:map,ticket:n})&&document.querySelector(`[data-map-ticket="${n}"] [data-source-confirmation]`)?.textContent.includes('exact ticket '+String(n).padStart(2,'0')),{},map,n);
  assert.match(await page.$eval('[data-source-confirmation]',e=>e.textContent),new RegExp('exact ticket 0'+n));
 }
 // Synthetic proof: an owner-decision ticket shows the launch panel, a preview notice and a single confirmation.
 assert.equal((await page.$$('[data-map-ticket="6"] [data-source-preview]')).length,1);
 assert.equal(await page.$eval('[data-map-ticket="6"] [data-map-answer]',e=>e.classList.contains('primary')),true);
 assert.match(await page.$eval('[data-map-ticket="6"]',e=>e.textContent),/Owner-decision ticket: only the owner/);
 {const form='[data-map-ticket="6"] [data-source-preview]';await evalNow(page,form,f=>{const group=f.closest('details[data-panel-group]');if(!group.open)group.querySelector('summary').click();});await evalNow(page,form,f=>f.requestSubmit());await page.waitForFunction(()=>document.querySelector('[data-map-ticket="6"] [data-source-confirmation] [data-owner-decision-preview]'));
 const text=await page.$eval('[data-map-ticket="6"] [data-source-confirmation]',e=>e.textContent);assert.match(text,/Owner-decision ticket\./);assert.match(text,/This ticket is an owner decision/);assert.equal((await page.$$('[data-map-ticket="6"] [data-confirm-source]')).length,1);}
 assert.match(await page.$eval('[data-map-ticket="5"]',e=>e.textContent),/fresh run.*Conversation fork is unavailable/);
 // A changed source invalidates the displayed preview before any claim or run.
 ticket(5,'open','\nChanged source wording.\n');await page.click('[data-confirm-source]');await page.waitForFunction(()=>document.getElementById('banner').textContent.includes('Source launch refused'));
 assert.equal((await api('/run-summaries/v1')).runs.length,0);assert.match(readFileSync(join(checkout,'issues/05-work.md'),'utf8'),/Status: open/);
 // Counted disclosures persist on reload, independently per group and map.
 await evalNow(page,'[data-map-group="claimed"]',e=>e.open=true);await page.waitForFunction(()=>localStorage.getItem([...Object.keys(localStorage)].find(k=>k.endsWith(':claimed')))==='true');
 await page.reload();await page.waitForSelector('[data-map-group="claimed"]');assert(await page.$eval('[data-map-group="claimed"]',e=>e.open));assert(!await page.$eval('[data-map-group="blocked"]',e=>e.open));
 mkdirSync(join(checkout,'empty/issues'),{recursive:true});writeFileSync(join(checkout,'empty/map.md'),'# Empty\n');const empty=(await api('/projects/'+project+'/maps',{host:'local',path:'empty/map.md',workstream_id:ws})).map.id;
 await page.evaluate(async id=>{await refresh(true);go('map:'+id);},empty);assert.equal(await page.$eval('[data-map-summary]',e=>e.textContent),'0/0 resolved · Frontier: none');assert.equal(await page.$('[data-map-group="frontier"]'),null,'empty frontier has no disclosure');assert(!await page.$eval('[data-map-group="claimed"]',e=>e.open));await open();
 // Dependency graph from the blocking edges: fan-out (1 to 2,3,4), fan-in (2,3,4 to 5), parallel (2,3,4), a chain (5 to 6) and a cycle (7,8).
 {
  mkdirSync(join(checkout,'graph/issues'),{recursive:true});writeFileSync(join(checkout,'graph/map.md'),'# Graph demo\n');
  const gt=(n,status,blockers,title,extra='')=>writeFileSync(join(checkout,`graph/issues/${String(n).padStart(2,'0')}-g.md`),`# ${title??'Graph '+n}\nType: task\nStatus: ${status}\n${blockers?'Blocked by: '+blockers+'\n':''}${extra}\n## Demo\nSynthetic.\n`);
  gt(1,'resolved','');gt(2,'open','1');gt(3,'claimed','1',null,'Drover claim: req-3\n');gt(4,'open','1','Fan <b>out</b> & "four"');gt(5,'open','2, 3, 4');gt(6,'open','5');gt(7,'open','8');gt(8,'open','7');gt(9,'open','8');gt(10,'open','9');
  const gmap=(await api('/projects/'+project+'/maps',{host:'local',path:'graph/map.md',workstream_id:ws})).map.id;
  await page.evaluate(async id=>{await refresh(true);go('map:'+id);},gmap);await page.waitForSelector('[data-map-graph]');
  const nodes=()=>page.$$eval('[data-graph-node]',es=>Object.fromEntries(es.map(e=>[e.dataset.graphNode,{state:e.dataset.graphState,left:parseInt(e.style.left),top:parseInt(e.style.top),label:e.querySelector('.graph-label').textContent,icon:e.querySelector('.graph-icon').textContent,title:e.querySelector('.graph-title').textContent,foot:e.querySelector('.graph-foot').textContent}])));
  let g=await nodes();
  assert.deepEqual(Object.keys(g).sort((a,b)=>a-b),['1','2','3','4','5','6','7','8','9','10']);
  assert.deepEqual(Object.fromEntries(Object.entries(g).map(([n,v])=>[n,v.state])),{1:'done',2:'ready',3:'external',4:'ready',5:'waiting',6:'waiting',7:'waiting',8:'waiting',9:'waiting',10:'waiting'});
  for(const v of Object.values(g)){assert(v.icon.trim()&&v.label.trim(),'every status has an icon and a text label');}
  assert.equal(g[1].label,'Done');assert.equal(g[2].label,'Ready');assert.equal(g[3].label,'Claimed outside Drover');assert.match(g[9].label,/behind a cycle/);assert(g[8].left<g[9].left&&g[9].left<g[10].left,'tickets below a cycle keep their own depth');assert.equal(g[5].label,'Waiting');
  assert(g[1].left<g[2].left&&g[2].left===g[3].left&&g[3].left===g[4].left&&g[4].left<g[5].left&&g[5].left<g[6].left,'fan-out and fan-in layers; 2,3,4 are parallel');
  assert.equal(new Set([g[2].top,g[3].top,g[4].top]).size,3,'parallel tickets stack in one column');
  assert.deepEqual(await page.$$eval('[data-graph-edge]',es=>es.map(e=>e.dataset.graphEdge+(e.classList.contains('cycle')?':cycle':'')).sort()),['1-2','1-3','1-4','2-5','3-5','4-5','5-6','7-8:cycle','8-7:cycle','8-9','9-10']);
  assert.match(await page.$eval('[data-graph-problem="cycle"]',e=>e.textContent),/Dependency cycle: tickets 07, 08 block each other/);
  assert.equal(await page.$('[data-graph-problem="missing"]'),null);
  // Text is escaped, not interpreted.
  assert.equal(g[4].title,'Fan <b>out</b> & "four"');assert.equal(await page.$('[data-graph-node="4"] b'),null);
  assert.match(g[5].foot,/after 02, 03, 04/);
  // Keyboard: the scroll region and one node are tab stops; the arrow keys, Home and End move between nodes.
  const tabStops=()=>page.$$eval('[data-graph-node]',es=>es.filter(e=>e.tabIndex===0).map(e=>e.dataset.graphNode));assert.deepEqual(await tabStops(),['1']);assert.equal(await page.$eval('.map-graph-scroll',e=>e.tabIndex),0);
  const focused=()=>page.evaluate(()=>document.activeElement.dataset.graphNode);
  await focus(page,'[data-graph-node="1"]');await page.keyboard.press('ArrowDown');const second=await focused();assert.notEqual(second,'1');assert.deepEqual(await tabStops(),[second]);
  await page.keyboard.press('ArrowUp');assert.equal(await focused(),'1');await page.keyboard.press('End');const last=await focused();assert.notEqual(last,'1');assert.deepEqual(await tabStops(),[last]);await page.keyboard.press('ArrowDown');assert.equal(await focused(),last,'the last node stays last');await page.keyboard.press('Home');assert.equal(await focused(),'1');
  // Run link: the run holding the claim, in the existing #run:<id> form. Synthetic run record; the real-run case is in planning.test.mjs.
  const link=await page.evaluate(id=>{const saved=D,m=structuredClone(mapOf(id));m.snapshot.tickets.find(t=>t.number===3).drover_claim=true;try{D={...D,planning:{...D.planning,maps:[m,...D.planning.maps.filter(x=>x.id!==id)]},runs:[{id:'run-graph-3',custom_name:'Graph agent',status:'running',agent_kind:'claude',verification:{state:'verified'},source:{kind:'map',map_id:id,ticket:3},source_request_id:'req-3'},{id:'run-graph-other',custom_name:'Other',status:'running',agent_kind:'claude',verification:{state:'verified'},source:{kind:'map',map_id:id,ticket:3},source_request_id:'req-old'}]};render();const a=document.querySelector('[data-graph-node="3"] [data-graph-run]');return {href:a?.getAttribute('href'),text:a?.textContent,label:document.querySelector('[data-graph-node="3"] .graph-label').textContent,none:document.querySelector('[data-graph-node="2"] [data-graph-run]')===null};}finally{D=saved;render();}},gmap);
  assert.deepEqual(link,{href:'#run:run-graph-3',text:'Graph agent',label:'In progress · Running',none:true});

  // Claim honesty: only a verified live run reads In progress. All of this is derived from the map claim and the run record the page already has (status, exited/archived, Herdr verification).
  const claimStates=await page.evaluate(id=>{
   const saved=D,base=structuredClone(mapOf(id)),out={};
   const run=(extra)=>({id:'run-c',custom_name:'Claim run',status:'running',agent_kind:'claude',verification:{state:'verified'},source:{kind:'map',map_id:id,ticket:3},source_request_id:'req-3',...extra});
   const cases={live:[run({})],failed:[run({status:'failed'})],exited:[run({exited_ms:1})],archived:[run({archived_ms:1})],unverified:[run({verification:{state:'unverified'}})],gone:[run({verification:{state:'gone'}})],none:[]};
   try{for(const [name,runs] of Object.entries(cases)){const m=structuredClone(base);m.snapshot.tickets.find(t=>t.number===3).drover_claim=true;D={...D,planning:{...D.planning,maps:[m,...D.planning.maps.filter(x=>x.id!==id)]},runs};render();const n=document.querySelector('[data-graph-node="3"]');out[name]={state:n.dataset.graphState,label:n.querySelector('.graph-label').textContent,icon:n.querySelector('.graph-icon').textContent,tone:n.dataset.tone,href:n.querySelector('[data-graph-run]')?.getAttribute('href')??null};}}finally{D=saved;render();}
   return out;},gmap);
  assert.deepEqual(claimStates.live,{state:'in-progress',label:'In progress · Running',icon:'▶',tone:'info',href:'#run:run-c'});
  for(const name of ['failed','exited','archived','gone'])assert.deepEqual([claimStates[name].state,claimStates[name].label,claimStates[name].tone,claimStates[name].href],['run-ended','Claimed, run ended','warn','#run:run-c'],name);
  assert.deepEqual([claimStates.unverified.state,claimStates.unverified.label,claimStates.unverified.tone,claimStates.unverified.href],['run-unverified','Claimed, run not verified','warn','#run:run-c']);
  assert.deepEqual([claimStates.none.state,claimStates.none.label,claimStates.none.tone,claimStates.none.href],['run-missing','Claimed, run not found','warn',null]);
  assert.equal(new Set(Object.values(claimStates).map(v=>v.icon)).size,4,'live, ended, unverified and missing each have their own icon');
  // A long blocker list and a long run name leave the run link visible and clickable inside its node.
  const foot=await page.evaluate(id=>{
   const saved=D,m=structuredClone(mapOf(id));
   const t6=m.snapshot.tickets.find(t=>t.number===6);t6.blockers=[1,2,3,4,5,7];t6.status='claimed';t6.claim='req-6';t6.drover_claim=true;
   try{D={...D,planning:{...D.planning,maps:[m,...D.planning.maps.filter(x=>x.id!==id)]},runs:[{id:'run-long',custom_name:'<img src=x onerror=alert(1)> '+'very-long-run-name-'.repeat(5),status:'running',agent_kind:'claude',verification:{state:'verified'},source:{kind:'map',map_id:id,ticket:6},source_request_id:'req-6'}]};render();
   const n=document.querySelector('[data-graph-node="6"]');n.scrollIntoView({block:'center',inline:'center'});const a=n.querySelector('[data-graph-run]'),nr=n.getBoundingClientRect(),ar=a.getBoundingClientRect(),hit=document.elementFromPoint(ar.left+Math.min(10,ar.width/2),ar.top+ar.height/2);
   return {inside:ar.top>=nr.top&&ar.bottom<=nr.bottom+0.5&&ar.left>=nr.left&&ar.right<=nr.right+0.5,visible:ar.width>20&&ar.height>5,clickable:hit===a,img:n.querySelector('img'),text:n.querySelector('.graph-foot').textContent,full:n.querySelector('[data-graph-after]').title};
   }finally{D=saved;render();}},gmap);
  assert(foot.inside&&foot.visible&&foot.clickable,JSON.stringify(foot));assert.equal(foot.img,null);assert.match(foot.text,/after 01, 02, 03, 04, 05, 07/);assert.match(foot.text,/<img src=x/);
  assert.match(g[1].foot,/no blockers · no run yet/,'a visible separator between the parts');
  // Accessible names and group.
  assert.equal(await page.$eval('.map-graph',e=>[e.getAttribute('role'),!!e.getAttribute('aria-label')]).then(String),'group,true');
  assert.match(await page.$eval('[data-graph-node="5"]',e=>e.getAttribute('aria-label')),/^05, Waiting, Graph 5, after 02, 03, 04$/);
  // Scroll position and focus survive a re-render (a poll).
  await page.setViewport({width:1100,height:700});
  const kept=await page.evaluate(async()=>{const sc=document.querySelector('.map-graph-scroll');sc.scrollLeft=240;sc.scrollTop=0;const before=sc.scrollLeft;document.querySelector('[data-graph-node="5"]').focus();const marker=document.querySelector('[data-graph-node="5"]');await refresh(true);render();const sc2=document.querySelector('.map-graph-scroll');return {before,replaced:marker!==document.querySelector('[data-graph-node="5"]'),after:sc2.scrollLeft,focus:document.activeElement?.closest?.('[data-graph-node]')?.dataset.graphNode??null,scrollable:sc2.scrollWidth>sc2.clientWidth};});
  assert.equal(kept.scrollable,true);assert(kept.before>0);assert.equal(kept.replaced,true,'the graph really was redrawn');assert.equal(kept.after,kept.before);assert.equal(kept.focus,'5');
  await focus(page,'.map-graph-scroll');const regionFocus=await page.evaluate(async()=>{await refresh(true);render();return document.activeElement.classList.contains('map-graph-scroll');});assert.equal(regionFocus,true,'the scroll region keeps focus too');
  await page.setViewport({width:800,height:600});
  // Self-block, duplicate numbers and a 500-ticket map.
  const odd=await page.evaluate(id=>{const m=structuredClone(mapOf(id)),ts=m.snapshot.tickets.map(x=>x.number===2?{...x,blockers:[1,2]}:x);ts.push({...ts.find(x=>x.number===4),title:'Duplicate four'});const box=document.createElement('div');box.innerHTML=mapGraph(m,ts);return {nodes4:box.querySelectorAll('[data-graph-node="4"]').length,dup:box.querySelector('[data-graph-problem="duplicate"]')?.textContent,cycle:box.querySelector('[data-graph-problem="cycle"]')?.textContent,self:box.querySelector('[data-graph-node="2"]')?.dataset.graphState,selfEdge:!!box.querySelector('[data-graph-edge="2-2"]')};},gmap);
  assert.equal(odd.nodes4,1);assert.match(odd.dup,/Duplicate ticket number: 04/);assert.match(odd.cycle,/tickets 02, 07, 08|ticket 02/);assert.equal(odd.selfEdge,false);
  const big=await page.evaluate(id=>{
   const m=structuredClone(mapOf(id)),T=(n,b)=>({number:n,title:'T'+n,path:'issues/x',kind:'task',status:'open',blockers:b,owner_decision:false,claim:null,reason:'blocked by unresolved tickets',drover_claim:false});
   const ts=[];for(let n=1;n<=400;n++)ts.push(T(n,n>1?[n-1]:[]));
   for(let n=401;n<=450;n++)ts.push(T(n,[1]));for(let n=451;n<=480;n++)ts.push(T(n,[...Array(20).keys()].map(i=>401+i)));
   ts.push(T(481,[482]),T(482,[481]));for(let n=483;n<=500;n++)ts.push(T(n,[n===483?482:n-1]));
   m.snapshot.tickets=ts;const runs=Array.from({length:300},(_,i)=>({id:'r'+i,custom_name:'R'+i,status:'running',agent_kind:'claude',verification:{state:'verified'},source:{kind:'map',map_id:id,ticket:i+1},source_request_id:'q'+i}));
   const saved=D;D={...D,runs};const box=document.createElement('div');const t0=performance.now();box.innerHTML=mapGraph(m,ts);const ms=performance.now()-t0;D=saved;
   return {ms,nodes:box.querySelectorAll('[data-graph-node]').length,cycle:box.querySelector('[data-graph-problem="cycle"]')?.textContent,last:parseInt(box.querySelector('[data-graph-node="500"]').style.left)>parseInt(box.querySelector('[data-graph-node="482"]').style.left)};},gmap);
  console.error('graph render, 500 tickets:',big.ms.toFixed(1),'ms');
  assert.equal(big.nodes,500);assert(big.ms<500,'500 tickets render in '+big.ms+' ms');assert.match(big.cycle,/tickets 481, 482/);assert.equal(big.last,true);
  // Refresh without a reload redraws the graph from the new map state.
  await page.evaluate(()=>{window.__graphNoReload=true;});
  gt(2,'resolved','1');gt(3,'resolved','1');gt(4,'resolved','1','Fan <b>out</b> & "four"');await api('/maps/'+gmap+'/refresh',{});
  await page.waitForFunction(()=>document.querySelector('[data-graph-node="5"]')?.dataset.graphState==='ready');
  assert.equal(await page.evaluate(()=>window.__graphNoReload),true,'no reload');g=await nodes();assert.equal(g[5].label,'Ready');assert.equal(g[2].label,'Done');
  if(evidence){await page.setViewport({width:1500,height:900});await (await page.$('[data-map-graph]')).screenshot({path:join(evidence,'map-graph.png')});await page.setViewport({width:800,height:600});}
  // A blocker that is not in the map makes the source unreadable: the last valid graph stays, with the source problem shown.
  gt(11,'open','42');await api('/maps/'+gmap+'/refresh',{});await page.waitForFunction(()=>/Source unavailable/.test(document.querySelector('#detail')?.textContent??''));
  assert.match(await page.$eval('#detail',e=>e.textContent),/missing blocker/);assert.equal((await page.$$('[data-graph-node]')).length,10,'last valid graph is kept');
  rmSync(join(checkout,'graph/issues/11-g.md'));await api('/maps/'+gmap+'/refresh',{});await page.waitForFunction(()=>!/Source unavailable/.test(document.querySelector('#detail')?.textContent??''));
  // And the page itself survives a snapshot that names a missing blocker.
  const dangling=await page.evaluate(id=>{const m=structuredClone(mapOf(id)),t=m.snapshot.tickets.map(x=>x.number===6?{...x,blockers:[5,42]}:x),box=document.createElement('div');box.innerHTML=mapGraph(m,t);return {problem:box.querySelector('[data-graph-problem="missing"]')?.textContent,node:box.querySelector('[data-graph-node="42"]')?.dataset.graphState,label:box.querySelector('[data-graph-node="42"] .graph-label')?.textContent,edge:!!box.querySelector('[data-graph-edge="42-6"]')};},gmap);
  assert.deepEqual(dangling,{problem:'Missing blocker: 42 is named as a blocker but not in this map.',node:'missing',label:'Missing ticket',edge:true});
  // Review counts come from the ledger's ticket_gate events, on the graph node and the ticket row.
  assert.equal(await page.$('[data-gate-counts]'),null,'no report, no counts');
  const gateEvent=(id,detail)=>JSON.stringify({id,at_ms:Date.now(),kind:'ticket_gate',actor:'agent',project_id:project,project_name:null,workstream_id:ws,workstream_name:null,run_id:'run_gate',artifact_id:null,reference:null,outcome:detail})+'\n';
  appendFileSync(ledgerFile(join(dir,'state')),gateEvent('g1',`${gmap}:5:review:round 1:issues 4`)+gateEvent('g2',`${gmap}:5:fix:round 1:issues 4`)+gateEvent('g3',`${gmap}:5:pass_with_minors:round 2:issues 1`)+gateEvent('g4',`${gmap}:6:review:round 3:issues 1`));
  const reopen=()=>page.evaluate(id=>{go('workspace:');go('map:'+id);},gmap);
  await reopen();await page.waitForSelector('[data-graph-node="5"] [data-gate-counts]');
  assert.equal(await evalNow(page,'[data-graph-node="5"] [data-gate-counts]',e=>e.innerText),'Passed with minors\n2 reviews · 5 issues · 1 pass');
  assert.equal(await page.$eval('[data-map-ticket="5"] [data-gate-counts]',e=>e.textContent),'Passed with minors · 2 reviews · 5 issues · 1 pass');
  assert.equal(await evalNow(page,'[data-graph-node="6"] [data-gate-counts]',e=>e.innerText),'In review · incomplete\n1 review · 1 issue · 0 passes');
  assert.equal(await page.$('[data-gate-note]'),null);
  assert(await evalNow(page,'[data-graph-node="5"]',e=>e.scrollHeight<=e.clientHeight),'the counts fit the node');
  if(evidence){await page.setViewport({width:1500,height:900});await (await page.$('[data-map-graph]')).screenshot({path:join(evidence,'map-gate-counts.png')});await page.setViewport({width:800,height:600});}
  // A run reporting a new gate refreshes the counts of the open page, without leaving it.
  appendFileSync(ledgerFile(join(dir,'state')),gateEvent('g5',`${gmap}:6:blocked:round 3:issues 2`));
  await page.evaluate(id=>{D={...D,runs:[{id:'run_gate',status:'running',agent_kind:'claude',verification:{state:'verified'},source:{kind:'map',map_id:id,ticket:6},ticket_gate:{gate:'blocked',round:3,issues_found:2}}]};render();},gmap);
  await page.waitForFunction(()=>document.querySelector('[data-graph-node="6"] [data-gate-counts]')?.textContent.startsWith('Blocked'));
  await page.evaluate(()=>refresh(true));
  appendFileSync(ledgerFile(join(dir,'state')),'not an event\n');await reopen();await page.waitForSelector('[data-gate-note]');
  assert.match(await page.$eval('[data-graph-node="5"] [data-gate-counts]',e=>e.textContent),/incomplete/);
  await open();
 }
 // Failed source refresh retains exactly the valid counts and disables dispatch.
 renameSync(join(checkout,'map.md'),join(checkout,'missing.md'));await refresh();assert.match(await page.$eval('[data-map-summary]',e=>e.textContent),/^1\/11 resolved · Frontier: 01, 02, 03, 04, 05, 06, 11 · stale/);assert.equal(await page.$('[data-source-preview]'),null);assert(await page.$eval('[data-map-ticket="6"] [data-map-answer]',e=>e.disabled));assert.deepEqual(await mapNeeds(),{all:[{id:'map:'+map,count:null,ms:originalAge,unavailable:true}],admitted:1});assert.match(await page.$eval('#workspace-attention .qrow[data-sel="map:'+map+'"]',e=>e.textContent),/Map source problem.*frontier unverified/);if(evidence)await page.screenshot({path:join(evidence,'map-attention-source-problem.png'),fullPage:true});renameSync(join(checkout,'missing.md'),join(checkout,'map.md'));
 // New valid snapshots replace the summary, including zero and all resolved.
 for(let n=1;n<=11;n++)ticket(n);await refresh();assert.match(await page.$eval('[data-map-summary]',e=>e.textContent),/^0\/11 resolved/);assert.equal((await mapNeeds()).all[0].ms,originalAge);assert.equal((await mapNeeds()).all[0].count,11);
 // Agent work also accepts explicit owner-supplied decisions through the guarded writer.
 await page.click('[data-map-ticket="1"] details[data-disclosure^="map-record:"] > summary');await page.waitForSelector('[data-map-ticket="1"] [data-map-decision] textarea',{visible:true});await focus(page,'[data-map-ticket="1"] [data-map-decision] textarea');await page.keyboard.type('Synthetic owner supplied result');assert(await evalNow(page,'[data-map-ticket="1"] [data-map-decision] textarea',e=>e===document.activeElement));await page.click('[data-map-ticket="1"] [data-map-answer]');await page.waitForFunction(()=>document.querySelector('[data-map-summary]').textContent.startsWith('1/11 resolved'));
 assert.match(readFileSync(join(checkout,'issues/01-work.md'),'utf8'),/## Answer\n\nSynthetic owner supplied result/);
 for(let n=1;n<=11;n++)ticket(n,'resolved');await refresh();assert.equal(await page.$eval('[data-map-summary]',e=>e.textContent),'11/11 resolved · Frontier: none');assert.equal(await page.$('[data-map-group="frontier"]'),null,'resolved map has no empty frontier list');assert.equal((await mapNeeds()).all.length,0);assert.equal((await api('/planning')).planning.maps.find(m=>m.id===map).attention_since_ms,null);

 // An owner-only frontier gets exactly one counted item and no dispatch authorization.
 ticket(6,'open','Owner decision: yes\n');await refresh();assert.equal((await mapNeeds()).all[0].count,1);assert((await mapNeeds()).all[0].ms>=originalAge);assert.equal((await page.$$('[data-map-ticket="6"] [data-source-preview]')).length,1);if(evidence)await page.screenshot({path:join(evidence,'map-attention-owner-only.png'),fullPage:true});
 // Synthetic proof: an owner-decision ticket claimed by something that is not a linked run (external or stale) is neither counted nor resolvable here.
 {ticket(6,'claimed','Owner decision: yes\nDrover claim: synthetic-external\n');await refresh();assert.equal((await mapNeeds()).all.length,0);assert.equal((await page.$$('[data-map-ticket="6"] [data-map-answer]:not([disabled])')).length,0);assert.equal(await page.$('[data-map-ticket="6"] [data-map-decision]'),null);}
 ticket(6,'resolved');await refresh();assert.equal((await mapNeeds()).all.length,0);
 // Re-charting under reused numbers refreshes the map and reconciles only numbers with recorded history.
 // Ticket 1 carries the committed owner decision recorded above; the other numbers carry none.
 const recharted=n=>join(checkout,`issues/${String(n).padStart(2,'0')}-new.md`),original=n=>join(checkout,`issues/${String(n).padStart(2,'0')}-work.md`);
 const savedOriginals=[];for(let n=1;n<=11;n++){savedOriginals[n]=readFileSync(original(n),'utf8');renameSync(original(n),join(dir,`parked-${n}.md`));}
 await refresh();
 for(let n=1;n<=11;n++)writeFileSync(recharted(n),`# Recharted ${n}\nType: task\nStatus: open\n`);
 await refresh();
 assert.match(await page.$eval('[data-map-summary]',e=>e.textContent),/^0\/11 resolved · Frontier: 01, 02, 03, 04, 05, 06, 07, 08, 09, 10, 11/,'the map shows the new frontier instead of a source problem');
 const panel=await page.$eval('[data-reconcile="1"]',e=>e.textContent);
 assert.match(panel,/Recharted 1/);assert.match(panel,/Work 1/);assert.match(panel,/0 runs/);assert.match(panel,/1 recorded decision/);
 assert.equal(await page.$('[data-reconcile="2"]'),null,'numbers with no recorded work are simply refreshed');
 assert.equal(await page.$('[data-map-ticket="1"] [data-source-preview]'),null,'dispatch is off for the reconciled ticket');
 assert.notEqual(await page.$('[data-map-ticket="2"] [data-source-preview]'),null,'other tickets stay dispatchable');
 assert.equal((await api('/planning')).planning.maps.find(m=>m.id===map).unavailable,null);
 // A replacement that vanishes and returns is still not silently accepted.
 const keep=readFileSync(recharted(1),'utf8');rmSync(recharted(1));await refresh();writeFileSync(recharted(1),keep);await refresh();
 assert.notEqual(await page.$('[data-reconcile="1"]'),null,'still awaiting the owner after a second disappearance');
 await page.click('[data-release-retired^="'+map+':1"]');await page.waitForFunction(()=>!document.querySelector('[data-reconcile="1"]'));
 assert.notEqual(await page.$('[data-map-ticket="1"] [data-source-preview]'),null,'accepting restores dispatch for that ticket');
 assert.deepEqual((await api('/planning')).planning.reconciliations[map]??{},{});
 for(let n=1;n<=11;n++){rmSync(recharted(n));writeFileSync(original(n),savedOriginals[n]);}await refresh();
 assert.equal(await page.$eval('[data-map-summary]',e=>e.textContent),'11/11 resolved · Frontier: none');
 // Denied browser storage falls back safely to in-memory disclosure state.
 await page.evaluate(()=>{Object.defineProperty(window,'localStorage',{configurable:true,get(){throw Error('Storage denied');}});render();document.querySelector('[data-map-group="resolved"]').open=true;});await new Promise(r=>setTimeout(r,50));await page.evaluate(()=>render());assert(await page.$eval('[data-map-group="resolved"]',e=>e.open));
 const denied=await browser.newPage();denied.on('pageerror',e=>errors.push(String(e)));await denied.evaluateOnNewDocument(()=>Object.defineProperty(window,'localStorage',{configurable:true,get(){throw Error('Storage denied at startup');}}));await denied.goto(`http://127.0.0.1:${port}/#map:${map}`);await denied.waitForSelector('[data-map-summary]');assert.equal(await denied.$eval('[data-map-summary]',e=>e.textContent),'11/11 resolved · Frontier: none');await denied.close();
 assert.equal((await api('/run-summaries/v1')).runs.length,0);assert.deepEqual(errors,[]);for(const args of readFileSync(herdrLog,'utf8').trim().split('\n').map(JSON.parse))assert.deepEqual(args,['--session',session,'api','snapshot']);
 console.log(JSON.stringify({result:'passed',browser:await browser.version(),liveHerdr:live,session:live?session:null,ownedWorkspace:ownedWorkspace??null,ownedPane:ownedPane??null,binary,checks:['one counted map item including owner frontier','project priority admission and priority-age order','archive suppression and restore admission','single unverified source problem with retained age','owner-only attention without dispatch','all five agent work types preview','direct owner action','changed-source refusal without claim','independent persisted counted groups','per-map preference','empty/zero/all resolved','numeric frontier includes owner excludes claims and blockers','failed-refresh counts retention and disabled dispatch','guarded secondary record decision','denied-storage memory fallback'],limitation:'No upstream agent launched; native control and remote capabilities are not asserted.'}));
} finally {await browser?.close();await stop(hub);if(live){try{herdr('server','stop');}catch{}await stop(server);if(evidence)writeFileSync(join(evidence,session+'-startup.json'),JSON.stringify({session,serverPid:server?.pid,exitCode:server?.exitCode,signalCode:server?.signalCode,ownedWorkspace,ownedPane,serverStderr,probeError},null,2),{mode:0o600});}rmSync(dir,{recursive:true,force:true});}
