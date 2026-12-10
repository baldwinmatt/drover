// Opt-in actual native admission probe. Never uses a model work prompt or owner sessions.
import {spawn,execFileSync} from 'node:child_process';
import {mkdtempSync,mkdirSync,writeFileSync,readFileSync,existsSync,chmodSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import {randomUUID} from 'node:crypto';
import assert from 'node:assert/strict';
import net from 'node:net';
import {authTokenPath,hubSocket,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const uuid=process.env.DROVER_RESUME_LIVE_UUID,cwd=process.env.DROVER_RESUME_LIVE_CWD;
assert.equal(process.env.HERDR_ENV,'1');assert(uuid&&cwd,'Provide an explicitly owned persisted local-only conversation UUID and its canonical cwd');assert.equal(realpathSync(cwd),cwd);
const session='dv11-resume20-e2e-'+Date.now(),dir=mkdtempSync(join(realpathSync(tmpdir()),'d20-e2e-'));chmodSync(dir,0o700);const state=join(dir,'state'),calls=join(dir,'calls.jsonl'),admitted=join(dir,'resume-admitted');mkdirSync(state,{mode:0o700});
const pause=ms=>new Promise(r=>setTimeout(r,ms)),env={...process.env};delete env.HERDR_SESSION;delete env.HERDR_SOCKET_PATH;
const herdr=execFileSync('which',['herdr'],{encoding:'utf8'}).trim(),binary=process.env.DROVER_BINARY??join(root,'target/debug/drover');
const native=(...args)=>{const raw=execFileSync(herdr,['--session',session,...args],{env,encoding:'utf8',timeout:30000,stdio:['ignore','pipe','pipe']});return raw.trim()?JSON.parse(raw):null;};
const adapter=join(dir,'herdr-safety.py');writeFileSync(adapter,`#!/usr/bin/env python3
import json,os,shlex,subprocess,sys,time
args=sys.argv[1:]
with open(${JSON.stringify(calls)},'a') as out: out.write(json.dumps({'op':args[2:4]})+'\\n')
if args[2:4]==['agent','prompt'] and args[-1]!='/exit':
 with open(${JSON.stringify(calls)},'a') as out: out.write(json.dumps({'unexpected_prompt':True})+'\\n')
 sys.stderr.write('unexpected model prompt refused by native test safety guard\\n');sys.exit(1)
if args[2:4]==['agent','start']:
 if '--' not in args: args.append('--')
 args+=['--strict-mcp-config','--resume',${JSON.stringify(uuid)}]
if args[2:4]==['pane','run']:
 argv=shlex.split(args[-1]);allowed={'--mcp-config','--append-system-prompt','--allowedTools','--model','--resume'};i=1
 if not os.path.isabs(argv[0]): raise RuntimeError('not an absolute executable')
 while i<len(argv):
  if argv[i]=='--strict-mcp-config':i+=1;continue
  if argv[i] not in allowed or i+1==len(argv):raise RuntimeError('unexpected positional native input')
  i+=2
 result=subprocess.run([${JSON.stringify(herdr)}]+args)
 if result.returncode==0:
  open(${JSON.stringify(admitted)},'w').write('actual absolute native command admitted; reply deliberately delayed')
  time.sleep(3)
 sys.exit(result.returncode)
os.execv(${JSON.stringify(herdr)},[${JSON.stringify(herdr)}]+args)
`);chmodSync(adapter,0o700);
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Owned production Resume'}],workstreams:[{id:'w',project_id:'p',name:'No model prompt'}],runs:[]}));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
let server,hub,cookie,origin,resumed;const result={session,dir,uuid,cwd,modelWorkPrompt:false};
const stopHub=async()=>{if(hub&&hub.exitCode===null&&hub.signalCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}};
const startHub=async()=>{hub=spawn(binary,['hub','--state-dir',state,'--herdr-session',session,'--herdr-bin',adapter,'--listen',`127.0.0.1:${port}`],{env,stdio:'ignore'});for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}const r=await fetch(`http://127.0.0.1:${port}/api/login`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({token:readFileSync(authTokenPath(state),'utf8').trim()})});assert(r.ok);cookie=r.headers.get('set-cookie').split(';')[0];};
const api=async(path,body,allowRefusal=false)=>{const r=await fetch(`http://127.0.0.1:${port}/api`+path,{method:body===undefined?'GET':'POST',headers:{cookie:cookie??'','Content-Type':'application/json'},body:body===undefined?undefined:JSON.stringify(body)});const value=await r.json();if(!allowRefusal)assert(r.ok&&value.ok!==false,path+': '+JSON.stringify(value));return value;};
try{
 server=spawn(herdr,['--session',session,'server'],{env,stdio:'ignore'});for(let i=0;;i++){try{native('api','snapshot');break;}catch{}assert(i<100);await pause(100);}native('workspace','create','--cwd',cwd,'--label','Owned production Resume','--no-focus');
 await startHub();const launched=await api('/workstreams/w/runs',{cwd,cli:'claude',host:'local'});const id=launched.run.id;let controls;
 for(let i=0;;i++){const run=(await api('/runs/'+id+'/detail/v1')).run;const read=await api('/runs/'+id+'/controls',undefined,true);if(read.ok&&read.controls.exit.enabled&&run.native_session){origin=run;controls=read.controls;break;}assert(!run.awaiting_owner,'Never answer trust or approval');assert(i<250,'no verified original native proof');await pause(200);}
 assert.equal(origin.agent_session,uuid);assert.equal((await api('/runs/'+id+'/continuations')).continuation.resume.enabled,false,'a live original cannot be resumed');
 const rpc=op=>new Promise((resolve,reject)=>{const s=net.connect(hubSocket(state));let b='';s.on('connect',()=>s.write(JSON.stringify(op)+'\n'));s.on('data',d=>{b+=d;if(b.includes('\n')){s.end();resolve(JSON.parse(b.split('\n')[0]));}});s.on('error',reject);});
 assert((await rpc({op:'report_status',run_id:id,message:'Synthetic prior completion marker; no model task',completed:true})).ok);
 const q=await rpc({op:'ask_question',run_id:id,text:'Owned preserved question',choices:[]});assert(q.ok);
 controls=(await api('/runs/'+id+'/controls')).controls;assert(controls.exit.enabled);await api('/runs/'+id+'/controls',{request_id:'owned-exit-'+randomUUID(),action:'exit',expected:controls.identity});
 for(let i=0;;i++){const run=(await api('/runs/'+id+'/detail/v1')).run;if(run.exited_ms){origin=run;break;}assert(i<100);await pause(100);}
 for(let i=0;;i++){try{process.kill(origin.native_session.identity.process.pid,0);}catch(error){assert.equal(error.code,'ESRCH');break;}assert(i<100,'original native PID still alive; refusing a second copy');await pause(50);}
 await api('/questions/'+q.question.id+'/answer',{answer:'Owned answer retained for the same conversation'});
 const expected=(await api('/runs/'+id+'/continuations/preview',{action:'resume'})).continuation_preview;assert.equal(expected.native_session.identity.conversation,uuid);
 const request={request_id:'owned-resume-'+randomUUID(),expected};const accepted=await api('/continuation-requests',request);assert.equal(accepted.run.id,id);assert.equal(accepted.run.status,'launching');
 for(let i=0;!existsSync(admitted);i++){assert(i<150,'absolute native command never admitted');await pause(50);}
 // Simulate loss after actual external admission. Restart only the owned hub; never repeat the launch.
 await stopHub();await startHub();const retried=await api('/continuation-requests',request);assert.equal(retried.run.id,id);
 for(let i=0;;i++){await api('/continuation-requests/'+request.request_id,undefined,true);const run=(await api('/runs/'+id+'/detail/v1')).run;if(run.status==='running'&&run.native_session.identity.process.pid!==origin.native_session.identity.process.pid){resumed=run;break;}assert(i<250,JSON.stringify({status:run.status,detail:run.detail}));await pause(200);}
 assert.equal(resumed.id,origin.id);assert.equal(resumed.created_ms,origin.created_ms);assert.equal(resumed.agent_session,uuid);assert.deepEqual(resumed.launch,origin.launch);assert.deepEqual(resumed.herdr_target,origin.herdr_target);assert.equal(resumed.completed_ms,null);assert.equal(resumed.reported_status,null);assert.notEqual(resumed.pane_id,origin.pane_id);
 const question=(await api('/questions')).questions.find(x=>x.id===q.question.id);assert.equal(question.answer,'Owned answer retained for the same conversation');assert.equal(question.status,'answer_saved');assert.equal(question.wake_outcome,null);
 const callsText=readFileSync(calls,'utf8'),ops=callsText.trim().split('\n').map(x=>JSON.parse(x));assert(!ops.some(x=>x.unexpected_prompt));assert.equal(ops.filter(x=>x.op.join(' ')==='pane run').length,1);assert.equal(ops.filter(x=>x.op.join(' ')==='agent start').length,1);
 const view=(await api('/runs/'+id+'/controls')).controls;assert.equal(view.exit.enabled,false,'unknown readiness cannot manufacture Exit capability');
 result.passed=true;result.runId=id;result.originalPid=origin.native_session.identity.process.pid;result.resumedPid=resumed.native_session.identity.process.pid;result.nativeVersion=resumed.native_session.identity.cli_version;result.originalPane=origin.pane_id;result.resumedPane=resumed.pane_id;result.sameFile=origin.native_session.identity.process.image.inode===resumed.native_session.identity.process.image.inode;result.scope='Actual same-run production preview/confirmation, absolute invocation, restart/reply-loss reconciliation and actual peer/foreground/image/UUID binding; no idle capability inferred';
 console.log(JSON.stringify(result));
}finally{
 await stopHub();try{native('server','stop');}catch{}
 if(server?.exitCode===null&&server?.signalCode===null)await Promise.race([new Promise(r=>server.once('exit',r)),pause(5000)]);
 result.cleaned={hub:!hub||hub.exitCode!==null||hub.signalCode!==null,server:!server||server.exitCode!==null||server.signalCode!==null};writeFileSync(join(dir,'result.json'),JSON.stringify(result,null,2));console.log('Owned production evidence: '+dir);
}
