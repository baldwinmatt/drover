import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import {activate,setValue} from './actions.mjs';
// Real Chrome + hub. Opt in to an isolated real Herdr session with DROVER_REAL_HERDR=1.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,rmSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
// Claude's trust dialog displays the physical directory, including through temp aliases.
const dir=realpathSync(mkdtempSync(join(tmpdir(),'drover-names-'))),state=join(dir,'state'),checkout=join(dir,'checkout');mkdirSync(state);mkdirSync(checkout);
const real=process.env.DROVER_REAL_HERDR==='1',session=real?'drover-names-'+Date.now():'demo';
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const herdr=(...args)=>execFileSync('herdr',['--session',session,...args],{encoding:'utf8',timeout:15000,stdio:['ignore','pipe','pipe']});
let hub,server,browser,page;
const stopHub=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const startHub=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session',session,...(real?[]:['--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh')]),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});const v=await r.json();if(!r.ok)throw Error(v.error);return v;},path,body);
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());};
const click=selector=>activate(page,selector);
const set=(selector,value)=>setValue(page,selector,value);
const waitRun=async id=>{for(let i=0;i<120;i++){const r=(await api('/run-summaries/v1')).runs.find(r=>r.id===id);if(real&&r.trust_request_id)await api('/runs/'+id+'/trust',{request_id:r.trust_request_id,allow:true});if(r.status==='running')return r;if(r.status==='failed')throw Error(r.detail);await pause(500);}throw Error('run did not start');};
try{
 if(real){server=spawn('herdr',['--session',session,'server'],{stdio:'ignore'});for(let i=0;;i++){try{herdr('api','snapshot');break;}catch{}assert(i<100);await pause(100);}herdr('workspace','create','--cwd',checkout,'--label','Drover naming demo','--no-focus');}
 await startHub();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));await login();
 const p=(await api('/projects',{name:'Naming demo'})).project.id,w=(await api('/projects/'+p+'/workstreams',{name:'Run names'})).workstream.id;
 await page.evaluate(async w=>{await refresh(true);go('ws:'+w);},w);
 await set('[data-launch] [aria-label="Working directory"]',checkout);await set('[data-launch] [aria-label="Agent kind"]','review');await click('[data-launch] button');
 await page.waitForFunction(()=>D.runs.length===1);const a=(await api('/run-summaries/v1')).runs[0];assert.equal(a.agent_kind,'review');assert.equal(a.kind_number,1);await waitRun(a.id);
 const b=(await api('/workstreams/'+w+'/runs',{cwd:checkout,cli:'claude',agent_kind:'review'})).run;assert.equal(b.kind_number,2);await waitRun(b.id);
 await page.evaluate(async id=>{await refresh(true);go('run:'+id);},a.id);assert.match(await page.$eval('#detail h2',e=>e.innerText),/Review 1/);
 const identity=await api('/run-summaries/v1');const before=identity.runs.find(r=>r.id===a.id);
 const checkNameFilter=async name=>{
  await page.setViewport({width:1200,height:850});await page.evaluate(()=>{m='list';render();});await set('#filter',name);
  const desktop=`.desktop-tree [data-sel="run:${a.id}"]`;await page.waitForSelector(desktop,{visible:true});assert.match(await page.$eval(desktop,e=>e.innerText),new RegExp(name));
  await page.setViewport({width:390,height:844});
  const phone=`.phone-workstream[data-sel="ws:${w}"]`;await page.waitForSelector(phone,{visible:true});assert.match(await page.$eval(phone,e=>e.innerText),/Run names/);
  await set('#filter','unmatched-name-probe');assert.equal(await page.$(phone),null,'phone filter admitted a nonmatching workstream');
  await set('#filter',name);await page.waitForSelector(phone,{visible:true});await click(phone);await page.waitForSelector(`[data-run="${a.id}"]`,{visible:true});assert.match(await page.$eval(`[data-run="${a.id}"]`,e=>e.innerText),new RegExp(name));
  await page.setViewport({width:1200,height:850});await page.evaluate(id=>{drafts.filter='';go('run:'+id);},a.id);
 };
 await set('[data-run-name] input','Security audit');await click('[data-run-name] button');await page.waitForFunction(()=>document.querySelector('#detail h2').innerText.includes('Security audit'));
 await checkNameFilter('Security audit');
 await set('[data-run-name] [aria-label="Agent kind"]','design');await click('[data-run-name] button');await page.waitForFunction(()=>document.querySelector('#detail h2 [data-agent-kind="design"]'));assert.match(await page.$eval('#detail h2',e=>e.innerText),/Security audit/);
 await set('[data-run-name] input','');await click('[data-run-name] button');await page.waitForFunction(()=>document.querySelector('#detail h2').innerText.includes('Design 1'));
 const after=(await api('/run-summaries/v1')).runs.find(r=>r.id===a.id);for(const key of ['id','pane_id','terminal_id','agent_session','host','herdr_session'])assert.equal(after[key],before[key],key+' changed on name edit');
 await checkNameFilter('Design 1');
 await stopHub();await startHub();await login();await page.evaluate(async id=>{await refresh(true);go('run:'+id);},a.id);assert.match(await page.$eval('#detail h2',e=>e.innerText),/Design 1/);
 assert.equal((await api('/run-summaries/v1')).runs.find(r=>r.id===b.id).kind_number,2);
 await api('/projects/'+p+'/execution',{default_host:'local',checkouts:{local:checkout}});
 const f=(await api('/projects/'+p+'/workflows',{workflow_id:null,name:'Research template',instructions:'No automatic inference',agent_kind:'research',cli:'claude'})).workflow;
 const preview=(await api('/workstreams/'+w+'/preview',{workflow_id:f.id,prompt:'Review this design'})).preview;assert.equal(preview.agent_kind,'research');
 const override=(await api('/workstreams/'+w+'/preview',{workflow_id:f.id,prompt:'Research this design',agent_kind:'none'})).preview;assert.equal(override.agent_kind,'none');
 if(!real){await page.evaluate(async w=>{drafts.filter='';await refresh(true);go('ws:'+w);},w);await set('[data-key^="adopt-kind:"]','grilling');await click('[data-pane="w1:p1"]');await page.waitForFunction(()=>D.runs.some(r=>r.adopted));assert.equal((await api('/run-summaries/v1')).runs.find(r=>r.adopted).agent_kind,'grilling');}
 await page.evaluate(async w=>{drafts.filter='';await refresh(true);go('ws:'+w);},w);await page.waitForFunction(()=>document.querySelector('[data-workstream-history]').innerText.includes('Design 1'));assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',mode:real?'real Herdr + real Claude + Chrome':'fake Herdr + real Chrome',session,checks:['duplicate kinds','custom name','kind change preserves custom name','clear derived name','restart','workflow default and explicit none','desktop and phone custom/derived name filtering','readable history','unchanged action identity',...(!real?['adoption kind']:[])]}));
}finally{await browser?.close();await stopHub();if(real){try{herdr('server','stop');}catch{}server?.kill();}rmSync(dir,{recursive:true,force:true});}
