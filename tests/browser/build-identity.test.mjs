// Run against each clean/dirty/archive binary using DROVER_BINARY and EXPECT_BUILD.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {activate} from './actions.mjs';
import {spawn, execFileSync} from 'node:child_process';
import {existsSync, mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync} from 'node:fs';
import {join, resolve} from 'node:path';
import {tmpdir} from 'node:os';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const binary=resolve(process.env.DROVER_BINARY || 'target/debug/drover');
const expected=process.env.EXPECT_BUILD;
assert(expected,'Set EXPECT_BUILD to the exact binary build label');
const dir=mkdtempSync(join(tmpdir(),'d30-')), state=join(dir,'state'), runtime=join(dir,'runtime');
mkdirSync(state);mkdirSync(runtime);
const git=(...args)=>execFileSync('git',['-C',runtime,...args],{stdio:'ignore'});
git('init','--quiet');git('config','user.name','Build demo');git('config','user.email','build@example.invalid');
writeFileSync(join(runtime,'source'),'original');git('add','source');git('commit','--quiet','-m','runtime source');
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Runtime checkout',cwd:runtime}],workstreams:[],runs:[]}));
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const origin=`http://127.0.0.1:${port}`;
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'Chrome required');
let hub,browser;
try {
 hub=spawn(binary,['hub','--state-dir',state,'--listen',`127.0.0.1:${port}`,'--herdr-bin',process.env.HERDR_BIN||resolve('tests/fixtures/fake-herdr.sh'),'--herdr-session',process.env.HERDR_SESSION||'demo'],{cwd:runtime,stdio:'ignore'});
 for(let i=0;;i++) {
  try { if(existsSync(authTokenPath(state))&&(await fetch(origin+'/api/session')).ok)break; } catch {}
  assert(i<100&&hub.exitCode===null,'hub startup');await new Promise(r=>setTimeout(r,100));
 }
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(origin);await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());
 await page.waitForSelector('#top:not([hidden])');
 assert.equal(await page.$eval('#build-identity',e=>e.textContent),expected);
 assert.equal(await page.$eval('link[rel="icon"]',e=>e.getAttribute('href')),'/favicon.svg');
 if(expected.startsWith('version unknown'))assert.equal(await page.$eval('#build-identity',e=>getComputedStyle(e).borderTopStyle),'dashed');
 // Mutating and committing a runtime checkout, then reloading, cannot alter a binary identity.
 writeFileSync(join(runtime,'source'),'runtime change');
 await page.reload();await page.waitForSelector('#top:not([hidden])');
 assert.equal(await page.$eval('#build-identity',e=>e.textContent),expected);
 git('commit','--quiet','-am','runtime change');
 await page.reload();await page.waitForSelector('#top:not([hidden])');
 assert.equal(await page.$eval('#build-identity',e=>e.textContent),expected);
 const evidence=process.env.DROVER_EVIDENCE_DIR;
 if(evidence){mkdirSync(evidence,{recursive:true});await page.screenshot({path:join(evidence,'header.png')});}
 // Every binary variant must show its complete identity and usable Settings
 // control on a phone, including the longer unknown-source label.
 const desktopViewport=page.viewport(),phoneChecks=[];
 const phoneLayout=()=>page.evaluate(()=>{
  const header=document.querySelector('#top'),identity=document.querySelector('#build-identity'),settings=header.querySelector('[data-sel="settings:hub"]');
  const h=header.getBoundingClientRect(),i=identity.getBoundingClientRect(),s=settings.getBoundingClientRect();
  const text=document.createRange();text.selectNodeContents(identity);
  const textVisible=[...text.getClientRects()].every(r=>r.width>0&&r.left>=i.left&&r.right<=i.right+1&&r.top>=i.top&&r.bottom<=i.bottom+1);
  const hit=document.elementFromPoint(s.left+s.width/2,s.top+s.height/2);
  return {viewport:innerWidth,documentWidth:document.documentElement.scrollWidth,headerWidth:header.scrollWidth,headerClientWidth:header.clientWidth,
   headerVisible:h.left>=0&&h.right<=innerWidth+1,identityVisible:textVisible&&i.left>=0&&i.right<=innerWidth+1&&i.top>=0&&i.bottom<=innerHeight,
   settingsVisible:s.width>0&&s.height>0&&s.left>=0&&s.right<=innerWidth+1&&s.top>=0&&s.bottom<=innerHeight&&settings.contains(hit),identity:identity.textContent};
 });
 for(const width of [390,320]) {
  await page.setViewport({width,height:844});
  for(const phase of ['current view','Settings']) {
   if(phase==='Settings'){await activate(page,'#top [data-sel="settings:hub"]');await page.waitForSelector('[data-doctor-panel]');}
   const layout=await phoneLayout();phoneChecks.push({width,phase,...layout});
   assert.equal(layout.identity,expected);
   assert(layout.identityVisible,`complete identity visible at ${width}px in ${phase}`);
   assert(layout.settingsVisible,`Settings accessible at ${width}px in ${phase}`);
   assert(layout.headerVisible&&layout.headerWidth<=layout.headerClientWidth+1,`header fits ${width}px in ${phase}`);
   assert(layout.documentWidth<=layout.viewport+1,`document fits ${width}px in ${phase}`);
  }
  if(evidence)await page.screenshot({path:join(evidence,`header-phone-${width}.png`)});
 }
 if(evidence)writeFileSync(join(evidence,'phone-layout.json'),JSON.stringify(phoneChecks,null,2));
 await page.setViewport(desktopViewport);
 const response=await page.goto(origin+'/favicon.svg');assert.equal(response.status(),200);assert.match(response.headers()['content-type'],/image\/svg\+xml/);
 for(const [theme,fill] of [['light','rgb(74, 83, 214)'],['dark','rgb(242, 184, 75)']]) {
  await page.emulateMediaFeatures([{name:'prefers-color-scheme',value:theme}]);
  assert.equal(await page.$eval('rect',e=>getComputedStyle(e).fill),fill);
 }
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({binary,expected,chrome:await browser.version(),runtimeMutation:'dirty and committed unchanged',phone:'complete identity and usable Settings; no header/document overflow at 390px and 320px',favicon:'HTTP 200 SVG; light indigo/dark amber'}));
} finally {
 if(browser)await browser.close();
 if(hub?.exitCode===null){const exited=new Promise(r=>hub.once('exit',r));hub.kill();await exited;}
 rmSync(dir,{recursive:true,force:true});
}
