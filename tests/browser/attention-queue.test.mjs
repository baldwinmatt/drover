// Attention queue (real hub + Chrome): Finished items, Ack, the "more items" line and the tab title.
// Queue rendering uses synthetic in-page data (D); the ack route and its persistence use the real hub.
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
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'queue-')),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Notices',priority:'now'}],workstreams:[{id:'w',project_id:'p',name:'Stream',priority:'now'}],runs:[],questions:[]}));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');
 const read=()=>page.evaluate(()=>({text:$('banner').textContent,hidden:$('banner').hidden,tone:$('banner').dataset.tone??null,hint:$('banner-hint').textContent,hintHidden:$('banner-hint').hidden,hintTone:$('banner-hint').dataset.tone??null,hintInside:!!$('banner').querySelector('#banner-hint'),dismissHidden:$('banner-dismiss').hidden}));
 const show=(...args)=>page.evaluate(a=>banner(...a),args);

 const api=async(path,body)=>{const r=await fetch(`http://127.0.0.1:${port}/api${path}`,{method:body?'POST':'GET',headers:{'content-type':'application/json',cookie},body:body?JSON.stringify(body):undefined});return r.json();};
 const cookie=(await page.cookies()).map(c=>c.name+'='+c.value).join('; ');
 const run=(id,extra)=>({id,workstream_id:'w',cli:'claude',cwd:'/tmp',status:'running',created_ms:1,agent_kind:'none',verification:{state:'verified'},...extra});
 // The UI's 2s refresh overwrites the synthetic D below; stop it so slow runners cannot race the assertions.
 await page.evaluate(()=>{clearInterval(timer);refreshGeneration++;refresh=async()=>{};});
 const setup=runs=>page.evaluate(rs=>{D={...D,questions:[],hosts:[],queueAcks:{},runs:rs,artifact_data:{attention:[]},panes:{}};workspaceAttention();},runs);
 // A reported success is a Finished item, FYI blue, with its own clears line.
 await setup([run('done',{completed_ms:5,completion_outcome:'succeeded'})]);
 let r=await page.evaluate(()=>({ids:queue().map(n=>n.id),tone:needTone(queue()[0]),row:attentionRow(queue()[0],'attention'),title:document.title}));
 assert.deepEqual(r.ids,['fin:done']);assert.equal(r.tone,'info');assert.match(r.row,/Finished/);assert.match(r.row,/Clears when you acknowledge it/);assert.equal(r.title,'Drover (1)');
 // A verified pane gets a Focus pane button on its queue row; an unverified one does not.
 await page.evaluate(()=>{D.runs[0].verification={state:'reused',controls:[],focusable:true};});
 assert.match(await page.evaluate(()=>attentionRow(queue()[0],'attention')),/data-focus="done"[^>]*>Focus pane/);
 await page.evaluate(()=>{D.runs[0].verification={state:'unverified',controls:[],focusable:false};});
 assert.doesNotMatch(await page.evaluate(()=>attentionRow(queue()[0],'attention')),/data-focus/);
 await page.evaluate(()=>{D.runs[0].verification={state:'verified'};});
 // Selecting a Finished item opens its run (the synthetic run is too bare for the real panel, so stub it), not an empty pane.
 await page.evaluate(()=>{window.__rp=runPanel;runPanel=r=>'RUN PANEL '+r.id;sel='fin:done';render();});
 assert.match(await page.$eval('#detail',e=>e.innerText),/RUN PANEL done/);
 await page.evaluate(()=>{runPanel=window.__rp;sel='';});
 // Failed, archived and unfinished runs are not Finished.
 await setup([run('f',{completed_ms:5,completion_outcome:'failed',completion_problem:true}),run('a',{completed_ms:5,completion_outcome:'succeeded',archived_ms:9}),run('u',{})]);
 assert.deepEqual(await page.evaluate(()=>allNeeds().map(n=>n.id)),['t:f']);
 // Zero items: title count 0, no "more" line.
 await setup([]);assert.equal(await page.evaluate(()=>document.title),'Drover (0)');assert.equal(await page.$('.attention-more'),null);
 // Exactly two items show no "more" line; three show "1 more item".
 const finished=n=>Array.from({length:n},(_,i)=>run('d'+i,{completed_ms:10+i,completion_outcome:'succeeded'}));
 await setup(finished(2));assert.equal(await page.$('.attention-more'),null);
 await setup(finished(5));assert.equal(await page.$eval('.attention-more',e=>e.textContent),'(3 more items, open queue to see full list)');assert.equal(await page.evaluate(()=>document.title),'Drover (5)');
 await setup(finished(3));assert.equal(await page.$eval('.attention-more',e=>e.textContent),'(1 more item, open queue to see full list)');
 // Ack posts to the hub, which stores it; the item leaves the queue.
 await setup(finished(1));
 const before=await page.evaluate(()=>({q:queue().length,all:needs().length}));assert.deepEqual(before,{q:1,all:1});
 await page.evaluate(()=>{window.__acks=[];const f=window.fetch;window.fetch=(u,o)=>{const sent=f(u,o);if(String(u).includes('/attention/ack'))sent.then(()=>window.__acks.push(JSON.parse(o.body)));return sent;};});
 await page.click('#workspace-attention [data-ack-need]');
 await page.waitForFunction(()=>window.__acks.length===1);
 assert.deepEqual(await page.evaluate(()=>window.__acks[0]),{item_id:'fin:d0',version:10});
 const overview=await api('/overview');assert.equal(overview.queue_acks['fin:d0'],10,'the hub stored the ack');
 // After the ack the item leaves the queue, the rail's Needs you and the per-workstream counts.
 await page.evaluate(()=>{D.queueAcks={'fin:d0':10};workspaceAttention();render();});
 assert.deepEqual(await page.evaluate(()=>({q:queue().length,title:document.title,counts:needCounts(queue()),rail:document.querySelectorAll('#rail .qrow[data-sel="t:d0"],#rail .qrow[data-sel="fin:d0"]').length})),{q:0,title:'Drover (0)',counts:{},rail:0});
 // The Needs you page lists acknowledged and hidden items in collapsed groups.
 await page.evaluate(()=>{sel='attention:';render();});
 let panel=await page.$eval('#detail',e=>e.innerText);
 assert.match(panel,/Nothing needs your attention/);assert.match(panel,/Acknowledged \(1\)/);assert.doesNotMatch(panel,/Agent reports it finished/);
 await page.evaluate(()=>document.querySelector('#detail [data-run-group="attention:Acknowledged"]').click());
 panel=await page.$eval('#detail',e=>e.innerText);assert.match(panel,/Agent reports it finished/);
 assert.equal(await page.evaluate(()=>attentionRow(needs()[0],'detail-attention').includes('data-ack-need')),false);
 await page.evaluate(()=>document.querySelector('#detail [data-run-group="attention:Acknowledged"]').click());
 // A newer occurrence of the same item (later version) re-enters the queue.
 await page.evaluate(()=>{D.runs[0].completed_ms=20;D.queueAcks={'fin:d0':10};});
 assert.equal(await page.evaluate(()=>queue().length),1);
 // The rail no longer repeats Needs you: the top strip and the page carry it.
 await page.evaluate(()=>{sel='';render();});
 assert.equal(await page.evaluate(()=>[...document.querySelectorAll('#rail .sec')].some(e=>/needs you/i.test(e.textContent))||!!document.querySelector('#rail #hidden-needs')||!!document.querySelector('#rail .qrow')),false);
 await page.evaluate(()=>document.querySelector('#workspace-attention [data-sel="attention:"]').click());
 assert.equal(await page.evaluate(()=>sel),'attention:');
 // Login resets the title.
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed'}));
} finally {
 await browser?.close();hub?.kill();rmSync(dir,{recursive:true,force:true});
}
