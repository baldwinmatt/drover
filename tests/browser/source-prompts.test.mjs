// Actual UI + Hub/source service; owned synthetic Herdr and Markdown only.
import assert from 'node:assert/strict';
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import {guardRequest} from './request-interception.mjs';
import {setValue} from './actions.mjs';
import {existsSync,mkdtempSync,realpathSync,mkdirSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {tmpdir} from 'node:os';
import net from 'node:net';
import {authTokenPath} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const binary=resolve(process.env.DROVER_BINARY??join(root,'target/debug/drover'));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=mkdtempSync(join(realpathSync(tmpdir()),'dsp-')),state=join(dir,'state'),checkout=join(dir,'checkout');
mkdirSync(state);mkdirSync(checkout);mkdirSync(join(checkout,'issues'));
// Strict owned status interface; this fixture never invokes an installed CLI.
const tools=join(dir,'tools');mkdirSync(tools);writeFileSync(join(tools,'claude'),`#!/bin/sh
if [ "$#" = 1 ] && [ "$1" = --version ]; then printf '2.1.336\\n'; exit 0; fi
if [ "$#" = 1 ] && [ "$1" = --help ]; then printf 'Commands:\\n  auth  Owned interface\\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = 'auth --help' ]; then printf 'Commands:\\n  status  Owned status\\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = 'auth status' ]; then printf '%s\\n' '{"loggedIn":true,"authMethod":"claude.ai"}'; exit 0; fi
exit 93
`,{mode:0o700});
writeFileSync(join(checkout,'map.md'),'# Synthetic owner task\n\n## Decisions so far\n');
const ticket=join(checkout,'issues/01-work.md');writeFileSync(ticket,'# Synthetic selected task\nType: build\nStatus: open\n\n## Demo\nSynthetic task only.\n');
const panes=join(dir,'panes.json'),calls=join(dir,'calls'),capture=join(dir,'submitted-task.utf8');
writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'claude',agent_session:'owner-prompt-fixture',agent_status:'idle'}]}));
const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('HERDR_')&&!k.startsWith('FAKE_')&&!k.startsWith('DROVER_')));
env.PATH=tools+':/usr/bin:/bin';
const port=await new Promise(resolve=>{const server=net.createServer().listen(0,'127.0.0.1',()=>{const p=server.address().port;server.close(()=>resolve(p));});});
let lifecycle,browser,page,complete=false,holdStatusReads=true,dropReply=false,launchPosts=0,confirmationPosts=0,accepted;
const errors=[],checks=[];
const evidence=process.env.DROVER_EVIDENCE_DIR;
// Optional visual evidence of the real synthetic workflow, without changing its actions.
const captureDesktopThemes=async(name,selectors)=>{
 const destination=process.env.DROVER_34_VISUAL_EVIDENCE;if(!destination)return;
 mkdirSync(destination,{recursive:true});const viewport=page.viewport(),positions=await page.evaluate(()=>['#detail','#rail','#authentication-confirmation'].map(selector=>[selector,document.querySelector(selector)?.scrollTop??0]));
 try{await page.setViewport({width:1512,height:1050});for(const theme of ['light','dark']){await page.emulateMediaFeatures([{name:'prefers-color-scheme',value:theme}]);for(let i=0;i<selectors.length;i++){await page.$eval(selectors[i],e=>e.scrollIntoView({block:'center'}));await page.screenshot({path:join(destination,name+'-'+theme+'-'+i+'.png')});}}}
 finally{await page.emulateMediaFeatures([]);await page.setViewport(viewport);await page.evaluate(positions=>{for(const [selector,top] of positions){const e=document.querySelector(selector);if(e)e.scrollTop=top;}},positions);}
};
try{
 lifecycle=await startSyntheticHub({binary,stateDir:state,fixtureRoot:dir,listen:`127.0.0.1:${port}`,env:{...env,FAKE_HERDR_PANES:panes,FAKE_HERDR_LOG:calls,FAKE_HERDR_CLAIM_CHECK:ticket,FAKE_HERDR_PROMPT_CAPTURE:capture,FAKE_HERDR_PROMPT_FAIL:'1'}});
 for(let i=0;;i++){try{if((await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&lifecycle.child.exitCode===null,'fixture hub startup');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();await page.setViewport({width:1280,height:900});page.on('pageerror',e=>errors.push(String(e)));
 await page.setRequestInterception(true);
 page.on('request',guardRequest(errors,async request=>{
  const path=new URL(request.url()).pathname;
  if(path==='/api/source-launches'&&request.method()==='POST'){
   launchPosts++;
  }
  if(path==='/api/authentication/confirm'&&request.method()==='POST'){confirmationPosts++;if(dropReply){dropReply=false;const response=await fetch(request.url(),{method:'POST',headers:request.headers(),body:request.postData()});const value=await response.json();accepted=value.result??value;assert(response.ok&&accepted.run,'synthetic source accepted before consent reply loss');await request.respond({status:502,contentType:'application/json',body:JSON.stringify({error:'Synthetic lost consent reply'})});return;}}
  if(holdStatusReads&&request.method()==='GET'&&path.startsWith('/api/source-launches/')){await request.respond({status:503,contentType:'application/json',body:JSON.stringify({error:'Synthetic receipt read temporarily unavailable'})});return;}
  await request.continue();
 }));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());const servedLabel=await page.$eval('#build-identity',e=>e.textContent.trim());if(process.env.DROVER_EXPECTED_BUILD_LABEL)assert.equal(servedLabel,process.env.DROVER_EXPECTED_BUILD_LABEL);
 const api=(path,body)=>page.evaluate(async(path,body)=>{const response=await fetch('/api'+path,{method:body===undefined?'GET':'POST',headers:{'Content-Type':'application/json'},body:body===undefined?undefined:JSON.stringify(body)});const value=await response.json();if(!response.ok)throw Error(JSON.stringify(value));return value;},path,body);
 const project=(await api('/projects',{name:'Source owner prompt'})).project.id,ws=(await api(`/projects/${project}/workstreams`,{name:'One-time task'})).workstream.id;
 await api(`/projects/${project}/execution`,{default_host:'local',checkouts:{local:checkout}});
 const workflow=async(name,instructions)=>(await api(`/projects/${project}/workflows`,{workflow_id:null,name,instructions,agent_kind:'implementation',cli:'claude',model:null,host:'local'})).workflow;
 const first=await workflow('Blue workflow','WORKFLOW BLUE INSTRUCTIONS'),second=await workflow('Amber workflow','WORKFLOW AMBER INSTRUCTIONS');
 const map=(await api(`/projects/${project}/maps`,{host:'local',path:'map.md',workstream_id:ws})).map.id;
 await page.evaluate(async id=>{await refresh(true);go('map:'+id);},map);
 const form='[data-map-ticket="1"] [data-source-preview]',field=key=>`${form} [data-key$=":${key}"]`;
 const preview=async()=>{const prior=await page.evaluate(()=>sourcePreview?.request_id??null);await page.evaluate(selector=>document.querySelector(selector).requestSubmit(),form);await page.waitForFunction(prior=>sourcePreview&&sourcePreview.request_id!==prior&&document.querySelector('[data-source-confirmation] pre')?.textContent===sourcePreview.expected.settings.final_prompt,{},prior);return page.evaluate(()=>structuredClone(sourcePreview.expected));};
 await page.waitForSelector(form);await page.$eval(form,f=>f.closest('details[data-panel-group]').open=true);await setValue(page,field('prompt'),'Owner task without a workflow');
 let expected=await preview();assert(expected.settings.final_prompt.includes('Owner task without a workflow'));assert(expected.settings.final_prompt.includes('exact ticket 01'));checks.push('no-workflow owner task plus mandatory context');
 await setValue(page,field('workflow'),first.id);assert.equal(await page.$eval(field('instructions'),e=>e.value),first.instructions);
 assert.equal(await page.$eval(field('prompt'),e=>e.value),'Owner task without a workflow');
 await setValue(page,field('instructions'),'Owner replacement instructions');assert.equal(await page.$eval(field('instructions-mode'),e=>e.value),'replace');
 await setValue(page,field('prompt'),'Owner draft A');expected=await preview();assert(expected.settings.final_prompt.startsWith('Owner replacement instructions\n\n'));assert(expected.settings.final_prompt.endsWith('Owner draft A'));assert(!expected.settings.final_prompt.includes(first.instructions));checks.push('edited instructions automatically replace only this launch');
 await page.evaluate(()=>{window.oldSourceButton=document.querySelector('[data-confirm-source]');});await setValue(page,field('prompt'),'Owner draft B');assert.equal(await page.$('[data-source-confirmation]'),null);await page.evaluate(()=>window.oldSourceButton.click());assert.equal(launchPosts,0,'detached stale confirmation never submits');
 await setValue(page,field('workflow'),second.id);assert.equal(await page.$eval(field('instructions'),e=>e.value),'Owner replacement instructions');assert.equal(await page.$eval(field('prompt'),e=>e.value),'Owner draft B');
 await setValue(page,field('instructions-mode'),'inherit');assert.equal(await page.$eval(field('instructions'),e=>e.value),second.instructions);
 await setValue(page,field('instructions'),'');assert.equal(await page.$eval(field('instructions-mode'),e=>e.value),'replace');
 await setValue(page,field('prompt'),'');expected=await preview();assert.equal(expected.settings.instructions,'');assert(!expected.settings.final_prompt.includes('Owner task:'));assert(expected.settings.final_prompt.includes('exact ticket 01'));checks.push('workflow switches preserve owner drafts and explicit empty overrides');
 await setValue(page,field('prompt'),'Owner final draft\nUse the amber path once.');
 await page.evaluate(async()=>{await refresh(true);render();});assert.equal(await page.$eval(field('prompt'),e=>e.value),'Owner final draft\nUse the amber path once.');assert.equal(await page.$eval(field('instructions'),e=>e.value),'');checks.push('polls retain task and empty instruction drafts');
 expected=await preview();const stale=structuredClone(expected);writeFileSync(ticket,readFileSync(ticket,'utf8')+'\nA changed authoritative source.\n');
 const refusal=await page.evaluate(async expected=>{const response=await fetch('/api/source-launches',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({request_id:'stale-owner-check',expected})});return {status:response.status,value:await response.json()};},stale);
 // This direct stale check must not pass through the lost-reply simulation.
 assert.equal(refusal.status,400);assert(refusal.value.confirmation_id,'stale source first requires explicit auth consent');
 const staleConsent=await page.evaluate(async id=>{const response=await fetch('/api/authentication/confirm',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({confirmation_id:id})});return {status:response.status,value:await response.json()};},refusal.value.confirmation_id);
 assert.equal(staleConsent.status,400);assert.match(staleConsent.value.result?.error??staleConsent.value.error,/changed|preview again/i);assert.equal((await api('/run-summaries/v1')).runs.length,0);assert(!readFileSync(ticket,'utf8').includes('Status: claimed'));checks.push('changed authoritative source refuses before claim');
 await page.evaluate(()=>document.querySelector('[data-refresh-map]').click());await page.waitForFunction(({id,old})=>mapOf(id)?.snapshot?.revision!==old,{}, {id:map,old:stale.source.revision});expected=await preview();
 // Exercise the real warning with no helper: editing invalidates its old consent.
 await page.evaluate(()=>document.querySelector('[data-confirm-source]').click());await page.waitForSelector('[data-authentication-anyway]');
 await page.evaluate(id=>{window.oldAuthButton=document.querySelector('[data-authentication-anyway]');go('ws:'+id);},ws);
 await page.waitForFunction(()=>!document.querySelector('#authentication-confirmation')&&!sourceBusy);await page.evaluate(()=>window.oldAuthButton.click());
 assert.equal(confirmationPosts,1);assert.equal((await api('/run-summaries/v1')).runs.length,0);assert(!readFileSync(ticket,'utf8').includes('Status: claimed'));checks.push('navigation invalidates detached authentication consent before any claim');
 await page.evaluate(id=>go('map:'+id),map);await page.waitForSelector(form);await setValue(page,field('prompt'),'Owner edited after auth warning');expected=await preview();assert.notEqual(expected.settings.final_prompt,stale.settings.final_prompt);const confirmed=await page.$eval('[data-source-confirmation] pre',e=>e.textContent);assert.equal(confirmed,expected.settings.final_prompt);await captureDesktopThemes('frozen-source-preview',['[data-source-confirmation] pre','[data-confirm-source]']);
 const finalValue=await page.evaluate(()=>structuredClone(sourcePreview));
 // The final UI consent is accepted, but its HTTP reply is lost and prompt ACK is unknown.
 dropReply=true;
 await page.evaluate(()=>document.querySelector('[data-confirm-source]').click());await page.waitForSelector('[data-authentication-anyway]');
 assert.equal(await page.$eval('#authentication-confirmation pre[data-authentication-prompt]',e=>e.textContent),confirmed);await captureDesktopThemes('frozen-source-auth-consent',['#authentication-confirmation pre[data-authentication-prompt]','[data-authentication-anyway]']);
 await page.evaluate(()=>{window.admittedAuthButton=document.querySelector('[data-authentication-anyway]');window.admittedAuthButton.click();});await page.waitForSelector('[data-authentication-read]:not([hidden])');await captureDesktopThemes('source-unknown-check',['[data-authentication-read]']);
 // An admitted unknown outcome survives draft invalidation and cannot consent twice.
 await page.evaluate(()=>{invalidateSourcePreview();window.admittedAuthButton.click();});assert.equal(confirmationPosts,2);assert(await page.$('#authentication-confirmation'));
 await page.reload();await page.waitForFunction(()=>authenticated&&D.projects.length>0);await page.evaluate(()=>{const group=document.querySelector('[data-map-group="claimed"]');if(group&&!group.open)group.querySelector('summary').click();});await page.waitForSelector('[data-source-pending]');assert.equal(await page.$eval('[data-source-pending] pre',e=>e.textContent),confirmed);assert(await page.$eval('[data-source-pending] pre',e=>e.scrollWidth<=e.clientWidth+1),'frozen pending task stays readable inside its recovery card');await captureDesktopThemes('claimed-map-accepted-run-check',['[data-source-pending] pre','[data-check-source]']);
 holdStatusReads=false;await page.reload();await page.waitForFunction(()=>authenticated&&D.projects.length>0);
 // A fresh page retains the frozen request for an explicit read-only check.
 await page.evaluate(()=>{const group=document.querySelector('[data-map-group="claimed"]');if(group&&!group.open)group.querySelector('summary').click();});
 await page.waitForSelector('[data-check-source]',{visible:true});await page.evaluate(()=>document.querySelector('[data-check-source]').click());await page.waitForFunction(()=>sourcePendings().length===0);
 assert(accepted?.run);assert.equal(accepted.run.source_request_id,finalValue.request_id);
 const run=accepted.run.id;await page.waitForFunction(async id=>{const value=await(await fetch('/api/runs/'+id+'/detail/v1')).json();return value.run?.launch_prompt_outcome==='delivery_unknown';},{timeout:10000},run);
 assert.equal(readFileSync(capture,'utf8'),confirmed,'actual prompt argument equals frozen confirmed text');
 const detail=await api('/runs/'+run+'/detail/v1');assert.equal(detail.run.launch.final_prompt,confirmed);assert.equal(detail.run.source_request_id,finalValue.request_id);
 await page.evaluate(()=>refresh(true));assert.equal((await api('/run-summaries/v1')).runs.length,1);assert.equal(launchPosts,3,'one stale refusal, one invalidated auth challenge and one final challenge; no automatic resend');assert.equal(confirmationPosts,2,'one stale refusal and one explicitly admitted immutable request; no repeats');
 const log=readFileSync(calls,'utf8');assert.equal(log.match(/agent prompt /g)?.length,1);assert.equal(log.match(/tab create /g)?.length,1);checks.push('lost reply reload reconciles once and unknown prompt delivery never repeats');
 const stored=(await api('/overview')).workflows;assert.deepEqual(stored.find(w=>w.id===first.id),first);assert.deepEqual(stored.find(w=>w.id===second.id),second);assert.deepEqual(errors,[]);checks.push('workflow templates remain byte-for-byte unchanged');
 if(evidence){mkdirSync(evidence,{recursive:true});writeFileSync(join(evidence,'source-prompts-result.json'),JSON.stringify({ok:true,checks,servedLabel,run,request_id:finalValue.request_id,confirmed,actual_task:readFileSync(capture,'utf8'),launch_posts:launchPosts,confirmation_posts:confirmationPosts,fixture_root:dir,scope:'synthetic Herdr; real UI/Hub; no upstream model'},null,2)+'\n');}
 console.log(JSON.stringify({ok:true,checks,servedLabel,browser:await browser.version()}));complete=true;
}catch(error){if(evidence){mkdirSync(evidence,{recursive:true});writeFileSync(join(evidence,'source-prompts-first-failure.json'),JSON.stringify({name:error.name,message:error.message,stack:error.stack,checks,fixture_root:dir,errors,launch_posts:launchPosts,confirmation_posts:confirmationPosts},null,2)+'\n',{flag:'wx'});if(page)await page.screenshot({path:join(evidence,'source-prompts-first-failure.png')});}throw error;}
finally{await browser?.close();await lifecycle?.stop();if(evidence&&lifecycle){mkdirSync(evidence,{recursive:true});writeFileSync(join(evidence,'source-synthetic-lifecycle.json'),readFileSync(lifecycle.recordPath));}if(complete)rmSync(dir,{recursive:true,force:true});}
