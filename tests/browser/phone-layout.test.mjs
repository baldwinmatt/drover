// Phone layout (real hub + Chrome, mobile emulation): Needs you, answering, acknowledging, launching, and on
// every page no sideways scroll, no overlapping controls, 44px tap targets and a keyboard that hides nothing.
import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import {loginWhenReady} from './login.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import puppeteer from 'puppeteer-core';
import assert from 'node:assert/strict';
import {existsSync,mkdirSync,writeFileSync,readFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {authTokenPath,stateFile} from './tiers.mjs';
import {freePort,tempDir} from './fixture.mjs';
import {focus} from './actions.mjs';

const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=tempDir('drover-phone-'),state=join(dir,'state'),checkout=join(dir,'a-checkout-with-a-rather-long-unbroken-directory-name');
for(const path of [state,checkout,join(checkout,'issues')])mkdirSync(path);
writeFileSync(join(checkout,'map.md'),'# Orchard delivery\n');
writeFileSync(join(checkout,'issues/01-ready.md'),'# Choose the irrigation schedule for the northern terraces\nType: build\nStatus: open\n');
writeFileSync(join(checkout,'issues/02-blocked.md'),'# Verify pumps\nType: build\nStatus: open\nBlocked by: 01\n');
const run=(id,workstream_id,extra={})=>({id,workstream_id,cli:'claude',cwd:checkout,status:'running',detail:'Synthetic retained run',herdr_session:'demo',pane_id:null,terminal_id:null,created_ms:1,...extra});
const questions=[
 {id:'q-batch-1',run_id:'run-a',batch_id:'batch',text:'Should the nightly irrigation job retry a failed valve command, or stop and wait for the pump logs?',choices:['Retry twice then stop','Stop immediately and notify'],recommendation:'Retry twice then stop',status:'waiting',asked_ms:1},
 {id:'q-batch-2',run_id:'run-a',batch_id:'batch',text:'Any notes for the rollout?',choices:[],status:'waiting',asked_ms:2},
 {id:'q-single',run_id:'run-b',text:'Which database should the harvest ledger use?',choices:['SQLite','Postgres'],status:'waiting',asked_ms:3}];
writeFileSync(stateFile(state),JSON.stringify({
 projects:[{id:'pa',name:'Orchard irrigation controller',slug:'orchard',priority:'now',default_host:'local',checkouts:{local:checkout}},{id:'pb',name:'Harvest ledger',slug:'ledger',priority:'next'}],
 workstreams:[{id:'wa',project_id:'pa',name:'Valve scheduling and retries',slug:'valves',priority:'now'},{id:'wb',project_id:'pb',name:'Research',slug:'research',priority:'now'}],
 runs:[run('run-a','wa',{reported_status:'Doing: rewriting the retry loop in src/valves/scheduler.rs'}),run('run-b','wb',{cli:'codex'}),run('run-done','wa',{completed_ms:5,completion_outcome:'succeeded'}),run('run-failed','wa',{status:'failed',detail:'agent start failed: string/with/an/unbroken/path/that/must/wrap/rather/than/push/the/page/sideways.log'})],
 questions,
 question_batches:[{id:'batch',run_id:'run-a',request_id:'phone-batch',input:questions.slice(0,2).map(q=>({text:q.text,choices:q.choices,recommendation:q.recommendation??null})),question_ids:['q-batch-1','q-batch-2'],version:1,submissions:[]}]
}));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));assert(chrome,'no Chrome found');
const port=await freePort(),origin=`http://127.0.0.1:${port}`,evidence=process.env.DROVER_EVIDENCE_DIR,errors=[];
if(evidence)mkdirSync(evidence,{recursive:true});
let lifecycle,browser,page,complete=false;
const settled=()=>page.waitForFunction(()=>refreshing===0);
const open=async selection=>{await page.evaluate(s=>go(s),selection);await settled();};
const tap=async selector=>{await page.waitForSelector(selector,{visible:true});await page.$eval(selector,e=>e.scrollIntoView({block:'center'}));await page.tap(selector);await settled();};

// What is wrong with the page as drawn, as readable strings.
const layoutProblems=()=>page.evaluate(()=>{
 const shown=e=>e.checkVisibility({visibilityProperty:true})&&e.getClientRects().length>0;
 const name=e=>`${e.tagName.toLowerCase()}.${e.className} "${(e.textContent||e.placeholder||e.getAttribute('aria-label')||'').trim().slice(0,40)}"`;
 const problems=[],width=document.documentElement.clientWidth;
 if(document.documentElement.scrollWidth>width)problems.push(`page scrolls sideways: ${document.documentElement.scrollWidth}px`);
 // The dependency graph and a terminal screen are two-dimensional and scroll on their own.
 for(const e of document.querySelectorAll('body *')) if(shown(e)&&!e.closest('.map-graph-scroll,.screen,input,select,textarea')&&getComputedStyle(e).textOverflow!=='ellipsis') {
  const overflow=getComputedStyle(e).overflowX;
  if(['auto','scroll'].includes(overflow)&&e.scrollWidth>e.clientWidth+1)problems.push(`scrolls sideways: ${name(e)}`);
  if(e.getBoundingClientRect().right>width+1)problems.push(`off the right edge: ${name(e)}`);
 }
 const controls=[...document.querySelectorAll('button,a[href],a.lnk,input,select,textarea,summary,[role=button],[role=treeitem]')].filter(e=>shown(e)&&!e.closest('.map-graph-scroll'));
 for(const e of controls) {
  // A link inside running text is not a button.
  if(e.matches('a')&&e.closest('p,dd,li,small'))continue;
  const target=e.matches('[type=checkbox],[type=radio]')?e.closest('label')??e:e;
  const height=target.getBoundingClientRect().height;
  if(height<43.5)problems.push(`${Math.round(height)}px tall: ${name(e)}`);
  if(e.matches('input:not([type=checkbox]):not([type=radio]),select,textarea')&&parseFloat(getComputedStyle(e).fontSize)<16)problems.push(`iOS zooms on focus: ${name(e)}`);
 }
 // The sticky filter covers rows scrolled under it by design.
 const boxes=controls.filter(e=>!e.closest('.filter')).map(e=>[e,[...e.getClientRects()]]);
 for(let i=0;i<boxes.length;i++)for(let j=i+1;j<boxes.length;j++) {
  const [a,as]=boxes[i],[b,bs]=boxes[j];
  if(a.contains(b)||b.contains(a))continue;
  if(as.some(x=>bs.some(y=>Math.min(x.right,y.right)-Math.max(x.left,y.left)>1&&Math.min(x.bottom,y.bottom)-Math.max(x.top,y.top)>1)))problems.push(`overlap: ${name(a)} / ${name(b)}`);
 }
 return problems;
});
const check=async label=>{
 if(evidence)await page.screenshot({path:join(evidence,label+'.png'),fullPage:true});
 assert.deepEqual(await layoutProblems(),[],label);
 // Forms behind a disclosure have to fit too.
 await page.evaluate(()=>{for(const e of document.querySelectorAll('#detail details:not(.run-menu)'))e.open=true;});
 assert.deepEqual(await layoutProblems(),[],label+' with every section open');
};
// iOS lays the keyboard over the page and shrinks only the visual viewport; headless Chrome has no keyboard to raise.
const keyboard=height=>page.evaluate(height=>{
 if(height)Object.defineProperty(visualViewport,'height',{configurable:true,get:()=>height});else delete visualViewport.height;
 visualViewport.dispatchEvent(new Event('resize'));
},height);
const aboveKeyboard=async(field,send)=>{
 await page.$eval(field,e=>e.scrollIntoView({block:'end'}));await focus(page,field);await keyboard(420);
 await page.waitForFunction((field,send)=>{const top=document.querySelector(field).getBoundingClientRect().top,bottom=document.querySelector(send).getBoundingClientRect().bottom;return top>=0&&bottom<=420;},{timeout:5000},field,send)
  .catch(()=>assert.fail(`the keyboard hides ${field} or ${send}`));
 await page.evaluate(()=>document.activeElement.blur());await keyboard(0);
};

try {
 lifecycle=await startSyntheticHub({binary:join(root,'target/debug/drover'),stateDir:state,fixtureRoot:dir,listen:`127.0.0.1:${port}`});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(origin+'/api/session')).ok)break;}catch{}assert(i<100&&lifecycle.child.exitCode===null,'synthetic hub startup');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(10000);
 page.on('pageerror',error=>errors.push(String(error.stack??error)));
 const viewport=width=>page.setViewport({width,height:800,isMobile:true,hasTouch:true});
 await viewport(360);
 await page.goto(origin);await page.waitForSelector('#token',{visible:true});await check('login');
 await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());
 await page.waitForFunction(()=>D.projects.length&&refreshing===0);
 // Rows age by the second; with the poll stopped, every redraw below is the test's own.
 await page.evaluate(()=>clearInterval(timer));
 const map=await page.evaluate(async()=>{const value=await post('/projects/pa/maps',{host:'local',path:'map.md',workstream_id:'wa'});await refresh(true);return value.map.id;});

 for(const width of [360,430]) {
  await viewport(width);
  await page.evaluate(()=>{sel='';m='list';render();});
  assert.equal(await page.$$eval('#workspace-attention .qrow',rows=>rows.filter(r=>r.checkVisibility()).length),await page.evaluate(()=>queue().length),'the home screen lists every Needs you item');
  await check(`${width}-home`);
  for(const [label,selection] of [['attention','attention:'],['batch','q:q-batch-1'],['question','q:q-single'],['finished','fin:run-done'],['run','run:run-a'],['failed-run','run:run-failed'],['workstream','ws:wa'],['project','proj:pa'],['runs','runs:'],['outcomes','outcomes:'],['settings','settings:hub'],['host','host:local'],['new-project','new-project:'],['map','map:'+map]]) {
   await open(selection);
   await check(`${width}-${label}`);
  }
 }

 await viewport(390);
 await open('q:q-single');
 await aboveKeyboard('[data-answer-form="q-single"] input','[data-answer-form="q-single"] button');
 await open('fin:run-done');await page.waitForSelector('[data-owner-prompt-form] textarea');
 await aboveKeyboard('[data-owner-prompt-form] textarea','[data-send-prompt]');

 // A redraw while the keyboard is up leaves the page where the owner scrolled it.
 await open('fin:run-done');await focus(page,'[data-owner-prompt-form] textarea');await keyboard(420);
 const scrolled=await page.evaluate(()=>{scrollTo(0,0);render();return scrollY;});
 assert.equal(scrolled,0,'a redraw scrolled back to the focused field');
 await page.evaluate(()=>document.activeElement.blur());await keyboard(0);

 // A refusal is readable from the bottom of a long page.
 await open('run:run-a');
 const noticeTop=await page.evaluate(()=>{scrollTo(0,document.documentElement.scrollHeight);banner('Launch refused: synthetic');return $('banner').getBoundingClientRect().top;});
 assert(noticeTop>=0&&noticeTop<400,`the notice is off screen at ${noticeTop}px`);
 await page.evaluate(()=>banner(''));

 // An item arriving in Needs you leaves the row being read where it was.
 await page.evaluate(()=>{sel='';m='list';render();});
 const moved=await page.evaluate(()=>{
  const row=()=>document.querySelector('#workspace-attention [data-sel="q:q-single"]');
  scrollTo(0,0);row().scrollIntoView({block:'start'});const before=row().getBoundingClientRect().top;
  D.runs.push({...D.runs.find(r=>r.id==='run-done'),id:'run-late',completed_ms:6,attention_since_ms:Date.now(),reported_ms:Date.now()});render();
  const after=row().getBoundingClientRect().top;D.runs.pop();render();return after-before;
 });
 assert(Math.abs(moved)<2,`the row being read moved ${moved}px`);

 // From the home screen: open an item, answer it, acknowledge another, then launch an agent.
 await page.evaluate(()=>{sel='';m='list';render();});
 await tap('#workspace-attention .qrow[data-sel="q:q-single"] .l1');
 await tap('#detail [data-answer="q-single"][data-v="SQLite"]');
 await page.waitForFunction(()=>D.questions.find(q=>q.id==='q-single').status!=='waiting');
 await tap('[data-back]');
 await tap('#workspace-attention [data-ack-need="t:run-done"]');
 await page.waitForFunction(()=>!document.querySelector('#workspace-attention [data-sel="t:run-done"]'));
 await tap('#rail .phone-workstream[data-sel="ws:wa"]');
 await tap('#detail [data-scroll-section="workstream-launch"]');
 await check('launch-form');
 await tap('form[data-launch="wa"] button');
 await page.waitForFunction(()=>sel.startsWith('run:')&&!['run:run-a','run:run-done','run:run-failed'].includes(sel),{timeout:20000});
 await check('launched-run');
 assert.deepEqual(errors,[]);
 complete=true;console.log(JSON.stringify({ok:true}));
} finally {
 await browser?.close();await lifecycle?.stop();
 if(complete)rmSync(dir,{recursive:true,force:true});else console.error('fixture retained at '+dir);
}
