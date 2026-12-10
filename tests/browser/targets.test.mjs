import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// A real Chrome/hub boundary; set DROVER_LIVE_HERDR_SESSION to an isolated
// running Herdr session with a workspace to repeat against the actual TUI.
import puppeteer from 'puppeteer-core';
import {clickStable} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync, mkdtempSync, readFileSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve, dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const chrome = [process.env.CHROME_PATH, '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', '/usr/bin/google-chrome', '/usr/bin/chromium'].find(p => p && existsSync(p));
assert(chrome, 'Chrome required');
const dir = mkdtempSync(join(tmpdir(), 'drover-targets-'));
const live = process.env.DROVER_LIVE_HERDR_SESSION;
const selected = live || 'demo';
const cli = process.env.DROVER_TARGET_DEMO_CLI || 'claude';
const herdr = live ? 'herdr' : join(root, 'tests/fixtures/fake-herdr.sh');
const port = await new Promise(res => { const s = net.createServer().listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => res(p)); }); });
const base = `http://127.0.0.1:${port}`;
const pause = ms => new Promise(r => setTimeout(r, ms));
let hub, browser;
const stop = async () => { if (hub && hub.exitCode === null && hub.signalCode === null) { const done = new Promise(r => hub.once('exit', r)); hub.kill('SIGKILL'); await done; } };
async function start(session) {
  hub = spawn(join(root, 'target/debug/drover'), ['hub', '--state-dir', dir, '--herdr-session', session, '--herdr-bin', herdr, '--listen', `127.0.0.1:${port}`], {stdio:'ignore'});
  for (let i=0;i<100;i++) {
    if (existsSync(authTokenPath(dir)) && await new Promise(r => net.connect(port,'127.0.0.1').on('connect',function(){this.end();r(true);}).on('error',()=>r(false)))) return;
    assert.equal(hub.exitCode,null,'hub exited'); await pause(100);
  }
  throw Error('hub unavailable');
}
try {
  await start(selected);
  browser = await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
  const page = await browser.newPage();
  page.setDefaultTimeout(10000);
  await page.goto(base);
  await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());
  const api = (path,body) => page.evaluate(async ({path,body}) => {
    const response = await fetch('/api'+path,{method:body?'POST':'GET',headers:{'Content-Type':'application/json'},body:body?JSON.stringify(body):undefined});
    return {status:response.status,body:await response.json()};
  },{path,body});
  const project = (await api('/projects',{name:'Target demo'})).body.project;
  const ws = (await api(`/projects/${project.id}/workstreams`,{name:'Pinned run'})).body.workstream;
  const launch = await api(`/workstreams/${ws.id}/runs`,{cli,cwd:root,host:'local'});
  assert.equal(launch.status,200,JSON.stringify(launch));
  const id = launch.body.run.id;
  assert.deepEqual(launch.body.run.herdr_target,{backend:'tui',session:selected,socket:null,machine:null});
  await page.waitForSelector(`#rail .proj[data-sel="proj:${project.id}"]`,{visible:true});
  if(await page.$eval(`#rail .proj[data-sel="proj:${project.id}"]`, e=>e.getAttribute('aria-expanded'))==='false') await clickStable(page,`#rail [data-tog="${project.id}"]`);
  await page.waitForSelector(`#rail .ws:not(.phone-workstream)[data-sel="ws:${ws.id}"]`,{visible:true});
  await clickStable(page,`#rail .ws:not(.phone-workstream)[data-sel="ws:${ws.id}"]`);
  await page.waitForSelector(`#detail [data-run="${id}"]`);
  await clickStable(page,`#detail [data-run="${id}"]`);
  await page.waitForSelector('#detail [data-herdr-target]');
  assert.match(await page.$eval('#detail [data-herdr-target]',e=>e.textContent),new RegExp(`tui.*session ${selected}`));
  await clickStable(page,'[data-sel="host:local"]');
  await page.waitForSelector('#detail [data-herdr-target]');
  assert.match(await page.$eval('#detail [data-herdr-target]',e=>e.textContent),new RegExp(`session ${selected}`));
  // Stop before editing persisted state; never race the hub's transactions.
  if(live) {
    let observed;
    for(let attempt=0;attempt<100;attempt++) {
      observed=(await api('/run-summaries/v1')).body.runs.find(r=>r.id===id);
      if(observed.pane_id) break;
      await pause(200);
    }
    assert(observed.pane_id,'live Herdr must create the run pane');
    console.log(`live pane ${observed.pane_id}; status ${observed.status}; verification ${observed.verification.state}`);
  }
  console.log('initial target displayed');
  await stop();
  await start('target-replacement-does-not-exist');
  await page.reload();
  await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());
  const runs = (await api('/run-summaries/v1')).body.runs;
  const pinned = runs.find(r=>r.id===id);
  assert.equal(pinned.herdr_target.session,selected,'restart must preserve the old run target');
  assert.equal(pinned.verification.controls.length,0,'another target cannot authorize control');
  const hosts = (await api('/hosts')).body.hosts;
  assert.equal(hosts.find(h=>h.local).herdr_target.session,'target-replacement-does-not-exist');
  console.log('changed target refused');
  // Core is representable and visible, but never routed into the TUI adapter.
  await stop();
  const statePath=stateFile(dir), data=JSON.parse(readFileSync(statePath,'utf8'));
  data.local_herdr_target={backend:'core',session:'core-demo',socket:'/tmp/core-demo.sock',machine:null};
  data.runs.find(r=>r.id===id).herdr_target={...data.local_herdr_target};
  writeFileSync(statePath,JSON.stringify(data));
  await start(selected);
  await page.reload();
  await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());
  const refused=await api(`/workstreams/${ws.id}/runs`,{cli,cwd:root,host:'local'});
  assert.notEqual(refused.status,200);
  assert.match(JSON.stringify(refused.body),/Core.*unsupported/i);
  await page.waitForSelector(`#rail .proj[data-sel="proj:${project.id}"]`,{visible:true});
  if(await page.$eval(`#rail .proj[data-sel="proj:${project.id}"]`, e=>e.getAttribute('aria-expanded'))==='false') await clickStable(page,`#rail [data-tog="${project.id}"]`);
  await page.waitForSelector(`#rail .ws:not(.phone-workstream)[data-sel="ws:${ws.id}"]`,{visible:true});
  await clickStable(page,`#rail .ws:not(.phone-workstream)[data-sel="ws:${ws.id}"]`);
  await page.waitForSelector(`#detail [data-run="${id}"]`);
  await clickStable(page,`#detail [data-run="${id}"]`);
  await page.waitForSelector('#detail [data-herdr-target]');
  assert.match(await page.$eval('#detail [data-herdr-target]',e=>e.textContent),/core.*unsupported in 0.1.1/);
  assert.equal((await page.$$('#detail [data-focus]')).length,0);
  console.log(`target browser test passed (${live?'live Herdr '+live:'synthetic Herdr'}): pin, restart/rebind refusal, Core refusal; state ${dir}`);
} catch(error) { console.error(error); throw error; } finally { if(browser) await browser.close(); await stop(); }
