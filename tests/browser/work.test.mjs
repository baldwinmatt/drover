// Who is working on a branch or PR: two runs through the real MCP bridge, then the run page,
// the PR artifact and `drover work` (real hub + Chrome).
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn,spawnSync} from 'node:child_process';
import {existsSync,mkdirSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {freePort,tempDir} from './fixture.mjs';
import {authTokenPath,hubSocket,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=tempDir('work-'),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const binary=join(root,'target/debug/drover'),port=await freePort(),pause=ms=>new Promise(r=>setTimeout(r,ms));
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Project',priority:'now'}],workstreams:[{id:'w',project_id:'p',name:'Stream',priority:'now'}],
 runs:[['author',1],['helper',2]].map(([id,created_ms])=>({id,workstream_id:'w',cli:'claude',cwd:'/tmp',status:'running',detail:'',herdr_session:'demo',created_ms,custom_name:id})),questions:[],
 waits:[{id:'wait_seeded',run_id:'helper',target:{kind:'run_finished',run_id:'author'},created_ms:1,deadline_ms:Date.now()+3600000},{id:'wait_pr',run_id:'helper',target:{kind:'pull_request_checks',repository:'example/repo',pull_request:7},created_ms:1,deadline_ms:Date.now()+3600000}]}));
let hub,browser;
try {
 hub=spawn(binary,['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 const socket=hubSocket(state);
 const tool=(run,name,args)=>{
  const input=[{jsonrpc:'2.0',id:1,method:'initialize',params:{protocolVersion:'2025-06-18'}},{jsonrpc:'2.0',id:2,method:'tools/call',params:{name,arguments:args}}].map(JSON.stringify).join('\n')+'\n';
  const out=spawnSync(binary,['mcp','--socket',socket,'--run',run],{input,encoding:'utf8',timeout:15000});
  const reply=out.stdout.split('\n').filter(Boolean).map(JSON.parse).find(m=>m.id===2);
  assert(reply?.result&&!reply.result.isError,out.stdout+out.stderr);
  return reply.result.content[0].text;
 };
 tool('author','drover_report_artifact',{report_id:'pr',reference:{kind:'url',url:'https://github.com/o/r/pull/7'}});
 tool('author','drover_report_push',{report_id:'push',repository:'o/r',reference:'refs/heads/fix'});
 const answer=JSON.parse(tool('helper','drover_work',{repository:'o/r',branch:'fix',pull_request:7,intent:'claim'}));
 assert.equal(answer.claimed_by_you,true);
 assert.deepEqual(answer.others.map(o=>[o.run_id,o.name,o.evidence.map(e=>e.kind)]),[['author','author',['pushed','reported_pull_request']]]);

 const printed=spawnSync(binary,['work','--json','--state-dir',state],{encoding:'utf8'});
 assert.equal(printed.status,0,printed.stderr);
 const work=JSON.parse(printed.stdout);
 assert.equal(work.version,1);assert.equal(work.items.length,1);
 assert.deepEqual(work.items[0].runs.map(r=>r.id),['author','helper']);
 assert.match(spawnSync(binary,['work','--state-dir',state],{encoding:'utf8'}).stdout,/o\/r:fix o\/r#7.*author/);

 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');
 await page.waitForFunction(()=>D.runs.length===2&&D.work.length===1);
 await page.evaluate(()=>go('run:author'));
 await page.waitForSelector('[data-work-item] [data-work-others="1"]');
 const section=await page.$eval('[data-work-item]',e=>e.textContent);
 assert.match(section,/o\/r#7/);assert.match(section,/Also on it: helper claimed/);
 await page.waitForSelector('[data-pull-work]');
 assert.match(await page.$eval('[data-pull-work]',e=>e.textContent),/Live runs: author .*helper claimed/);
 // A waiting run says what it waits on.
 await page.evaluate(()=>go('run:helper'));
 await page.waitForSelector('[data-wait]');
 assert.match(await page.$eval('[data-wait]',e=>e.textContent),/For author to finish/);
 assert.match(await page.$eval('[data-wait="wait_pr"]',e=>e.textContent),/required checks on example\/repo#7/);
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({checks:['mcp-claim','cli-work','run-page','pr-card','waiting-on']}));
} finally {
 await browser?.close();
 if(hub&&hub.exitCode===null){hub.kill();await new Promise(r=>hub.once('exit',r));}
 rmSync(dir,{recursive:true,force:true});
}
