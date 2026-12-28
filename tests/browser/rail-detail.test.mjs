// Rail rows for attached artifacts open a detail page that can Detach them.
// Real hub and Chrome; artifacts are attached and detached through the HTTP API.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {activate} from './actions.mjs';
import {freePort,tempDir} from './fixture.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdirSync,readFileSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {authTokenPath} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=tempDir('rail-detail-'),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const port=await freePort();
const pause=ms=>new Promise(r=>setTimeout(r,ms));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');

 const ids=await page.evaluate(async()=>{
  await post('/projects',{name:'Demo'});await refresh(true);
  const project=D.projects[0].id;
  await post('/projects/'+project+'/workstreams',{name:'Stream'});await refresh(true);
  const ws=D.workstreams[0].id,scope={kind:'workstream',id:ws};
  for(const [url,group,title] of [['https://github.com/example/repo/pull/1','link','Some PR'],['https://example.test/design.md','doc','Design doc'],['https://example.test/ref','link','Reference link']])await post('/artifacts/attach',{scope,reference:{kind:'url',url},group,title});
  await refresh(true);open.add(project);open.add(ws);render();
  const att=title=>D.artifact_data.attachments.find(a=>artifactOf(a.artifact_id).title===title).id;
  return {ws,pr:att('Some PR'),doc:att('Design doc'),link:att('Reference link')};
 });

 const row=id=>`#rail [data-sel="document:${id}"]`,card='#detail [data-artifact]';
 const openGroups=()=>page.evaluate(()=>{for(const d of document.querySelectorAll('#rail details[data-panel-group^="rail-docs:"]'))d.open=true;});
 const detachShown=()=>page.evaluate(()=>!!document.querySelector('#detail [data-detach-artifact]')?.getClientRects().length);
 const startButtons=()=>page.evaluate(()=>document.querySelectorAll('#detail [data-read-document]').length);

 // An Other row is reachable by keyboard and opens its details without a further click.
 await openGroups();
 await page.evaluate(sel=>document.querySelector(sel).focus(),row(ids.pr));
 assert.equal(await page.evaluate(sel=>document.activeElement===document.querySelector(sel),row(ids.pr)),true,'the Other row takes focus');
 await page.keyboard.press('Enter');
 await page.waitForSelector(card);
 assert.equal(await page.evaluate(sel=>document.querySelector(sel).getAttribute('aria-selected'),row(ids.pr)),'true');
 assert.equal(await detachShown(),true,'details are shown with Detach');
 assert.equal(await page.evaluate(()=>document.querySelector('#detail [data-artifact] a').href),'https://github.com/example/repo/pull/1');
 assert.equal(await startButtons(),0);
 assert.equal(await page.evaluate(()=>document.querySelector('#detail [data-source-preview] h3')?.textContent),'Start an agent on this','a PR page offers the launch form');
 await page.evaluate(async dir=>{await post('/projects/'+D.projects[0].id+'/execution',{default_host:'local',checkouts:{local:dir}});},dir);
 const prompt=await page.evaluate(async id=>(await post('/source-launches/preview',{request:{kind:'document',attachment_id:id},options:{}})).source_preview.settings.final_prompt,ids.pr);
 assert.match(prompt,/pull request: https:\/\/github\.com\/example\/repo\/pull\/1\..*Then wait for further instructions/s);

 // Docs and Links pages keep the collapsed card, which offers Detach but no second start button.
 for(const id of [ids.doc,ids.link]) {
  await openGroups();
  await activate(page,row(id));
  await page.waitForSelector('#detail [data-source-preview]');
  await activate(page,'#detail [data-artifact] > summary small');
  assert.equal(await detachShown(),true);
  assert.equal(await startButtons(),0);
 }

 // Detach leaves the dead page for the workstream that held the attachment.
 for(const id of [ids.doc,ids.link,ids.pr]) {
  await openGroups();
  await activate(page,row(id));
  await page.waitForFunction(id=>document.querySelector('#detail [data-detach-artifact]')?.dataset.detachArtifact===id,{},id);
  await activate(page,'#detail [data-detach-artifact]');
  await page.waitForFunction((ws,id)=>sel==='ws:'+ws&&!D.artifact_data.attachments.some(a=>a.id===id&&a.active),{},ids.ws,id);
 }
 assert.deepEqual(errors,[]);
 console.log('rail detail browser test passed: Other rows open, detail pages detach');
} finally {await browser?.close();if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}rmSync(dir,{recursive:true,force:true});}
