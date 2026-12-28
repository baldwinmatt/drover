// Project page and rail (real hub + Chrome): workstreams first, setup sections collapsed,
// docs and links open their detail page, and their cards offer "Start an agent on this".
// Attachments are synthetic in-page data (D) over a real hub page.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'projpage-')),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Notices',priority:'now'}],workstreams:[{id:'w',project_id:'p',name:'Stream',priority:'now'}],runs:[],questions:[]}));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('#project-name');
 const read=()=>page.evaluate(()=>({text:$('banner').textContent,hidden:$('banner').hidden,tone:$('banner').dataset.tone??null,hint:$('banner-hint').textContent,hintHidden:$('banner-hint').hidden,hintTone:$('banner-hint').dataset.tone??null,hintInside:!!$('banner').querySelector('#banner-hint'),dismissHidden:$('banner-dismiss').hidden}));
 const show=(...args)=>page.evaluate(a=>banner(...a),args);

 await page.evaluate(()=>go('proj:p'));await page.waitForSelector('[data-newws]');
 // Workstreams come before every setup section, and each setup section is a collapsed details group.
 const order=await page.evaluate(()=>{const d=document.querySelector('#detail');const at=s=>{const e=d.querySelector(s);return e?[...d.querySelectorAll('*')].indexOf(e):-1;};return {ws:at('[data-newws]'),maps:at('[data-panel-group="proj:p:maps"]'),artifacts:at('[data-panel-group="proj:p:artifacts"]'),github:at('[data-panel-group="proj:p:github"]'),execution:at('[data-panel-group="proj:p:execution"]'),workflows:at('[data-panel-group="proj:p:workflows"]')};});
 assert(order.ws>0&&order.ws<order.maps&&order.maps<order.artifacts&&order.artifacts<order.github,JSON.stringify(order));
 assert(order.execution>0&&order.workflows>order.execution,JSON.stringify(order));
 for(const g of ['maps','artifacts','github','execution','workflows'])assert.equal(await page.$eval(`[data-panel-group="proj:p:${g}"]`,e=>e.open),false,g+' is collapsed by default');
 // Registering a map is collapsed inside Maps; opening Maps alone does not open it.
 assert.equal(await page.$eval('[data-panel-group="proj:p:register-map"]',e=>e.open),false);
 await page.click('[data-panel-group="proj:p:maps"] > summary');
 assert.equal(await page.$eval('[data-panel-group="proj:p:maps"]',e=>e.open),true);assert.equal(await page.$eval('[data-panel-group="proj:p:register-map"]',e=>e.open),false);
 // Docs and links in the rail open their page on the right.
 await page.evaluate(()=>{
  const art=(id,group,identity,title)=>({id,title,group,identity,access:'Readable',classification:{},source_runs:[],github:null});
  D.artifact_data={...D.artifact_data,attention:[],artifacts:[art('ad','doc',{kind:'url',url:'https://example.test/d'},'Design doc'),art('al','link',{kind:'url',url:'https://example.test/l'},'Useful link')],attachments:[{id:'atd',artifact_id:'ad',active:true,revision:1,scope:{kind:'workstream',id:'w'}},{id:'atl',artifact_id:'al',active:true,revision:1,scope:{kind:'workstream',id:'w'}}]};
  open.add('p');open.add('w');render();
 });
 for(const g of ['doc','link'])await page.evaluate(g=>{const e=document.querySelector(`[data-panel-group="rail-docs:workstream:w:${g}"]`);if(e)e.open=true;rememberPanelGroup(e);},g);
 const rows=await page.$$eval('#rail .row.doc[data-sel]',els=>els.map(e=>[e.dataset.sel,e.textContent.trim()]));
 assert.deepEqual(rows,[['document:atd','Design doc'],['document:atl','Useful link']]);
 await page.click('#rail [data-sel="document:atd"]');await page.waitForFunction(()=>sel==='document:atd'&&document.querySelector('#detail h2')?.textContent==='Read Design doc');
 await page.click('#rail [data-sel="document:atl"]');await page.waitForFunction(()=>sel==='document:atl'&&document.querySelector('#detail h2')?.textContent==='Read Useful link');
 // Cards offer the same action, including the artifact page, which has no attachment of its own.
 const labels=await page.evaluate(()=>({link:artifactCard(artifactOf('al'),D.artifact_data.attachments[1]).match(/data-read-document="atl">([^<]*)</)?.[1],doc:artifactCard(artifactOf('ad'),null).match(/data-read-document="atd">([^<]*)</)?.[1]}));
 assert.deepEqual(labels,{link:'Start an agent on this',doc:'Start an agent on this'});
 // Without an attachment of its own a card prefers the viewer's scope and skips archived ones.
 const chosen=await page.evaluate(()=>{
  D.artifact_data.attachments.push({id:'atp',artifact_id:'ad',active:true,revision:1,scope:{kind:'project',id:'p'}});
  const from=options=>artifactCard(artifactOf('ad'),null,options).match(/data-read-document="(\w+)"/)?.[1];
  const preferred=from({preferredScopes:[null,'p']});
  wsOf('w').archive={at_ms:1};
  const unarchived=from();
  delete wsOf('w').archive;D.artifact_data.attachments.pop();
  return {preferred,unarchived};
 });
 assert.deepEqual(chosen,{preferred:'atp',unarchived:'atp'});
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed'}));
} finally {
 await browser?.close();hub?.kill();rmSync(dir,{recursive:true,force:true});
}
