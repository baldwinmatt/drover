import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
import {clickStable} from './actions.mjs';
// Drives the web UI in headless Chrome against a real `drover hub` and the
// synthetic fake Herdr. Run `cargo build` first, then `npm ci && npm test`.
// CHROME_PATH overrides the Chrome executable.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import {authTokenPath,hubSocket} from './tiers.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const chrome = [process.env.CHROME_PATH,
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/usr/bin/google-chrome', '/usr/bin/chromium', '/usr/bin/chromium-browser'].find(p => p && existsSync(p));
assert(chrome, 'no Chrome found: set CHROME_PATH');

const freePort = () => new Promise(res => {
  const s = net.createServer().listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => res(port)); });
});

const dir = mkdtempSync(join(tmpdir(), 'drover-browser-'));
const port = await freePort();
const hub = spawn(join(root, 'target/debug/drover'), ['hub', '--state-dir', dir, '--herdr-session', 'demo',
  '--herdr-bin', join(root, 'tests/fixtures/fake-herdr.sh'), '--listen', `127.0.0.1:${port}`], { stdio: 'ignore' });
let browser;
try {
  for (let i = 0; ; i++) {
    if (existsSync(authTokenPath(dir)) && await new Promise(r => net.connect(port, '127.0.0.1').on('connect', function () { this.end(); r(true); }).on('error', () => r(false)))) break;
    assert(i < 100 && hub.exitCode === null, 'hub did not start');
    await new Promise(r => setTimeout(r, 100));
  }
  const token = readFileSync(authTokenPath(dir), 'utf8').trim();
  browser = await puppeteer.launch({ executablePath: chrome, headless: true, args: ['--no-sandbox'] });
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', e => errors.push(String(e)));

  await page.goto(`http://127.0.0.1:${port}/`);
  await loginWhenReady(page, token);
  await page.waitForSelector('#project-name');

  // Create a project and a workstream from the rail and project page.
  await clickStable(page, '[data-add-project]');
  await page.type('#project-name', 'Demo');
  await clickStable(page, '#project-form button');
  await page.waitForSelector('#rail [data-sel^="proj:"]', { visible: true });
  await clickStable(page, '#rail [data-sel^="proj:"]');
  const wsField = 'input[placeholder="New workstream name"]';
  await page.waitForSelector(wsField, { visible: true });
  await page.type(wsField, 'feat');
  await clickStable(page, '[data-newws] button');
  await page.waitForSelector('#rail [data-sel^="ws:"]', { visible: true });
  await clickStable(page, '#rail [data-sel^="ws:"]');
  // Priority buttons, keys, boundaries, stable sorting and reload persistence.
  const priority = value => page.waitForFunction(v => document.querySelector(`#detail [data-priority="${v}"]`) && document.querySelector('#detail [data-priority-step][aria-disabled="false"]'), {}, value);
  const focusedPriority = step => page.waitForFunction(s => document.activeElement.getAttribute('data-priority-step') === s && !document.activeElement.disabled, {}, step);
  await priority('next');
  await clickStable(page, '[aria-label="Raise workstream priority"]');
  await priority('now');
  assert.equal(await page.$eval('[aria-label="Raise workstream priority"]', b => b.disabled), true);
  await focusedPriority('1');
  await page.keyboard.press('-');
  await priority('next');
  await focusedPriority('1');
  // A server-side change triggers the normal live refresh while a priority button has focus.
  await page.evaluate(async () => { await fetch('/api/projects', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ name: 'Live refresh' }) }); });
  await page.waitForFunction(() => [...document.querySelectorAll('#rail .proj')].some(p => p.textContent.includes('Live refresh')));
  await focusedPriority('1');
  await page.keyboard.press('-');
  await priority('later');
  await page.keyboard.press('-');
  await priority('parked');
  assert.equal(await page.$eval('[aria-label="Lower workstream priority"]', b => b.disabled), true);
  await focusedPriority('-1');
  await page.keyboard.press('+');
  await priority('later');
  await page.reload();
  await priority('later');
  await clickStable(page, '#detail .crumb [data-sel^="proj:"]');
  await clickStable(page, '[aria-label="Raise project priority"]');
  await priority('now');
  await focusedPriority('1');
  await page.keyboard.press('-');
  await priority('next');
  await focusedPriority('1');
  // Editable fields and modified keypresses keep their ordinary behavior.
  await page.focus(wsField);
  await page.keyboard.press('-');
  assert.equal(await page.$eval(wsField, e => e.value), '-');
  await page.$eval(wsField, e => { e.value = ''; e.dispatchEvent(new Event('input', { bubbles: true })); });
  await page.focus('[aria-label="Lower project priority"]');
  await page.keyboard.down('Control');
  await page.keyboard.press('-');
  await page.keyboard.up('Control');
  await priority('next');
  await page.type(wsField, 'second');
  await clickStable(page, '[data-newws] button');
  await page.waitForFunction(() => document.querySelectorAll('#rail .desktop-tree .row.ws').length === 2);
  assert.deepEqual(await page.$$eval('#rail .desktop-tree .row.ws .t', rows => rows.map(r => r.textContent)), ['second', 'feat']);
  // Select by visible label because priority sorting changes rail order.
  await page.evaluate(() => [...document.querySelectorAll('#rail .desktop-tree .row.ws')].find(r => r.querySelector('.t').textContent === 'feat').click());
  await priority('later');
  // Priority shortcuts also apply when a link has focus, without activating the link.
  await page.$eval('#detail .crumb a', a => { a.tabIndex = 0; a.focus(); });
  await page.keyboard.press('+');
  await priority('next');
  await page.keyboard.press('-');
  await priority('later');
  // Ticket 22 gates Needs you below next; return this run to the queue before the question demo.
  await clickStable(page, '[aria-label="Raise workstream priority"]');
  await priority('next');
  const cwdInput = 'input[placeholder^="Absolute working"]';
  await page.waitForSelector(cwdInput, { visible: true });
  const click = (text) => page.evaluate((t) => [...document.querySelectorAll('button')].find(b => b.textContent === t).click(), text);
  const runCount = () => page.$$eval('#detail .item[data-run]', r => r.length);

  // Launch: the run appears, then reaches running.
  await page.type(cwdInput, dir);
  await click('Launch agent');
  await page.waitForSelector('#detail .item[data-run]', { visible: true });
  const runId = await page.$eval('#detail .item[data-run]', r => r.dataset.run);
  assert.match(runId, /^run_[0-9a-f]{12}$/);
  await clickStable(page, `#detail .item[data-run="${runId}"]`);
  await page.waitForSelector('#detail strong[data-status="running"]', { timeout: 15000 });
  const head = await page.$eval('#detail', e => e.innerText);
  assert.match(head, /feat[\s\S]*claude[\s\S]*Claude Code is ready/);

  // The agent's run-scoped MCP server asks a question; it reaches Needs you and the owner answers it.
  const mcp = spawn(join(root, 'target/debug/drover'), ['mcp', '--socket', hubSocket(dir), '--run', runId], { stdio: ['pipe', 'pipe', 'inherit'] });
  const reply = new Promise(res => { let buf = ''; mcp.stdout.on('data', d => { buf += d; if (buf.includes('\n')) res(JSON.parse(buf.split('\n')[0])); }); });
  mcp.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'drover_ask_question', arguments: { question: 'Which color?', choices: ['red', 'blue'] } } }) + '\n');
  await page.waitForSelector('#workspace-attention .qrow', { visible: true, timeout: 15000 });
  assert.match(await page.$eval('#workspace-attention', e => e.innerText), /NEEDS YOU[\s\S]*Question[\s\S]*Which color\?/i);
  await clickStable(page, '#workspace-attention .qrow');
  await page.waitForSelector('#questions [data-status="waiting"]', { visible: true });
  assert.match(await page.$eval('#questions', e => e.innerText), /Waiting for owner[\s\S]*Which color\?/);
  await click('blue');
  const answer = await reply;
  assert.match(answer.result.content[0].text, /blue/);
  // Delivered clears the item from Needs you; the confirmation stays on the run.
  await page.waitForFunction(() => !document.querySelector('#workspace-attention .qrow'), { timeout: 15000 });
  await clickStable(page, `#rail [data-sel="run:${runId}"]`);
  await page.waitForSelector('#questions [data-status="delivered"]', { timeout: 15000 });
  assert.match(await page.$eval('#questions', e => e.innerText), /Delivered[\s\S]*Answer: blue/);
  mcp.kill();

  // Typing a free-text answer keeps focus when another question arrives.
  const ask = (id, question) => ({ jsonrpc: '2.0', id, method: 'tools/call', params: { name: 'drover_ask_question', arguments: { question, wait_seconds: 1 } } });
  const mcp2 = spawn(join(root, 'target/debug/drover'), ['mcp', '--socket', hubSocket(dir), '--run', runId], { stdio: ['pipe', 'ignore', 'inherit'] });
  mcp2.stdin.write(JSON.stringify(ask(1, 'Name the branch?')) + '\n');
  const field = '#questions [data-status="waiting"] input';
  await page.waitForSelector(field, { visible: true, timeout: 15000 });
  // Resolve and focus together so a poll cannot detach Puppeteer's input handle.
  await page.evaluate(selector => {
    const input = document.querySelector(selector);
    if (!input?.isConnected || input.disabled) throw Error('answer input is unavailable');
    input.focus();
    if (document.activeElement !== input) throw Error('answer input did not receive focus');
  }, field);
  await page.keyboard.type('ab');
  assert.deepEqual(await page.evaluate(() => {
    const input = document.activeElement; return [input.tagName, input.value, input.selectionStart];
  }), ['INPUT', 'ab', 2], 'typing precondition before another question arrives');
  mcp2.stdin.write(JSON.stringify(ask(2, 'Another one?')) + '\n');
  await page.waitForFunction(() => document.querySelectorAll('#questions [data-status="waiting"]').length === 2, { timeout: 15000 });
  const kept = await page.evaluate(() => { const a = document.activeElement; return [a.tagName, a.value, a.selectionStart]; });
  assert.deepEqual(kept, ['INPUT', 'ab', 2]);
  mcp2.kill();

  // The run survives a page reload (state lives in the hub) and the selection with it.
  await page.reload();
  await page.waitForSelector('#detail strong[data-status="running"]', { visible: true, timeout: 15000 });

  // A relative directory is refused with a visible message and no new run.
  await clickStable(page, '#detail .crumb a[data-sel^="ws:"]');
  await page.waitForSelector(cwdInput, { visible: true });
  // A poll re-render can wipe the typed value before the click; set it and launch again until the refusal shows.
  for (let attempt = 0; ; attempt++) {
    await page.$eval(cwdInput, i => { i.value = ''; });
    await page.type(cwdInput, 'relative/dir');
    await click('Launch agent');
    try {
      await page.waitForFunction(() => /Launch refused: working directory must be an absolute path/.test(document.getElementById('banner').innerText), { timeout: 5000 });
      break;
    } catch (error) {
      if (attempt >= 5) throw error;
      await page.waitForSelector(cwdInput, { visible: true });
    }
  }
  assert.equal(await runCount(), 1);

  // Adopt the already running Claude pane: the run shows verified controls.
  await page.waitForSelector('button[data-pane="w1:p1"]', { visible: true });
  await clickStable(page, 'button[data-pane="w1:p1"]');
  await page.waitForSelector('#detail [data-verification="verified"]', { timeout: 15000 });
  const adopted = await page.$eval('#detail .item[data-run]:has([data-verification="verified"])', r => r.innerText);
  assert.match(adopted, /Adopted a running pane \(adopted\)[\s\S]*Verified/);
  await clickStable(page, '#detail .item[data-run]:has([data-verification="verified"])');
  await page.waitForSelector('#detail [data-focus]', { visible: true });
  await click('Focus pane');
  // Tracked panes disappear from the adopt list. A stale rendered action
  // still receives the same refusal and cannot create another run.
  await clickStable(page, '#detail .crumb a[data-sel^="ws:"]');
  await page.waitForFunction(() => !document.querySelector('button[data-pane="w1:p1"]'));
  assert.equal(await page.$('button[data-pane="w1:p1"]'), null);
  await page.$eval('#detail', detail => {
    const stale = document.createElement('button');
    stale.dataset.pane = 'w1:p1'; stale.textContent = 'Stale adopt action';
    detail.appendChild(stale);
  });
  await page.$eval('button[data-pane="w1:p1"]', b => b.click()); // the 2s refresh may replace the node
  await page.waitForFunction(() => /Adopt refused: pane w1:p1 is already tracked/.test(document.getElementById('banner').innerText));
  assert.equal(await runCount(), 2);

  assert.deepEqual(errors, [], 'page raised JavaScript errors');
  console.log('browser test passed');
} finally {
  await browser?.close();
  hub.kill();
  rmSync(dir, { recursive: true, force: true });
}
