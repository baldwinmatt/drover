import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import {clickStable,setValue} from './actions.mjs';
// Drives the host view, the grouped host warning and a remote launch in
// headless Chrome: a real hub, a real spoke, the SSH relay through a fake ssh,
// and the synthetic fake Herdr. Run `cargo build` first, then `npm test`.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import { spawn } from 'node:child_process';
import { existsSync, rmSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import {authTokenPath} from './tiers.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const bin = join(root, 'target/debug/drover');
const chrome = [process.env.CHROME_PATH,
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/usr/bin/google-chrome', '/usr/bin/chromium', '/usr/bin/chromium-browser'].find(p => p && existsSync(p));
assert(chrome, 'no Chrome found: set CHROME_PATH');
const sleep = (ms) => new Promise(r => setTimeout(r, ms));
const freePort = () => new Promise(res => {
  const s = net.createServer().listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => res(port)); });
});
// Retry an assertion until it holds: the UI re-renders on a 2s poll and CI runners are slow.
const eventually = async (check, timeout = 20000) => {
  const deadline = Date.now() + timeout;
  for (;;) {
    try { return await check(); } catch (error) {
      if (Date.now() >= deadline) throw error;
      await sleep(100);
    }
  }
};
const listening = (port) => new Promise(r => net.connect(port, '127.0.0.1').on('connect', function () { this.end(); r(true); }).on('error', () => r(false)));

const dir = mkdtempSync(join(tmpdir(), 'drover-remote-'));
const spokeDir = join(dir, 'spoke'), hubDir = join(dir, 'hub');
mkdirSync(spokeDir); mkdirSync(hubDir);
const panes = join(dir, 'panes.json'), down = join(dir, 'ssh-down'), pids = join(dir, 'ssh-pids');
const snapshot = session => writeFileSync(panes, JSON.stringify({ result: { panes: [{ pane_id: 'w1:p9', terminal_id: 'term_new', workspace_id: 'w1', tab_id: 'w1:t9', agent_status: 'idle', agent: 'claude', agent_session: session, cwd: '/work' }] } }));
snapshot('remote-chrome');
const screen = join(dir, 'screen'), herdrCalls = join(dir, 'spoke-calls'), suspended = join(dir, 'suspended');
writeFileSync(screen, '\x1b[31mremote-screen-marker\x1b[0m\n');
const fakeHerdr = join(root, 'tests/fixtures/fake-herdr.sh');
const spoke = spawn(bin, ['spoke', '--state-dir', spokeDir, '--herdr-session', 'demo', '--herdr-bin', fakeHerdr],
  { stdio: 'ignore', env: { ...process.env, FAKE_HERDR_PANES: panes, FAKE_HERDR_SCREEN: screen, FAKE_HERDR_LOG: herdrCalls, FAKE_HERDR_SUSPENDED: suspended } });
const port = await freePort();
const hub = spawn(bin, ['hub', '--state-dir', hubDir, '--herdr-session', 'demo', '--herdr-bin', fakeHerdr, '--listen', `127.0.0.1:${port}`,
  '--host', 'linux=fakehost', '--ssh-bin', join(root, 'tests/fixtures/fake-ssh.sh'), '--remote-drover', bin, '--spoke-socket', join(spokeDir, 'spoke.sock')],
  { stdio: 'ignore', env: { ...process.env, FAKE_SSH_DOWN: down, FAKE_SSH_PIDFILE: pids } });
let browser, bridge;
try {
  for (let i = 0; ; i++) {
    if (existsSync(authTokenPath(hubDir)) && await listening(port)) break;
    assert(i < 100 && hub.exitCode === null, 'hub did not start');
    await sleep(100);
  }
  const token = readFileSync(authTokenPath(hubDir), 'utf8').trim();
  browser = await puppeteer.launch({ executablePath: chrome, headless: true, args: ['--no-sandbox'] });
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', e => errors.push(String(e)));
  await page.goto(`http://127.0.0.1:${port}/`);
  await loginWhenReady(page, token);
  await page.waitForSelector('#project-name');
  const click = (text) => page.evaluate((t) => [...document.querySelectorAll('button')].find(b => b.textContent === t).click(), text);

  // The host view lists each host and its state.
  await page.waitForSelector('#rail [data-sel="host:linux"]', { visible: true });
  await page.waitForFunction(() => /Connected/.test(document.querySelector('#rail [data-sel="host:linux"]').innerText), { timeout: 15000 });
  await clickStable(page, '#rail [data-sel="host:linux"]');
  await page.waitForSelector('#detail [data-host-state="connected"]', { visible: true });
  await eventually(async () => assert.match(await page.$eval('#detail', e => e.innerText), /fakehost[\s\S]*Connected[\s\S]*spoke_/));
  await eventually(async () => assert.match(await page.$eval('#workspace-attention', e => e.innerText), /Nothing needs your attention/));

  // Launch on the remote host from a workstream.
  await clickStable(page, '[data-add-project]');
  await page.type('#project-name', 'Demo');
  await clickStable(page, '#project-form button');
  await page.waitForSelector('#rail [data-sel^="proj:"]', { visible: true });
  await clickStable(page, '#rail [data-sel^="proj:"]');
  // A poll re-render can drop typed text before the click lands; type again until the workstream exists.
  await eventually(async () => {
    const input = await page.waitForSelector('input[placeholder="New workstream name"]', { visible: true, timeout: 2000 });
    await input.click({ clickCount: 3 });
    await input.type('feat');
    await clickStable(page, '[data-newws] button');
    await page.waitForSelector('#rail [data-sel^="ws:"]', { visible: true, timeout: 3000 });
  }, 60000);
  await clickStable(page, '#rail [data-sel^="ws:"]');
  await page.waitForSelector('select[data-key="host"]', { visible: true });
  // page.select and page.type look a field up and act on it in two steps, and a poll can replace it in between.
  await setValue(page, 'select[data-key="host"]', 'linux');
  await setValue(page, 'input[placeholder^="Absolute working"]', dir);
  await click('Launch agent');
  await page.waitForFunction(()=>sel.startsWith('run:'));
  const runId = await page.evaluate(() => sel.slice(4));
  await page.waitForSelector('#detail strong[data-status="running"]', { timeout: 15000 });
  await eventually(async () => assert.match(await page.$eval('#detail', e => e.innerText), /host linux/));
  await page.waitForSelector('#detail [data-verification="verified"]', { timeout: 15000 });

  // The pane view and typing reach the run's pane through the spoke, which checks it again itself.
  const sends = () => readFileSync(herdrCalls, 'utf8').split('\ndemo ').filter(l => /^(pane send-text|agent send-keys) /.test(l)).map(l => l.trimEnd());
  await clickStable(page, `[data-show-screen="${runId}"]`);
  await page.waitForFunction(() => document.querySelector('#detail .screen')?.textContent.includes('remote-screen-marker'), { timeout: 15000 });
  await clickStable(page, '[data-start-input]');
  await page.waitForSelector('[data-screen-form]');
  await page.type('[data-screen-form] textarea', 'typed-marker');
  await clickStable(page, '[data-screen-form] [value="enter"]');
  await eventually(async () => assert.deepEqual(sends(), ['pane send-text w1:p9 \x1b[200~typed-marker\x1b[201~', 'agent send-keys w1:p9 enter']));
  writeFileSync(suspended, '');
  await clickStable(page, '[data-screen-key="up"]');
  await page.waitForFunction(() => /not in the pane's foreground/.test(document.querySelector('#detail .pane-screen')?.textContent), { timeout: 15000 });
  unlinkSync(suspended);
  await clickStable(page, '[data-start-input]');
  await page.waitForSelector('[data-screen-form]');
  snapshot('another-conversation');
  await page.waitForFunction(() => /Input is off/.test(document.querySelector('#detail .pane-screen')?.textContent), { timeout: 15000 });
  assert.equal(await page.$('[data-screen-form]'), null);
  assert.equal(sends().length, 2, 'a refused or stopped input reaches no pane');
  snapshot('remote-chrome');
  await clickStable(page, '[data-hide-screen]');
  for (const state of [hubDir, spokeDir]) {
    for (const file of readdirSync(state, { recursive: true, withFileTypes: true }).filter(entry => entry.isFile())) {
      assert.doesNotMatch(readFileSync(join(file.parentPath, file.name), 'utf8'), /typed-marker|remote-screen-marker/, `${file.name} holds screen or typed text`);
    }
  }
  await page.waitForSelector('#detail [data-verification="verified"]', { timeout: 15000 });

  // Cut the link: one warning with the number of affected runs; the run keeps its state, controls off.
  writeFileSync(down, '');
  for (const pid of readFileSync(pids, 'utf8').split('\n').filter(Boolean)) { try { process.kill(Number(pid), 'SIGKILL'); } catch {} }
  await page.waitForSelector('#workspace-attention .qrow', { visible: true, timeout: 15000 });
  assert.equal((await page.$$('#workspace-attention .qrow')).length, 1);
  assert.match(await page.$eval('#workspace-attention .qrow', e => e.innerText), /Host linux unreachable · 1 run affected/);
  await page.waitForSelector('#detail [data-status="running"]');
  assert.equal((await page.$$('#detail [data-focus]')).length, 0, 'controls must be off');
  await eventually(async () => assert.match(await page.$eval('#detail', e => e.innerText), /Not checked/));

  // The agent retains reports and questions on the spoke while the link is down.
  const config=JSON.parse(readFileSync(join(spokeDir,'mcp',runId+'.json'),'utf8')).mcpServers.drover;
  bridge=spawn(config.command,config.args,{stdio:['pipe','pipe','inherit']});
  let buffer='',nextId=0;const pending=new Map();
  bridge.stdout.on('data',chunk=>{buffer+=chunk;for(;;){const end=buffer.indexOf('\n');if(end<0)break;const reply=JSON.parse(buffer.slice(0,end));buffer=buffer.slice(end+1);const call=pending.get(reply.id);if(call){clearTimeout(call.timer);pending.delete(reply.id);call.resolve(reply);}}});
  const tool=(name,args)=>new Promise((resolve,reject)=>{const id=++nextId;const timer=setTimeout(()=>{pending.delete(id);reject(new Error('remote MCP tool timed out'));},20000);pending.set(id,{resolve,timer});bridge.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method:'tools/call',params:{name,arguments:args}})+'\n');});
  assert.equal((await tool('drover_report_status',{message:'Offline Chrome report'})).result.isError,false);
  const asked=await tool('drover_ask_question',{question:'Offline Chrome choice?',choices:['blue','red'],wait_seconds:0});assert.equal(asked.result.isError,false);assert.match(asked.result.content[0].text,/queued locally/);
  const qid=asked.result.content[0].text.match(/q_[a-f0-9]+/)[0];

  // Opening the warning shows the host with Dismiss. Dismissing clears it for this outage.
  await page.evaluate(()=>document.querySelector('#workspace-attention .qrow').scrollIntoView({block:'nearest'}));await clickStable(page, '#workspace-attention .qrow');
  await page.waitForSelector('#detail [data-dismiss-host]', { visible: true });
  await eventually(async () => assert.match(await page.$eval('#detail', e => e.innerText), /1 run on this host keeps the last known state with controls off/));
  await click('Dismiss warning');
  await page.waitForFunction(() => !document.querySelector('#workspace-attention .qrow'), { timeout: 15000 });
  await sleep(2500);
  assert.equal((await page.$$('#workspace-attention .qrow')).length, 0, 'a dismissed warning must not return during the same outage');
  await eventually(async () => assert.match(await page.$eval('#rail [data-sel="host:linux"]', e => e.innerText), /Unreachable/));

  // The launch form will not offer an unreachable host.
  await clickStable(page, '#rail [data-sel^="ws:"]');
  await page.waitForSelector('select[data-key="host"]', { visible: true });
  assert.equal(await page.$eval('select[data-key="host"] option[value="linux"]', o => o.disabled), true);

  // A reconnect ends the outage and the run is verified again.
  unlinkSync(down);
  await page.waitForFunction(() => /Connected/.test(document.querySelector('#rail [data-sel="host:linux"]').innerText), { timeout: 15000 });
  await page.waitForSelector(`#detail .item[data-run="${runId}"] [data-verification="verified"]`, { timeout: 15000 });

  await page.waitForSelector(`#workspace-attention [data-sel="q:${qid}"]`,{timeout:15000});await page.evaluate(id=>document.querySelector(`#workspace-attention [data-sel="q:${id}"]`).scrollIntoView({block:'nearest'}),qid);await clickStable(page, `#workspace-attention [data-sel="q:${qid}"]`);await page.waitForSelector('#questions [data-status="waiting"]');await click('blue');
  const answer=await tool('drover_get_answer',{question_id:qid,wait_seconds:10});assert.equal(answer.result.isError,false);assert.match(answer.result.content[0].text,/blue/);
  await page.waitForFunction(id=>!document.querySelector(`#workspace-attention [data-sel="q:${id}"]`),{timeout:15000},qid);

  assert.deepEqual(errors, [], 'page raised JavaScript errors');
  console.log('remote browser test passed');
} finally {
  await browser?.close();
  await Promise.all([bridge,hub,spoke].filter(Boolean).map(async child=>{
    if(child.exitCode!==null||child.signalCode!==null)return;
    const exited=new Promise(resolve=>child.once('exit',resolve));child.kill();await exited;
  }));
  rmSync(dir,{recursive:true,force:true});
}

assert(!existsSync(dir), "remote browser suite left its temporary directory behind");
