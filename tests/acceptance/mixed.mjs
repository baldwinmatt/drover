import {loginWhenReady} from '../browser/login.mjs';
import {fileURLToPath} from 'node:url';
import {dirname,resolve} from 'node:path';
import puppeteer from '../browser/node_modules/puppeteer-core/lib/puppeteer/puppeteer-core.js';
import {spawn,execFileSync} from 'node:child_process';
import {mkdtempSync,mkdirSync,writeFileSync,readFileSync,existsSync,rmSync} from 'node:fs';
import assert from 'node:assert/strict';
import net from 'node:net';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync('/private/tmp/drover-mixed-'),checkout=dir+'/checkout',state=dir+'/state',session='drover-mixed-'+Date.now();mkdirSync(checkout);mkdirSync(checkout+'/issues');
writeFileSync(checkout+'/map.md','# Synthetic live map\n\n## Decisions so far\n');
writeFileSync(checkout+'/issues/01-agent-ask.md','# Report the synthetic fixture\nType: build\nStatus: open\n\n## Demo outcome\nDo not edit files. Use drover_report_status to report map_fixture_ready. Then call drover_ask_question with text "Which synthetic map option?" and choices blue and green. Use wait_seconds 1. If no answer arrives, end this turn; do not poll. When woken later retrieve the saved answer by question ID, report map_received_<answer> and stop. This fixture proves the exact ticket context; do not choose any other ticket.\n');
writeFileSync(checkout+'/issues/02-eligible.md','# Another eligible ticket\nType: task\nStatus: open\n');
writeFileSync(checkout+'/issues/03-blocked.md','# Blocked ticket\nType: task\nStatus: open\nBlocked by: 1\n');
writeFileSync(checkout+'/issues/04-external.md','# External claim\nType: task\nStatus: claimed\n');
const document=checkout+'/proposal.md';writeFileSync(document,'# Synthetic release proposal\n\nThe original prose says release the sample in blue.\n\n## Open comment thread\n\n- Owner — OPEN, unresolved: blue is obsolete. Use green for the release instead. This comment materially changes the recommendation; mention it in your TL;DR and ask for next instructions.\n\nThis is a synthetic fixture, not a real release. Do not edit any file.\n');
const linuxLocal=process.env.DROVER_ACCEPTANCE_LINUX_LOCAL==='1';
const target=process.env.DROVER_ACCEPTANCE_SSH_TARGET,ssh=process.env.DROVER_ACCEPTANCE_SSH_BIN??'ssh';
const remoteBin=process.env.DROVER_ACCEPTANCE_REMOTE_BIN??'drover';
assert(target && /^[a-zA-Z0-9_./~@:=+,-]+$/.test(target)&&!target.startsWith('-'),'explicit safe SSH target required');
assert(/^[a-zA-Z0-9_./~@:=+,-]+$/.test(remoteBin)&&!remoteBin.startsWith('-'),'safe remote binary required');
const remoteSession=session+'-linux',remoteCheckout='/tmp/'+session+'-checkout',remoteState='/tmp/'+session+'-spoke';
const quote=value=>"'"+String(value).replaceAll("'","'\\''")+"'";
const remote=(...args)=>execFileSync(ssh,['-o','BatchMode=yes',target,args.map(quote).join(' ')],{encoding:'utf8',timeout:20000});
const script=input=>execFileSync(ssh,['-o','BatchMode=yes',target,'sh'],{input,encoding:'utf8',timeout:20000});
const remoteHerdr=(...args)=>remote('herdr','--session',remoteSession,...args);
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
let server,hub,browser;const pause=ms=>new Promise(r=>setTimeout(r,ms));
const herdr=(...args)=>execFileSync('herdr',['--session',session,...args],{encoding:'utf8',timeout:15000});
try{
 remote('mkdir','-p',remoteCheckout,remoteState);
 execFileSync(ssh,['-o','BatchMode=yes',target,'tar','xf','-','-C',remoteCheckout],{input:execFileSync('tar',['cf','-','-C',checkout,'.'],{env:{...process.env,COPYFILE_DISABLE:'1'}}),timeout:20000});
 script(`nohup herdr --session ${remoteSession} server >${remoteState}/herdr.log 2>&1 </dev/null &\n`);
 for(let i=0;;i++){try{remoteHerdr('api','snapshot');break;}catch{}assert(i<100,'remote named Herdr startup');await pause(100);}
 remoteHerdr('workspace','create','--cwd',remoteCheckout,'--label','Drover mixed-host synthetic demo','--no-focus');
 script(`nohup ${remoteBin} ${linuxLocal?'hub':'spoke'} --state-dir ${remoteState} --herdr-session ${remoteSession} ${linuxLocal?'--listen 127.0.0.1:'+port:''} >${remoteState}/spoke.log 2>&1 </dev/null &
echo $! >${remoteState}/owned-spoke.pid
`);
 if(!linuxLocal) {
 server=spawn('herdr' ,['--session',session,'server'],{stdio:'ignore'});
 for(let i=0;;i++){try{herdr('api','snapshot');break;}catch{}assert(i<100,'named server startup timed out');await pause(100);}
 herdr('workspace','create','--cwd',checkout,'--label','Drover release synthetic demo','--no-focus');
 }
 hub=linuxLocal?spawn(ssh,['-o','BatchMode=yes','-N','-L',`${port}:127.0.0.1:${port}`,target],{stdio:'ignore'}):spawn(root+'/target/debug/drover',['hub','--state-dir',state,'--herdr-session',session,'--listen',`127.0.0.1:${port}`,'--host','linux='+target,'--ssh-bin',ssh,'--remote-drover',remoteBin,'--spoke-socket',remoteState+'/spoke.sock'],{stdio:'ignore'});
 for(let i=0;;i++){try{if((linuxLocal||existsSync(state+'/auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100,'hub startup timed out');await pause(100);}
 browser=await puppeteer.launch({executablePath:'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',headless:true,args:['--no-sandbox']});const page=await browser.newPage();
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,linuxLocal?remote('cat',remoteState+'/auth-token').trim():readFileSync(state+'/auth-token','utf8').trim());await page.waitForSelector('#project-name',{visible:true});
 const api=async(path,body)=>page.evaluate(async(p,b)=>{const r=await fetch('/api'+p,{method:b===undefined?'GET':'POST',headers:{'Content-Type':'application/json'},body:b===undefined?undefined:JSON.stringify(b)});const v=await r.json();if(!r.ok)throw Error(JSON.stringify(v));return v;},path,body);
 const click=async text=>page.evaluate(t=>{const b=[...document.querySelectorAll('button')].find(b=>b.textContent.trim()===t);if(!b)throw Error('button absent: '+t);b.click();},text);
 if(!linuxLocal) for(let i=0;;i++){const h=(await api('/hosts')).hosts.find(h=>h.id==='linux');if(h?.state==='connected'){assert.equal(h.herdr_session,remoteSession);break;}assert(i<100,'SSH spoke not connected');await pause(200);}
 const p=(await api('/projects' ,{name:'Live planning fixture'})).project.id,w=(await api('/projects/'+p+'/workstreams',{name:'Map and document demo'})).workstream.id;
 await api('/projects/'+p+'/execution',{default_host:linuxLocal?'local':'linux',checkouts:linuxLocal?{local:remoteCheckout}:{linux:remoteCheckout}});const map=(await api('/projects/'+p+'/maps',{host:linuxLocal?'local':'linux',path:'map.md',workstream_id:w})).map.id;
 await page.reload();await page.waitForSelector(`#rail [data-sel="proj:${p}"]`);await page.click(`#rail [data-sel="proj:${p}"]`);await page.waitForSelector(`#rail [data-sel="map:${map}"]`);await page.click(`#rail [data-sel="map:${map}"]`);
 const first='[data-map-ticket="1"] [data-source-preview]';await page.waitForSelector(first);await page.$eval(first,f=>f.requestSubmit());await page.waitForSelector('[data-confirm-source]');await click('Claim and dispatch');await page.waitForSelector('#detail [data-status]',{timeout:20000});
 const waitRun=async predicate=>{for(let i=0;i<180;i++){const runs=(await api('/runs')).runs,run=runs.at(-1);if(run?.awaiting_owner==='trust_folder'&&!run.trust_request_id){
 const observed=JSON.parse(remoteHerdr('api','snapshot')).result.snapshot;
 assert(observed.tabs.some(t=>t.label==='claude '+run.id),'owned remote run label missing');
 const screen=remoteHerdr('agent','read',run.pane_id,'--source','recent-unwrapped','--lines','40');
 if(!(screen.includes(remoteCheckout)&&screen.includes('No, exit')&&screen.includes('Yes, I trust this folder'))) { await pause(200); continue; }
 if(/❯\s*No, exit/.test(screen))remoteHerdr('agent','send-keys',run.pane_id,'down','enter');
 else if(/❯\s*Yes, I trust this folder/.test(screen))remoteHerdr('agent','send-keys',run.pane_id,'enter');
 else throw Error('unrecognized remote trust selection');
 }if(run?.trust_request_id){await page.evaluate(id=>{const b=document.querySelector('[data-trust="'+id+'"][data-allow="true"]');if(b)b.click();},run.id);}if(run&&predicate(run))return run;if(run?.status==='failed')throw Error(run.detail);await pause(1000);}throw Error('run wait timed out');};
 const mapRun=await waitRun(r=>r.reported_status?.includes('map_fixture_ready'));
 await page.waitForSelector('#questions [data-status="waiting"]',{timeout:60000});assert.match(await page.$eval('#questions',e=>e.innerText),/Which synthetic map option/);await pause(5000);await click('green');
 await waitRun(r=>r.id===mapRun.id&&r.reported_status?.includes('map_received_green'));assert.match(remote('cat',remoteCheckout+'/issues/01-agent-ask.md'),/Status: claimed/);assert.match(remote('cat',remoteCheckout+'/issues/04-external.md'),/Status: claimed/);
 await api('/artifacts/attach',{scope:{kind:'workstream',id:w},reference:{kind:'file',host:linuxLocal?'local':'linux',path:remoteCheckout+'/proposal.md'},group:'doc',title:'Release proposal with open comment'});
 await page.click(`#rail [data-sel="ws:${w}"]`);await page.waitForSelector('[data-read-document]');await page.click('[data-read-document]');await page.waitForSelector('[data-source-preview]');await page.$eval('[data-source-preview]',f=>f.requestSubmit());await page.waitForSelector('[data-confirm-source]');await click('Confirm document launch');
 const docRun=await waitRun(r=>r.source_preview?.source.kind==='document'&&r.reported_status?.startsWith('Ready for instructions:'));
 assert.match(docRun.reported_status,/green/i);assert.match(docRun.reported_status,/comment|supersed|obsolete|blue/i);
 await page.waitForSelector('#questions [data-status="waiting"]',{timeout:60000});const q=(await api('/questions')).questions.find(q=>q.run_id===docRun.id&&q.status==='waiting');assert(q,'document agent did not ask direction');
 await api('/questions/'+q.id+'/answer',{answer:q.choices.length?q.choices[0]:'The synthetic demo is complete. Stop without changing files.'});
 for(let i=0;;i++){const delivered=(await api('/questions')).questions.find(x=>x.id===q.id);if(delivered?.status==='delivered')break;assert(i<100,'document direction was not delivered');await pause(100);}
 await page.screenshot({path:dir+'/browser.png',fullPage:true});
 writeFileSync(dir+'/result.json',JSON.stringify({candidate:execFileSync('git',['rev-parse','HEAD'],{cwd:root,encoding:'utf8'}).trim(),session,remoteSession,remoteCheckout,remoteState,state,checkout,topology:linuxLocal?'Linux single-host':'macOS hub/Linux spoke',remote_approval_mode:linuxLocal?'verified local trust controls or Open pane fallback':'Open pane fallback via explicitly named test Herdr session',authenticated_remote_conversation:true,map_id:map,map_run:mapRun.id,document_run:docRun.id,document_summary:docRun.reported_status,question:q.text,real_claude:true,real_herdr:true},null,2));
 console.log('EVIDENCE',dir);
 console.log('REAL PLANNING DEMO PASSED: browser map claim/dispatch and structured answer; actual document TLDR reflects open green comment and asks direction');
}finally{await browser?.close();hub?.kill();if(!linuxLocal)try{herdr('server','stop');}catch{}server?.kill();try{remoteHerdr('server','stop');}catch{}
 try{script(`pid=$(cat ${remoteState}/owned-spoke.pid)
case "$pid" in ''|*[!0-9]*) exit 1;; esac
if test -r /proc/$pid/cmdline && grep -zFx -- '${remoteState}' /proc/$pid/cmdline >/dev/null; then kill "$pid"; fi
`);}catch{}
}
