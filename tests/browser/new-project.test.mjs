// Drives the new project wizard in headless Chrome: a real hub and spoke, the
// SSH relay through a fake ssh, and real directories and git. Run `cargo build`
// first, then `npm test`.
import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdirSync,readFileSync,rmSync,writeFileSync} from 'node:fs';
import net from 'node:net';
import {dirname,join,resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {authTokenPath} from './tiers.mjs';
import {freePort,tempDir} from './fixture.mjs';
import {activate,setValue} from './actions.mjs';

const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),bin=join(root,'target/debug/drover');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium','/usr/bin/chromium-browser'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found: set CHROME_PATH');
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const listening=port=>new Promise(r=>net.connect(port,'127.0.0.1').on('connect',function(){this.end();r(true);}).on('error',()=>r(false)));

const dir=tempDir('drover-wizard-');
const spokeDir=join(dir,'spoke'),hubDir=join(dir,'hub'),panes=join(dir,'panes.json'),existing=join(dir,'existing');
for(const d of [spokeDir,hubDir,existing]) mkdirSync(d);
writeFileSync(panes,JSON.stringify({result:{panes:[]}}));
const fakeHerdr=join(root,'tests/fixtures/fake-herdr.sh');
const spoke=spawn(bin,['spoke','--state-dir',spokeDir,'--herdr-session','demo','--herdr-bin',fakeHerdr],{stdio:'ignore',env:{...process.env,FAKE_HERDR_PANES:panes}});
const port=await freePort();
const hub=spawn(bin,['hub','--state-dir',hubDir,'--herdr-session','demo','--herdr-bin',fakeHerdr,'--listen',`127.0.0.1:${port}`,
  '--host','linux=fakehost','--ssh-bin',join(root,'tests/fixtures/fake-ssh.sh'),'--remote-drover',bin,'--spoke-socket',join(spokeDir,'spoke.sock')],{stdio:'ignore'});
let browser;
try {
  for(let i=0;;i++){
    if(existsSync(authTokenPath(hubDir))&&await listening(port))break;
    assert(i<100&&hub.exitCode===null,'hub did not start');await sleep(100);
  }
  browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
  const page=await browser.newPage(),errors=[];
  page.on('pageerror',e=>errors.push(String(e)));
  await page.goto(`http://127.0.0.1:${port}/`);
  await loginWhenReady(page,readFileSync(authTokenPath(hubDir),'utf8').trim());
  await page.waitForSelector('#project-name');
  await page.waitForFunction(()=>/Connected/.test(document.querySelector('#rail [data-sel="host:linux"]')?.textContent),{timeout:20000});
  // Each step acts inside one evaluation: a poll redraw cannot replace a node in between.
  const set=async(key,value)=>{await page.waitForSelector(`[data-key="${key}"]`);await setValue(page,`[data-key="${key}"]`,value);};
  const press=async selector=>{await page.waitForSelector(selector+':not([disabled])');await activate(page,selector);};
  const step=n=>page.waitForFunction(n=>document.querySelector('#detail')?.textContent.includes(`Step ${n} of 4`),{},n);
  const status=(host,pattern)=>page.waitForFunction((host,source)=>new RegExp(source).test(document.querySelector(`[data-path-status="${host}"]`)?.textContent??''),{},host,pattern.source);
  const next='[data-wizard="next"]';

  await press('#rail [data-open-wizard]');await step(1);
  await press(next);
  await page.waitForFunction(()=>/friendly name/.test(document.querySelector('#detail [role="alert"]')?.textContent));
  await set('np:name','Wizard demo');await set('np:slug','wizard');await set('np:priority','now');
  await press(next);await step(2);
  await press('[data-wizard-host="linux"]');
  await page.waitForSelector('[data-key="np:default-host"] option[value="linux"]');
  await set('np:default-host','linux');
  await press(next);await step(3);
  await press(next);
  await page.waitForFunction(()=>/checkout path for This machine/.test(document.querySelector('#detail [role="alert"]')?.textContent));

  const local=join(dir,'made','local'),remote=join(dir,'made','remote'),evidence=process.env.DROVER_EVIDENCE_DIR;
  await set('np:path:local','relative');await set('np:path:linux',remote);
  await press(next);
  await page.waitForFunction(()=>/absolute path/.test(document.querySelector('#detail [role="alert"]')?.textContent));
  await set('np:path:local',local);
  await press(next);
  await status('local',/No folder/);await status('linux',/No folder/);
  assert(!existsSync(local)&&!existsSync(remote),'checking creates nothing');
  if(evidence)await page.screenshot({path:join(evidence,'new-project-wizard.png')});
  await set('np:path:local',local+'-typo');
  assert.equal(await page.$('[data-path-status="local"]'),null,'an edited path keeps no old prompt');
  await set('np:path:local',local);await press(next);await status('local',/No folder/);
  await press('[data-wizard="create"][data-host="local"]');
  await status('local',/Folder found/);
  assert(existsSync(local)&&!existsSync(join(local,'.git')));
  await press('[data-wizard="create-git"][data-host="linux"]');
  await status('linux',/Folder found/);
  assert(existsSync(join(remote,'.git')),'the spoke created and initialized the folder');
  await press(next);await step(4);
  await press(next);

  await page.waitForFunction(()=>location.hash.startsWith('#proj:'));
  const project=await page.evaluate(async()=>(await (await fetch('/api/overview')).json()).projects.find(p=>p.slug==='wizard'));
  assert.equal(project.name,'Wizard demo');
  assert.equal(project.priority,'now');
  assert.equal(project.default_host,'linux');
  assert.deepEqual(project.checkouts,{linux:remote,local});

  // A second run starts empty, refuses a taken slug, and can leave a folder missing.
  await press('#rail [data-open-wizard]');await step(1);
  assert.equal(await page.$eval('[data-key="np:name"]',e=>e.value),'');
  await set('np:name','Later');await set('np:slug','wizard');await press(next);
  await page.waitForFunction(()=>/already used/.test(document.querySelector('#detail [role="alert"]')?.textContent));
  await set('np:slug','later');await press(next);await step(2);await press(next);await step(3);
  const absent=join(dir,'absent');
  await set('np:path:local',absent);await press(next);await status('local',/No folder/);
  await press('[data-wizard="skip"]');await step(4);
  assert.match(await page.$eval('[data-wizard-review]',e=>e.textContent),/folder not confirmed/);
  await press(next);
  await page.waitForFunction(()=>location.hash.startsWith('#proj:')&&document.querySelector('#detail')?.textContent.includes('Later'));
  assert(!existsSync(absent));

  assert.deepEqual(errors,[],'page raised JavaScript errors');
  console.log('new project wizard browser test passed');
} finally {
  await browser?.close();
  await Promise.all([hub,spoke].map(async child=>{
    if(child.exitCode!==null||child.signalCode!==null)return;
    const exited=new Promise(r=>child.once('exit',r));child.kill();await exited;
  }));
  rmSync(dir,{recursive:true,force:true});
}
