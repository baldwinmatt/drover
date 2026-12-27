import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// The read-only pane view: a real Chrome and hub over a synthetic Herdr screen.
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
const dir=tempDir('d26-screen-'),screen=join(dir,'screen'),log=join(dir,'calls');
const port=await freePort();
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const E='\x1b[',wide='w'.repeat(160);
writeFileSync(screen,`${E}0m${E}31mred${E}0m ${E}1m${E}38;2;1;2;3mrgb${E}0m ${E}7mpicked${E}0m <img src=x onerror=alert(1)> \x1b]8;;http://x\x1b\\link\n\n${wide}\n`);
const run=(id,pane,terminal,extra={})=>({id,workstream_id:'w',cli:'claude',cwd:dir,status:'running',detail:'Fixture',herdr_session:'demo',pane_id:pane,terminal_id:terminal,agent_session:'sess-1',created_ms:1,...extra});
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Panes'}],workstreams:[{id:'w',project_id:'p',name:'View'}],runs:[run('live','w1:p1','term_a'),run('replaced','w1:p2','term_b'),run('remote','w1:p1','term_a',{host:'elsewhere'})]}));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,FAKE_HERDR_SCREEN:screen,FAKE_HERDR_LOG:log}});
 const base=`http://127.0.0.1:${port}`;
 for(let i=0;;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(base+'/api/session')).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 assert.equal((await fetch(base+'/api/runs/live/screen')).status,401,'the screen needs a session');
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage(),errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));page.on('dialog',d=>{errors.push('dialog '+d.message());d.dismiss();});
 await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
 await page.goto(base);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());await page.waitForSelector('#project-name');
 const read=id=>page.evaluate(async id=>{const r=await fetch('/api/runs/'+id+'/screen');return {status:r.status,cache:r.headers.get('cache-control'),...await r.json()};},id);
 const live=await read('live');assert.equal(live.status,200);assert.equal(live.cache,'no-store');assert(live.screen.includes('picked'));
 for(const [id,reason] of [['replaced','no longer runs this agent CLI'],['remote','remote pane']]) {const refused=await read(id);assert.equal(refused.status,400);assert(refused.error.includes(reason),refused.error);assert.equal(refused.screen,undefined);}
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
 console.log('pane view browser test passed: verified-only reads, escaped colour rendering, phone width, live update and stop');
}finally{await browser?.close();if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}rmSync(dir,{recursive:true,force:true,maxRetries:10,retryDelay:100});}
