import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// A browser session ending: a real Chrome and hub. Expiry timing is covered by the
// Rust session tests; here the hub ends the session and the page has to cope.
import puppeteer from 'puppeteer-core';
import {activate} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
import {freePort,tempDir} from './fixture.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=tempDir('d41-expiry-');
const port=await freePort();
const pause=ms=>new Promise(r=>setTimeout(r,ms));
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Sessions'}],workstreams:[{id:'w',project_id:'p',name:'Drafts'}]}));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 const base=`http://127.0.0.1:${port}`;
 for(let i=0;;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(base+'/api/session')).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 const token=readFileSync(authTokenPath(dir),'utf8').trim();
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage(),errors=[],requests=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));
 page.on('request',r=>requests.push(r.method()+' '+new URL(r.url()).pathname));
 const count=entry=>requests.filter(r=>r===entry).length;
 await page.setViewport({width:390,height:844});
 await page.goto(base+'/#ws:w');await loginWhenReady(page,token);await page.waitForSelector('[data-launch="w"]');
 assert.equal(await page.$eval('#session-ended',e=>e.hidden),true,'a first sign-in says nothing about an ended session');

 // Polling alone reports no activity.
 const polls=count('GET /api/snapshot'),reported=count('POST /api/session/activity');
 while(count('GET /api/snapshot')<polls+2)await pause(100);
 assert.equal(count('POST /api/session/activity'),reported);

 await page.evaluate(()=>go('ws:w'));
 const prompt='[data-launch="w"] [data-key="direct-prompt:w"]',draft='half-typed launch task';
 await page.evaluate(()=>{activityReportedMs=0;});
 const activity=page.waitForResponse(r=>r.url().endsWith('/api/session/activity'));
 await page.type(prompt,draft);
 assert.equal((await activity).status(),200);

 // A modal left open when the session ends must not block the login form.
 await page.evaluate(()=>{const base={host:'local',target:{backend:'tui',session:'demo',socket:null,machine:null},context:'synthetic',observed_ms:Date.now(),method:'synthetic',login_command:'claude auth login'};void reviewAuthentication({error:'synthetic',confirmation_id:'synthetic',authentication:{...base,status:'signed_in'},preview:{cli:'claude',cwd:'/synthetic'}}).catch(()=>{});});
 await page.waitForSelector('#authentication-confirmation');

 const session=(await page.cookies()).find(c=>c.name===`drover_session_${port}`);
 assert.equal((await fetch(base+'/api/logout',{method:'POST',headers:{cookie:session.name+'='+session.value}})).status,200);
 await page.waitForSelector('#login',{visible:true});
 assert.equal(await page.$('#authentication-confirmation'),null);
 assert.equal(await page.$eval('#session-ended',e=>e.checkVisibility()),true);
 await page.type('#token',token);await activate(page,'#login-form button');
 await page.waitForSelector(prompt,{visible:true});
 assert.equal(await page.$eval(prompt,e=>e.value),draft);
 assert.equal(await page.$eval('#shell',e=>e.dataset.m),'detail','the phone layout stays on the page that was open');

 await page.type(prompt,' more');
 await Promise.all([page.waitForNavigation(),activate(page,'[data-sign-out]')]);
 await page.waitForSelector('#login',{visible:true});
 assert.equal((await page.cookies()).find(c=>c.name===session.name),undefined);

 await loginWhenReady(page,token);
 const other=await browser.createBrowserContext(),phone=await other.newPage();phone.setDefaultTimeout(10000);
 await phone.goto(base);await loginWhenReady(phone,token);
 await page.evaluate(()=>go('settings:hub'));await page.waitForSelector('[data-sign-out="/logout-all"]');
 await Promise.all([page.waitForNavigation(),activate(page,'[data-sign-out="/logout-all"]')]);
 await page.waitForSelector('#login',{visible:true});
 await phone.waitForSelector('#login',{visible:true});

 // A tab left on the login screen resumes once another tab has signed in.
 await loginWhenReady(page,token);
 const second=await browser.newPage();second.setDefaultTimeout(10000);await second.goto(base);await second.waitForSelector('#project-name');
 await page.bringToFront();
 await page.evaluate(()=>showLogin());
 await page.evaluate(()=>window.dispatchEvent(new Event('focus')));
 await page.waitForSelector('#shell',{visible:true});await page.waitForFunction(()=>mutationsAvailable());

 // A write the hub refuses is known not to have happened, so no caller holds it as unconfirmed.
 const refused=await page.evaluate(async()=>{clearInterval(timer);await fetch('/api/logout',{method:'POST'});return post('/projects',{name:'never'}).catch(e=>({definitive:e.definitive,unconfirmed:unconfirmedMutations.size}));});
 assert.deepEqual(refused,{definitive:true,unconfirmed:0});
 assert.deepEqual(errors,[]);
 console.log('session expiry browser test passed: no activity from polling, drafts kept across sign-in, sign out here and everywhere');
}finally{await browser?.close();if(hub?.exitCode===null){const exited=new Promise(r=>hub.once('exit',r));hub.kill();await exited;}rmSync(dir,{recursive:true,force:true});}
