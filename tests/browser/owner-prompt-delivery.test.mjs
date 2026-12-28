import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// SYNTHETIC proof. A real hub process, the real /api owner-prompt routes, the
// synthetic Herdr fixture and real Chrome. Nothing here is live Herdr or live-agent evidence.
import puppeteer from 'puppeteer-core';
import {activate,clickStable} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {freePort,tempDir,writeExecutable} from './fixture.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdirSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket,ledgerFile,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=tempDir('owner-prompt-'),state=join(dir,'state'),panes=join(dir,'panes'),fail=join(dir,'fail'),log=join(dir,'calls'),wrapper=join(dir,'herdr.sh');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await freePort();
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const snapshot=status=>writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p1',terminal_id:'term_a',agent:'claude',agent_session:'sess-1',agent_status:status}]}));
snapshot('working');
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Prompts'}],workstreams:[{id:'w',project_id:'p',name:'Prompt demo'}],runs:[{id:'run-a',workstream_id:'w',cli:'claude',cwd:dir,status:'running',detail:'Fixture',herdr_session:'demo',pane_id:'w1:p1',terminal_id:'term_a',agent_session:'sess-1',created_ms:1},{id:'run-b',workstream_id:'w',cli:'claude',cwd:dir,status:'running',detail:'Fixture',herdr_session:'demo',created_ms:2}]}));
// A lost acknowledgment makes the send outcome unknown.
writeExecutable(wrapper,`#!/bin/sh\nif [ "$3 $4" = "agent prompt" ] && [ -e '${fail}' ]; then echo lost >&2; exit 1; fi\nexec '${join(root,'tests/fixtures/fake-herdr.sh')}' "$@"\n`);
let hub,browser,page;
const stop=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const rpc=op=>new Promise((resolve,reject)=>{const socket=net.connect(hubSocket(state));let buffer='';socket.on('connect',()=>socket.write(JSON.stringify(op)+'\n'));socket.on('data',d=>{buffer+=d;if(buffer.includes('\n')){socket.end();resolve(JSON.parse(buffer.split('\n')[0]));}});socket.on('error',reject);});
const sent=()=>existsSync(log)?readFileSync(log,'utf8').split('\n').filter(l=>l.includes('agent prompt')):[];
const states=async()=>(await rpc({op:'owner_prompts',run_id:'run-a'})).owner_prompts.map(p=>p.state);
const until=async(check,what)=>{for(let i=0;i<150;i++){if(await check())return;await pause(100);}assert.fail('timed out: '+what);};
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',wrapper,'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_PANES:panes,FAKE_HERDR_LOG:log}});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(20000);
 const errors=[],pageErrors=[];page.on('pageerror',e=>pageErrors.push(String(e)));page.on('dialog',d=>d.accept());
 const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');await page.evaluate(async()=>{await refresh(true);go('run:run-a');});await page.waitForSelector('[data-owner-prompts] textarea');};
 await login();
 const text=selector=>page.$eval(selector,e=>e.textContent);
 const slot=()=>text('[data-owner-send-slot]');
 const draftBox='[data-owner-prompts] textarea';
 const type=value=>page.evaluate(v=>{const t=document.querySelector('[data-owner-prompts] textarea');t.focus();t.value=v;t.dispatchEvent(new Event('input',{bubbles:true}));},value);
 const readyToSend=()=>page.waitForFunction(()=>{const b=document.querySelector('[data-send-prompt]');return b&&!b.disabled;});
 await readyToSend();

 // A draft survives a reload and is kept until a send is accepted.
 await type('first instruction');
 await page.reload();await login();
 assert.equal(await page.$eval(draftBox,e=>e.value),'first instruction','draft survives reload');

 // Busy run: the prompt queues, the draft clears only now, nothing is sent.
 await readyToSend();await activate(page,'[data-send-prompt]');
 await page.waitForSelector('[data-owner-prompt][data-owner-prompt-state="queued"]');
 assert.equal(await page.$eval(draftBox,e=>e.value),'','draft cleared on submit');
 assert.equal(await page.evaluate(()=>localStorage.getItem('drover.draft:run-a')),null);
 assert.deepEqual(sent(),[]);
 assert.match(await text('[data-owner-prompt]'),/first instruction/,'run detail shows the body');
 assert.match(await text('[data-owner-prompt]'),/Queued/);

 // A native approval holds the queue and disables the send control with its reason.
 snapshot('blocked');
 await page.waitForFunction(()=>document.querySelector('[data-send-prompt]')?.disabled&&/native approval/i.test(document.querySelector('[data-send-reason]')?.textContent));
 await type('typed while blocked');
 const refused=await page.evaluate(async()=>{const before=document.querySelector('[data-owner-prompts] textarea').value;await sendOwnerPrompt('run-a',before);await new Promise(r=>setTimeout(r,500));return {before,after:document.querySelector('[data-owner-prompts] textarea').value,banner:document.getElementById('banner').textContent};});
 assert.equal(refused.after,'typed while blocked','refusal keeps the draft');
 assert.match(refused.banner,/Prompt refused/);
 assert.match(refused.banner,/native approval/i);
 assert.equal((await states()).length,1,'a refused send creates no record');
 assert.deepEqual(sent(),[],'nothing is sent into an approval');

 // Idle: the head is sent exactly once; the pane showing a turn is the only delivery evidence.
 snapshot('idle');
 await page.waitForSelector('[data-owner-prompt][data-owner-prompt-state="submitted"]',{timeout:20000});
 assert.equal(sent().length,1);assert.match(sent()[0],/first instruction/);
 snapshot('working');
 await page.waitForSelector('[data-owner-prompt][data-owner-prompt-state="delivered"]',{timeout:20000});
 assert.equal(sent().length,1,'delivered evidence never resends');

 // Queue, then drop one while it is still queued; a dropped prompt is never sent.
 await readyToSend();await activate(page,'[data-send-prompt]');
 await page.waitForSelector('[data-owner-prompt][data-owner-prompt-state="queued"]');
 await activate(page,'[data-drop-prompt]');
 await page.waitForFunction(()=>!document.querySelector('[data-owner-prompt][data-owner-prompt-state="queued"]')&&document.querySelector('[data-owner-prompt][data-owner-prompt-state="dropped"]'));
 await type('');

 // Edit a queued prompt: same request ID and place, shown as edited, held briefly, sent once with the new text.
 snapshot('working');
 await type('edit me');await readyToSend();await activate(page,'[data-send-prompt]');
 await page.waitForSelector('[data-owner-prompt][data-owner-prompt-state="queued"]');
 await type('');
 const requestId=await page.$eval('[data-owner-prompt]',e=>e.dataset.ownerPrompt);
 assert.equal(await page.$('[data-prompt-edited]'),null,'a prompt never edited is not marked');
 await activate(page,'[data-edit-prompt]');
 await page.waitForSelector('[data-save-prompt-edit]');
 await page.evaluate(()=>{const t=document.querySelector('[data-owner-prompt] textarea');t.focus();t.value='edited instruction';t.dispatchEvent(new Event('input',{bubbles:true}));});
 await page.evaluate(()=>{const t=document.querySelector('[data-owner-prompt] textarea');t.focus();t.setSelectionRange(6,6);});
 await pause(3500);
 assert.deepEqual(await page.evaluate(()=>{const t=document.querySelector('[data-owner-prompt] textarea');return {value:t.value,focused:document.activeElement===t,caret:t.selectionStart};}),{value:'edited instruction',focused:true,caret:6},'an open edit keeps its text, focus and caret across polls');
 await activate(page,'[data-save-prompt-edit]');
 await page.waitForSelector('[data-prompt-edited]');
 assert.equal(await page.$('[data-save-prompt-edit]'),null);
 assert.match(await text('[data-owner-prompt]'),/edited instruction/);
 assert.equal(await page.$eval('[data-owner-prompt]',e=>e.dataset.ownerPrompt),requestId,'same request ID');
 // Cancel leaves the stored text alone.
 await activate(page,'[data-edit-prompt]');
 await page.evaluate(()=>{const t=document.querySelector('[data-owner-prompt] textarea');t.value='never saved';t.dispatchEvent(new Event('input',{bubbles:true}));});
 await activate(page,'[data-cancel-prompt-edit]');
 assert.match(await text('[data-owner-prompt]'),/edited instruction/);
 const before=sent().length;
 snapshot('idle');
 await page.waitForSelector('[data-owner-prompt][data-owner-prompt-state="submitted"]',{timeout:20000});
 assert.equal(sent().length,before+1);assert.match(sent().at(-1),/edited instruction/);assert(!sent().at(-1).includes('edit me'));
 // The send claimed it first: the edit is refused with "Already sending"/not-queued and the text is unchanged.
 const late=await page.evaluate(async()=>{const id=document.querySelector('[data-owner-prompt]').dataset.ownerPrompt;const r=await fetch('/api/runs/run-a/owner-prompts/'+encodeURIComponent(id)+'/edit',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({content:'too late'})});return {ok:r.ok,body:await r.text()};});
 assert.equal(late.ok,false);assert.match(late.body,/Already sent|Already sending/);
 assert.equal(sent().length,before+1,'a refused edit sends nothing');
 snapshot('working');
 await page.waitForSelector('[data-owner-prompt][data-owner-prompt-state="delivered"]',{timeout:20000});
 await pause(4500);

 // An open editor never freezes the list, and never loses its text, focus or caret.
 snapshot('working');
 const apiPost=(path,body)=>page.evaluate(async(path,body)=>{const r=await fetch('/api/runs/run-a/owner-prompts'+path,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)});return {ok:r.ok,body:await r.text()};},path,body);
 const card=(id,st)=>`[data-owner-prompt="${id}"]${st?`[data-owner-prompt-state="${st}"]`:''}`;
 for(const id of ['ed-a','ed-b'])assert.equal((await apiPost('',{request_id:id,content:'body '+id})).ok,true);
 await page.waitForSelector(card('ed-a','queued'));await page.waitForSelector(card('ed-b','queued'));
 const openEditor=async id=>{await clickStable(page,`[data-edit-prompt][data-request="${id}"]`);await page.waitForSelector(`${card(id)} textarea`);await page.evaluate(sel=>{const t=document.querySelector(sel);t.focus();t.value='typing in '+t.closest('[data-owner-prompt]').dataset.ownerPrompt;t.dispatchEvent(new Event('input',{bubbles:true}));t.setSelectionRange(4,4);},`${card(id)} textarea`);};
 const editorState=id=>page.evaluate(sel=>{const t=document.querySelector(sel);return t&&{value:t.value,focused:document.activeElement===t,caret:t.selectionStart};},`${card(id)} textarea`);
 // (a) Another prompt changes state while an editor is open: the list updates around it.
 await openEditor('ed-a');
 assert.equal((await apiPost('/ed-b/drop',{})).ok,true);
 await page.waitForSelector(card('ed-b','dropped'),{timeout:15000});
 assert.deepEqual(await editorState('ed-a'),{value:'typing in ed-a',focused:true,caret:4},'the open editor keeps text, focus and caret while the list refreshes');
 // (b) Drop with the editor open clears it and the list keeps refreshing.
 await clickStable(page,'[data-drop-prompt][data-request="ed-a"]');
 await page.waitForSelector(card('ed-a','dropped'));
 assert.equal(await page.evaluate(()=>promptEditing.size),0,'dropping clears the open edit');
 assert.equal((await apiPost('',{request_id:'ed-c',content:'body ed-c'})).ok,true);
 await page.waitForSelector(card('ed-c','queued'),{timeout:15000});
 // (c) The dispatcher claims the head while its editor is open: real state and a note, text kept.
 await openEditor('ed-c');
 snapshot('idle');
 await page.waitForSelector(card('ed-c','submitted'),{timeout:20000});
 await page.waitForSelector(`${card('ed-c')} [data-edit-lost]`);
 assert.match(await text(`${card('ed-c')} [data-edit-lost]`),/already sent; your edit was not applied/i);
 assert.equal(await page.$eval(`${card('ed-c')} textarea`,e=>e.value),'typing in ed-c','the draft text stays visible');
 assert.equal(await page.$(`${card('ed-c')} [data-save-prompt-edit]`),null,'no live Save on a prompt that is no longer queued');
 snapshot('working');
 await page.waitForSelector(card('ed-c','delivered'),{timeout:20000});
 // The old 4.5 s pause waited for the page to pick up the post-delivery state before a new draft; the next `readyToSend()` waits for exactly that (the Send button enabled by the hub's own gate).

 // Text typed while a send is in flight is a new draft and survives the send.
 await readyToSend();
 const typedDuring=await page.evaluate(async()=>{const box=()=>document.querySelector('[data-owner-prompts] textarea');box().value='sent text';box().dispatchEvent(new Event('input',{bubbles:true}));const pending=sendOwnerPrompt('run-a','sent text');box().value='typed meanwhile';box().dispatchEvent(new Event('input',{bubbles:true}));await pending;await new Promise(r=>setTimeout(r,300));return {box:box().value,stored:localStorage.getItem('drover.draft:run-a')};});
 assert.deepEqual(typedDuring,{box:'typed meanwhile',stored:'typed meanwhile'});
 await page.waitForSelector('[data-owner-prompt][data-owner-prompt-state="queued"]');
 await activate(page,'[data-drop-prompt]');
 await page.waitForFunction(()=>!document.querySelector('[data-owner-prompt][data-owner-prompt-state="queued"]'));
 await type('');

 // A lost acknowledgment leaves an unknown prompt that is never retried and blocks later sends.
 writeFileSync(fail,'');
 await type('risky instruction');
 await readyToSend();await activate(page,'[data-send-prompt]');
 await page.waitForSelector('[data-owner-prompt][data-owner-prompt-state="queued"]');
 snapshot('idle');
 await page.waitForSelector('[data-owner-prompt][data-owner-prompt-state="unknown"]',{timeout:20000});
 const unknownSummary=(await page.evaluate(()=>fetch('/api/runs/run-a/summary/v1').then(r=>r.json()))).run;
 assert.equal(unknownSummary.owner_prompt_unknown.length,1,'summary names the unknown prompt (no body)');
 await page.waitForFunction(()=>allNeeds().some(n=>n.id==='t:run-a'),{},{timeout:20000});
 const attempts=sent().length;
 await pause(6500);assert.equal(sent().length,attempts,'an unknown prompt is never retried');
 await page.waitForFunction(()=>document.querySelector('[data-send-prompt]')?.disabled&&/uncertain input/i.test(document.querySelector('[data-send-reason]')?.textContent));
 assert.match(await page.$eval('[data-owner-prompt-state="unknown"]',e=>e.textContent),/Delivery unknown/);
 // Copy to draft returns the text to the owner without sending it.
 await activate(page,'[data-copy-prompt]');
 await page.waitForFunction(()=>document.querySelector('[data-owner-prompts] textarea').value==='risky instruction');
 assert.equal(sent().length,attempts);
 // Dismissing keeps the record, never sends it, and re-enables the control.
 await activate(page,'[data-drop-prompt][data-dismiss]');
 await readyToSend();
 assert.match(await page.$eval('[data-owner-prompts]',e=>e.textContent),/dismissed/);
 assert.equal(sent().length,attempts,'dismissal sends nothing');

 // Another run's message is labelled as such, cannot be edited, and the owner can drop it.
 snapshot('working');
 const message=await rpc({op:'send_message',run_id:'run-b',to_run:'run-a',request_id:'m1',text:'agent body'});
 assert.equal(message.message?.state,'queued',JSON.stringify(message));
 const messageCard='[data-owner-prompt^="agent_"]';
 await page.waitForSelector(messageCard+'[data-owner-prompt-state="queued"]');
 assert.match(await page.$eval(messageCard,e=>e.textContent),/message from agent run[\s\S]*> agent body/);
 assert.equal(await page.$(messageCard+' [data-edit-prompt]'),null,'a message is not editable');
 await activate(page,messageCard+' [data-drop-prompt]');
 await page.waitForSelector(messageCard+'[data-owner-prompt-state="dropped"]');
 assert.equal(sent().length,attempts,'a dropped message is never sent');
 await page.evaluate(()=>go('run:run-b'));
 await page.waitForSelector('[data-sent-message]');
 assert.match(await page.$eval('[data-sent-message]',e=>e.textContent),/Dropped[\s\S]*agent body/);

 // Bodies appear in run detail only, never in the compact summary list.
 const summary=JSON.stringify(await page.evaluate(()=>fetch('/api/run-summaries/v1').then(r=>r.json())));
 assert(!summary.includes('risky instruction')&&!summary.includes('first instruction')&&!summary.includes('agent body'),'summaries never carry prompt bodies');
 const ledger=readFileSync(ledgerFile(state),'utf8');
 assert(ledger.includes('owner_prompt')&&!ledger.includes('risky instruction')&&!ledger.includes('first instruction'),'ledger records transitions and hashes, never bodies');

 assert.deepEqual(errors,[]);assert.deepEqual(pageErrors,[]);
 console.log(JSON.stringify({result:'passed',proof:'synthetic',browser:await browser.version(),checks:['draft survives reload','queue on busy run','draft cleared only on accepted send','native approval disables send with reason and keeps the draft','verified idle sends once','turn start is delivered evidence','open edit keeps focus and caret across polls','drop queued prompt','edit queued prompt keeps request ID, shows edited, sends new text once; late edit refused','unknown never retried; copy to draft; dismiss','agent message labelled, droppable, listed for its sender','no bodies in summaries or ledger']}));
} finally {await browser?.close();await stop();rmSync(dir,{recursive:true,force:true});}
