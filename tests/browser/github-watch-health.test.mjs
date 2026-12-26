import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Ticket 12. SYNTHETIC proof: a real hub and Chrome against a loopback GitHub
// fixture. No live GitHub, no token and no owner credentials are involved.
import {activate,setValue} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {freePort,tempDir} from './fixture.mjs';
import puppeteer from 'puppeteer-core';
import {spawn} from 'node:child_process';
import {existsSync,readFileSync,writeFileSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import http from 'node:http';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=tempDir('d12-');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await freePort();
const pause=ms=>new Promise(r=>setTimeout(r,ms));
let status=404,hits=0;
const github=http.createServer((req,res)=>{hits++;res.writeHead(status,{'content-type':'application/json'});res.end(status===200?'[]':'{"message":"RAW_BODY_SECRET"}');});
await new Promise(r=>github.listen(0,'127.0.0.1',r));
const env={...process.env,DROVER_GITHUB_API_BASE:`http://127.0.0.1:${github.address().port}`};
delete env.HERDR_SOCKET_PATH;delete env.HERDR_SESSION;delete env.HERDR_MACHINE;delete env.DROVER_GITHUB_TOKENS_FILE;
writeFileSync(stateFile(dir),JSON.stringify({projects:[{id:'p',name:'Health demo'}]}));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{env,stdio:'ignore'});
 for(let i=0;i<100;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert.equal(hub.exitCode,null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage(),errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim());
 await page.waitForSelector('[data-sel="proj:p"]');await activate(page,'#rail [data-sel="proj:p"]');await page.waitForSelector('[data-watch-repository]');
 // Help is static, covers the login field, and offers no token input.
 await activate(page,'[data-panel-group="github-help:p"] > summary');
 const help=await page.$eval('[data-github-help]',e=>e.textContent);
 for(const text of ['DROVER_GITHUB_TOKENS_FILE','0600','Pull requests','Commit statuses','Checks','Administration','Contents','Metadata','does not select the token','resource owner','Your GitHub login','lowercase owner login','restart the hub','re-reads the file on each refresh','read-only token','only whether a credential is configured'])assert(help.includes(text),text);
 assert.equal(await page.$$eval('[data-github-help] input,[data-github-help] textarea',e=>e.length),0,'help must not accept a token');
 // Adding a watch checks once, automatically, and shows the typed result on the card.
 const before=hits;
 await setValue(page,'[data-key="github-repo:p"]','https://github.com/example/private');await setValue(page,'[data-key="github-owner:p"]','me');
 await page.evaluate(()=>document.querySelector('[data-watch-repository]').requestSubmit());
 await page.waitForSelector('[data-watch-card] [data-health-code="no_credential"]');
 assert.equal(hits-before,1,'exactly one bounded request on add');
 let card=await page.$eval('[data-watch-card]',e=>e.textContent);
 assert(card.includes('No GitHub credential is configured'),card);assert(card.includes('Credential configured for example: no'),card);assert(!card.includes('RAW_BODY_SECRET'));
 assert.equal(await page.$eval('[data-credential-configured]',e=>e.dataset.credentialConfigured),'false');
 // A failure that cannot clear itself is in the queue at once, with its own panel.
 await page.waitForFunction(()=>allNeeds().some(n=>n.kind==='github_watch'));
 assert.equal(await page.evaluate(()=>D.artifact_data.attention.length),0,'the watch is not a pull request attention item');
 assert((await page.$eval('#workspace-attention',e=>e.textContent)).includes('example/private'));
 await page.evaluate(()=>{sel=allNeeds().find(n=>n.kind==='github_watch').id;render();});
 await page.waitForSelector('[data-sel="proj:p"].lnk');assert((await page.$eval('#detail',e=>e.textContent)).includes('No GitHub token is configured'));
 // A failure that clears itself waits for 3 failing checks in a row and 15 minutes.
 const waits=await page.evaluate(()=>{const w=D.artifact_data.watches[0],keep={...w},wait=Date.now()-16*60*1000;const asks=fields=>{Object.assign(w,{health_code:'rate_limited',health_since_ms:wait,failing_since_ms:wait,failed_checks_in_a_row:3},fields);return allNeeds().some(n=>n.kind==='github_watch');};
  const result={full:asks({}),fewChecks:asks({failed_checks_in_a_row:2}),recent:asks({health_since_ms:Date.now()-60*1000,failing_since_ms:Date.now()-60*1000}),flapping:asks({health_code:'timeout',health_since_ms:Date.now()-60*1000}),transport:asks({health_code:'transport'}),timeout:asks({health_code:'timeout'})};Object.assign(w,keep);return result;});
 assert.deepEqual(waits,{full:true,fewChecks:false,recent:false,flapping:true,transport:true,timeout:true});
 // A second watch failing for the same cause joins the same item.
 await activate(page,'#rail [data-sel="proj:p"]');await page.waitForSelector('[data-watch-repository]');
 await setValue(page,'[data-key="github-repo:p"]','https://github.com/example/other');await setValue(page,'[data-key="github-owner:p"]','me');
 await page.evaluate(()=>document.querySelector('[data-watch-repository]').requestSubmit());
 await page.waitForFunction(()=>allNeeds().filter(n=>n.kind==='github_watch').map(n=>n.repositories.length).join()==='2');
 const id='ghwatch:no_credential:anonymous';
 await page.waitForFunction(id=>document.querySelector(`#workspace-attention [data-sel="${id}"]`)?.textContent.includes('2 repositories (example/private, example/other)'),{},id);
 await page.evaluate(id=>{sel=id;render();},id);
 assert.match(await page.$eval('#detail a[href*="docs/artifacts.md"]',e=>e.textContent),/Set up a GitHub token/);
 // Ack dismisses the one item; a different cause raises a new one.
 await activate(page,`#workspace-attention [data-ack-need="${id}"]`);
 await page.waitForFunction(()=>!queue(allNeeds()).some(n=>n.kind==='github_watch'));
 assert.deepEqual(await page.evaluate(()=>{const keep=D.artifact_data.watches.map(w=>({...w}));for(const w of D.artifact_data.watches)w.health_code='moved';const raised=queue(allNeeds()).filter(n=>n.kind==='github_watch').map(n=>n.id);D.artifact_data.watches=keep;return raised;}),['ghwatch:moved:anonymous']);
 // Recovery on "Refresh GitHub".
 status=200;await activate(page,'#rail [data-sel="proj:p"]');await activate(page,'[data-refresh-github]');
 await page.waitForFunction(()=>!document.querySelector('[data-health-code]'));
 assert.equal(await page.evaluate(()=>allNeeds().some(n=>n.kind==='github_watch')),false,'recovery clears the queue item');
 card=await page.$eval('[data-watch-card]',e=>e.textContent);assert(!card.includes('No GitHub credential'),card);
 assert.deepEqual(errors,[]);
 console.log('github-watch-health: synthetic OK');
} finally {
 await browser?.close();
 if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill('SIGKILL');await done;}
 github.close();
}
