import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real hub + Chrome: distinguish ambiguous attempted writes from known refusals.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'d21-outcome-')),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Existing',slug:'existing'}]}));
let hub,browser,page;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[],projectPosts=[];page.on('pageerror',error=>errors.push(String(error)));page.on('request',request=>{if(request.method()==='POST'&&new URL(request.url()).pathname==='/api/projects')projectPosts.push(request.postData());});
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');await page.waitForFunction(()=>mutationsAvailable());
 await page.evaluate(()=>{window.outcomeAccepted=[];const original=window.fetch.bind(window);window.fetch=async(...args)=>{const response=await original(...args);if(String(args[0])==='/api/projects'&&args[1]?.method==='POST'&&window.loseNextProjectReply){window.loseNextProjectReply=false;window.outcomeAccepted.push((await response.clone().json()).project.id);throw new TypeError('Synthetic reply lost after actual project acceptance');}return response;};});
 const create=async(name,lose=false,slug='')=>{await page.evaluate(({name,lose,slug})=>{window.loseNextProjectReply=lose;drafts['project-name']=name;drafts['project-slug']=slug;$('project-name').value=name;document.querySelector('[data-key="project-slug"]').value=slug;document.querySelector('#project-form').requestSubmit();},{name,lose,slug});};
 const reconnect=async()=>{await page.setOfflineMode(true);await page.waitForFunction(()=>$('connection').dataset.scope==='browser');await page.setOfflineMode(false);await page.waitForFunction(()=>mutationsAvailable()&&$('reconnect-notice').textContent.includes('nothing was resent'));};
 {
 const counts=[];
 await create('First distinct uncertain project',true);await page.waitForFunction(()=>window.outcomeAccepted.length===1&&$('banner').textContent.length>0&&mutationsAvailable());
 assert.equal(projectPosts.length,1);assert.equal((await page.evaluate(async()=>(await(await fetch('/api/overview')).json()).projects)).filter(p=>p.name==='First distinct uncertain project').length,1,'the unknown write was actually accepted exactly once');
 {assert.match(await page.$eval('#banner',e=>e.textContent),/Outcome unknown/i,'an accepted write with a lost reply cannot be labelled refused');assert.doesNotMatch(await page.$eval('#banner',e=>e.textContent),/refused/i);}
 await reconnect();assert.equal(await page.evaluate(()=>drafts['project-name']),'First distinct uncertain project');assert.equal(projectPosts.length,1,'read-only reconnect never repeats the accepted write');counts.push(await page.evaluate(()=>reconnectPendingCount()));
 await create('Second distinct uncertain project',true);await page.waitForFunction(()=>window.outcomeAccepted.length===2&&$('banner').textContent.length>0&&mutationsAvailable());await reconnect();assert.equal(projectPosts.length,2,'a second explicit owner intent is one additional POST, not a resend');counts.push(await page.evaluate(()=>reconnectPendingCount()));
 await create('Known successful third project');await page.waitForFunction(()=>drafts['project-name']===''&&refreshing===0);await reconnect();counts.push(await page.evaluate(()=>reconnectPendingCount()));
 assert.deepEqual(counts,[1,2,2],'separate nonjournaled writes retain separate unknown outcomes; a later success settles only itself');
 assert.match(await page.$eval('#reconnect-notice',e=>e.textContent),/2 actions unconfirmed/);assert.equal(projectPosts.length,3);
 const projects=await page.evaluate(async()=>(await(await fetch('/api/overview')).json()).projects);assert.equal(projects.length,4);assert.equal(new Set(projects.map(p=>p.id)).size,4);
 // A definitive backend refusal and a never-sent invalid form remain distinct.
 await create('Refused duplicate slug',false,'existing');await page.waitForFunction(()=>$('banner').textContent.startsWith('Create refused:'));assert.equal(projectPosts.length,4);assert.equal(await page.evaluate(()=>reconnectPendingCount()),2,'a definitive 4xx does not add uncertainty');assert.doesNotMatch(await page.$eval('#banner',e=>e.textContent),/Outcome unknown/i);
 await create('',false,'');await pause(100);assert.equal(projectPosts.length,4,'client validation sends nothing');assert.equal(await page.evaluate(()=>reconnectPendingCount()),2);
 await page.evaluate(()=>act(()=>api('/missing-read-only-fixture'),'Read unavailable'));assert.match(await page.$eval('#banner',e=>e.textContent),/Read unavailable:/);assert.doesNotMatch(await page.$eval('#banner',e=>e.textContent),/Outcome unknown/i);assert.equal(await page.evaluate(()=>reconnectPendingCount()),2,'a failed read is not an uncertain write');
 }
 {
 const beforeMalformed=await page.evaluate(()=>reconnectPendingCount()),postsBeforeMalformed=projectPosts.length;
 const malformed=await page.evaluate(async()=>{const original=window.fetch.bind(window);window.fetch=async(...args)=>{const response=await original(...args);if(String(args[0])==='/api/projects'&&args[1]?.method==='POST'&&!window.malformedAccepted){window.malformedAccepted=(await response.clone().json()).project.id;return new Response('not valid JSON',{status:200,headers:{'Content-Type':'application/json'}});}return response;};const completed=await act(()=>post('/projects',{name:'Accepted but malformed reply'}),'Create refused');return {completed,accepted:window.malformedAccepted,message:$('banner').textContent,count:reconnectPendingCount()};});
 assert(malformed.accepted,'the backend really accepted the malformed-reply write');assert.equal(projectPosts.length,postsBeforeMalformed+1);assert.match(malformed.message,/Outcome unknown/i,'an accepted 200 with unreadable JSON is still an unknown attempted write');assert.equal(malformed.completed,false);assert.equal(malformed.count,beforeMalformed+1);await reconnect();assert.equal(projectPosts.length,postsBeforeMalformed+1,'malformed reply recovery resends nothing');
 }
 for(const status of [503,408]){
 const beforeHttp=await page.evaluate(()=>reconnectPendingCount()),postsBeforeHttp=projectPosts.length;
 const http=await page.evaluate(async status=>{const original=window.fetch.bind(window);let replaced=false;window.fetch=async(...args)=>{const response=await original(...args);if(String(args[0])==='/api/projects'&&args[1]?.method==='POST'&&!replaced){replaced=true;window.httpAccepted=(await response.clone().json()).project.id;return new Response(JSON.stringify({error:'Synthetic indeterminate reply after acceptance'}),{status,headers:{'Content-Type':'application/json'}});}return response;};let classification;const completed=await act(async()=>{try{await post('/projects',{name:'Accepted indeterminate HTTP '+status});}catch(error){classification={status:error.status,definitive:error.definitive,outcome:error.mutationOutcome};throw error;}},'Create refused');return {completed,classification,accepted:window.httpAccepted,message:$('banner').textContent};},status);
 assert.deepEqual(http.classification,{status,definitive:false,outcome:'unknown'});assert.equal(http.completed,false);assert(http.accepted);assert.match(http.message,/Outcome unknown/i);assert.equal(projectPosts.length,postsBeforeHttp+1);assert.equal(await page.evaluate(()=>reconnectPendingCount()),beforeHttp+1);await reconnect();assert.equal(projectPosts.length,postsBeforeHttp+1);
 }
 const beforeReadFailure=await page.evaluate(()=>reconnectPendingCount()),postsBeforeReadFailure=projectPosts.length;
 await page.evaluate(async()=>{const original=window.fetch.bind(window);let failed=false;window.fetch=async(...args)=>{if(String(args[0])==='/api/overview'&&!failed){failed=true;throw new TypeError('Synthetic read-only connection failure');}return original(...args);};await act(()=>api('/overview'),'Read unavailable');});assert.match(await page.$eval('#banner',e=>e.textContent),/^Read unavailable:/);assert.equal(await page.evaluate(()=>reconnectPendingCount()),beforeReadFailure,'a failed read transport is not an uncertain mutation');assert.equal(projectPosts.length,postsBeforeReadFailure);
 const beforeHeld=await page.evaluate(()=>reconnectPendingCount()),postsBeforeHeld=projectPosts.length;
 await page.evaluate(()=>{const original=window.fetch.bind(window);window.fetch=async(...args)=>{const response=await original(...args);if(String(args[0])==='/api/projects'&&args[1]?.method==='POST'&&!window.heldAccepted){window.heldAccepted=(await response.clone().json()).project.id;await new Promise(resolve=>{window.releaseHeldReply=resolve;});}return response;};window.pendingHeldWrite=act(()=>post('/projects',{name:'Accepted reply still in flight'}),'Create refused');});
 await page.waitForFunction(()=>window.heldAccepted&&window.releaseHeldReply);await reconnect();assert.equal(projectPosts.length,postsBeforeHeld+1);assert.equal(await page.evaluate(()=>reconnectPendingCount()),beforeHeld+1,'an actually attempted write stays unconfirmed while its accepted reply is still in flight');
 await page.evaluate(async()=>{window.releaseHeldReply();await window.pendingHeldWrite;});assert.equal(await page.evaluate(()=>reconnectPendingCount()),beforeHeld,'a known response retires only this held attempt');assert.equal(projectPosts.length,postsBeforeHeld+1);await reconnect();assert.equal(await page.evaluate(()=>reconnectPendingCount()),beforeHeld);
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['actual accepted project POST lost reply','unknown wording','exactly one record and POST','draft retained/read-only reconnect/no resend','two distinct uncertain writes counted separately','later success does not settle earlier unknowns','definitive backend refusal','never-sent client validation','read-only failure is not an unknown write','accepted malformed 200 remains unknown','in-flight attempted mutation counted before reply','successful held reply retires only its own attempt','accepted HTTP 503/408 retain structured unknown outcome','read transport failure adds no uncertain write']}));
} finally {await browser?.close();if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}rmSync(dir,{recursive:true,force:true});}
