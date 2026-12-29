import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// The pane view and typing into it: a real Chrome and hub over a synthetic Herdr screen.
import puppeteer from 'puppeteer-core';
import {activate} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
import {freePort,herdrSends,tempDir} from './fixture.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=tempDir('d26-screen-'),screen=join(dir,'screen'),log=join(dir,'calls'),panes=join(dir,'panes'),suspended=join(dir,'suspended');
const snapshot=session=>writeFileSync(panes,JSON.stringify({result:{snapshot:{panes:[{pane_id:'w1:p1',terminal_id:'term_a',workspace_id:'w1',tab_id:'w1:t1',focused:true,agent_status:'blocked'},{pane_id:'w1:p2',terminal_id:'term_b',workspace_id:'w1',tab_id:'w1:t1',focused:false,agent_status:'idle'},{pane_id:'w1:p3',terminal_id:'term_c',workspace_id:'w1',tab_id:'w1:t1',focused:false,agent_status:'idle'}],agents:[{pane_id:'w1:p1',agent:'claude',agent_session:{kind:'id',value:session}},{pane_id:'w1:p2',agent:'codex'}]}}}));
snapshot('sess-1');
const port=await freePort();
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const E='\x1b[',wide='w'.repeat(160);
writeFileSync(screen,`${E}0m${E}31mred${E}0m ${E}1m${E}38;2;1;2;3mrgb${E}0m ${E}7mpicked${E}0m <img src=x onerror=alert(1)> \x1b]8;;http://x\x1b\\link\n\n${wide}\n`);
const run=(id,pane,terminal,extra={})=>({id,workstream_id:'w',cli:'claude',cwd:dir,status:'running',detail:'Fixture',herdr_session:'demo',pane_id:pane,terminal_id:terminal,agent_session:'sess-1',created_ms:1,...extra});
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Panes'}],workstreams:[{id:'w',project_id:'p',name:'View'}],runs:[run('live','w1:p1','term_a'),run('replaced','w1:p2','term_b'),run('exited','w1:p3','term_c'),run('remote','w1:p1','term_a',{host:'elsewhere'}),run('unpinned','w1:p1','term_a',{agent_session:undefined})]}));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_SCREEN:screen,FAKE_HERDR_LOG:log,FAKE_HERDR_PANES:panes,FAKE_HERDR_SUSPENDED:suspended}});
 const base=`http://127.0.0.1:${port}`;
 for(let i=0;;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(base+'/api/session')).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 assert.equal((await fetch(base+'/api/runs/live/screen')).status,401,'the screen needs a session');
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage(),errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));page.on('dialog',d=>{errors.push('dialog '+d.message());d.dismiss();});
 await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
 await page.goto(base);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());await page.waitForSelector('#project-name');
 const read=id=>page.evaluate(async id=>{const r=await fetch('/api/runs/'+id+'/screen');return {status:r.status,cache:r.headers.get('cache-control'),...await r.json()};},id);
 const live=await read('live');assert.equal(live.status,200);assert.equal(live.cache,'no-store');assert(live.screen.includes('picked'));
 // The hub records an exit only after two spaced snapshots lack the CLI. Until then the refusal reads like 'replaced'.
 await page.waitForFunction(async()=>(await (await fetch('/api/runs/exited/screen')).json()).error?.includes('the recorded CLI exited'),{polling:250});
 for(const [id,reason] of [['replaced','no longer runs this agent CLI'],['exited','the recorded CLI exited'],['remote','unknown host']]) {const refused=await read(id);assert.equal(refused.status,400);assert(refused.error.includes(reason),refused.error);assert.equal(refused.screen,undefined);}
 const reads=()=>existsSync(log)?readFileSync(log,'utf8').split('\n').filter(l=>l.includes('pane read')).length:0;
 assert.equal(reads(),1,'only the verified run reaches Herdr');

 await page.evaluate(()=>go('run:replaced'));await page.waitForSelector('#detail [data-verification]');assert.equal(await page.$('[data-show-screen]'),null);
 await page.evaluate(()=>go('run:live'));await activate(page,'[data-show-screen="live"]');await page.waitForSelector('#detail .screen');
 const shown=await page.$eval('#detail .screen',e=>({text:e.textContent,images:e.querySelectorAll('img').length,red:[...e.querySelectorAll('span')].find(s=>s.textContent==='red').style.color,rgb:[...e.querySelectorAll('span')].find(s=>s.textContent==='rgb').style.color,scrolls:e.scrollWidth>e.clientWidth,page:document.documentElement.scrollWidth<=innerWidth}));
 assert(shown.text.includes('<img src=x onerror=alert(1)> link\n\n'+wide),shown.text);assert.equal(shown.images,0);assert.equal(shown.red,'rgb(224, 108, 117)');assert.equal(shown.rgb,'rgb(1, 2, 3)');
 assert(shown.scrolls,'a wide pane scrolls sideways on a phone');assert(shown.page,'the page itself does not scroll sideways');

 // A redraw of the whole page keeps the sideways position; a new screen appears by itself.
 await page.$eval('#detail .screen',e=>{e.scrollLeft=200;});await page.evaluate(()=>render());assert.equal(await page.$eval('#detail .screen',e=>e.scrollLeft),200);
 writeFileSync(screen,`${wide}\nsecond screen\n`);await page.waitForFunction(()=>document.querySelector('#detail .screen')?.textContent.includes('second screen'));
 assert.equal(await page.$eval('#detail .screen',e=>e.scrollLeft),200);

 // While text is selected the screen holds still; focus survives an update.
 await page.$eval('#detail .screen',e=>{e.focus();getSelection().selectAllChildren(e);});
 writeFileSync(screen,`${wide}\nthird screen\n`);await pause(2500);
 await page.evaluate(()=>render());
 assert(await page.evaluate(()=>getSelection().toString().includes('second screen')),'a selection holds the text across updates and redraws');
 await page.evaluate(()=>getSelection().removeAllRanges());await page.waitForFunction(()=>document.querySelector('#detail .screen')?.textContent.includes('third screen'));
 assert(await page.evaluate(()=>document.activeElement?.matches('#detail .screen')),'focus stays on the screen');

 await activate(page,'[data-back]');await pause(1500);const behind=reads();await pause(1500);assert.equal(reads(),behind,'a screen behind the phone list is not read');
 await page.evaluate(()=>{m='detail';render();});

 await activate(page,'[data-fit-screen]');await page.waitForSelector('#detail .screen.fit');
 assert(await page.$eval('#detail .screen',e=>e.scrollWidth<=e.clientWidth+1),'fit width shows every column');

 await page.evaluate(()=>go('ws:w'));await pause(1500);const stopped=reads();await pause(1500);assert.equal(reads(),stopped,'leaving the run stops the reads');
 await page.evaluate(()=>go('run:live'));await page.waitForSelector('[data-show-screen]');assert.equal(await page.$('#detail .screen'),null);
 await activate(page,'[data-show-screen="live"]');await page.waitForSelector('#detail .screen');await activate(page,'[data-hide-screen]');assert.equal(await page.$('#detail .screen'),null);
 assert.deepEqual(errors,[]);

 // Input reaches only the verified pane, under the identity the screen was read with.
 const sends=()=>herdrSends(log);
 const sent=async expected=>{for(let i=0;sends().length<expected.length&&i<100;i++)await pause(100);assert.deepEqual(sends(),expected);writeFileSync(log,'\n');};
 const input=(id,body)=>page.evaluate(async(id,body)=>{const r=await fetch('/api/runs/'+id+'/input',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)});return {status:r.status,...await r.json().catch(()=>({}))};},id,body);
 writeFileSync(log,'\n');
 const {identity}=await read('live');
 assert.equal((await fetch(base+'/api/runs/live/input',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({identity,text:'x'})})).status,401,'typing needs a session');
 assert.equal((await input('live',{identity,text:'--help',keys:['enter']})).status,200);
 await sent(['pane send-text w1:p1 -','pane send-text w1:p1 -help','agent send-keys w1:p1 enter']);
 for(const [id,body,reason] of [['live',{identity:'stale',text:'x'},'pane or conversation changed'],['replaced',{identity,text:'x'},'no longer runs this agent CLI'],['exited',{identity,text:'x'},'agent exited'],['remote',{identity,text:'x'},'unknown host'],['live',{identity,text:'x'.repeat(20000)},'too much input']]) {const refused=await input(id,body);assert.equal(refused.status,400);assert(refused.error.includes(reason),refused.error);}
 await sent([]);
 writeFileSync(suspended,'');
 const backgrounded=await input('live',{identity,text:'rm -r .',keys:['enter']});assert(backgrounded.error.includes('not in the pane\'s foreground'),backgrounded.error);await sent([]);rmSync(suspended);
 assert.equal((await input('live',{identity,text:'--session=x'})).status,200);await sent(['pane send-text w1:p1 -','pane send-text w1:p1 -session=x']);

 await page.setViewport({width:1200,height:900});
 // Leaving isMobile reloads the page. Until its first full read the page disables its buttons, and a click on one is lost.
 await page.waitForFunction(()=>mutationsAvailable());
 await page.evaluate(()=>go('run:live'));await page.waitForSelector('[data-show-screen="live"]');await activate(page,'[data-show-screen="live"]');await page.waitForSelector('[data-start-input]');
 assert.equal(await page.$('[data-screen-form]'),null,'input starts off');
 await activate(page,'[data-start-input]');await page.waitForSelector('[data-screen-form]');
 assert(await page.evaluate(()=>document.activeElement.matches('#detail .screen')),'turning input on focuses the screen');

 // Keys typed on the screen go to the pane, not to the page's shortcuts.
 for(const key of ['y','j','/','Enter','Escape','ArrowDown','Home'])await page.keyboard.press(key);
 await page.keyboard.down('Control');await page.keyboard.press('z');await page.keyboard.up('Control');
 await page.keyboard.down('Shift');await page.keyboard.press('Tab');await page.keyboard.up('Shift');
 await page.keyboard.down('Control');await page.keyboard.press('c');await page.keyboard.up('Control');
 for(let i=0;!sends().join().includes('ctrl+c')&&i<100;i++)await pause(100);
 const order=sends().map(line=>{const [,kind,value]=/^(pane send-text|agent send-keys) w1:p1 (.*)$/s.exec(line);return kind==='pane send-text'?value:value.split(' ').map(key=>'<'+key+'>').join('');}).join('');
 assert.equal(order,'yj/<enter><esc><down>\x1b[H<shift+tab><ctrl+c>');
 assert.equal(await page.evaluate(()=>sel),'run:live');
 assert(await page.evaluate(()=>document.activeElement.matches('#detail .screen')));
 writeFileSync(log,'\n');
 // A paste targets whatever was clicked, here a coloured span inside the screen.
 await page.$eval('#detail .screen',e=>{const data=new DataTransfer();data.setData('text/plain','one\r\ntwo\x1b[201~');(e.querySelector('span')??e).dispatchEvent(new ClipboardEvent('paste',{clipboardData:data,bubbles:true,cancelable:true}));});
 await sent(['pane send-text w1:p1 \x1b[200~one\ntwo[201~\x1b[201~']);
 await page.keyboard.down('Shift');await page.keyboard.press('Escape');await page.keyboard.up('Shift');
 assert(await page.evaluate(()=>!document.activeElement.matches('#detail .screen')),'Shift+Esc releases the keyboard');
 await sent([]);

 // The buttons and the text box.
 await activate(page,'[data-screen-key="up"]');await sent(['agent send-keys w1:p1 up']);
 await page.type('[data-screen-form] textarea','/status');await page.evaluate(()=>render());
 assert.equal(await page.$eval('[data-screen-form] textarea',e=>e.value),'/status','a redraw keeps the draft');
 await activate(page,'[data-screen-form] [value="text"]');await sent(['pane send-text w1:p1 \x1b[200~/status\x1b[201~']);
 assert.equal(await page.$eval('[data-screen-form] textarea',e=>e.value),'');
 await page.type('[data-screen-form] textarea','2');await page.keyboard.press('Enter');
 await sent(['pane send-text w1:p1 2','agent send-keys w1:p1 enter']);

 // Another conversation in the pane turns input off, and nothing more is sent.
 snapshot('sess-2');await page.waitForFunction(()=>!document.querySelector('[data-screen-form]'));
 assert(await page.$eval('#detail .pane-screen',e=>e.textContent.includes('Input is off')));
 // Keys still being typed do not drive the page.
 for(const key of ['y','j','Escape','Enter'])await page.keyboard.press(key);
 assert.equal(await page.evaluate(()=>sel),'run:live');assert.equal(await page.evaluate(()=>m),'detail');await sent([]);
 snapshot('sess-1');

 // A run that recorded no conversation still stops when the live one changes.
 await page.evaluate(()=>go('run:unpinned'));await page.waitForSelector('[data-show-screen="unpinned"]');await activate(page,'[data-show-screen="unpinned"]');await page.waitForSelector('[data-start-input]');await activate(page,'[data-start-input]');await page.waitForSelector('[data-screen-form]');
 snapshot('sess-2');await page.waitForFunction(()=>document.querySelector('#detail .pane-screen')?.textContent.includes('pane or conversation changed'));
 assert.equal(await page.$('[data-screen-form]'),null);assert(await page.$('[data-start-input]'),'input can be turned on again after review');
 assert.deepEqual(errors,[]);
 console.log('pane view browser test passed: verified-only reads and input, escaped colour rendering, phone width, live update, typing and stop');
}finally{await browser?.close();if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}rmSync(dir,{recursive:true,force:true,maxRetries:10,retryDelay:100});}
