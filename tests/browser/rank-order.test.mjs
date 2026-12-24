// Rank numbers and reordering (real hub + Chrome): rank per priority bucket, up/down buttons with key hints,
// "[" and "]" on a focused row, API calls, order after reload, edge disable, and the phone layout.
// Moves are real POSTs to /api/{projects,workstreams}/:id/move against a real hub: REAL proof.
// The phone layout check resizes the same page to a phone viewport: REAL proof.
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
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'rank-')),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
// Stored order is the rank. Archived items sit inside the buckets and must not take a rank number.
writeFileSync(stateFile(state),JSON.stringify({
 projects:[{id:'pn',name:'Alpha',priority:'now'},{id:'pa',name:'Ghost',priority:'now',archive:{at_ms:1,action_id:"a1",cascade:null}},{id:'pn2',name:'Bravo',priority:'now'},{id:'pn3',name:'Charlie',priority:'now'},{id:'pl',name:'Delta',priority:'later'}],
 workstreams:[
  {id:'w1',project_id:'pn',name:'One',priority:'now'},{id:'wg',project_id:'pn',name:'Gone',priority:'now',archive:{at_ms:1,action_id:"a1",cascade:null}},{id:'w2',project_id:'pn',name:'Two',priority:'now'},{id:'w3',project_id:'pn',name:'Three',priority:'now'},
  {id:'w4',project_id:'pn',name:'Four',priority:'next'},{id:'wx',project_id:'pn2',name:'Other project',priority:'now'}],
 runs:[],questions:[]}));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[],moves=[];
 page.on('pageerror',e=>errors.push(String(e)));
 page.on('request',r=>{if(r.method()==='POST'&&/\/move$/.test(r.url()))moves.push(new URL(r.url()).pathname.replace('/api/','')+' '+r.postData());});
 await page.setViewport({width:1400,height:900});
 const token=readFileSync(authTokenPath(state),'utf8').trim();
 const open=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,token);await page.waitForSelector('#rail .desktop-tree .row.proj');await page.evaluate(()=>{clearInterval(timer);});await page.waitForFunction(()=>refreshing===0);};
 await open();
 const projOrder=()=>page.$$eval('#rail .desktop-tree .row.proj',els=>els.map(e=>e.dataset.sel.slice(5)));
 const wsOrder=()=>page.$$eval('#rail .desktop-tree .row.ws',els=>els.map(e=>e.dataset.sel.slice(3)));
 const rankText=sel=>page.$eval(`#rail .desktop-tree [data-sel="${sel}"] .rank`,e=>e.textContent.trim());
 const ctl=(sel,dir)=>`#rail .desktop-tree [data-sel="${sel}"] [data-rank-move="${dir}"]`;
 // "detached" and "not clickable / not an Element" both mean the lookup or the click failed before any input was dispatched (a refresh rebuilt the rail between lookup and click), so retrying cannot double-send; movesAfter asserts exact POST counts. The controls are hover-revealed, so each retry re-hovers the row first.
 const press=async selector=>{const row=selector.split(' [data-rank-move')[0];for(let i=0;;i++){try{return await page.click(selector);}catch(e){if(i>4||!/detached|not clickable|not an Element/.test(String(e)))throw e;await pause(100);await page.hover(row).catch(()=>{});}}};
 // page.focus looks the row up and focuses it in separate round trips; a rail rebuild between them drops the focus and the next key does nothing.
 const focusRow=selector=>page.evaluate(s=>document.querySelector(s).focus(),selector);
 const settle=async()=>{await page.waitForFunction(()=>refreshing===0&&!rankBusy);};
 const movesAfter=async(n)=>{for(let i=0;i<100&&moves.length<n;i++)await pause(50);assert.equal(moves.length,n,'move request count: '+JSON.stringify(moves));await settle();};

 // Rank numbers: per priority bucket for projects, archived projects take no rank.
 assert.deepEqual(await projOrder(),['pn','pn2','pn3','pl']);
 assert.deepEqual([await rankText('proj:pn'),await rankText('proj:pn2'),await rankText('proj:pn3'),await rankText('proj:pl')],['1','2','3','1'],'rank restarts in each bucket');
 // Workstreams: rank per project and bucket. Open pn and pn2 to see them.
 await page.evaluate(()=>{open.add('pn');open.add('pn2');drafts.includeArchived=true;render();});
 assert.deepEqual(await wsOrder(),['w1','wg','w2','w3','w4','wx']);
 assert.deepEqual([await rankText('ws:w1'),await rankText('ws:w2'),await rankText('ws:w3'),await rankText('ws:w4'),await rankText('ws:wx')],['1','2','3','1','1'],'rank is per project and bucket, archived items skipped');
 // Archived items take no rank and show no controls.
 for(const sel of ['proj:pa','ws:wg']){
  assert.equal(await page.$eval(`#rail .desktop-tree [data-sel="${sel}"]`,e=>[!!e.querySelector('.rank'),!!e.querySelector('[data-rank-move]')].join()),'false,false','archived '+sel+' has no rank or controls');
 }
 await page.evaluate(()=>{drafts.includeArchived=false;render();});

 // Controls are hidden until hover or selection; they carry visible key hints.
 await page.evaluate(()=>go('runs:'));
 const shown=sel=>page.$eval(`#rail .desktop-tree [data-sel="${sel}"] .rank-ctl`,e=>e.getClientRects().length>0);
 assert.equal(await shown('proj:pn2'),false,'controls hidden on an idle row');
 await page.hover('#rail [data-sel="proj:pn2"]');
 assert.equal(await shown('proj:pn2'),true,'controls shown on hover');
 await page.mouse.move(700,500);
 await page.evaluate(()=>go('proj:pn2'));await page.waitForFunction(()=>sel==='proj:pn2');
 assert.equal(await shown('proj:pn2'),true,'controls shown on the selected row');
 assert.match(await page.$eval(ctl('proj:pn2','up'),e=>e.textContent),/▲\s*\[/,'up button shows its key hint');
 assert.match(await page.$eval(ctl('proj:pn2','down'),e=>e.textContent),/▼\s*\]/,'down button shows its key hint');
 assert.match(await page.$eval(ctl('proj:pn2','up'),e=>e.getAttribute('aria-label')),/up.*\[/i);
 // Edges are disabled: first row cannot go up, last cannot go down; a lone bucket item can do neither.
 const dis=(sel)=>page.$eval(`#rail .desktop-tree [data-sel="${sel}"]`,e=>[e.querySelector('[data-rank-move="up"]').disabled,e.querySelector('[data-rank-move="down"]').disabled].join());
 assert.equal(await dis('proj:pn'),'true,false');assert.equal(await dis('proj:pn2'),'false,false');assert.equal(await dis('proj:pn3'),'false,true');assert.equal(await dis('proj:pl'),'true,true');

 // Project by button: Bravo down. The API gets one call; the rail refreshes from the server.
 await press(ctl('proj:pn2','down'));await movesAfter(1);
 assert.equal(moves[0],'projects/pn2/move {"direction":"down"}');
 await page.waitForFunction(()=>[...document.querySelectorAll('#rail .desktop-tree .row.proj')].map(e=>e.dataset.sel).join()==='proj:pn,proj:pn3,proj:pn2,proj:pl');
 assert.deepEqual([await rankText('proj:pn3'),await rankText('proj:pn2')],['2','3']);
 assert.equal(await page.evaluate(()=>sel),'proj:pn2','moving does not change the selection');
 assert.equal(await dis('proj:pn2'),'false,true','the moved row now sits at the bottom edge');
 // Project by key: focus Charlie's row, "]" moves it down; "[" moves it back up.
 await focusRow('#rail [data-sel="proj:pn3"]');await page.keyboard.press(']');await movesAfter(2);
 assert.equal(moves[1],'projects/pn3/move {"direction":"down"}');
 await page.waitForFunction(()=>[...document.querySelectorAll('#rail .desktop-tree .row.proj')].map(e=>e.dataset.sel).join()==='proj:pn,proj:pn2,proj:pn3,proj:pl');
 assert.equal(await page.evaluate(()=>document.activeElement?.dataset.sel),'proj:pn3','the row keeps keyboard focus after it moves');
 await page.keyboard.press('[');await movesAfter(3);
 assert.equal(moves[2],'projects/pn3/move {"direction":"up"}');
 await page.waitForFunction(()=>[...document.querySelectorAll('#rail .desktop-tree .row.proj')].map(e=>e.dataset.sel).join()==='proj:pn,proj:pn3,proj:pn2,proj:pl');
 // Order survives a reload (it is the server's order, not optimistic UI).
 await open();
 assert.deepEqual(await projOrder(),['pn','pn3','pn2','pl'],'order after reload');

 // Edge: "[" on the first row of a bucket sends nothing.
 await page.evaluate(()=>{open.add('pn');open.add('pn2');render();});
 await focusRow('#rail [data-sel="proj:pn"]');await page.keyboard.press('[');await pause(300);
 assert.equal(moves.length,3,'"[" at the top edge sends no request');
 await focusRow('#rail [data-sel="proj:pl"]');await page.keyboard.press(']');await pause(300);
 assert.equal(moves.length,3,'"]" on a lone bucket item sends no request');

 // Workstream by button and by key (inside project Alpha, bucket now: One, Two, Three).
 await page.evaluate(()=>go('ws:w1'));await page.waitForFunction(()=>sel==='ws:w1');
 await press(ctl('ws:w1','down'));await movesAfter(4);
 assert.equal(moves[3],'workstreams/w1/move {"direction":"down"}');
 await page.waitForFunction(()=>[...document.querySelectorAll('#rail .desktop-tree .row.ws')].map(e=>e.dataset.sel).join().startsWith('ws:w2,ws:w1,ws:w3'));
 await focusRow('#rail [data-sel="ws:w3"]');await page.keyboard.press('[');await movesAfter(5);
 assert.equal(moves[4],'workstreams/w3/move {"direction":"up"}');
 await page.waitForFunction(()=>[...document.querySelectorAll('#rail .desktop-tree .row.ws')].map(e=>e.dataset.sel).join().startsWith('ws:w2,ws:w3,ws:w1'));
 assert.deepEqual([await rankText('ws:w2'),await rankText('ws:w3'),await rankText('ws:w1'),await rankText('ws:w4')],['1','2','3','1']);
 // Only the bucket's neighbours swap: w4 (next) and the other project's workstream are untouched.
 await open();await page.evaluate(()=>{open.add('pn');open.add('pn2');render();});
 assert.deepEqual(await wsOrder(),['w2','w3','w1','w4','wx'],'workstream order after reload');
 assert.equal(await dis('ws:w2'),'true,false');assert.equal(await dis('ws:w1'),'false,true');assert.equal(await dis('ws:w4'),'true,true');

 // Keys are ignored while typing, with a modifier, and on rows that are not ranked.
 await page.focus('#filter');await page.keyboard.press('[');await page.keyboard.press(']');
 assert.equal(await page.$eval('#filter',e=>e.value),'[]');await page.evaluate(()=>{drafts.filter='';document.querySelector('#filter').value='';render();});
 await focusRow('#rail [data-sel="ws:w3"]');
 await page.keyboard.down('Control');await page.keyboard.press('[');await page.keyboard.up('Control');
 await page.keyboard.down('Meta');await page.keyboard.press(']');await page.keyboard.up('Meta');
 await focusRow('#rail [data-sel="runs:"]');await page.keyboard.press('[');await page.keyboard.press(']');
 await pause(300);
 assert.equal(moves.length,5,'typing, modifier keys and unranked rows send nothing: '+JSON.stringify(moves));
 // The existing keys still work.
 await page.evaluate(()=>go('ws:w2'));await page.evaluate(()=>document.activeElement.blur());await page.keyboard.press('j');
 assert.equal(await page.evaluate(()=>sel),'ws:w3','j still moves the selection');

 // Accessibility: the digit is hidden from assistive tech; the row and buttons carry the rank and the keys.
 const a11y=await page.$eval('#rail .desktop-tree [data-sel="ws:w3"]',e=>({keys:e.getAttribute('aria-keyshortcuts'),desc:e.getAttribute('aria-description'),hidden:e.querySelector('.rank').getAttribute('aria-hidden'),label:e.querySelector('[data-rank-move="up"]').getAttribute('aria-label')}));
 assert.equal(a11y.keys,'[ ]');assert.equal(a11y.desc,'Rank 2 of 3 in now');assert.equal(a11y.hidden,'true');assert.match(a11y.label,/Three.*up.*rank 2 of 3 in now.*\[/i);

 // Success toast names the move and the new rank (read after the refresh).
 const orderIs=ids=>page.waitForFunction(ids=>[...document.querySelectorAll('#rail .desktop-tree .row.ws')].map(e=>e.dataset.sel.slice(3)).join().startsWith(ids),{},ids);
 await focusRow('#rail [data-sel="ws:w3"]');await page.keyboard.press('[');await movesAfter(6);await orderIs('w3,w2,w1');
 await page.waitForFunction(()=>/Three moved up · rank 1 of 3 in now/.test(document.querySelector('#queue-toast').textContent));
 await page.keyboard.press(']');await movesAfter(7);await orderIs('w2,w3,w1');

 // SYNTHETIC: a move the server accepts but does not apply (rank unchanged after the refresh) gets no "moved" toast.
 await page.evaluate(()=>{clearQueueToast();window.__act=act;act=async()=>true;});
 await page.keyboard.press(']');await pause(400);
 await page.evaluate(()=>{act=window.__act;});
 assert.equal(await page.$eval('#queue-toast',e=>e.textContent),'','no "moved" toast when the rank did not change');
 assert.equal(moves.length,7,'the stubbed action never reached the server');

 // Failed move (REAL 422 from an intercepted request): banner shows, the rail refreshes, selection stays, no success toast.
 let failNext=true,held=null,intercepting=true;
 await page.setRequestInterception(true);
 page.on('request',r=>{if(!intercepting||r.isInterceptResolutionHandled())return;if(r.method()==='POST'&&/\/move$/.test(r.url())){if(failNext){failNext=false;return r.respond({status:422,contentType:'application/json',body:JSON.stringify({error:'disk full'})});}if(held==='hold'){held=r;return;}}r.continue();});
 await page.evaluate(()=>go('ws:w3'));await focusRow('#rail [data-sel="ws:w3"]');
 const before=await wsOrder();
 await page.keyboard.press(']');await movesAfter(8);
 await page.waitForFunction(()=>/Move refused/.test(document.querySelector('#banner').textContent));
 assert.match(await page.$eval('#banner',e=>e.textContent),/disk full/);
 assert.deepEqual(await wsOrder(),before,'a failed move leaves the order unchanged');
 assert.equal(await page.evaluate(()=>sel),'ws:w3','selection is kept after a failed move');
 assert.equal(await page.$eval('#queue-toast',e=>e.textContent),'','no success toast after a failed move');
 assert.equal(await page.evaluate(()=>rankBusy),false,'the busy flag is released after a failure');

 // Double press while a move is in flight: exactly one POST; the second press is ignored, not queued or duplicated.
 held='hold';
 await page.keyboard.press('[');for(let i=0;i<100&&held==='hold';i++)await pause(20);
 assert.notEqual(held,'hold','the first press reached the network');
 await page.keyboard.press('[');await pause(300);
 assert.equal(moves.length,9,'a second press while busy sends no second POST');
 const heldRequest=held;held=null;await heldRequest.continue();await settle();
 assert.equal(moves.length,9,'still exactly one POST after the held move completes');
 await orderIs('w3,w2,w1');
 intercepting=false;await page.setRequestInterception(false);
 await page.keyboard.press(']');await movesAfter(10);await orderIs('w2,w3,w1');

 // Phone layout: same order, no controls and no rank numbers.
 await page.setViewport({width:390,height:844});await page.evaluate(()=>{m='list';render();});
 const phone=await page.evaluate(()=>({ws:[...document.querySelectorAll('#rail .phone-workstreams .row.ws')].map(e=>e.dataset.sel.slice(3)),proj:[...document.querySelectorAll('#rail .phone-workstreams .row.proj')].map(e=>e.dataset.sel.slice(5)),
  ctl:[...document.querySelectorAll('#rail [data-rank-move]')].filter(e=>e.getClientRects().length).length,rank:[...document.querySelectorAll('#rail .rank')].filter(e=>e.getClientRects().length).length}));
 assert.deepEqual(phone.ws,['w2','w3','w1','wx','w4'],'phone workstreams: priority, then the server rank');
 assert.deepEqual(phone.proj,['pn','pn3','pn2','pl'],'phone projects keep the same order');
 assert.equal(phone.ctl,0,'no move controls on the phone');assert.equal(phone.rank,0,'no rank numbers on the phone');
 await page.keyboard.press('Escape');await focusRow('#rail .phone-workstreams [data-sel="ws:w3"]');await page.keyboard.press('[');await pause(300);
 assert.equal(moves.length,10,'"[" does nothing on a phone row');
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',proof:'real hub and Chrome: real move POSTs, reload and phone viewport'}));
} finally {await browser?.close();if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}rmSync(dir,{recursive:true,force:true});}
