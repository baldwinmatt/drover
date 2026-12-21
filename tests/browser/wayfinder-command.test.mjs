import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
import {tierPath,authTokenPath} from './tiers.mjs';
assert(process.env.DROVER_REAL_HERDR!=='1'&&!process.env.HERDR_BIN&&process.env.DROVER_NATIVE_SERVICE_TEST!=='1'&&!process.argv.some(value=>/^--(?:live|native)(?:-|$)/.test(value)),'Wayfinder command fixture requires its owned synthetic authentication tools');
installSyntheticAuthentication({inconclusiveClaude:true});
// Real CLI + hub + Chrome; synthetic Markdown, Herdr and MCP worker only.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn,execFile} from 'node:child_process';
import {promisify} from 'node:util';
import {existsSync,mkdtempSync,realpathSync,mkdirSync,writeFileSync,readFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {tmpdir} from 'node:os';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const binary=resolve(process.env.DROVER_BINARY??join(root,'target/debug/drover'));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=mkdtempSync(join(realpathSync(tmpdir()),'dc33-')),checkout=join(dir,'checkout'),state=join(dir,'state'),panes=join(dir,'panes.json'),log=join(dir,'calls');
mkdirSync(join(checkout,'issues'),{recursive:true});
writeFileSync(join(checkout,'map.md'),'# Command browser fixture\n\n## Decisions so far\n');
for(const [n,extra] of [[1,''],[2,'Blocked by: 1\n'],[3,'Owner decision: yes\n']])writeFileSync(join(checkout,`issues/0${n}-work.md`),`# Work ${n}\nType: build\nStatus: open\n${extra}\n## Demo\nSynthetic work only.\n`);
writeFileSync(panes,JSON.stringify({panes:[{pane_id:'w1:p9',terminal_id:'term_new',workspace_id:'w1',agent:'claude',agent_session:'command-session',agent_status:'idle'}]}));
const env=Object.fromEntries(Object.entries(process.env).filter(([key])=>!key.startsWith('HERDR_')&&!key.startsWith('FAKE_')));
const port=await new Promise(r=>{const server=net.createServer().listen(0,'127.0.0.1',()=>{const port=server.address().port;server.close(()=>r(port));});});
const stop=async child=>{if(!child||child.exitCode!==null||child.signalCode!==null)return;const done=new Promise(r=>child.once('exit',r));child.kill();await done;};
const ownerCommand=async args=>{
 let output;try{output=await promisify(execFile)(binary,args,{env,timeout:35000});}catch(error){if(error.killed||error.signal||typeof error.stdout!=='string')throw error;output={stdout:error.stdout,stderr:error.stderr,ok:false};}
 return {ok:output.ok!==false,value:JSON.parse(output.stdout),stderr:output.stderr};
};
const command=(map,ticket)=>ownerCommand(['wayfinder','--state-dir',state,'--request-id','browser-command','--',map,String(ticket)]);
const confirmation=(id,admit=false)=>ownerCommand(['launch-confirmation',id,'--state-dir',state,...(admit?['--launch-anyway']:[])]);
let hub,browser,bridge,answerTimer;
try{
 hub=spawn(binary,['hub','--state-dir',state,'--herdr-session','command33-fixture','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{env:{...env,FAKE_HERDR_ALLOW_SESSION:'command33-fixture',FAKE_HERDR_PANES:panes,FAKE_HERDR_LOG:log,FAKE_HERDR_CLAIM_CHECK:join(checkout,'issues/01-work.md')},stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'fixture hub startup');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage(),errors=[];page.on('pageerror',error=>errors.push(String(error)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');
 const api=async(path,body)=>page.evaluate(async(path,body)=>{const response=await fetch('/api'+path,{method:body===undefined?'GET':'POST',headers:{'Content-Type':'application/json'},body:body===undefined?undefined:JSON.stringify(body)});const result=await response.json();if(!response.ok)throw Error(JSON.stringify(result));return result;},path,body);
 const project=(await api('/projects',{name:'Command fixture'})).project.id;
 const ws=(await api(`/projects/${project}/workstreams`,{name:'Command worker'})).workstream.id;
 await api(`/projects/${project}/execution`,{default_host:'local',checkouts:{local:checkout}});
 const map=(await api(`/projects/${project}/maps`,{host:'local',path:'map.md',workstream_id:ws})).map.id;
 const sourceBefore=readFileSync(join(checkout,'issues/01-work.md'),'utf8');
 const challenge=await command(map,1);assert.equal(challenge.ok,false);assert.equal(challenge.value.ok,false);assert.equal(challenge.value.authentication.status,'unable_to_determine');const confirmationId=challenge.value.confirmation_id;assert.match(confirmationId,/^[a-f0-9]{32}$/);assert.match(challenge.stderr,/launch-confirmation/);assert.equal(challenge.value.preview.workstream_id,ws);
 const reviewed=await confirmation(confirmationId);assert(reviewed.ok);assert.equal(reviewed.value.pending,true);assert.equal(reviewed.value.confirmation_id,confirmationId);assert(reviewed.stderr.includes(challenge.value.preview.final_prompt));assert.match(reviewed.stderr,/Host: local/);
 assert.equal(readFileSync(join(checkout,'issues/01-work.md'),'utf8'),sourceBefore,'reviewing an auth challenge does not claim the source');assert.equal((await api('/run-summaries/v1')).runs.length,0);assert(!existsSync(join(checkout,'issues/01-work.md.observed')));assert.equal(existsSync(log)?(readFileSync(log,'utf8').match(/tab create/g)||[]).length:0,0);
 const accepted=await confirmation(confirmationId,true),receipt=accepted.value;assert(accepted.ok&&receipt.ok);const run=receipt.run.id;assert.equal(receipt.run.source_request_id,'browser-command');
 const readAccepted=await confirmation(confirmationId);assert(readAccepted.ok);assert.equal(readAccepted.value.run.id,run);
 const replay=await command(map,1);assert(replay.ok);assert.equal(replay.value.run.id,run);
 await page.evaluate(async id=>{await refresh(true);go('run:'+id);},run);
 await page.waitForSelector('#detail [data-status="running"]');
 assert.match(readFileSync(join(checkout,'issues/01-work.md'),'utf8'),/Drover claim: browser-command/);
 assert(existsSync(join(checkout,'issues/01-work.md.observed')));
 assert.match(await page.$eval('#detail',e=>e.innerText),/From map ticket 1/);
 // Start only the run-scoped bridge written by this dispatch; no agent CLI.
 const config=JSON.parse(readFileSync(tierPath(state,"state",`mcp/${run}.json`),'utf8')).mcpServers.drover;
 bridge=spawn(config.command,config.args,{env,stdio:['pipe','pipe','inherit']});
 let buffer='';const reply=new Promise(resolve=>bridge.stdout.on('data',data=>{buffer+=data;const line=buffer.split('\n').find(line=>line.includes('"id":1'));if(line)resolve(JSON.parse(line));}));
 bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params:{name:'drover_ask_question',arguments:{question:'Choose command fixture direction',choices:['blue','green'],wait_seconds:30}}})+'\n');
 await page.waitForSelector('#questions [data-status="waiting"]');
 const questions=(await api('/questions')).questions;assert.equal(questions.length,1);assert.equal(questions[0].run_id,run);
 await page.evaluate(()=>{const button=[...document.querySelectorAll('#questions button')].find(e=>e.textContent.trim()==='green');assertButton(button);function assertButton(button){if(!button)throw Error('answer button missing');button.click();}});
 const answer=await Promise.race([reply,new Promise((_,reject)=>answerTimer=setTimeout(()=>reject(Error('same-run answer deadline')),35000))]);
 assert.match(answer.result.content[0].text,/green/);
 assert.equal((await api('/run-summaries/v1')).runs.length,1);
 assert.equal(readFileSync(log,'utf8').match(/tab create/g).length,1);
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',browser:await browser.version(),checks:['command authentication challenge','read-only exact preview leaves source/runs unchanged','explicit one-use CLI confirmation preserves original request ID','command dispatch','same request reconciliation','claim before launch','source-linked run in browser','exact-run question and browser answer'],limitation:'Synthetic Herdr/worker; no upstream agent model was run.'}));
}finally{clearTimeout(answerTimer);await stop(bridge);await browser?.close();await stop(hub);rmSync(dir,{recursive:true,force:true});}
