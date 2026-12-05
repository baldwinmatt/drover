import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Ticket25: actual HTTP/Chrome; synthetic dependencies by default. No auth checks.
// --live-herdr adds only a uniquely owned empty TUI session, never an agent turn.
import {activate,setValue} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import puppeteer from 'puppeteer-core';
import {spawn,spawnSync,execFileSync} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync,chmodSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),state=mkdtempSync(join(realpathSync(tmpdir()),'d25-'));
const binary=process.env.DROVER_BINARY??join(root,'target/debug/drover');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const live=process.argv.includes('--live-herdr'),session=live?'drover-doctor25-'+Date.now():'demo',pause=ms=>new Promise(r=>setTimeout(r,ms));
const missingClaude=join(state,'missing-claude');if(!live)writeFileSync(missingClaude,'synthetic version failure');
const env={...process.env};delete env.HERDR_SESSION;delete env.HERDR_SOCKET_PATH;delete env.HERDR_MACHINE;
// Default fixtures own their version-only dependencies; no caller PATH wrapper.
if(!live){
 const tools=join(state,'version-only-tools');mkdirSync(tools,{mode:0o700});
 for(const [name,version] of [['claude','2.1.336'],['codex','0.1.0'],['opencode','1.0.0']]){
  const path=join(tools,name);writeFileSync(path,`#!/bin/sh\nif [ '${name}' = claude ] && [ -f '${missingClaude}' ]; then exit 127; fi\nif [ "$#" = 1 ] && [ "$1" = --version ]; then printf '%s\\n' '${version}'; exit 0; fi\nexit 93\n`,{mode:0o700});chmodSync(path,0o700);
 }
 env.PATH=tools+':'+(env.PATH??'');
}

const timeoutFlag=join(state,'slow-version'),sensitiveFlag=join(state,'sensitive-version'),probeLog=join(state,'diagnostic-calls'),herdr=join(state,'herdr');
const fake=join(root,'tests/fixtures/fake-herdr.sh');
writeFileSync(herdr,`#!/bin/sh
case "$1" in
 --version) printf '%s\n' version >> '${probeLog}'
  if [ -f '${timeoutFlag}' ]; then exec /bin/sleep 10; fi
  if [ -f '${sensitiveFlag}' ]; then printf 'herdr 0.9.5\nAuthorization: Bearer D25_SYNTHETIC_CREDENTIAL\n'; exit 0; fi;;
 integration) printf '%s\n' integration >> '${probeLog}';;
esac
exec '${fake}' "$@"
`,{mode:0o700});chmodSync(herdr,0o700);
writeFileSync(join(state,'config.json'),JSON.stringify({revision:0,config:{hosts:{offline:{target:'d25-synthetic-unreachable',herdr_target:{backend:'tui',session:'remote-demo',socket:null,machine:null}}},restart:{ssh_bin:'/usr/bin/false'}}}));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence)mkdirSync(evidence,{recursive:true});
let hub,browser,server,failed=false;
try {
 if(live){
  assert.equal(process.env.HERDR_ENV,'1','native fixture requires explicit Herdr environment');
  const absent=spawnSync('herdr',['--session',session,'pane','list'],{env,encoding:'utf8',timeout:10000});assert(absent.status!==0&&/server_not_running/.test(absent.stderr),'requires unused exact owned session');
  server=spawn('herdr',['--session',session,'server'],{env,stdio:'ignore'});
  let workspace;for(let i=0;i<100;i++){try{workspace=JSON.parse(execFileSync('herdr',['--session',session,'workspace','create','--cwd',state,'--label','Doctor25 read-only demo','--no-focus'],{env,encoding:'utf8',stdio:['ignore','pipe','ignore'],timeout:10000}));break;}catch{await pause(100);}}
  assert(workspace?.result?.root_pane,'owned empty workspace is ready');
 }
 hub=spawn(binary,['hub','--state-dir',state,'--herdr-session',session,'--herdr-bin',live?'herdr':herdr,'--listen',`127.0.0.1:${port}`],{env,stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(join(state,'auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'owned hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});const page=await browser.newPage(),errors=[],requests=[];page.setDefaultTimeout(25000);page.on('pageerror',e=>errors.push(String(e)));page.on('request',r=>requests.push({url:r.url(),method:r.method()}));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(join(state,'auth-token'),'utf8').trim());await page.waitForSelector('#project-name');
 await activate(page,'[data-sel="settings:hub"]');await page.waitForSelector('[data-doctor-panel]');
 await setValue(page,'[data-key="settings:default-instructions"]','Retained diagnostics draft');
 const count=()=>requests.filter(r=>r.url.endsWith('/api/diagnostics/local')).length;
 const writesBefore=requests.filter(r=>r.method==='POST').length;
 await activate(page,'[data-doctor-check]');await page.waitForSelector('[data-doctor-totals]');
 let report=await page.evaluate(()=>doctorResults.get('local').report);
 assert(report.checks.length>3);for(const c of report.checks){assert.equal(c.host,'local');assert.equal(c.target.session,session);assert(c.context&&c.method&&c.observed_ms);assert.equal(c.ok,c.outcome==='pass');}
 for(const outcome of ['pass','fail','warn','unable_to_determine'])assert.equal(report.totals[outcome],report.checks.filter(c=>c.outcome===outcome).length);
 if(!live){
  const cli=report.checks.find(c=>c.check==='claude version');assert.equal(cli.outcome,'fail');assert.equal(cli.remedy,'curl -fsSL https://claude.ai/install.sh | bash');assert.match(cli.guidance,/captured PATH/);
  const row='[data-doctor-check-name="claude version"]';assert.equal(await page.$eval(row+' [data-doctor-remedy]',e=>e.textContent),cli.remedy);assert.equal(await page.$eval(row+' [data-doctor-guidance]',e=>e.textContent),cli.guidance);rmSync(missingClaude);
 }
 assert(await page.$('[data-doctor-age] time[title]'),'age includes exact timestamp');
 assert.equal(await page.$eval('[data-key="settings:default-instructions"]',e=>e.value),'Retained diagnostics draft');
 const first=report.observed_ms,initialCount=count();await activate(page,'[data-doctor-check]');await page.waitForFunction(t=>doctorResults.get('local').report.observed_ms>t,{},first);assert.equal(count(),initialCount+1,'explicit re-check performs one read');
 assert.equal(requests.filter(r=>r.method==='POST').length,writesBefore,'diagnostics perform no writes');
 if(!live){
  writeFileSync(timeoutFlag,'synthetic timeout');const before=count();await activate(page,'[data-doctor-check]');await page.waitForFunction(()=>doctorResults.get('local').report.checks.some(c=>c.check==='herdr version'&&c.outcome==='unable_to_determine'));
  report=await page.evaluate(()=>doctorResults.get('local').report);assert.equal(report.checks.find(c=>c.check==='herdr version').ok,false);assert(report.totals.unable_to_determine>=1);await pause(700);assert.equal(count(),before+1,'polling never repeats diagnostics');rmSync(timeoutFlag);
  const beforePrivate=await page.evaluate(()=>doctorResults.get('local').report.observed_ms);writeFileSync(sensitiveFlag,'synthetic private output');await activate(page,'[data-doctor-check]');await page.waitForFunction(t=>doctorResults.get('local').report.observed_ms>t,{},beforePrivate);
  assert(!(await page.$eval('[data-doctor-panel]',e=>e.innerText)).includes('D25_SYNTHETIC_CREDENTIAL'));assert(!JSON.stringify(await page.evaluate(()=>doctorResults.get('local').report)).includes('D25_SYNTHETIC_CREDENTIAL'));rmSync(sensitiveFlag);
 }
 const calls=existsSync(probeLog)?readFileSync(probeLog,'utf8'):'';
 await page.select('[data-doctor-host]','offline');await activate(page,'[data-doctor-check]');await page.waitForSelector('[data-doctor-outcome="unable_to_determine"]');
 report=await page.evaluate(()=>doctorResults.get('offline').report);assert.equal(report.totals.pass,0);assert(report.checks.every(c=>c.host==='offline'&&c.target.session==='remote-demo'));assert.equal(report.checks[0].remedy,"ssh 'd25-synthetic-unreachable' ''\\''drover'\\'' --version'");assert.equal(existsSync(probeLog)?readFileSync(probeLog,'utf8'):'',calls,'remote failure does not run a Local probe');
 // A changed stored target invalidates prior observations and refuses fallback.
 await page.evaluate(async()=>{const {settings}=await api('/settings');const config=structuredClone(settings.stored);config.local_target={backend:'core',session:'unsupported-doctor',socket:null,machine:null};await post('/settings',{revision:settings.revision,config});await refresh(true);});
 await page.select('[data-doctor-host]','local');assert.match(await page.$eval('[data-doctor-panel]',e=>e.innerText),/Previous observations do not apply/);await activate(page,'[data-doctor-check]');await page.waitForSelector('[data-doctor-outcome="fail"]');report=await page.evaluate(()=>doctorResults.get('local').report);assert.equal(report.checks[0].target.backend,'core');assert.match(report.checks[0].detail,/unsupported/);
 await page.setViewport({width:390,height:844});assert(await page.$eval('[data-doctor-panel]',e=>e.scrollWidth<=e.clientWidth),'diagnostic results fit phone');
 if(evidence)await page.screenshot({path:join(evidence,live?'doctor-native-phone.png':'doctor-phone.png'),fullPage:true});
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',browser:await browser.version(),mode:live?'actual isolated Herdr + hub/Chrome, no agent turn':'synthetic dependencies + actual hub/Chrome',session,checks:['four outcomes and exact totals','host/target/context/method/time','explicit re-check and no poll resend','draft retention','bounded timeout','redacted details','remote failure without Local fallback','unsupported Core target','phone']}));
}catch(error){failed=true;writeFileSync(join(state,'fixture-failure.json'),JSON.stringify({name:error.name,message:String(error.message).replace(/D25_SYNTHETIC_CREDENTIAL/g,'[redacted]')},null,2),{mode:0o600});console.log(JSON.stringify({result:'failed',state,session,native:live}));throw error;}
finally {
 await browser?.close();if(hub?.exitCode===null&&hub.signalCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill('SIGTERM');await done;}
 if(server?.exitCode===null&&server.signalCode===null&&!failed){execFileSync('herdr',['--session',session,'server','stop'],{env,stdio:'ignore',timeout:10000});await Promise.race([new Promise(r=>server.once('exit',r)),pause(3000)]);assert.notEqual(server.exitCode,null,'owned Herdr server stopped');}
 if(!failed)rmSync(state,{recursive:true,force:true});else console.log(JSON.stringify({cleanup:'failed fixture retained for inspection',state,session,native:live}));
}
