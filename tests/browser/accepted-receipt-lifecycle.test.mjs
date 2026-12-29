import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real hub + Chrome: control receipts and permanent absence retain terminal client identities.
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
import {countFetches} from './fetch-idle.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'d21-outcome-')),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const requestId='control-accepted',identity={host:'local',spoke_id:null,target:null,pane_id:null,terminal_id:null,conversation:null,cli:'claude',cli_version:'synthetic',process:null};
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Receipt lifecycle'}],workstreams:[{id:'w',project_id:'p',name:'Retained uncertain control'}],runs:[{id:'control',workstream_id:'w',cli:'claude',cwd:dir,status:'unknown',detail:'Original synthetic control',herdr_session:'demo',created_ms:1,control_actions:[{request_id:requestId,action:'interrupt',identity,method:'synthetic',outcome:'uncertain',at_ms:1,detail:'Durable delivery remains unknown'}]}]}));
let hub,browser,page;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null);await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[],posts=[];page.on('pageerror',error=>errors.push(String(error)));page.on('request',request=>{if(request.method()==='POST')posts.push(new URL(request.url()).pathname);});
 const fetchesDone=await countFetches(page);await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');await page.waitForFunction(()=>mutationsAvailable());await fetchesDone();const before=posts.length;
 const result=await page.evaluate(async requestId=>{
  clearInterval(timer);go('proj:p');trackMutation({id:'unrelated-unknown',path:'/projects',outcome:'unknown'});
  localStorage.setItem('drover.control:control',JSON.stringify({request_id:requestId}));trackMutation({id:requestId,path:'/runs/control/controls',outcome:'unknown'});await loadControls('control');
  const control={pending:controlPending('control'),terminal:settledRequestIds.has(requestId),backend:controlViews.get('control').attempts.find(value=>value.request_id===requestId).outcome};trackMutation({id:requestId,path:'/runs/control/controls',outcome:'unknown'});control.lateUnknown=unconfirmedMutations.has(requestId);control.count=reconnectPendingCount();
  const deletionId='deletion:project:permanently-deleted-fixture';localStorage.setItem('drover.deletion:project:permanently-deleted-fixture',JSON.stringify({target:{kind:'project',id:'permanently-deleted-fixture'}}));trackMutation({id:deletionId,path:'/deletions',outcome:'unknown'});await refresh(true);await reconcileConnection();const deletion={pending:localStorage.getItem('drover.deletion:project:permanently-deleted-fixture'),terminal:settledRequestIds.has(deletionId)};trackMutation({id:deletionId,path:'/deletions',outcome:'unknown'});deletion.lateUnknown=unconfirmedMutations.has(deletionId);deletion.count=reconnectPendingCount();
  return {control,deletion};
 },requestId);console.log(JSON.stringify({phase:'accepted_receipt_lifecycle',...result}));
 assert.equal(result.control.backend,'uncertain','accepted journal does not invent delivery');assert.equal(result.control.pending,null);assert.equal(result.control.terminal,true,'matching durable control receipt must settle terminally');assert.equal(result.control.lateUnknown,false);assert.equal(result.control.count,2,'backend uncertain control and unrelated unknown both remain');assert.equal(result.deletion.pending,null);assert.equal(result.deletion.terminal,true,'verified permanent target absence must settle terminally');assert.equal(result.deletion.lateUnknown,false);assert.equal(result.deletion.count,2,'deleted client attempt cannot survive permanent absence');assert.equal(posts.length,before,'receipt checks and late bookkeeping send no mutation');assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['matching real backend control journal receipt terminal','backend unknown delivery retained','verified permanent deletion absence terminal','late attempt bookkeeping cannot resurrect identities','unrelated unknown retained','no POST']}));
} finally {await browser?.close();if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}rmSync(dir,{recursive:true,force:true});}
