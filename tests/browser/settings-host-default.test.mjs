import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Fresh direct-form drafts inherit the configured remote host; only an owner
// selection overrides it. Core refusal and fake Herdr prevent native work.
import puppeteer from 'puppeteer-core';
import {activate,setValue} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,seedConfig,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const owned=mkdtempSync(join(realpathSync(tmpdir()),'d22-host-')),dir=join(owned,'state');mkdirSync(dir);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms)),evidence=process.env.DROVER_EVIDENCE_DIR;
if(evidence)mkdirSync(evidence,{recursive:true});
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Host defaults'}],workstreams:[{id:'w',project_id:'p',name:'Fresh direct form'}]}));
seedConfig(dir,{defaults:{host:'linux'},hosts:{linux:{target:'synthetic-linux',herdr_target:{backend:'core',session:'unsupported-remote',socket:null,machine:null}}},restart:{ssh_bin:'/usr/bin/false'}});
let hub,browser,page,lifecycle,originalError;const launchPosts=[],confirmationPosts=[];
try {
 lifecycle=await startSyntheticHub({binary:join(root,'target/debug/drover'),stateDir:dir,fixtureRoot:owned,listen:`127.0.0.1:${port}`});hub=lifecycle.child;
 for(let i=0;i<100;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<99&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();const errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));page.on('request',request=>{if(request.method()!=='POST')return;const path=new URL(request.url()).pathname;if(path==='/api/workstreams/w/runs')launchPosts.push(JSON.parse(request.postData()));if(path==='/api/authentication/confirm')confirmationPosts.push(JSON.parse(request.postData()).confirmation_id);});
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());await page.waitForSelector('#project-name');await page.evaluate(()=>go('ws:w'));await page.waitForSelector('[data-launch="w"]');
 const host='[data-launch="w"] [data-key="host"]';
 assert.equal(await page.$eval(host,e=>e.value),'','a fresh page must inherit; Host has never been touched');assert.match(await page.$eval(host,e=>e.selectedOptions[0].textContent),/Configured host.*linux/);
 await setValue(page,'[data-launch="w"] [data-key="cwd"]',dir);
 const submit=async()=>{const pending=page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/workstreams/w/runs');await activate(page,'[data-launch="w"] button');const response=await pending;return {status:response.status(),body:JSON.parse(response.request().postData()),result:await response.json()};};
 const inherited=await submit();assert.equal(inherited.body.host,null,'untouched Host must not override the saved default');assert.equal(inherited.result.ok,false);assert.match(inherited.result.error,/core.*unsupported|unsupported.*core/i,'backend follows linux Core refusal, rather than accepting Local');
 await page.waitForFunction(()=>!actionBusy.has('launch:w'));
 assert.equal(await page.evaluate(async()=>{const r=await fetch('/api/run-summaries/v1');return (await r.json()).runs.length;}),0,'remote refusal creates no accidental Local run');
 // Owner deliberately chooses Local. A passive refresh must retain that exact
 // choice rather than resetting it to inheritance or the configured remote.
 await setValue(page,host,'local');await setValue(page,'[data-launch="w"] [data-key="cwd"]',dir);await page.evaluate(()=>refresh(true));assert.equal(await page.$eval(host,e=>e.value),'local');
 const explicit=await submit();assert.equal(explicit.body.host,'local');let accepted=explicit.result;
 if(explicit.result.confirmation_id){assert.equal(explicit.result.preview.host,'local');assert.equal(explicit.result.authentication.target.session,'demo');const outcome=await page.waitForFunction(async id=>{const response=await fetch('/api/authentication/confirm/'+encodeURIComponent(id));const value=await response.json();if(!response.ok)throw Error(value.error??'Cannot inspect exact confirmation');return value.result??false;},{},explicit.result.confirmation_id);accepted=await outcome.jsonValue();await outcome.dispose();assert.deepEqual(confirmationPosts,[explicit.result.confirmation_id],'only the original opaque challenge was confirmed');}
 assert.equal(accepted.ok,true,JSON.stringify(accepted));assert.equal(accepted.run.host,'local');assert.equal(accepted.run.herdr_target.session,'demo');assert.equal(launchPosts.length,2,'inherited refusal and explicit Local request were each posted once');const acceptedCount=await page.evaluate(async()=>(await(await fetch('/api/run-summaries/v1')).json()).runs.length);assert.equal(acceptedCount,1,'one explicit Local launch created one run');
 if(evidence)writeFileSync(join(evidence,'settings-host-default-result.json'),JSON.stringify({inherited_post_host:inherited.body.host,inherited_refusal:inherited.result.error,explicit_post_host:explicit.body.host,initial_wire_status:explicit.status,initial_authentication:explicit.result.authentication?.status??null,accepted_run_host:accepted.run.host,accepted_target:accepted.run.herdr_target,launch_posts:launchPosts.length,confirmation_posts:confirmationPosts.length,same_opaque_confirmation:explicit.result.confirmation_id?confirmationPosts[0]===explicit.result.confirmation_id:null,accepted_run_count:acceptedCount,scope:'Actual UI/body and exact read-only accepted outcome; no response fabrication or launch resend'},null,2)+'\n');
 await page.waitForFunction(()=>!actionBusy.has('launch:w'));await page.evaluate(()=>go('ws:w'));assert.equal(await page.$eval(host,e=>e.value),'','an accepted launch leaves a blank form');assert.deepEqual(errors,[]);
 if(evidence){await page.$eval(host,e=>e.scrollIntoView({block:'center'}));await page.screenshot({path:join(evidence,'settings-direct-host-default.png')});}
 console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['fresh page untouched Host inherits linux','actual POST host null','backend remote Core refusal without Local run','explicit owner Local persists through refresh','actual POST Local accepted using fake Herdr','no paid/native agent work']}));
} catch(error){originalError=error;try{const out=evidence??owned;mkdirSync(out,{recursive:true});writeFileSync(join(out,'settings-host-default-first-failure.json'),JSON.stringify({name:error.name,message:error.message,stack:error.stack,fixture_root:owned,state_dir:dir,launch_posts:launchPosts.length,confirmation_posts:confirmationPosts.length},null,2)+'\n',{flag:'wx'});if(page)await page.screenshot({path:join(out,'settings-host-default-first-failure.png'),fullPage:true});}catch(captureError){console.error('Failure evidence capture failed: '+String(captureError));}throw error;}
finally{try{await browser?.close();await lifecycle?.stop();if(evidence&&lifecycle)writeFileSync(join(evidence,'settings-host-default-synthetic-lifecycle.json'),readFileSync(lifecycle.recordPath));if(!originalError)rmSync(owned,{recursive:true,force:true});}catch(cleanupError){if(!originalError)throw cleanupError;console.error('Cleanup also failed: '+String(cleanupError));}}
