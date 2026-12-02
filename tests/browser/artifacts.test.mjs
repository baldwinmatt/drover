// Real Chrome + a read-only synthetic GitHub API + real hub/MCP processes.
import puppeteer from 'puppeteer-core';
import {spawn} from 'node:child_process';
import {mkdtempSync,readFileSync,existsSync,rmSync,unlinkSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import http from 'node:http';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=mkdtempSync(join(tmpdir(),'d23-ui-'));
const freePort=()=>new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const port=await freePort();let stage=0,unavailable=false;const methods=[];
const pull=n=>({number:n,title:n===1?'Implementation PR':'Review me',user:{login:n===1?'owner':'someone'},head:{sha:'abcd'},base:{ref:'main'},requested_reviewers:n===2&&stage!==2?[{login:'owner'}]:[],state:'open',merged_at:null});
const fixture=http.createServer((req,res)=>{
 methods.push(req.method);res.setHeader('Content-Type','application/json');
 if(unavailable){res.writeHead(503);res.end('{}');return;}
 const path=new URL(req.url,'http://fixture').pathname;let value;
 if(path==='/repos/example/repo/pulls') value=[pull(1),pull(2),pull(3)];
 else if(/^\/repos\/example\/repo\/pulls\/\d+$/.test(path)) value=pull(Number(path.split('/').at(-1)));
 else if(path.endsWith('/reviews')) value=stage?[{id:11,state:'CHANGES_REQUESTED',submitted_at:'2026-12-01T00:00:00Z'}]:[];
 else if(path.endsWith('/protection/required_status_checks')) value={contexts:['build'],checks:[]};
 else if(path.endsWith('/check-runs')) value={total_count:1,check_runs:[{id:1,name:'build',conclusion:stage===1||stage===3?'failure':'success'}]};
 else if(path.endsWith('/status')) value={statuses:[]};
 else if(path.includes('/rules/branches/')) value=[];
 else {res.writeHead(404);res.end('{}');return;}
 res.end(JSON.stringify(value));
});
await new Promise(r=>fixture.listen(0,'127.0.0.1',r));
let hub,browser,bridge;
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,DROVER_GITHUB_API_BASE:`http://127.0.0.1:${fixture.address().port}`}});for(let i=0;i<100;i++){try{if(existsSync(join(dir,'auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)return;}catch{}assert(hub.exitCode===null);await new Promise(r=>setTimeout(r,100));}throw Error('hub did not start');};
const stop=async()=>{if(hub?.exitCode===null){const exited=new Promise(r=>hub.once('exit',r));hub.kill();await exited;}};
try{
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage();const select=selector=>page.evaluate(sel=>{const element=document.querySelector(sel);if(!element)throw Error('missing element '+sel);element.click();},selector);const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 const login=async()=>{await page.goto(`http://127.0.0.1:${port}/`);await page.waitForSelector('#token',{visible:true});await page.type('#token',readFileSync(join(dir,'auth-token'),'utf8').trim());await select('#login-form button');await page.waitForSelector('#project-name',{visible:true});};
 const click=async text=>page.evaluate(t=>{const b=[...document.querySelectorAll('button')].find(b=>b.textContent===t);if(!b)throw Error("missing button "+t); b.click();},text);
 const api=(path,body)=>page.evaluate(async(path,body)=>{const r=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});const v=await r.json();if(!r.ok)throw Error(v.error);return v;},path,body);
 await login();await page.type('#project-name','Artifacts demo');await select('#project-form button');await page.waitForSelector('#rail .proj');const project=await page.$eval('#rail .proj',e=>e.dataset.sel.slice(5));await select('#rail .proj');await page.type('[placeholder="New workstream name"]','implementation');await select('[data-newws] button');await page.waitForSelector('#rail .ws');const ws=await page.$eval('#rail .ws',e=>e.dataset.sel.slice(3));await select('#rail .ws');await page.type('[data-key="cwd"]',dir);await click('Launch agent');await page.waitForSelector('[data-run]');const run=await page.$eval('[data-run]',e=>e.dataset.run);await select(`[data-run="${run}"]`);await page.waitForSelector('[data-status="running"]',{timeout:15000});
 bridge=spawn(join(root,'target/debug/drover'),['mcp','--socket',join(dir,'hub.sock'),'--run',run],{stdio:['pipe','pipe','inherit']});let next=1,buffer='';const pending=new Map();bridge.stdout.on('data',d=>{buffer+=d;for(;;){const i=buffer.indexOf('\n');if(i<0)break;const msg=JSON.parse(buffer.slice(0,i));buffer=buffer.slice(i+1);pending.get(msg.id)?.(msg);pending.delete(msg.id);}});const tool=(name,args)=>new Promise((resolve,reject)=>{const id=next++;const timer=setTimeout(()=>reject(Error('MCP result timeout')),10000);pending.set(id,msg=>{clearTimeout(timer);if(msg.result?.isError)reject(Error(JSON.stringify(msg)));else resolve(msg);});bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method:'tools/call',params:{name,arguments:args}})+'\n');});
 const doc={report_id:'document-1',reference:{kind:'url',url:'https://docs.example.test/design.md?token=PRIVATE_QUERY'},group:'doc',title:'Design document'};
 const pr={report_id:'pr-1',reference:{kind:'url',url:'https://github.com/Example/Repo/pull/1/files'},title:'Implementation PR',handoff:true};
 await tool('drover_report_status',{message:'PRIVATE_STATUS',artifacts:[doc,pr]});await page.waitForFunction(()=>document.querySelectorAll('#detail [data-artifact]').length===2,{timeout:15000});await select(`#rail [data-sel="ws:${ws}"]`);await page.waitForSelector('[data-artifact-group="doc"] [data-artifact]');assert.equal(await page.$$eval('[data-artifact-group="pr"] [data-artifact]',e=>e.length),1);
 const docId=await page.$eval('[data-artifact-group="doc"] [data-artifact]',e=>e.dataset.artifact);await select('[data-artifact-group="doc"] [data-detach-artifact]');await page.waitForFunction(()=>!document.querySelector('[data-artifact-group="doc"] [data-artifact]'));await tool('drover_report_artifact',doc);await new Promise(r=>setTimeout(r,2200));assert.equal(await page.$$eval('[data-artifact-group="doc"] [data-artifact]',e=>e.length),0);await tool('drover_report_artifact',{...doc,report_id:'document-2'});await page.waitForSelector('[data-artifact-group="doc"] [data-artifact]',{timeout:15000});assert.equal(await page.$eval('[data-artifact-group="doc"] [data-artifact]',e=>e.dataset.artifact),docId);
 await select(`#rail [data-sel="proj:${project}"]`);await page.type('[aria-label="Existing artifact ID"]',docId);await select('[data-attach-existing] button');await page.waitForSelector('[data-artifact-group="doc"] [data-artifact]');await page.type('[aria-label="GitHub repository URL"]','https://github.com/example/repo');await page.type('[aria-label="Your GitHub login"]','owner');await select('[data-watch-repository] button');await click('Refresh GitHub');await page.waitForFunction(()=>document.querySelectorAll('#detail [data-artifact-group="pr"] [data-artifact]').length===2,{timeout:15000});let data=(await api('/artifacts')).artifact_data;assert.equal(data.artifacts.length,3);assert.equal(data.artifacts.filter(a=>a.identity.kind==='pull_request'&&a.identity.number===1).length,1);
 const handoff=data.attention.find(a=>a.kind==='handoff');await select(`#rail [data-sel="artifact-attention:${handoff.id}"]`);await click('Acknowledge');await page.waitForFunction(id=>!document.querySelector(`#rail [data-sel="artifact-attention:${id}"]`),{},handoff.id);await api('/github/refresh',{});await page.reload();await page.waitForSelector('#project-name');assert(!await page.$(`#rail [data-sel="artifact-attention:${handoff.id}"]`));
 stage=1;await api('/github/refresh',{});data=(await api('/artifacts')).artifact_data;assert(data.attention.some(a=>a.kind==='changes_requested'&&a.active));assert(data.attention.some(a=>a.kind==='required_check'&&a.active));const failure=data.attention.find(a=>a.kind==='required_check'&&a.active);await api('/artifact-attention/'+failure.id+'/ack',{});stage=2;await api('/github/refresh',{});stage=3;await api('/github/refresh',{});data=(await api('/artifacts')).artifact_data;assert.equal(data.attention.filter(a=>a.kind==='required_check').length,2);assert(data.attention.some(a=>a.kind==='required_check'&&a.active&&!a.acknowledged_ms));
 unavailable=true;await api('/github/refresh',{});data=(await api('/artifacts')).artifact_data;assert(data.watches[0].error);assert(data.artifacts.find(a=>a.identity.kind==='pull_request'&&a.identity.number===1).github);unavailable=false;
 bridge.kill();bridge=null;await stop();unlinkSync(join(dir,'ledger.jsonl'));await start();await login();data=(await api('/artifacts')).artifact_data;assert(data.attention.find(a=>a.id===handoff.id).acknowledged_ms);assert(data.attachments.some(a=>a.artifact_id===docId&&a.scope.id===ws&&a.active));assert.deepEqual(errors,[]);assert(methods.every(m=>m==='GET'),'GitHub adapter performed a write');
 if(existsSync(join(dir,'ledger.jsonl'))){const ledger=readFileSync(join(dir,'ledger.jsonl'),'utf8');assert(!ledger.includes('PRIVATE_QUERY'));assert(!ledger.includes('PRIVATE_STATUS'));}
 console.log('artifact browser test passed: MCP reports, scoped detach/reattach, GitHub identity/triggers/ack, provider failure, state-only restart, private ledger');
}finally{bridge?.kill();await browser?.close();await stop();await new Promise(r=>fixture.close(r));rmSync(dir,{recursive:true,force:true});}
