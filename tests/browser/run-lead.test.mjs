import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// The run lead strip: one state, label and next line for each run shape, readable at 760px.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const dir=mkdtempSync(join(tmpdir(),'lead-'));
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Lead',priority:'now'}],workstreams:[{id:'w',project_id:'p',name:'Runs',priority:'now'}],runs:[],questions:[]}));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});

const verified={state:'verified',reason:'Pane matches',focusable:true,controls:[]};
const base={id:'r1',workstream_id:'w',cli:'claude',cwd:'/work/drover',host:'local',status:'running',detail:'Running',pane_id:'w1:p1',created_ms:1,verification:verified,reported_ms:Date.now()-120000};
const shapes=[
 {name:'running healthy',run:{reported_status:'doing: writing pager tests | next: run cargo test | blocked: no'},state:'doing',cell:'Doing',text:/writing pager tests/,next:'Agent: run cargo test',button:'focus'},
 {name:'structured blocker mid-run',run:{reported_status:'still going',status_parts:{blocked:'needs a token'}},state:'blocked',cell:'Blocked',text:/The agent is blocked: needs a token$/,next:'You: Read the report and unblock the agent.',button:'focus'},
 {name:'structured parts win over the message',run:{reported_status:'doing: old | next: old step | blocked: no',status_parts:{doing:'writing docs',next:'open the PR'}},state:'doing',cell:'Doing',text:/writing docs/,next:'Agent: open the PR',button:'focus'},
 {name:'waiting on a question',run:{reported_status:'doing: stuck on pagination | next: none | blocked: needs a decision'},questions:[{run_id:'r1',status:'waiting'}],state:'blocked',cell:'Blocked',text:/Waiting for your answer to 1 question\./,next:'You: Answer below; the agent resumes by itself.',button:'focus'},
 {name:'awaiting trust',run:{status:'launching',awaiting_owner:{},trust_request_id:'t1'},state:'blocked',cell:'Blocked',text:/asks whether to trust \/work\/drover/,next:'You: Trust the folder or Exit.',button:'trust'},
 {name:'finished succeeded with artifact',run:{completed_ms:5,completion_outcome:'succeeded',completion_verified:true,reported_status:'doing: PR opened | next: none | blocked: no'},artifact:true,state:'done',cell:'Done',text:/PR opened/,next:'You: Review the reported artifact, then archive this run.',mismatch:/Pane status reads "Running"/,button:'focus'},
 {name:'finished unverified',run:{completed_ms:5,completion_outcome:null,completion_verified:false,reported_status:'doing: done | next: none | blocked: no'},state:'done',unverified:true,cell:'Done',text:/done \(unverified\)/,mismatch:/agent reported done \(unverified\)/,next:'You: Open the pane and check the work before trusting "done".',button:'focus'},
 {name:'failed launch',run:{status:'failed',detail:'codex exited with status 127',pane_id:null,verification:{...verified,state:'unverified',reason:'No pane',focusable:false}},state:'blocked',cell:'Blocked',text:/Launch failed: codex exited with status 127/,next:'You: Fix the cause, then start a replacement run.',button:null},
 {name:'archived',run:{archived_ms:9,completed_ms:5,completion_outcome:'succeeded',completion_verified:true,status:'running',reported_status:'doing: merged | next: none | blocked: no',verification:{...verified,focusable:false}},state:'done',cell:'Done',text:/merged/,next:'Nothing. Restore the run to bring it back to the rail.',button:null},
 {name:'unreachable remote host',run:{host:'buildbox',reported_status:'doing: running the integration suite | next: none | blocked: no'},hosts:[{id:'buildbox',state:'unreachable'}],state:'blocked',cell:'Blocked',text:/Host buildbox is unreachable; current run state is unknown\./,lastKnown:true,next:'You: Check the host. Drover re-checks when it reconnects.',button:'focus'},
 {name:'finished blocked outcome',run:{completed_ms:5,completion_outcome:'blocked',reported_status:'doing: stopped | next: none | blocked: needs access'},state:'blocked',cell:'Blocked',text:/The agent finished blocked: needs access$/,next:'You: Read the report, then decide whether to relaunch.',mismatch:/completion outcome is blocked/,button:'focus'},
 {name:'archived failed outcome',run:{archived_ms:9,completed_ms:5,completion_outcome:'failed',reported_status:'doing: crashed | next: none | blocked: no',verification:{...verified,focusable:false}},state:'blocked',cell:'Blocked',text:/The agent finished failed\./,next:'You: Read the report, then decide whether to relaunch.',button:null},
 {name:'archived blocked outcome',run:{archived_ms:9,completed_ms:5,completion_outcome:'blocked',reported_status:'doing: stopped | next: none | blocked: needs access',verification:{...verified,focusable:false}},state:'blocked',cell:'Blocked',text:/The agent finished blocked: needs access$/,next:'You: Read the report, then decide whether to relaunch.',button:null},
 {name:'agent blocked part beside a Drover reason',run:{reported_status:'doing: stuck | next: none | blocked: needs a decision'},questions:[{run_id:'r1',status:'waiting'}],state:'blocked',cell:'Blocked',text:/Waiting for your answer to 1 question\.[\s\S]*Agent said 2m ago: needs a decision/,next:'You: Answer below; the agent resumes by itself.',button:'focus'},
 {name:'report containing a pipe',run:{reported_status:'doing: compare a | b outputs | next: run tests | then ship | blocked: no'},state:'doing',cell:'Doing',text:/compare a \| b outputs/,next:'Agent: run tests | then ship',button:'focus'},
 {name:'native request',run:{native_blocked:true},state:'blocked',cell:'Blocked',text:/waiting on a native request/,next:'You: Open the pane and answer it.',button:'focus'},
 {name:'unknown input delivery',run:{launch_prompt_outcome:'delivery_unknown'},state:'blocked',cell:'Blocked',text:/Input delivery is unknown/,next:'You: Inspect the pane, then acknowledge.',button:'ack'},
 {name:'exited without completion',run:{exited_ms:7,status:'running'},state:'blocked',cell:'Blocked',text:/exited without reporting completion/,next:'You: Read the last report, then resume or launch again.',button:'focus'},
 {name:'gone pane',run:{reported_status:'doing: refactoring the ledger | next: none | blocked: no',verification:{state:'gone',reason:'No such pane',focusable:false}},state:'blocked',cell:'Blocked',text:/Herdr no longer has this pane/,lastKnown:true,next:'You: Check the terminal Herdr restored it under, or start a replacement.',button:null},
];
let browser;
try {
 for(let i=0;;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub failed');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage(),errors=[];
 page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}/`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());
 await page.waitForFunction(()=>typeof leadStrip==='function'&&typeof D!=='undefined');
 for(const shape of shapes){
  const run={...base,...shape.run};
  const got=await page.evaluate((run,shape)=>{
   const saved={questions:D.questions,hosts:D.hosts,artifact_data:D.artifact_data,scope:connection.scope};
   D.questions=shape.questions??[];D.hosts=shape.hosts??[];D.artifact_data=shape.artifact?{attention:[{run_id:run.id,active:true,acknowledged_ms:null}],reports:[]}:D.artifact_data;connection.scope='connected';
   try{
    const host=document.createElement('div');host.id='probe';host.innerHTML=leadStrip(run);document.body.append(host);
    const cell=id=>host.querySelector(`[data-lead-cell="${id}"]`);
    return {lead:runLead(run),section:host.firstElementChild.dataset.runLead,unverifiedTag:host.firstElementChild.hasAttribute('data-lead-unverified'),
     lit:[...host.querySelectorAll('[data-lead-cell]')].filter(c=>c.dataset.lit==='true').map(c=>c.dataset.leadCell),
     labels:[...host.querySelectorAll('.lead-label')].map(l=>l.textContent),
     litText:cell(shape.state==='doing'?'doing':shape.state).textContent,nextText:cell('next').querySelector('.lead-text').textContent,
     dimmedText:[...host.querySelectorAll('[data-lead-cell][data-lit="false"] .lead-text')].map(t=>t.textContent),
     mismatch:host.querySelector('[data-lead-mismatch]')?.textContent??null,
     buttons:[...host.querySelectorAll('button')].map(b=>Object.keys(b.dataset)[0]),
     opacity:{lit:getComputedStyle(host.querySelector('[data-lit="true"]')).opacity,dim:getComputedStyle(host.querySelector('[data-lit="false"]')).opacity}};
   } finally {document.getElementById('probe')?.remove();Object.assign(D,{questions:saved.questions,hosts:saved.hosts,artifact_data:saved.artifact_data});connection.scope=saved.scope;}
  },run,shape);
  const label=`${shape.name}: `;
  assert.equal(got.lead.state,shape.state,label+'state');
  assert.equal(got.section,shape.state,label+'section state');
  assert.deepEqual(got.labels,['Done','Doing','Next','Blocked'],label+'cell labels');
  assert.deepEqual(got.lit.sort(),[shape.state,'next'].sort(),label+'lit cells');
  assert.match(got.litText,shape.cell==='Doing'?/Doing/:new RegExp(shape.cell),label+'lit label');
  assert.match(got.litText,shape.text,label+'lit text');
  assert.equal(got.nextText,shape.next,label+'next line');
  assert.equal(got.lead.unverified,!!shape.unverified,label+'unverified');
  assert.equal(got.unverifiedTag,!!shape.unverified,label+'unverified marker');
  assert.equal(got.lead.lastKnown,!!shape.lastKnown,label+'last known');
  assert.notEqual(got.lead.state==='doing'&&got.lead.lastKnown,true,label+'last known never Doing');
  assert(got.dimmedText.every(t=>/^Nothing /.test(t)),label+'dimmed cells read "Nothing …": '+got.dimmedText);
  assert(Number(got.opacity.dim)<Number(got.opacity.lit),label+'dimmed cells are dimmed');
  if(shape.mismatch)assert.match(got.mismatch??'',shape.mismatch,label+'mismatch note');else assert.equal(got.mismatch,null,label+'no mismatch note');
  const expectedButtons={focus:['focus'],trust:['trust','trust','focus'],ack:['ackUncertain'],null:[]}[String(shape.button)];
  assert.deepEqual(got.buttons,expectedButtons,label+'primary actions reuse existing handlers');
 }
 assert(await page.evaluate(run=>{
   const saved={runs:D.runs,sel};D.runs=[run];sel='blocked:'+run.id;
   try{detail();return !!document.querySelector('#detail [data-run-lead="blocked"]');}
   finally{D.runs=saved.runs;sel=saved.sel;detail();}
  },{...base,status_parts:{blocked:'needs a token'}}),'selecting a blocked item shows its run');
 const unknownRun={...base,status:'unknown',reported_status:'doing: x | next: y | blocked: no'};
 assert.equal(await page.evaluate(run=>runLead(run,{openQuestions:0,hostDown:false,hubStale:false,artifactAwaitingReview:false}).state,unknownRun),'blocked','unknown status is never Doing');
 {const done={...base,completed_ms:5,completion_outcome:'succeeded',completion_verified:true};
  const lead=await page.evaluate(run=>runLead(run,{openQuestions:0,hostDown:true,hubStale:false,artifactAwaitingReview:false}),done);
  assert.equal(lead.state,'done');assert.equal(lead.lastKnown,true,'a finished run on an unreachable host is last known');
  const trusting={...base,status:'launching',awaiting_owner:{},trust_request_id:'t1'};
  assert.equal(await page.evaluate(run=>runLead(run,{openQuestions:0,hostDown:false,hubStale:true,artifactAwaitingReview:false}).primary?.kind??null,trusting),'focus','no trust decision against a last-known view');}
 assert.equal(await page.evaluate(run=>runLead(run,{openQuestions:0,hostDown:false,hubStale:true,artifactAwaitingReview:false}).state,base),'blocked','a stale hub view is never Doing');

 {const order=await page.evaluate(run=>{
   const saved=D.questions;D.questions=[];controlViews.set(run.id,{error:'probe',read_ms:Date.now()});
   try{
    document.body.insertAdjacentHTML('beforeend',`<div id="panel" style="width:100%">${runPanel(run)}</div>`);
    const panel=document.getElementById('panel'),at=selector=>{const e=panel.querySelector(selector);return e?[...panel.querySelectorAll('*')].indexOf(e):-1;};
    const headings=[...panel.querySelectorAll('h3')].map(h=>h.textContent);
    return {head:at('.run-head'),strip:at('[data-run-lead]'),controls:at('[data-native-controls],[data-check-control]'),details:at('[data-verification]'),observation:at('[data-run-observation]'),runId:at('[data-run-id]'),
     observationVisible:panel.querySelector('[data-run-observation]')?.checkVisibility(),recheckInMenu:!!panel.querySelector('.run-menu [data-refresh-run-observation]'),
     launchFold:panel.querySelector('details[data-disclosure^="run-launch:"]')?.open,questionsFold:panel.querySelector('details[data-disclosure^="run-questions:"] summary')?.textContent,headings};
   } finally {document.getElementById('panel')?.remove();D.questions=saved;controlViews.delete(run.id);}
  },{...base,reported_status:'doing: x | next: y | blocked: no',custom_name:'A very long run name '.repeat(8)});
  assert(order.head>=0&&order.head<order.strip,'the header comes before the strip');
  assert(order.strip<order.controls&&order.controls<order.details&&order.details<order.observation,'strip, controls, details, observation in that order: '+JSON.stringify(order));
  assert(order.observationVisible&&!order.recheckInMenu,'the observation line is visible in Details, not only in the menu');
  assert(order.runId>order.details,'run id is in Details');
  assert.equal(order.launchFold,false,'launch settings are folded by default');
  assert.equal(order.questionsFold,'Questions (0)','empty questions fold away');}
 await page.setViewport({width:700,height:900});
 const narrow=await page.evaluate(run=>{
  document.body.insertAdjacentHTML('beforeend',`<div id="probe" style="width:100%">${leadStrip(run)}</div>`);
  const cells=[...document.querySelectorAll('#probe [data-lead-cell]')].map(c=>c.getBoundingClientRect()),probe=document.getElementById('probe');
  return {stacked:cells.every((c,i)=>i===0||(c.top>=cells[i-1].bottom-1&&Math.abs(c.left-cells[0].left)<1)),overflow:probe.scrollWidth>probe.clientWidth,width:Math.min(...cells.map(c=>c.width)),viewport:innerWidth};
 },{...base,reported_status:'doing: '+'a long sentence about the work '.repeat(8)+'| next: none | blocked: no'});
 assert(narrow.stacked,'cells stack vertically at 760px and below');
 assert(!narrow.overflow,'the strip does not overflow at 700px');
 assert(narrow.width>=300,'each stacked cell has room to read: '+narrow.width);
 {const wide=await page.evaluate(run=>{
   document.body.insertAdjacentHTML('beforeend',`<div id="panel" style="width:100%">${runPanel(run)}</div>`);
   const panel=document.getElementById('panel'),head=panel.querySelector('.run-head').getBoundingClientRect(),menu=panel.querySelector('.run-menu').getBoundingClientRect(),result={overflow:panel.scrollWidth>panel.clientWidth,menuInside:menu.right<=innerWidth&&menu.left>=0,headBottom:head.bottom,menuBottom:menu.bottom};
   panel.remove();return result;
  },{...base,custom_name:'A very long run name '.repeat(8)});
  assert(!wide.overflow&&wide.menuInside,'a long run name wraps without pushing the menu out at 700px: '+JSON.stringify(wide));}
 assert.deepEqual(errors,[]);
 console.log('run lead browser passed: nine run shapes, dimmed inapplicable cells, unverified and last-known honesty, stacked at 760px');
} finally {if(browser)await browser.close();if(hub.exitCode===null){const exited=new Promise(r=>hub.once('exit',r));hub.kill();await exited;}rmSync(dir,{recursive:true,force:true});}
