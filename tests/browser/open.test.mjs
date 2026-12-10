import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Ticket23: actual Chrome uses the real local CLI mint and existing session.
// --live-herdr manually owns an isolated TUI; Drover never starts that server.
import puppeteer from 'puppeteer-core';
import {spawn,spawnSync,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {tierPath,authTokenPath,seedConfig} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const binary=process.env.DROVER_BINARY||join(root,'target/debug/drover');
const dir=mkdtempSync(join(realpathSync(tmpdir()),'d23-'));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const live=process.argv.includes('--live-herdr'),expiry=process.argv.includes('--expiry');
const session=`drover-open-${Date.now()}`,env={...process.env};
for(const key of ['HERDR_SOCKET_PATH','HERDR_SESSION','HERDR_MACHINE'])delete env[key];
const pause=ms=>new Promise(r=>setTimeout(r,ms));
const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
seedConfig(dir,{restart:{listen:'127.0.0.1:0',herdr_bin:live?'herdr':join(root,'tests/fixtures/fake-herdr.sh'),herdr_session:session}});
let hub,browser,server,base,ownedPane;
const stop=async()=>{if(hub?.exitCode===null&&hub.signalCode===null){const exit=new Promise(r=>hub.once('exit',r));hub.kill('SIGTERM');await exit;}};
const start=async()=>{
 hub=spawn(binary,['hub','--state-dir',dir],{env,stdio:'ignore'});
 for(let i=0;i<100;i++){
  if(existsSync(tierPath(dir,'state','login-control.json'))){const result=spawnSync(binary,['open','--state-dir',dir,'--no-browser'],{env,encoding:'utf8',timeout:2000});if(result.status===0){const url=result.stdout.split('\n').find(l=>l.startsWith('http://'));base=new URL(url).origin;return;}}
  assert.equal(hub.exitCode,null,'hub startup');await pause(100);
 }throw Error('hub startup timeout');
};
const mint=()=>{const result=spawnSync(binary,['open','--state-dir',dir,'--no-browser'],{env,encoding:'utf8',timeout:5000});assert.equal(result.status,0,result.stderr);assert(result.stdout.includes('ssh -N -L'));return result.stdout.split('\n').find(l=>l.startsWith('http://'));};
try{
 if(live){assert.equal(process.env.HERDR_ENV,'1');const result=spawnSync('herdr',['--session',session,'pane','list'],{env,encoding:'utf8',timeout:10000});assert(result.status!==0&&result.stderr.includes('server_not_running'),'requires unused isolated Herdr session');}
 await start();
 if(live){const result=spawnSync('herdr',['--session',session,'pane','list'],{env,encoding:'utf8',timeout:10000});assert(result.status!==0&&result.stderr.includes('server_not_running'),'hub must not auto-start Herdr');server=spawn('herdr',['--session',session,'server'],{env,stdio:'ignore'});let workspace;for(let i=0;i<100;i++){try{workspace=JSON.parse(execFileSync('herdr',['--session',session,'workspace','create','--cwd',dir,'--label','browser-login-demo','--no-focus'],{env,encoding:'utf8',timeout:10000,stdio:['ignore','pipe','ignore']}));break;}catch{await pause(100);}}assert(workspace?.result?.root_pane);ownedPane=workspace.result.root_pane.pane_id;}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 let page=await browser.newPage();page.setDefaultTimeout(10000);
 const url=mint();await page.goto(url);await page.waitForSelector('#project-name');assert.equal(page.url(),base+'/');
 const cookies=await browser.cookies();const cookie=cookies.find(c=>c.name===`drover_session_${new URL(base).port}`);assert(cookie?.httpOnly);assert.equal(cookie.sameSite,'Strict');
 assert.equal((await page.evaluate(async()=>await(await fetch('/api/session')).json())).authenticated,true);
 // A second browser context has no session and cannot redeem the used ticket.
 const other=await browser.createBrowserContext();const clean=await other.newPage();await clean.goto(url);assert.equal(clean.url(),base+'/');assert.equal((await clean.evaluate(async()=>await(await fetch('/api/session')).json())).authenticated,false);
 await clean.goto(mint());await clean.waitForSelector('#project-name');
 if(live){let found=false;for(let i=0;i<100;i++){const panes=await clean.evaluate(async()=>await(await fetch('/api/panes')).json());if(JSON.stringify(panes).includes(ownedPane)){found=true;break;}await pause(100);}assert(found,'owned real Herdr pane visible through authenticated UI');}
 if(evidence)await clean.screenshot({path:join(evidence,live?'open-native.png':'open-chrome.png'),fullPage:true});
 const pending=mint();await stop();await start();await clean.goto(pending.replace(new URL(pending).origin,base));assert.equal((await clean.evaluate(async()=>await(await fetch('/api/session')).json())).authenticated,false);
 if(expiry){const expired=mint();console.log('Waiting for actual 60-second ticket expiry');await pause(31000);console.log('Expiry check remains active');await pause(30000);await clean.goto(expired);assert.equal((await clean.evaluate(async()=>await(await fetch('/api/session')).json())).authenticated,false);}
 // Existing manual login is still usable after ticket rejection.
 await clean.goto(base);await clean.evaluate(async(token)=>{const r=await fetch('/api/login',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({token})});if(!r.ok)throw Error('manual login failed');},readFileSync(authTokenPath(dir),'utf8').trim());
 assert.equal((await clean.evaluate(async()=>await(await fetch('/api/session')).json())).authenticated,true);
 console.log(JSON.stringify({result:'passed',browser:await browser.version(),mode:live?'actual isolated Herdr + Chrome':'synthetic Herdr + Chrome',expiry,checks:['CLI-minted ticket','HttpOnly SameSite Strict','URL redirect','new ticket repeat login','replay refusal','restart invalidation','manual login recovery',...(live?['no Herdr auto-start','owned native pane visible']:[])]}));
}finally{await browser?.close();await stop();if(server?.exitCode===null&&server.signalCode===null){try{execFileSync('herdr',['--session',session,'server','stop'],{env,stdio:'ignore',timeout:10000});}finally{await Promise.race([new Promise(r=>server.once('exit',r)),pause(3000)]);if(server.exitCode===null&&server.signalCode===null)server.kill('SIGKILL');}}rmSync(dir,{recursive:true,force:true,maxRetries:10,retryDelay:100});}
