// Drives the host view, the grouped host warning and a remote launch in
// headless Chrome: a real hub, a real spoke, the SSH relay through a fake ssh,
// and the synthetic fake Herdr. Run `cargo build` first, then `npm test`.
import puppeteer from 'puppeteer-core';
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';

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
const listening = (port) => new Promise(r => net.connect(port, '127.0.0.1').on('connect', function () { this.end(); r(true); }).on('error', () => r(false)));

const dir = mkdtempSync(join(tmpdir(), 'drover-remote-'));
const spokeDir = join(dir, 'spoke'), hubDir = join(dir, 'hub');
mkdirSync(spokeDir); mkdirSync(hubDir);
const panes = join(dir, 'panes.json'), down = join(dir, 'ssh-down'), pids = join(dir, 'ssh-pids');
writeFileSync(panes, JSON.stringify({ result: { panes: [{ pane_id: 'w1:p9', terminal_id: 'term_new', workspace_id: 'w1', tab_id: 'w1:t9', agent_status: 'idle', agent: 'claude', cwd: '/work' }] } }));
const fakeHerdr = join(root, 'tests/fixtures/fake-herdr.sh');
const spoke = spawn(bin, ['spoke', '--state-dir', spokeDir, '--herdr-session', 'demo', '--herdr-bin', fakeHerdr],
  { stdio: 'ignore', env: { ...process.env, FAKE_HERDR_PANES: panes } });
const port = await freePort();
const hub = spawn(bin, ['hub', '--state-dir', hubDir, '--herdr-session', 'demo', '--herdr-bin', fakeHerdr, '--listen', `127.0.0.1:${port}`,
  '--host', 'linux=fakehost', '--ssh-bin', join(root, 'tests/fixtures/fake-ssh.sh'), '--remote-drover', bin, '--spoke-socket', join(spokeDir, 'spoke.sock')],
  { stdio: 'ignore', env: { ...process.env, FAKE_SSH_DOWN: down, FAKE_SSH_PIDFILE: pids } });
let browser;
try {
  for (let i = 0; ; i++) {
    if (existsSync(join(hubDir, 'auth-token')) && await listening(port)) break;
    assert(i < 100 && hub.exitCode === null, 'hub did not start');
    await sleep(100);
  }
  const token = readFileSync(join(hubDir, 'auth-token'), 'utf8').trim();
  browser = await puppeteer.launch({ executablePath: chrome, headless: true, args: ['--no-sandbox'] });
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', e => errors.push(String(e)));
  await page.goto(`http://127.0.0.1:${port}/`);
  await page.type('#token', token);
  await page.click('#login-form button');
  await page.waitForSelector('#project-name', { visible: true });
  const click = (text) => page.evaluate((t) => [...document.querySelectorAll('button')].find(b => b.textContent === t).click(), text);

  // The host view lists each host and its state.
  await page.waitForSelector('#rail [data-sel="host:linux"]', { visible: true });
  await page.waitForFunction(() => /Connected/.test(document.querySelector('#rail [data-sel="host:linux"]').innerText), { timeout: 15000 });
  await page.click('#rail [data-sel="host:linux"]');
  await page.waitForSelector('#detail [data-host-state="connected"]', { visible: true });
  assert.match(await page.$eval('#detail', e => e.innerText), /fakehost[\s\S]*Connected[\s\S]*spoke_/);
  assert.match(await page.$eval('#rail', e => e.innerText), /nothing needs you/);

  // Launch on the remote host from a workstream.
  await page.type('#project-name', 'Demo');
  await page.click('#project-form button');
  await page.waitForSelector('#rail [data-sel^="proj:"]', { visible: true });
  await page.click('#rail [data-sel^="proj:"]');
  await page.type('input[placeholder="New workstream name"]', 'feat');
  await page.click('[data-newws] button');
  await page.waitForSelector('#rail [data-sel^="ws:"]', { visible: true });
  await page.click('#rail [data-sel^="ws:"]');
  await page.waitForSelector('select[data-key="host"]', { visible: true });
  await page.select('select[data-key="host"]', 'linux');
  await page.type('input[placeholder^="Absolute working"]', '/srv/not-on-this-machine');
  await click('Launch agent');
  await page.waitForSelector('#detail .item[data-run]', { visible: true });
  const runId = await page.$eval('#detail .item[data-run]', r => r.dataset.run);
  await page.click(`#detail .item[data-run="${runId}"]`);
  await page.waitForSelector('#detail strong[data-status="running"]', { timeout: 15000 });
  assert.match(await page.$eval('#detail', e => e.innerText), /host linux/);
  await page.waitForSelector('#detail [data-verification="verified"]', { timeout: 15000 });

  // Cut the link: one warning with the number of affected runs; the run keeps its state, controls off.
  writeFileSync(down, '');
  for (const pid of readFileSync(pids, 'utf8').split('\n').filter(Boolean)) { try { process.kill(Number(pid), 'SIGKILL'); } catch {} }
  await page.waitForSelector('#rail .qrow', { visible: true, timeout: 15000 });
  assert.equal((await page.$$('#rail .qrow')).length, 1);
  assert.match(await page.$eval('#rail .qrow', e => e.innerText), /Host linux unreachable · 1 run affected/);
  await page.waitForSelector('#detail [data-status="running"]');
  assert.equal((await page.$$('#detail [data-focus]')).length, 0, 'controls must be off');
  assert.match(await page.$eval('#detail', e => e.innerText), /Not checked/);

  // Opening the warning shows the host with Dismiss. Dismissing clears it for this outage.
  await page.click('#rail .qrow');
  await page.waitForSelector('#detail [data-dismiss-host]', { visible: true });
  assert.match(await page.$eval('#detail', e => e.innerText), /1 run on this host keeps the last known state with controls off/);
  await click('Dismiss warning');
  await page.waitForFunction(() => !document.querySelector('#rail .qrow'), { timeout: 15000 });
  await sleep(2500);
  assert.equal((await page.$$('#rail .qrow')).length, 0, 'a dismissed warning must not return during the same outage');
  assert.match(await page.$eval('#rail [data-sel="host:linux"]', e => e.innerText), /Unreachable/);

  // The launch form will not offer an unreachable host.
  await page.click('#rail [data-sel^="ws:"]');
  await page.waitForSelector('select[data-key="host"]', { visible: true });
  assert.equal(await page.$eval('select[data-key="host"] option[value="linux"]', o => o.disabled), true);

  // A reconnect ends the outage and the run is verified again.
  unlinkSync(down);
  await page.waitForFunction(() => /Connected/.test(document.querySelector('#rail [data-sel="host:linux"]').innerText), { timeout: 15000 });
  await page.waitForSelector(`#detail .item[data-run="${runId}"] [data-verification="verified"]`, { timeout: 15000 });

  assert.deepEqual(errors, [], 'page raised JavaScript errors');
  console.log('remote browser test passed');
} finally {
  await browser?.close();
  hub.kill(); spoke.kill();
}
