// Only the hardwired synthetic Herdr fixture belongs in this private process group.
import assert from 'node:assert/strict';
import {spawn,execFile} from 'node:child_process';
import {promisify} from 'node:util';
import {lstatSync,realpathSync,writeFileSync,renameSync} from 'node:fs';
import {dirname,join,resolve,sep} from 'node:path';
import {fileURLToPath} from 'node:url';
const execute=promisify(execFile);
const fakeHerdr=resolve(dirname(fileURLToPath(import.meta.url)),'../fixtures/fake-herdr.sh');
const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));
const same=(before,after)=>after&&['pid','uid','birth'].every(key=>before[key]===after[key]);
async function observe(pid,timeout=1000) {
 try {
  const {stdout}=await execute('/bin/ps',['-p',String(pid),'-o','pid=,ppid=,pgid=,uid=,lstart=,stat=,comm='],{encoding:'utf8',timeout,env:{...process.env,LC_ALL:'C'}});
  const fields=stdout.trim().split(/\s+/);assert(fields.length>=11,'malformed owned process observation');
  return {pid:Number(fields[0]),ppid:Number(fields[1]),pgid:Number(fields[2]),uid:Number(fields[3]),birth:fields.slice(4,9).join(' '),status:fields[9],comm:fields.slice(10).join(' ')};
 }catch(error){if(error.code===1&&!error.stdout?.trim()&&!error.stderr?.trim())return null;throw error;}
}
export async function startSyntheticHub({binary,stateDir,fixtureRoot,listen,env=process.env}) {
 assert(typeof process.getuid==='function','synthetic lifecycle requires Unix ownership');
 assert(env.DROVER_REAL_HERDR!=='1'&&!env.DROVER_LIVE_HERDR_SESSION&&env.LIVE_HERDR!=='1','private-group helper is restricted to default synthetic fixtures');
 const root=realpathSync(fixtureRoot),rootInfo=lstatSync(root),uid=process.getuid();
 assert.equal(root,fixtureRoot);assert(rootInfo.isDirectory()&&rootInfo.uid===uid);
 assert(realpathSync(stateDir).startsWith(root+sep),'state must be inside the owned fixture root');
 assert.equal(realpathSync(binary),binary);assert(lstatSync(binary).isFile()&&!lstatSync(binary).isSymbolicLink());
 assert(lstatSync(fakeHerdr).isFile()&&!lstatSync(fakeHerdr).isSymbolicLink());
 const node=await observe(process.pid);assert(node&&node.uid===uid);
 const child=spawn(binary,['hub','--state-dir',stateDir,'--herdr-session','demo','--herdr-bin',fakeHerdr,'--listen',listen],{detached:true,stdio:'ignore',env});
 const recordPath=join(root,`synthetic-hub-${child.pid}.json`),seen=new Map(),history=new Map();
 let leader=null,stopping=null;
 const record={synthetic_only:true,uid,fixture_root:{path:root,device:rootInfo.dev,inode:rootInfo.ino,type:'directory'},node_group:node.pgid,node_identity:node,spawned_pid:child.pid,leader:null,phases:[],first_error:null};
 writeFileSync(recordPath,JSON.stringify(record,null,2)+'\n',{flag:'wx',mode:0o600});
 const save=()=>{const temporary=recordPath+'.tmp';writeFileSync(temporary,JSON.stringify({...record,seen:[...seen.values()],history:Object.fromEntries(history)},null,2)+'\n',{mode:0o600});renameSync(temporary,recordPath);};
 const remember=row=>{const old=seen.get(row.pid);if(row.uid!==uid||row.pgid!==child.pid||(old&&!same(old,row))){record.ownership_conflict={before:old??null,after:{...row}};throw Error('synthetic PID/UID/birth/group ownership changed');}if(!old)seen.set(row.pid,{...row});const display={ppid:row.ppid,pgid:row.pgid,status:row.status,comm:row.comm},values=history.get(row.pid)??[];if(!values.length||Object.keys(display).some(key=>values.at(-1)[key]!==display[key])){assert(values.length<32,'process transition limit');values.push({at_ms:Date.now(),...display});history.set(row.pid,values);}};
 const exit=new Promise(resolve=>{child.once('exit',(code,signal)=>resolve({code,signal}));child.once('error',error=>resolve({spawn_error:error.code??'spawn error'}));});
 async function members(remaining) {
  let stdout='';try{({stdout}=await execute('/usr/bin/pgrep',['-g',String(child.pid)],{encoding:'utf8',timeout:remaining()}));}catch(error){if(error.code!==1||error.stdout?.trim()||error.stderr?.trim())throw error;}
  const pids=stdout.trim()?stdout.trim().split(/\s+/).map(Number):[];assert(pids.length<=64&&pids.every(Number.isInteger),'invalid synthetic group inventory');
  const rows=[];for(const pid of pids){const row=await observe(pid,remaining());if(row){remember(row);rows.push(row);}}return rows;
 }
 const fail=error=>{record.first_error??={name:error.name,message:error.message};save();throw error;};
 try {
  leader=await observe(child.pid);record.startup_observation=leader;assert(leader&&leader.ppid===process.pid&&leader.pgid===child.pid&&leader.pgid!==node.pgid,'detached synthetic Hub group ownership unavailable');
  remember(leader);record.leader={...leader};record.phases.push({phase:'private-group-bound',at_ms:Date.now()});save();
 }catch(error){fail(error);}
 return {child,recordPath,ownership:{...leader},stop(){
  if(stopping)return stopping;
  stopping=(async()=>{
   const deadline=Date.now()+3000;
   const remaining=()=>{const left=deadline-Date.now();assert(left>0,'synthetic Hub teardown deadline');return Math.min(1000,left);};
   const bounded=async promise=>{let timer;try{return await Promise.race([promise,new Promise((_,reject)=>{timer=setTimeout(()=>reject(Error('synthetic Hub exit deadline')),Math.max(1,deadline-Date.now()));})]);}finally{clearTimeout(timer);}};
   try {
    let current=await observe(child.pid,remaining());
    if(current){if(!same(leader,current)||current.pgid!==leader.pgid){record.ownership_conflict={before:{...leader},after:{...current}};throw Error('synthetic Hub ownership changed before teardown');}remember(current);}
    const initial=await members(remaining);
    if(!current){if(initial.length)record.unbound_group={leader_before:{...leader},leader_after:null,members:initial};assert.equal(initial.length,0,'Hub exited before its surviving group could be freshly bound');}
    else {
     current=await observe(child.pid,remaining());if(!same(leader,current)||current.pgid!==child.pid||current.pgid===node.pgid){record.ownership_conflict={before:{...leader},after:current};throw Error('group no longer bound to the owned live Hub');}
     // Detached creation and the fresh leader bind this private session. A process
     // outside that session cannot join it; all observed members have the same UID.
     record.phases.push({phase:'verified-private-group-SIGTERM',at_ms:Date.now(),pgid:child.pid});save();process.kill(-child.pid,'SIGTERM');
    }
    await bounded(exit);
    for(;;){const rows=await members(remaining);if(!rows.length)break;await pause(Math.min(10,remaining()));}
    for(const row of seen.values()){const after=await observe(row.pid,remaining());if(after!==null){record.ownership_conflict={before:{...row},after};throw Error('recorded owned PID remains or was reused; preserve fixture');}}
    record.phases.push({phase:'hub-reaped-and-private-group-absent',at_ms:Date.now()});save();
   }catch(error){fail(error);}
  })();return stopping;
 }};
}
