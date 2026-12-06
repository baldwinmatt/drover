import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Ticket 12. SYNTHETIC proof: a real hub and Chrome against a loopback GitHub
// fixture. No live GitHub, no token and no owner credentials are involved.
import {activate,setValue} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import puppeteer from 'puppeteer-core';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,readFileSync,writeFileSync,realpathSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import http from 'node:http';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'d12-'));
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
let status=404,hits=0;
const github=http.createServer((req,res)=>{hits++;res.writeHead(status,{'content-type':'application/json'});res.end(status===200?'[]':'{"message":"RAW_BODY_SECRET"}');});
await new Promise(r=>github.listen(0,'127.0.0.1',r));
const env={...process.env,DROVER_GITHUB_API_BASE:`http://127.0.0.1:${github.address().port}`};
delete env.HERDR_SOCKET_PATH;delete env.HERDR_SESSION;delete env.HERDR_MACHINE;delete env.DROVER_GITHUB_TOKENS_FILE;
writeFileSync(join(dir,'state.json'),JSON.stringify({projects:[{id:'p',name:'Health demo'}]}));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{env,stdio:'ignore'});
 for(let i=0;i<100;i++){try{if(existsSync(join(dir,'auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert.equal(hub.exitCode,null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage(),errors=[];page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(join(dir,'auth-token'),'utf8').trim());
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
 // Persistent failure stays card-only.
 assert.equal(await page.evaluate(()=>D.artifact_data.attention.length),0);
 assert(!(await page.$eval('#workspace-attention',e=>e.textContent)).includes('example/private'));
 // Recovery on "Refresh GitHub".
 status=200;await activate(page,'[data-refresh-github]');
 await page.waitForFunction(()=>!document.querySelector('[data-health-code]'));
 card=await page.$eval('[data-watch-card]',e=>e.textContent);assert(!card.includes('No GitHub credential'),card);
 assert.deepEqual(errors,[]);
 console.log('github-watch-health: synthetic OK');
} finally {
 await browser?.close();
 if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill('SIGKILL');await done;}
 github.close();
}
