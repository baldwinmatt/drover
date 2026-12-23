// `drover queue` / `drover runs` against the browser (real hub + Chrome): the shared fixture fixes the
// queue rules for every item kind, and a live hub checks the two readers agree end to end.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn,spawnSync} from 'node:child_process';
import {existsSync,mkdirSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {freePort,tempDir} from './fixture.mjs';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=tempDir('cli-'),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const binary=join(root,'target/debug/drover'),port=await freePort(),pause=ms=>new Promise(r=>setTimeout(r,ms));
const cli=(...args)=>spawnSync(binary,[...args,'--state-dir',state],{encoding:'utf8'});
const json=(...args)=>{const r=cli(...args,'--json');assert.equal(r.status,0,r.stderr);return JSON.parse(r.stdout);};
const none=cli('queue');assert.notEqual(none.status,0);assert.match(none.stderr,/No hub is running/);
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Project',priority:'now'}],workstreams:[{id:'w',project_id:'p',name:'Stream',priority:'now'},{id:'old',project_id:'p',name:'Retired',priority:'now',archive:{at_ms:3,action_id:'a',cascade:null}}],
 unverified_archives:{shelved:{codes:['live_pane'],at_ms:3}},
 runs:[['older',1,'failed'],['newer',2,'blocked']].map(([id,created_ms,completion_outcome])=>({id,workstream_id:'w',cli:'claude',cwd:'/tmp',status:'running',detail:'',herdr_session:'demo',created_ms,completed_ms:10-created_ms,completion_outcome,reported_status:'SECRET-REPORT'})).concat({id:'shelved',workstream_id:'old',cli:'claude',cwd:'/tmp',status:'running',detail:'',herdr_session:'demo',created_ms:0}),
 questions:[{id:'q',run_id:'older',text:'SECRET-QUESTION',status:'waiting',asked_ms:20}]}));
let hub,browser;
try {
 hub=spawn(binary,['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');
 await page.waitForFunction(()=>D.runs.length===3&&queue().length>0);
 const shown=await page.evaluate(()=>queue().map(n=>n.id));
 const printed=json('queue');
 assert.equal(printed.version,1);assert.deepEqual(printed.items.map(i=>i.id),shown);
 const runs=json('runs');
 assert.equal(runs.version,1);assert.deepEqual(runs.runs.map(r=>r.id),['newer','older']);
 assert.equal(runs.runs[0].project,'Project');assert.equal(runs.runs[0].workstream,'Stream');assert.equal(runs.runs[0].host,'local');
 const shelved=json('runs','--all').runs.find(r=>r.id==='shelved');
 assert.equal(shelved.archived,true);assert.deepEqual(shelved.archive_warnings,['live_pane']);
 assert.match(cli('runs','--all').stdout,/archived with warnings/);
 for(const args of [['queue'],['queue','--json'],['runs'],['runs','--json']]){const r=cli(...args);assert.equal(r.status,0,r.stderr);assert.doesNotMatch(r.stdout+r.stderr,/SECRET/);}

 const {sources,run_defaults,expected}=JSON.parse(readFileSync(join(root,'tests/fixtures/needs-you.json'),'utf8'));
 await page.evaluate(()=>{clearInterval(timer);refreshGeneration++;refresh=async()=>{};});
 const ids=await page.evaluate(({sources:s,run_defaults})=>{
  D={...D,projects:s.overview.projects,workstreams:s.overview.workstreams,queueAcks:s.overview.queue_acks,staleRuns:s.overview.stale_runs,
   runs:s.runs.map(r=>({...run_defaults,...r})).sort((a,b)=>a.created_ms-b.created_ms),questions:[...s.questions.questions].sort((a,b)=>a.asked_ms-b.asked_ms),
   panes:s.panes,hosts:s.hosts.hosts,artifact_data:s.artifacts.artifact_data,planning:s.planning.planning};
  return queue().map(n=>n.id);
 },{sources,run_defaults});
 assert.deepEqual(ids,expected);
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({checks:['no-hub','live-queue','live-runs','redaction','fixture-parity']}));
} finally {
 await browser?.close();
 if(hub&&hub.exitCode===null){hub.kill();await new Promise(r=>hub.once('exit',r));}
 rmSync(dir,{recursive:true,force:true});
}
