import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Direct launches use the owning project's checkout for the selected host.
// Synthetic only: fake Herdr, synthetic state; no paid/native agent work.
import puppeteer from 'puppeteer-core';
import {activate,setValue} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import {freePort,tempDir} from './fixture.mjs';
import {existsSync,mkdirSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {authTokenPath,seedConfig,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const owned=tempDir('ff04-ctx-'),dir=join(owned,'state');mkdirSync(dir);
const dirA=join(owned,'checkout-a'),dirB=join(owned,'checkout-b'),dirOwner=join(owned,'owner-override');
for(const d of [dirA,dirB,dirOwner])mkdirSync(d);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await freePort();
const pause=ms=>new Promise(r=>setTimeout(r,ms)),evidence=process.env.DROVER_EVIDENCE_DIR;
if(evidence)mkdirSync(evidence,{recursive:true});
writeFileSync(stateFile(dir),JSON.stringify({
 projects:[{id:'p1',name:'Alpha',checkouts:{local:dirA,linux:'/remote/alpha'}},{id:'p2',name:'Beta',checkouts:{local:dirB,linux:'/remote/beta'}},{id:'p3',name:'Gamma'}],
 workstreams:[{id:'w1',project_id:'p1',name:'Alpha work'},{id:'w2',project_id:'p2',name:'Beta work'},{id:'w3',project_id:'p3',name:'Gamma work'}]}));
seedConfig(dir,{defaults:{host:'local'},hosts:{linux:{target:'synthetic-linux',herdr_target:{backend:'core',session:'unsupported-remote',socket:null,machine:null}}},restart:{ssh_bin:'/usr/bin/false'}});
let hub,browser,page,lifecycle,originalError;const launchPosts=[];
try {
 lifecycle=await startSyntheticHub({binary:join(root,'target/debug/drover'),stateDir:dir,fixtureRoot:owned,listen:`127.0.0.1:${port}`});hub=lifecycle.child;
 for(let i=0;i<100;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<99&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();const errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));
 page.on('request',request=>{if(request.method()==='POST'&&/^\/api\/workstreams\/[^/]+\/runs$/.test(new URL(request.url()).pathname))launchPosts.push({path:new URL(request.url()).pathname,body:JSON.parse(request.postData())});});
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());await page.waitForSelector('#top:not([hidden])');
 const identity=await page.$eval('#build-identity',e=>e.textContent);assert(identity.length>0,'served binary identity is recorded');
 const field=(ws,key)=>`[data-launch="${ws}"] [data-key="${key}"]`;
 const open=async ws=>{await page.evaluate(id=>go('ws:'+id),ws);await page.waitForSelector(`[data-launch="${ws}"]`);};
 const submit=async ws=>{const pending=page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname===`/api/workstreams/${ws}/runs`);await activate(page,`[data-launch="${ws}"] button`);const response=await pending;const result=await response.json();await page.waitForFunction(id=>!actionBusy.has('launch:'+id),{},ws);return {body:JSON.parse(response.request().postData()),result};};
 const settle=async result=>{if(!result.confirmation_id)return result;const outcome=await page.waitForFunction(async id=>{const response=await fetch('/api/authentication/confirm/'+encodeURIComponent(id));const value=await response.json();if(!response.ok)throw Error(value.error??'Cannot inspect confirmation');return value.result??false;},{},result.confirmation_id);const value=await outcome.jsonValue();await outcome.dispose();return value;};
 const runs=()=>page.evaluate(async()=>(await(await fetch('/api/run-summaries/v1')).json()).runs);
 // 1. Owner types an explicit checkout for Alpha. Moving to Beta must not carry it over.
 await open('w1');await setValue(page,field('w1','cwd'),dirOwner);
 await open('w2');
 assert.equal(await page.$eval(field('w2','cwd'),e=>e.value),'','another project\'s typed checkout must not appear in Beta');
 assert((await page.$eval(field('w2','cwd'),e=>e.placeholder)).includes(dirB),'Beta shows its own configured local checkout');
 await open('w1');assert.equal(await page.$eval(field('w1','cwd'),e=>e.value),dirOwner,'Alpha keeps its own explicit draft');
 // 2. Host switch scopes the draft and the displayed default.
 await setValue(page,field('w1','host'),'linux');
 assert.equal(await page.$eval(field('w1','cwd'),e=>e.value),'','the local draft is not offered for the remote host');
 assert((await page.$eval(field('w1','cwd'),e=>e.placeholder)).includes('/remote/alpha'));
 await open('w2');await setValue(page,field('w2','host'),'linux');assert((await page.$eval(field('w2','cwd'),e=>e.placeholder)).includes('/remote/beta'));
 await setValue(page,field('w2','host'),'');await open('w1');await setValue(page,field('w1','host'),'local');assert.equal(await page.$eval(field('w1','cwd'),e=>e.value),dirOwner,'returning to Local restores its explicit draft');
 await page.evaluate(()=>refresh(true));assert.equal(await page.$eval(field('w1','cwd'),e=>e.value),dirOwner,'refresh keeps the draft');
 // 3. Beta with a blank checkout launches in Beta's checkout, not Alpha's.
 await open('w2');await setValue(page,field('w2','cwd'),'');await setValue(page,'[data-launch="w2"] [data-key="direct-prompt:w2"]','Beta task');
 const beta=await submit('w2');assert.equal(beta.body.cwd,'');
 const accepted=await settle(beta.result);assert.equal(accepted.ok,true,JSON.stringify(accepted));assert.equal(accepted.run.cwd,dirB);
 await page.waitForFunction(id=>sel==='run:'+id,{},accepted.run.id);
 await open('w2');assert.equal(await page.$eval('[data-launch="w2"] [data-key="direct-prompt:w2"]',e=>e.value),'','an accepted launch leaves a blank form');assert.equal(await page.$eval(field('w2','host'),e=>e.value),'');
 // 4. Missing setting: specific refusal, never another project's checkout.
 await open('w3');
 const missing=await submit('w3');assert.equal(missing.result.ok,false);assert.match(missing.result.error,/checkout is missing for host local/);assert(!missing.result.error.includes(dirA)&&!missing.result.error.includes(dirB));
 await setValue(page,field('w3','host'),'linux');const missingRemote=await submit('w3');assert.match(missingRemote.result.error,/checkout is missing for host linux/);
 // 5. Historical run keeps its value after the project setting changes.
 await page.evaluate(d=>post('/projects/p2/execution',{default_host:null,checkouts:{local:d}}),dirOwner);
 const after=(await runs()).find(r=>r.id===accepted.run.id);assert.equal(after.cwd,dirB,'historical launch value is unchanged by later project edits');
 assert.equal((await runs()).length,1,'refusals created no run');
 // 6. Workflow defaults resolve each project's own checkout (server-side preview), identical to direct resolution.
 for(const [project,ws,expected] of [['p1','w1',dirA],['p2','w2',dirOwner]]){
  const id=await page.evaluate(async(project)=>{await post('/projects/'+project+'/workflows',{workflow_id:null,name:'Default flow',instructions:'Do the task',agent_kind:null,cli:'claude',model:null,host:null});await refresh(true);return D.workflows.find(f=>f.project_id===project)?.id;},project);
  assert(id,'workflow created for '+project);
  const preview=await page.evaluate(async(ws,id)=>{const r=await post('/workstreams/'+ws+'/preview',{workflow_id:id,agent_kind:null,prompt:'x'});return r.preview;},ws,id);
  assert.equal(preview.cwd,expected,'workflow preview uses the owning project checkout');
 }
 // 7. Reload drops drafts; the blank form still resolves the same project checkout, and no global draft remains.
 await page.reload();await page.waitForSelector('#top:not([hidden])');await open('w2');
 assert.equal(await page.$eval(field('w2','cwd'),e=>e.value),'');assert.equal(await page.evaluate(()=>localStorage.getItem('drover.cwd')),null);
 assert((await page.$eval(field('w2','cwd'),e=>e.placeholder)).includes(dirOwner),'reload shows the current project checkout');
 // 8. An accepted launch consumes its checkout override; a refused one keeps it for correction.
 await open('w1');await setValue(page,field('w1','cwd'),dirOwner);
 const alpha=await submit('w1');assert.equal(alpha.body.cwd,dirOwner);
 const alphaAccepted=await settle(alpha.result);assert.equal(alphaAccepted.ok,true,JSON.stringify(alphaAccepted));assert.equal(alphaAccepted.run.cwd,dirOwner);
 await open('w2');await open('w1');
 assert.equal(await page.$eval(field('w1','cwd'),e=>e.value),'','the same workstream and host open with an empty override after an accepted launch');
 assert((await page.$eval(field('w1','cwd'),e=>e.placeholder)).includes(dirA),'the placeholder shows the project checkout again');
 await open('w2');assert.equal(await page.$eval(field('w2','cwd'),e=>e.value),'','project B stays empty');
 await open('w1');await setValue(page,field('w1','cwd'),'relative/not-absolute');
 const refused=await submit('w1');assert.equal(refused.result.ok,false,JSON.stringify(refused.result));
 assert.equal(await page.$eval(field('w1','cwd'),e=>e.value),'relative/not-absolute','a refused launch keeps the typed override for correction');
 await open('w2');await open('w1');assert.equal(await page.$eval(field('w1','cwd'),e=>e.value),'relative/not-absolute','the refused override survives reopening');
 await open('w2');assert.equal(await page.$eval(field('w2','cwd'),e=>e.value),'','project B is still empty');
 if(evidence)writeFileSync(join(evidence,'workstream-launch-context.json'),JSON.stringify({scope:'synthetic',identity,launchPosts},null,2)+'\n');
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',scope:'synthetic',identity,browser:await browser.version()}));
} catch(error){originalError=error;try{const out=evidence??owned;mkdirSync(out,{recursive:true});writeFileSync(join(out,'workstream-launch-context-first-failure.json'),JSON.stringify({name:error.name,message:error.message,stack:error.stack,launchPosts},null,2)+'\n',{flag:'wx'});}catch(captureError){console.error('Failure evidence capture failed: '+String(captureError));}throw error;}
finally{try{await browser?.close();await lifecycle?.stop();if(!originalError)rmSync(owned,{recursive:true,force:true});}catch(cleanupError){if(!originalError)throw cleanupError;console.error('Cleanup also failed: '+String(cleanupError));}}
