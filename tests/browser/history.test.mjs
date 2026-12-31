import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real Chrome, real hub/MCP, synthetic Herdr: workstream ledger history.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {guardRequest} from './request-interception.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,readFileSync,writeFileSync,appendFileSync,rmSync,unlinkSync,mkdirSync,renameSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket,ledgerFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const dir=mkdtempSync(join(tmpdir(),'d27-history-'));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const url=`http://127.0.0.1:${port}`;
const bounded=(promise,ms=15000)=>{let timer;return Promise.race([promise,new Promise((_,reject)=>{timer=setTimeout(()=>reject(Error('bounded operation timed out')),ms);})]).finally(()=>clearTimeout(timer));};
let hub,browser,bridge;
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,DROVER_GITHUB_API_BASE:'http://127.0.0.1:9'}});for(let i=0;i<100;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(url+'/api/session')).ok)return;}catch{}assert(hub.exitCode===null,'hub exited');await new Promise(r=>setTimeout(r,100));}throw Error('hub start timeout');};
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await bounded(done);}};
try{
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage();const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 const click=selector=>page.evaluate(s=>{const e=document.querySelector(s);if(!e)throw Error('missing '+s);e.click();},selector);
 const login=async hash=>{await page.goto(url+(hash||''));if(hash)await page.reload();await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim(),{submit:()=>click('#login-form button')});await page.waitForSelector('#project-name');};
 const api=(path,body)=>page.evaluate(async(path,body)=>{const response=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});const value=await response.json();if(!response.ok)throw Error(value.error);return value;},path,body);
 await login();await page.click('[data-add-project]');await page.type('#project-name','History project');await click('#project-form button');await page.waitForSelector('#rail .proj');const project=await page.$eval('#rail .proj',e=>e.dataset.sel.slice(5));await click('#rail .proj');await page.type('[placeholder="New workstream name"]','History');await click('[data-newws] button');await page.waitForSelector('#rail .ws');const ws=await page.$eval('#rail .ws',e=>e.dataset.sel.slice(3));
 const other=(await api('/projects/'+project+'/workstreams',{name:'Other workstream'})).workstream.id;await api('/workstreams/'+other+'/priority',{priority:'parked'});await api('/workstreams/'+ws+'/priority',{priority:'now'});
 const run=(await api('/workstreams/'+ws+'/runs',{cwd:dir,cli:'claude',host:'local'})).run.id;await page.waitForFunction(async id=>(await(await fetch('/api/run-summaries/v1')).json()).runs.some(r=>r.id===id&&r.status==='running'),{timeout:15000},run);
 const adopted=(await api('/workstreams/'+ws+'/adopt',{pane_id:'w1:p1'})).run.id;
 bridge=spawn(join(root,'target/debug/drover'),['mcp','--socket',hubSocket(dir),'--run',run],{stdio:['pipe','pipe','inherit']});let next=1,buffer='';const pending=new Map();bridge.stdout.on('data',data=>{buffer+=data;for(;;){const i=buffer.indexOf('\n');if(i<0)break;const message=JSON.parse(buffer.slice(0,i));buffer=buffer.slice(i+1);pending.get(message.id)?.(message);pending.delete(message.id);}});
 const tool=(name,args)=>bounded(new Promise((resolve,reject)=>{const id=next++;pending.set(id,message=>message.result?.isError?reject(Error(JSON.stringify(message))):resolve(message.result.content[0].text));bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method:'tools/call',params:{name,arguments:args}})+'\n');}));
 await tool('drover_report_status',{message:'PRIVATE_STATUS_ONE'});await tool('drover_report_status',{message:'PRIVATE_STATUS_TWO',doing:'the history rows',blocked:'a <b>review</b>'});await tool('drover_ask_question',{question:'PRIVATE_QUESTION',wait_seconds:0});const question=(await api('/questions')).questions.find(q=>q.text==='PRIVATE_QUESTION').id;assert(question);await api('/questions/'+question+'/answer',{answer:'PRIVATE_ANSWER'});await tool('drover_get_answer',{question_id:question});
 const doc={report_id:'doc1',reference:{kind:'url',url:'https://docs.example.test/history.md'},group:'doc',title:'History design'};await tool('drover_report_artifact',doc);await tool('drover_report_artifact',{report_id:'pr1',reference:{kind:'url',url:'https://github.com/example/history/pull/1'},title:'History PR',handoff:true});
 let data=(await api('/artifacts')).artifact_data;const document=data.artifacts.find(a=>a.title==='History design');const attachment=data.attachments.find(a=>a.artifact_id===document.id&&a.scope.id===ws);await api('/attachments/'+attachment.id+'/detach',{revision:attachment.revision});await tool('drover_report_artifact',{...doc,report_id:'doc2'});data=(await api('/artifacts')).artifact_data;const handoff=data.attention.find(a=>a.kind==='handoff');await api('/artifact-attention/'+handoff.id+'/ack',{});
 await page.waitForSelector(`#rail [data-sel="ws:${ws}"]`);await click(`#rail [data-sel="ws:${ws}"]`);const section=`[data-workstream-history="${ws}"]`;await page.waitForFunction(s=>document.querySelector(s)?.innerText.includes('PR handoff acknowledged'),{timeout:15000},section);
 const text=await page.$eval(section,e=>e.innerText);for(const label of ['Run launched','Run adopted','Agent question asked','Agent question answered','Answer delivered','Artifact attached','Artifact detached','PR handed off','PR handoff acknowledged','Priority changed to now'])assert(text.includes(label),'missing '+label);for(const privateText of ['PRIVATE_QUESTION','PRIVATE_ANSWER','PRIVATE_STATUS_ONE','Priority changed to parked'])assert(!text.includes(privateText),'history leaked '+privateText);
 assert.equal(await page.$$eval(section+' [data-report-count]',e=>e.length),1);assert.equal(await page.$eval(section+' [data-report-count]',e=>e.dataset.reportCount),'5');const times=await page.$$eval(section+' time',e=>e.map(e=>Date.parse(e.dateTime)));assert(times.every((t,i)=>i===0||times[i-1]>=t));
 // A new report may replace only the history section, independently of
 // the full view refresh. A pressed original run link must keep its identity.
 // The page's two-second poll can re-render between the hit test and the press, which moves the link under the pointer. Stop it and drain the reads in flight; the poll is re-armed after the release. refreshHistory() does nothing while a read of the same page is pending, so a pending one would hide the report appended below.
 await page.evaluate(()=>clearInterval(timer));await page.waitForFunction(()=>refreshing===0&&historyRequests.size===0);
 const pressedLink=section+` [data-sel="run:${adopted}"]`;
 await page.waitForSelector(pressedLink,{timeout:15000});const pressedPoint=await page.$eval(pressedLink,e=>{e.scrollIntoView({block:'center'});const r=e.getBoundingClientRect(),x=r.x+r.width/2,y=r.y+r.height/2;return{x,y,hit:document.elementFromPoint(x,y)?.closest('[data-sel]')?.dataset.sel};});
 assert.equal(pressedPoint.hit,'run:'+adopted);
 // Observe the node actually pressed; a legitimate pre-press poll can replace
 // the earlier queried node before the gesture begins.
 await page.evaluate(selector=>document.addEventListener('pointerdown',event=>{const link=event.target.closest(selector);if(link)link.dataset.pressWitness='original';},{capture:true,once:true}),pressedLink);
 await page.mouse.move(pressedPoint.x,pressedPoint.y);await page.mouse.down();assert.equal(await page.$eval(pressedLink,e=>e.dataset.pressWitness),'original','the actual pressed link must be witnessed before refresh');
 appendFileSync(ledgerFile(dir),JSON.stringify({id:'pressed-history-report',at_ms:Date.now(),kind:'status_reported',actor:'agent',project_id:project,project_name:null,workstream_id:ws,workstream_name:null,run_id:run,artifact_id:null,reference:null,outcome:null})+'\n');
 await page.evaluate(()=>refreshHistory());await page.waitForFunction(()=>historyView.history?.entries.some(e=>e.report_count===6),{timeout:15000});assert.equal(await page.$eval(pressedLink,e=>e.dataset.pressWitness),'original','history replaced the pressed link');
 await page.mouse.up();await page.evaluate(()=>start());await page.waitForSelector('#detail [data-status="running"]');assert.equal(await page.$eval('#detail [data-run-id]',e=>e.textContent),adopted);assert.equal(await page.evaluate(()=>sel),'run:'+adopted);
 await click(`#rail [data-sel="ws:${ws}"]`);await page.waitForSelector(section);
 // The old 4.2 s sleep let the poll's reads settle before the ledger-only change, so a read started earlier could not land after the focus. Wait for that state instead: count completed refreshes and let two finish after the section is shown, so the one in flight then has ended and a later one has run. This needs the poll alive, and times out if it is not.
 await page.evaluate(()=>{if(window.refreshCompleted===undefined){window.refreshCompleted=0;const original=refresh;refresh=async(...args)=>{try{return await original(...args);}finally{window.refreshCompleted++;}};}});
 const shown=await page.evaluate(()=>window.refreshCompleted);await page.waitForFunction(n=>window.refreshCompleted>=n+2&&refreshing===0,{timeout:15000},shown);
 const older=(await api('/workstreams/'+ws+'/history')).history.entries.find(e=>e.label.endsWith(' · Run launched')&&e.run_ids.includes(run));
 const olderLink=section+` [data-history-entry="${older.id}"] [data-sel="run:${run}"]`;
 await page.focus(olderLink);
 appendFileSync(ledgerFile(dir),JSON.stringify({id:'focus-refresh-only',at_ms:Date.now(),kind:'run_outcome',actor:'drover',project_id:project,project_name:null,workstream_id:ws,workstream_name:null,run_id:run,artifact_id:null,reference:null,outcome:'running'})+'\n');
 await page.waitForSelector(section+' [data-history-entry="focus-refresh-only"]',{timeout:15000});
 assert.equal(await page.evaluate(()=>document.activeElement.closest('[data-history-entry]')?.dataset.historyEntry),older.id,'history-only refresh moved duplicate link focus');
 await api('/workstreams/'+ws+'/priority',{priority:'next'});
 await page.waitForFunction(s=>document.querySelector(s)?.innerText.includes('Priority changed to next'),{timeout:15000},section);
 assert.equal(await page.evaluate(()=>document.activeElement.closest('[data-history-entry]')?.dataset.historyEntry),older.id,'full refresh moved duplicate link focus');
 // Updating history must not replace unrelated form fields or steal typing focus.
 await page.$eval('#detail [data-key="cwd"]',e=>{e.dataset.historyProbe='kept';e.focus();e.value='history draft';e.dispatchEvent(new Event('input',{bubbles:true}));});
 appendFileSync(ledgerFile(dir),JSON.stringify({id:'history-refresh-only',at_ms:Date.now(),kind:'run_outcome',actor:'drover',project_id:project,project_name:null,workstream_id:ws,workstream_name:null,run_id:run,artifact_id:null,reference:null,outcome:'running'})+'\n');
 await page.waitForSelector(section+' [data-history-entry="history-refresh-only"]',{timeout:15000});
 assert.deepEqual(await page.$eval('#detail [data-key="cwd"]',e=>[e.dataset.historyProbe,e.value,document.activeElement===e]),['kept','history draft',true]);
 await page.waitForSelector(section+` [data-sel="run:${adopted}"]`,{timeout:15000});await page.focus(section+` [data-sel="run:${adopted}"]`);await page.keyboard.press('Enter');await page.waitForSelector('#detail [data-status="running"]');await click(`#rail [data-sel="ws:${ws}"]`);await page.waitForSelector(section+` [data-sel="artifact:${document.id}"]`);await click(section+` [data-sel="artifact:${document.id}"]`);await page.waitForSelector(`#detail [data-artifact="${document.id}"]`);
 const content=value=>JSON.parse(JSON.stringify(value,(key,value)=>key.endsWith('_cursor')?undefined:value));const before=content((await api('/workstreams/'+ws+'/history')).history);bridge.kill();bridge=null;await stop();await start();await login('#ws:'+ws);await page.waitForFunction(s=>document.querySelector(s)?.innerText.includes('PR handoff acknowledged'),{timeout:15000},section);assert.deepEqual(content((await api('/workstreams/'+ws+'/history')).history),before);
 // Behind a day's count, each report shows its own status parts as text.
 await click(section+' [data-history-action="reports"]');await page.waitForSelector(section+' [data-status-part]',{timeout:15000});
 assert.deepEqual(await page.$$eval(section+' [data-status-part]',rows=>rows.map(e=>e.textContent)),['Reported doing: the history rows','Reported blocked: a <b>review</b>']);
 assert(!(await page.$eval(section,e=>e.innerText)).includes('PRIVATE_STATUS'));
 await click(section+' [data-history-action="timeline"]');await page.waitForSelector(section+' [data-report-count]',{timeout:15000});
 // An obsolete delayed response cannot put another workstream's history in the pane.
 await page.setRequestInterception(true);let held,hold=false,holdOther=false;const otherHeld=[];
 const intercepted=guardRequest(errors,async request=>{const path=new URL(request.url()).pathname;if(holdOther&&path.endsWith('/workstreams/'+other+'/history'))otherHeld.push(request);else if(hold&&!held&&path.endsWith('/workstreams/'+ws+'/history')){held=request;hold=false;}else await request.continue();});
 page.on('request',intercepted);await click(`#rail [data-sel="ws:${other}"]`);await page.waitForSelector(`[data-workstream-history="${other}"] [data-history-entry]`);
 hold=true;await click(`#rail [data-sel="ws:${ws}"]`);for(let i=0;!held&&i<50;i++)await new Promise(r=>setTimeout(r,20));assert(held);
 await click(`#rail [data-sel="ws:${other}"]`);
 await page.waitForFunction(id=>historyView.workstream_id===id&&![...historyRequests.keys()].some(key=>JSON.parse(key)[0]===id),{},other);
 const otherEntries=await page.$$eval(`[data-workstream-history="${other}"] [data-history-entry]`,entries=>entries.map(e=>e.textContent));
 holdOther=true;await held.continue();
 await page.waitForFunction(id=>![...historyRequests.keys()].some(key=>JSON.parse(key)[0]===id),{},ws);
 assert.equal(await page.evaluate(()=>historyView.workstream_id),other,'stale response clobbered the selected history state');
 assert.deepEqual(await page.$$eval(`[data-workstream-history="${other}"] [data-history-entry]`,entries=>entries.map(e=>e.textContent)),otherEntries);
 holdOther=false;await Promise.all(otherHeld.map(request=>request.continue()));page.off('request',intercepted);await page.setRequestInterception(false);

 await click(`#rail [data-sel="ws:${ws}"]`);const ledger=readFileSync(ledgerFile(dir),'utf8');unlinkSync(ledgerFile(dir));await page.waitForFunction(s=>document.querySelector(s)?.innerText.includes('ledger is missing'),{timeout:15000},section);assert.equal((await api('/run-summaries/v1')).runs.length,2);writeFileSync(ledgerFile(dir),ledger+'{"unfinished":');await page.waitForFunction(s=>document.querySelector(s)?.innerText.includes('Some ledger entries'),{timeout:15000},section);assert(await page.$(section+' [data-report-count]'));unlinkSync(ledgerFile(dir));mkdirSync(ledgerFile(dir));await page.waitForFunction(s=>document.querySelector(s)?.innerText.includes('History could not be read'),{timeout:15000},section);assert.equal((await api('/overview')).workstreams.length,2);
 // Complete history and all report links remain reachable through bounded pages.
 rmSync(ledgerFile(dir),{recursive:true});
 const dayStart=Math.floor(Date.now()/86400000)*86400000;
 const fixture=(id,kind,at_ms)=>({id,kind,at_ms,actor:'owner',project_id:project,project_name:null,workstream_id:ws,workstream_name:null,run_id:run,artifact_id:null,reference:'PRIVATE_PADDING'.repeat(300),outcome:null});
 writeFileSync(ledgerFile(dir),[...Array.from({length:230},(_,i)=>fixture('paged'+i,'question_asked',dayStart+2000+i)),...Array.from({length:350},(_,i)=>fixture('report-page'+i,'status_reported',dayStart+1000+i))].map(e=>JSON.stringify(e)+'\n').join(''));
 await page.waitForSelector(section+' [data-history-action="older"]',{timeout:15000});assert.equal(await page.$$eval(section+' [data-history-entry]',e=>e.length),100);
 const timelineIds=new Set();for(;;){for(const id of await page.$$eval(section+' [data-history-entry]',e=>e.map(x=>x.dataset.historyEntry)))assert(!timelineIds.has(id)&&timelineIds.add(id));if(!await page.$(section+' [data-history-action="older"]'))break;const first=await page.$eval(section+' [data-history-entry]',e=>e.dataset.historyEntry);await click(section+' [data-history-action="older"]');await page.waitForFunction((s,id)=>{const e=document.querySelector(s+' [data-history-entry]');return e&&e.dataset.historyEntry!==id;},{timeout:15000},section,first);if(timelineIds.size===100){
 const stableIds=await page.$$eval(section+' [data-history-entry]',e=>e.map(x=>x.dataset.historyEntry));
 for(const scope of [other,ws]){appendFileSync(ledgerFile(dir),JSON.stringify({...fixture('append-'+scope,'status_reported',dayStart+9999),workstream_id:scope})+'\n');await new Promise(r=>setTimeout(r,2600));assert.deepEqual(await page.$$eval(section+' [data-history-entry]',e=>e.map(x=>x.dataset.historyEntry)),stableIds,'append displaced the pinned older page');assert(!await page.$(section+' .perr'));}
 await page.focus(section+` [data-sel="run:${run}"]`);await page.keyboard.press('Enter');await page.waitForSelector('#detail [data-status="running"]');await click(`#rail [data-sel="ws:${ws}"]`);await page.waitForSelector(section+' [data-history-action="older"]');assert.deepEqual(await page.$$eval(section+' [data-history-entry]',e=>e.map(x=>x.dataset.historyEntry)),stableIds);
 }}assert.equal(timelineIds.size,231);
 await page.waitForSelector(section+' [data-report-count="350"]');await click(section+' [data-report-count="350"] [data-history-action="reports"]');await page.waitForFunction(s=>document.querySelector(s)?.innerText.includes('Agent status reported'),{timeout:15000},section);
 const reportIds=new Set();for(;;){for(const id of await page.$$eval(section+' [data-history-entry]',e=>e.map(x=>x.dataset.historyEntry)))assert(!reportIds.has(id)&&reportIds.add(id));assert(await page.$(section+` [data-sel="run:${run}"]`));if(!await page.$(section+' [data-history-action="older"]'))break;const first=await page.$eval(section+' [data-history-entry]',e=>e.dataset.historyEntry);await click(section+' [data-history-action="older"]');await page.waitForFunction((s,id)=>{const e=document.querySelector(s+' [data-history-entry]');return e&&e.dataset.historyEntry!==id;},{timeout:15000},section,first);}assert.equal(reportIds.size,350);
 await click(section+' [data-history-action="timeline"]');await page.waitForSelector(section+' [data-report-count="350"]',{timeout:15000});appendFileSync(ledgerFile(dir),JSON.stringify(fixture('history-after-append','run_adopted',dayStart+9999))+'\n');await new Promise(r=>setTimeout(r,2600));assert(await page.$(section+' [data-report-count="350"]'),'related append changed a pinned report aggregate');await api('/ledger/paged0/delete',{});await page.waitForFunction(s=>document.querySelector(s)?.innerText.includes('History changed or this page expired'),{timeout:15000},section);assert.equal(await page.$$eval(section+' [data-history-entry]',e=>e.length),0);await click(section+' [data-history-action="latest"]');await page.waitForSelector(section+' [data-history-entry="history-after-append"]',{timeout:15000});assert.equal(await page.$$eval(section+' [data-history-entry="paged0"]',e=>e.length),0);await click(section+' [data-history-action="older"]');await page.waitForSelector(section+' [data-history-action="newer"]');const replacement=readFileSync(ledgerFile(dir));writeFileSync(ledgerFile(dir)+'.replacement',replacement);renameSync(ledgerFile(dir)+'.replacement',ledgerFile(dir));await page.waitForFunction(s=>document.querySelector(s)?.innerText.includes('History changed or this page expired'),{timeout:15000},section);assert.equal(await page.$$eval(section+' [data-history-entry]',e=>e.length),0);
 assert.deepEqual(errors,[]);console.log('history browser test passed: ledger events, UTC report groups, scoped privacy, exact focus, restart, degraded history, bounded pages/all links, stable append snapshots and deletion/replacement reset');
}finally{bridge?.kill();await bounded(browser?.close()??Promise.resolve());await stop();rmSync(dir,{recursive:true,force:true});}
