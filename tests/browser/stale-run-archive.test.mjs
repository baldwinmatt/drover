import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// SYNTHETIC proof: a real hub binary and Chrome against synthetic state and a
// synthetic herdr stub. The recorded session `drover-demo` is not running and the
// hub's current target is `default`, which does hold a pane with the stale run's
// IDs. Nothing here touches a real Herdr session, drover-data or credentials.
import puppeteer from 'puppeteer-core';
import {activate} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {freePort,tempDir,writeExecutable} from './fixture.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdirSync,readFileSync,writeFileSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=tempDir('r12-'),state=join(dir,'state'),log=join(dir,'calls'),bin=join(dir,'herdr');mkdirSync(state);
writeExecutable(bin,`#!/bin/sh
echo "$@" >> '${log}'
if [ "$1" = "--version" ]; then echo 'herdr 0.9.5'; exit 0; fi
case "$2" in
 drover-demo) echo '{"error":{"code":"server_not_running","message":"no herdr server is running"}}' >&2; exit 1 ;;
 default) echo '{"panes":[{"pane_id":"w1:p1","terminal_id":"t-demo","agent":"claude","agent_session":"sess-replacement"}]}' ;;
 *) echo '{"panes":[]}' ;;
esac
`);writeFileSync(log,'');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await freePort();
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const target=session=>({backend:'tui',session});
const run=(id,ws,session)=>({id,workstream_id:ws,cli:'claude',cwd:'/tmp',status:'running',detail:'Fixture',herdr_session:session,herdr_target:target(session),pane_id:'w1:p1',terminal_id:'t-demo',created_ms:1});
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Stale project'}],workstreams:[{id:'w',project_id:'p',name:'Stale workstream'}],runs:[run('stale','w','drover-demo'),{...run('stale2','w','drover-demo'),terminal_id:'t-two'}]}));
let hub,browser,page;
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','default','--herdr-bin',bin,'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});return {ok:r.ok,...await r.json().catch(()=>({}))};},path,body);
const rpc=op=>new Promise((resolve,reject)=>{const socket=net.connect(hubSocket(state));let buffer='';socket.on('connect',()=>socket.write(JSON.stringify(op)+'\n'));socket.on('data',d=>{buffer+=d;if(buffer.includes('\n')){socket.end();try{resolve(JSON.parse(buffer))}catch(e){reject(e)}}});socket.on('error',reject);});
const navigate=id=>page.evaluate(async id=>{await refresh(true);go(id);},id);
const calls=()=>readFileSync(log,'utf8').split('\n').filter(Boolean);
try {
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(10000);
 const errors=[];page.on('pageerror',e=>errors.push(e.message));await login();
 // The blocking run, reason, evidence and available actions show on every level before any click.
 await navigate('run:stale');await page.waitForSelector('[data-stale-run="stale"]');
 let text=await page.$eval('[data-stale-run="stale"]',e=>e.textContent);
 assert(text.includes('drover-demo')&&text.includes('default'),text);assert(text.includes('Archive'),text);
 assert(await page.$('[data-archive-run="stale"]'),'run page offers the one Archive action');
 assert.equal(await page.$('[data-archive-unverified]'),null,'no separate Archive unverified path');
 for(const id of ['ws:w','proj:p']){await navigate(id);await page.waitForSelector('[data-scope-stale] [data-stale-run="stale"]');text=await page.$eval('[data-scope-stale]',e=>e.textContent);assert(text.includes('drover-demo'),text);assert(await page.$('[data-scope-lifecycle]'),id);assert.equal(await page.$('[data-archive-scope-unverified]'),null,id);}
 // The acknowledgement modal warns a process may still be running; cancelling changes nothing.
 await navigate('run:stale');const dialogs=[];let accept=false;page.on('dialog',async d=>{dialogs.push(d.message());await (accept?d.accept():d.dismiss());});
 await activate(page,'[data-archive-run="stale"]');await pause(300);
 assert.equal(dialogs.length,1);assert(dialogs[0].includes('may still be running')&&dialogs[0].includes('drover-demo'),dialogs[0]);assert(dialogs[0].includes('closes no pane')&&/may still be running/i.test(dialogs[0]),dialogs[0]);
 assert.equal(await page.$('[data-unverified-banner="stale"]'),null,'cancelling changes nothing');
 // Archive: records only. Evidence is one read-only snapshot of the recorded session.
 accept=true;await activate(page,'[data-archive-run="stale"]');await page.waitForSelector('[data-restore-run="stale"]');assert.equal(dialogs.length,2);
 await navigate('run:stale');await page.waitForSelector('[data-unverified-banner="stale"]');
 text=await page.$eval('[data-unverified-banner="stale"]',e=>e.textContent);assert(text.includes('may still be running')&&text.includes('drover-demo'),text);
 await page.waitForSelector('[data-restore-run="stale"]');
 for(const call of calls())assert(/^--session (drover-demo|default) api snapshot$/.test(call),`only read-only snapshots: ${call}`);
 // Archive the project so the containing scope shows the persistent banner too.
 await navigate('proj:p');await page.waitForSelector('[data-scope-stale] [data-stale-run="stale2"]');await activate(page,'[data-scope-lifecycle="p"]');await page.waitForFunction(()=>!!D.projects.find(p=>p.id==='p').archive);assert.equal(dialogs.length,4);assert(dialogs[2].includes('and its descendants'),dialogs[2]);assert(dialogs[3].includes('may still be running'),dialogs[3]);
 for(const id of ['proj:p','ws:w']){await navigate(id);await page.waitForSelector('[data-scope-unverified-banner]');assert((await page.$eval('[data-scope-unverified-banner]',e=>e.textContent)).includes('may still be running'));}
 // Deletion stays archive-then-delete and lists what needs separate handling.
 await navigate('proj:p');await activate(page,'[data-delete-preview="p"]');await page.waitForSelector('[data-unverified-run="stale"]');
 text=await page.$eval('[data-deletion-preview]',e=>e.textContent);assert(text.includes('drover-demo')&&text.includes('does not stop or close anything'),text);
 // Restore re-imposes the unverified state and blocker: the run is stale again and keeps its warning.
 assert((await api('/scopes/lifecycle',{scope:{kind:'project',id:'p'},archived:false})).ok);
 assert((await api('/runs/stale/restore',{})).ok);
 await navigate('run:stale');await page.waitForSelector('[data-stale-run="stale"]');await page.waitForSelector('[data-unverified-banner="stale"]');
 await navigate('ws:w');await page.waitForSelector('[data-scope-stale] [data-stale-run="stale"]');
 {const again=await api('/runs/stale/archive',{});assert.equal(again.ok,false,'Restore brings the warnings back: archiving lists them again');assert(again.warnings.some(w=>w.code==='target_changed'));}
 // An open question is a warning too: it stays recorded on the archived run, leaves the attention queue, and Restore returns it.
 assert((await rpc({op:'ask_question',run_id:'stale',text:'Keep going?',choices:[]})).ok);
 await navigate('run:stale');await page.waitForFunction(()=>allNeeds().some(n=>n.run?.id==='stale'&&n.kind==='question'));
 dialogs.length=0;await activate(page,'[data-archive-run="stale"]');await page.waitForSelector('[data-restore-run="stale"]');assert(/open question/i.test(dialogs[0]),dialogs[0]);
 assert.equal(await page.evaluate(()=>allNeeds().some(n=>n.run?.id==='stale')),false,'archived run leaves the attention queue');assert.equal((await api('/questions')).questions.filter(q=>q.run_id==='stale'&&q.status==='waiting').length,1,'question still recorded');
 assert((await api('/runs/stale/restore',{})).ok);await navigate('run:stale');await page.waitForFunction(()=>allNeeds().some(n=>n.run?.id==='stale'&&n.kind==='question'));
 assert.deepEqual(errors,[]);
 for(const call of calls())assert(/^--session (drover-demo|default) api snapshot$/.test(call),`no mutating call: ${call}`);
 console.log('stale-run-archive browser suite passed (synthetic)');
} finally {await browser?.close();await stop();}
