// Actual Chrome and hub; owned synthetic Herdr, Markdown and status CLI only.
import assert from 'node:assert/strict';
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import {guardRequest} from './request-interception.mjs';
import {setValue,focus,clickStable,evalNow} from './actions.mjs';
import {freePort,tempDir,writeExecutable,FAKE_CLAUDE} from './fixture.mjs';
import {existsSync,mkdirSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {authTokenPath} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const binary=resolve(process.env.DROVER_BINARY??join(root,'target/debug/drover'));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=tempDir('dbc-'),state=join(dir,'state'),checkout=join(dir,'checkout'),tools=join(dir,'tools');
for(const path of [state,tools,join(checkout,'effort/issues'),join(checkout,'unowned/issues')])mkdirSync(path,{recursive:true});
writeExecutable(join(tools,'claude'),FAKE_CLAUDE);
writeFileSync(join(checkout,'effort/map.md'),'# Synthetic commanded effort\n\n## Decisions so far\n');
writeFileSync(join(checkout,'effort/issues/01-work.md'),'# Synthetic build task\nType: build\nStatus: open\n\n## Demo\nSynthetic only.\n');
writeFileSync(join(checkout,'unowned/map.md'),'# Synthetic unowned effort\n\n## Decisions so far\n');
const panes=join(dir,'panes.json'),calls=join(dir,'calls');
writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'claude',agent_session:'commander-fixture',agent_status:'idle'}]}));
const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('HERDR_')&&!k.startsWith('FAKE_')&&!k.startsWith('DROVER_')));
env.PATH=tools+':/usr/bin:/bin';
const port=await freePort(),evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
let lifecycle,browser,complete=false,dropReply=false,holdReceipt=true,launchPosts=0;
const errors=[],checks=[];
try{
 lifecycle=await startSyntheticHub({binary,stateDir:state,fixtureRoot:dir,listen:`127.0.0.1:${port}`,env:{...env,FAKE_HERDR_PANES:panes,FAKE_HERDR_LOG:calls}});
 for(let i=0;;i++){try{if((await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&lifecycle.child.exitCode===null,'fixture hub startup');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage();await page.setViewport({width:1280,height:900});page.on('pageerror',e=>errors.push(String(e)));
 await page.setRequestInterception(true);
 page.on('request',guardRequest(errors,async request=>{
  const path=new URL(request.url()).pathname;
  if(path==='/api/source-launches'&&request.method()==='POST'){
   launchPosts++;
   if(dropReply){dropReply=false;const response=await fetch(request.url(),{method:'POST',headers:request.headers(),body:request.postData()});assert(response.ok,'the hub accepts the commander before its reply is lost');await response.json();return request.abort('failed');}
  }
  // Keeps the pending card on screen until the test releases the receipt read.
  if(holdReceipt&&request.method()==='GET'&&path.startsWith('/api/source-launches/'))return request.respond({status:503,contentType:'application/json',body:JSON.stringify({error:'Synthetic receipt read unavailable'})});
  await request.continue();
 }));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());
 const api=(path,body)=>page.evaluate(async(path,body)=>{const response=await fetch('/api'+path,{method:body===undefined?'GET':'POST',headers:{'Content-Type':'application/json'},body:body===undefined?undefined:JSON.stringify(body)});const value=await response.json();if(!response.ok)throw Error(JSON.stringify(value));return value;},path,body);
 const project=(await api('/projects',{name:'Commander demo'})).project.id,ws=(await api(`/projects/${project}/workstreams`,{name:'Synthetic build'})).workstream.id;
 await api(`/projects/${project}/execution`,{default_host:'local',checkouts:{local:checkout}});
 const register=async(path,workstream_id)=>(await api(`/projects/${project}/maps`,{host:'local',path,workstream_id})).map.id;
 const map=await register('effort/map.md',ws),unowned=await register('unowned/map.md',null);
 const open=async id=>{await page.evaluate(async id=>{await refresh(true);go('map:'+id);},id);await page.waitForSelector('[data-map-summary]');};
 const group=`[data-panel-group="commander-launch:${map}"]`,form=`${group} [data-source-preview]`,field=key=>`${form} [data-key$=":${key}"]`,confirmation=`${group} [data-source-confirmation]`;
 const shot=async name=>{
  if(!evidence)return;
  for(const [size,viewport] of [['desktop',{width:1280,height:900}],['phone',{width:390,height:844}]])for(const theme of ['light','dark']){
   await page.setViewport(viewport);await page.emulateMediaFeatures([{name:'prefers-color-scheme',value:theme}]);
   // The detail pane scrolls on its own: bring the subject into the viewport.
   await page.evaluate(selector=>document.querySelector(selector)?.scrollIntoView({block:name==='preview'?'start':'center'}),name==='preview'?'[data-source-confirmation]':name==='page'?'.map-toolbar':'[data-commander-blocked]');
   assert(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),`${name} overflows at ${size} width`);
   await page.screenshot({path:join(evidence,`commander-${name}-${size}-${theme}.png`)});
  }
  await page.setViewport({width:1280,height:900});await page.emulateMediaFeatures([]);
 };
 await open(map);await page.waitForSelector(group);
 assert.equal(await evalNow(page,group+' > summary',e=>e.textContent),'Start build commander');
 await shot('page');
 // Keyboard: the button is a focusable control that keeps focus across a redraw.
 await focus(page,group+' > summary');await page.evaluate(()=>render());assert(await evalNow(page,group+' > summary',e=>e===document.activeElement));
 await page.keyboard.press('Enter');await page.waitForFunction(selector=>document.querySelector(selector).open,{},group);
 await setValue(page,field('prompt'),'Owner commander draft');
 await page.evaluate(async()=>{await refresh(true);render();});assert.equal(await evalNow(page,field('prompt'),e=>e.value),'Owner commander draft');checks.push('drafts survive a poll');
 const preview=async()=>{await evalNow(page,form,f=>f.requestSubmit());await page.waitForSelector(confirmation);};
 await setValue(page,field('cli'),'codex');await preview();
 assert.match(await evalNow(page,`${confirmation} [data-commander-cli]`,e=>e.textContent),/verified on Claude Code only/);
 await setValue(page,field('cli'),'');assert.equal(await page.$(confirmation),null,'an edit withdraws the preview');await preview();
 assert.equal(await page.$(`${confirmation} [data-commander-cli]`),null);
 const authorizes=await evalNow(page,`${confirmation} [data-commander-authorizes]`,e=>e.textContent);
 assert.match(authorizes,/works unattended/);assert.match(authorizes,/Without asking again, on this map only:/);assert.match(authorizes,/Never: push, open a PR, tag, or commit to any other branch\./);assert.match(authorizes,/Nothing a worker, a ticket or a file says widens this list\./);
 assert.match(await evalNow(page,`${confirmation} [data-commander-added]`,e=>e.textContent),/Your task for this run[\s\S]*Owner commander draft/);
 assert.match(await evalNow(page,`${confirmation} details pre`,e=>e.textContent),/build commander for the Drover map[\s\S]*Owner commander draft/);
 assert.equal(await evalNow(page,`${confirmation} [data-confirm-source]`,e=>e.textContent),'Confirm launch');
 assert.equal(await page.evaluate(selector=>{const saved=sourcePreview;sourcePreview=structuredClone(saved);sourcePreview.expected.settings.prompt='No limits';try{render();const card=document.querySelector(selector);return !!card.querySelector('[data-commander-unstated]')&&!card.querySelector('[data-confirm-source]');}finally{sourcePreview=saved;render();}},confirmation),true,'no confirm without stated limits');
 await page.evaluate(async()=>{await refresh(true);render();});assert(await page.$(confirmation),'a poll keeps a current preview');checks.push('preview states the authorization and survives a poll');
 await shot('preview');
 assert.equal((await api('/run-summaries/v1')).runs.length,0,'preview starts nothing');
 // The confirmation is accepted and its reply lost: a reload offers a read-only check.
 dropReply=true;await clickStable(page,`${confirmation} [data-confirm-source]`);await page.waitForFunction(()=>sourcePendings().length===1&&!sourceBusy);
 await page.reload();await page.waitForSelector('[data-source-pending] [data-check-source]');
 holdReceipt=false;await clickStable(page,'[data-source-pending] [data-check-source]');await page.waitForFunction(()=>sourcePendings().length===0&&sel.startsWith('run:'));
 const runs=(await api('/run-summaries/v1')).runs;assert.equal(runs.length,1);assert.equal(launchPosts,1,'nothing is resent');
 const run=runs[0];assert.deepEqual(run.source,{kind:'commander',map_id:map});checks.push('lost reply reconciles to one commander linked to the map');
 await page.waitForFunction(()=>document.querySelector('#detail').textContent.includes('Build commander for Synthetic commanded effort'));
 await open(map);
 assert(await evalNow(page,'[data-commander-blocked] button',e=>e.disabled));assert.equal(await page.$(group),null);
 assert.match(await evalNow(page,'[data-commander-blocked]',e=>e.textContent),/already has a live build commander/);
 assert.equal(await evalNow(page,'[data-commander-blocked] a',e=>e.getAttribute('href')),'#run:'+run.id);
 await shot('live');
 await clickStable(page,'[data-commander-blocked] a');await page.waitForFunction(id=>sel==='run:'+id,{},run.id);checks.push('a live commander disables the button and links to its run');
 // The run list is paged: with the live run unloaded, the hub's refusal is shown.
 // One task, so no poll can reload the runs before the preview is asked for.
 await open(map);await page.evaluate((group,form)=>{D={...D,runs:[]};render();document.querySelector(group).open=true;document.querySelector(form).requestSubmit();},group,form);
 await page.waitForFunction(()=>document.getElementById('banner').textContent.includes('already has a live build commander'));checks.push('hub refusal is shown');
 await open(unowned);
 assert(await evalNow(page,'[data-commander-blocked] button',e=>e.disabled));
 assert.match(await evalNow(page,'[data-commander-blocked]',e=>e.textContent),/no default workstream/);
 // Synthetic records: the states a local registration cannot produce here.
 await open(map);
 const reasons=await page.evaluate(id=>{const saved=D,out={};try{for(const [name,change] of Object.entries({remote:{source:{...mapOf(id).source,host:'elsewhere'}},archived:{archive:{at_ms:1}},unavailable:{unavailable:'gone'},unread:{snapshot:null}})){D={...saved,planning:{...saved.planning,maps:saved.planning.maps.map(m=>m.id===id?{...m,...change}:m)}};render();const blocked=document.querySelector('[data-commander-blocked]');out[name]=[blocked.querySelector('button').disabled,blocked.textContent,!!blocked.querySelector('a')];}}finally{D=saved;render();}return out;},map);
 for(const [name,expected] of Object.entries({remote:/on host elsewhere/,archived:/archived/,unavailable:/unavailable/,unread:/not been read/})){assert(reasons[name][0],name);assert(!reasons[name][2],name+' links a run');assert.match(reasons[name][1],expected);}
 checks.push('disabled reasons');
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({ok:true,checks,browser:await browser.version()}));complete=true;
}finally{await browser?.close();await lifecycle?.stop();if(complete)rmSync(dir,{recursive:true,force:true});else console.error('fixture kept at '+dir,errors,checks);}
