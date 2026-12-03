// Opt-in paid upstream CLI acceptance. New named Herdr session + synthetic state.
import puppeteer from '../browser/node_modules/puppeteer-core/lib/puppeteer/puppeteer-core.js';
import {loginWhenReady} from '../browser/login.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {mkdtempSync,mkdirSync,writeFileSync,readFileSync,existsSync,rmSync,copyFileSync,readdirSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import {resolve,dirname} from 'node:path';
import assert from 'node:assert/strict';
import net from 'node:net';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const dir=mkdtempSync('/private/tmp/drover-release-'),state=dir+'/state',checkout=dir+'/checkout',session='drover-release-'+Date.now();mkdirSync(checkout);mkdirSync(state);
const cliList=process.argv.slice(2).length?process.argv.slice(2):['claude','codex','opencode'];assert(cliList.every(c=>['claude','codex','opencode'].includes(c)));
const herdr=(...args)=>execFileSync('herdr',['--session',session,...args],{encoding:'utf8',timeout:15000,stdio:['ignore','pipe','pipe']});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
let server,hub,browser,page;
const stopHub=async()=>{if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const startHub=async()=>{hub=spawn(root+'/target/debug/drover',['hub','--state-dir',state,'--herdr-session',session,'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});for(let i=0;;i++){try{if(existsSync(state+'/auth-token')&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100,'hub startup');await pause(100);}};
const login=async()=>{await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(state+'/auth-token','utf8').trim());await page.waitForSelector('#project-name',{visible:true});};
const api=(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,b===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});const v=await r.json();if(!r.ok)throw Error(v.error);return v;},path,body);
const poll=async(fn,label)=>{for(let i=0;i<180;i++){const value=await fn();if(value)return value;await pause(1000);}throw Error(label);};
const results=[];
try {
 server=spawn('herdr',['--session',session,'server'],{stdio:'ignore'});
 for(let i=0;;i++){try{herdr('api','snapshot');break;}catch{}assert(i<100,'Herdr startup');await pause(100);}
 herdr('workspace','create','--cwd',checkout,'--label','Synthetic release acceptance','--no-focus');
 await startHub();browser=await puppeteer.launch({executablePath:process.env.CHROME_PATH??'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true,args:['--no-sandbox']});page=await browser.newPage();await login();
 const p=(await api('/projects',{name:'Synthetic release acceptance'})).project.id,w=(await api('/projects/'+p+'/workstreams',{name:'Recovery and CLI loop'})).workstream.id;
 const doc=checkout+'/proposal.md';writeFileSync(doc,'# Synthetic public proposal\n\nUse green.\n');
 await api('/artifacts/attach',{scope:{kind:'workstream',id:w},reference:{kind:'file',host:'local',path:doc},group:'doc',title:'Synthetic document'});
 for(const cli of cliList){
  const run=(await api('/workstreams/'+w+'/runs',{cwd:checkout,cli})).run.id;
  await page.goto(`http://127.0.0.1:${port}/?view=${Date.now()}#run:${run}`);
  await poll(async()=>{const r=(await api('/run-summaries/v1')).runs.find(r=>r.id===run);if(r.trust_request_id)await api('/runs/'+run+'/trust',{request_id:r.trust_request_id,allow:true});return r.status==='running'&&r;},'launch '+cli);
  herdr('agent','prompt',run,`This is synthetic Drover release acceptance. Do not inspect files, run commands or use tools other than Drover MCP. Report status "${cli} fixture ready". Report artifact with report_id "${cli}-published", reference {kind:"url",url:"https://example.org/drover-synthetic-published"}, group "doc", title "Published synthetic plan". Then ask structured question "Which synthetic color for ${cli}?" choices blue,green and wait_seconds 1. If no answer arrives end the turn and wait. When a later wake prompts retrieval, retrieve that exact question_id and report status "${cli} received green".`);
  const q=await poll(async()=>(await api('/questions')).questions.find(q=>q.run_id===run&&q.status==='waiting'),'question '+cli);
  await pause(7000);
  const before=(await api('/run-summaries/v1')).runs.find(r=>r.id===run);assert(before.agent_session,'real native conversation identity');
  const diagnostic=JSON.parse(execFileSync(root+'/target/debug/drover',['doctor','--cli',cli,'--herdr-session',session,'--checkout',checkout,'--socket',state+'/hub.sock','--run',run],{encoding:'utf8'}));assert(diagnostic.every(c=>c.ok));
  const saved=JSON.parse(readFileSync(state+'/state.json','utf8'));
  // Restart from exactly state.json. The same live panes and socket location
  // remain; no ledger/config/token/scratch data is used to rebuild the hub.
  copyFileSync(state+'/ledger.jsonl',dir+'/surviving-ledger.jsonl');
  await stopHub();copyFileSync(state+'/state.json',dir+'/state-only.json');
  for(const name of readdirSync(state))if(name!=='state.json')rmSync(state+'/'+name,{recursive:true,force:true});
  assert.deepEqual(readdirSync(state),['state.json']);await startHub();await login();
  const restored=await poll(async()=>{const r=(await api('/run-summaries/v1')).runs.find(r=>r.id===run);return r?.verification.state==='verified'&&r;},'restored verified run '+cli);
  for(const key of ['id','pane_id','terminal_id','agent_session','herdr_session','workstream_id'])assert.equal(restored[key],before[key],key);
  const artifacts=(await api('/artifacts')).artifact_data;assert(artifacts.attachments.some(a=>a.active&&a.scope.id===w));
  assert((await api('/questions')).questions.some(x=>x.id===q.id&&x.status==='waiting'));
  await page.goto(`http://127.0.0.1:${port}/?view=${Date.now()}#run:${run}`);await page.waitForSelector('#questions [data-status="waiting"]');
  await page.evaluate(()=>{const b=[...document.querySelectorAll('#questions button')].find(b=>b.textContent.trim()==='green');if(!b)throw Error('green button missing');b.click();});
  await poll(async()=>{const q2=(await api('/questions')).questions.find(x=>x.id===q.id);return q2?.status==='delivered'&&q2;},'delivered '+cli);
  const final=await poll(async()=>{const r=(await api('/run-summaries/v1')).runs.find(x=>x.id===run);return r.reported_status?.includes(cli+' received green')&&r;},'answer status '+cli);
  assert.equal(final.agent_session,before.agent_session);
  const latest=JSON.parse(readFileSync(state+'/state.json','utf8'));assert(latest.runs.some(r=>r.id===saved.runs.find(r=>r.id===run).id));
  results.push({cli,run,question:q.id,conversation_identity:true,state_only_restart:true,delayed_wake:true});
  console.log('PASS',cli,'actual MCP + state-only restart + browser answer + verified delayed wake');
 }
 if(cliList.includes('claude')) {
  const tab=JSON.parse(herdr('tab','create','--cwd',checkout,'--label','Synthetic adoption','--no-focus')).result.root_pane;
  execFileSync('herdr',['--session',session,'agent','start','release_adoption','--kind','claude','--pane',tab.pane_id],{encoding:'utf8',timeout:45000});
  const adopted=(await api('/workstreams/'+w+'/adopt',{pane_id:tab.pane_id})).run;
  assert(adopted.adopted&&adopted.agent_session);
  const adoptedView=await poll(async()=>{const r=(await api('/run-summaries/v1')).runs.find(x=>x.id===adopted.id);return r?.verification.state==='verified'&&r;},'verified adopted pane');assert(adoptedView.adopted);
  const exitCheckout=dir+'/exit-checkout';mkdirSync(exitCheckout);
  const exitRun=(await api('/workstreams/'+w+'/runs',{cwd:exitCheckout,cli:'claude'})).run.id;
  const trust=await poll(async()=>{const r=(await api('/run-summaries/v1')).runs.find(x=>x.id===exitRun);return r?.trust_request_id&&r;},'new exact native exit request');
  await page.goto(`http://127.0.0.1:${port}/?view=${Date.now()}#run:${exitRun}`);await page.waitForSelector('[data-trust]');
  await page.evaluate(()=>{const b=[...document.querySelectorAll('[data-trust]')].find(b=>b.textContent.trim()==='Exit');if(!b)throw Error('Exit absent');b.click();});
  await poll(async()=>{const r=(await api('/run-summaries/v1')).runs.find(x=>x.id===exitRun);return r?.trust_decision?.outcome==='confirmed'&&r;},'native Exit confirmed');
  results.push({cli:'claude',adoption:true,native_exit:true});
  console.log('PASS actual Claude adoption + exact browser native Exit');
 }
 const recoveryDir=dir+'/ledger-only';mkdirSync(recoveryDir);copyFileSync(dir+'/surviving-ledger.jsonl',recoveryDir+'/ledger.jsonl');assert.deepEqual(readdirSync(recoveryDir),['ledger.jsonl']);
 const recovered=JSON.parse(execFileSync(root+'/target/debug/drover',['recover','--ledger',recoveryDir+'/ledger.jsonl'],{encoding:'utf8'}));
 assert(Object.keys(recovered.projects).length);assert(JSON.stringify(recovered).includes('https://example.org/drover-synthetic-published'));
 await page.screenshot({path:dir+'/browser.png',fullPage:true});
 writeFileSync(dir+'/result.json',JSON.stringify({session,state,checkout,results,ledger_only_outline:true},null,2));console.log('EVIDENCE',dir);
} finally {await browser?.close();await stopHub();try{herdr('server','stop');}catch{}server?.kill();}
