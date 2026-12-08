// Rail tree (real hub + Chrome): priority buckets, agents directly under workstreams,
// Maps/Docs/other as collapsed sub-groups, quiet need markers, muted Finished/Archived
// toggles, and the create-project form collapsed behind "+ Project".
// The tree checks render synthetic in-page data (D) over a real hub page: SYNTHETIC proof.
// The create-project submit is a real POST /projects: REAL proof.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn} from 'node:child_process';
import {existsSync,mkdtempSync,mkdirSync,readFileSync,writeFileSync,rmSync,realpathSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'rail-')),state=join(dir,'state');mkdirSync(state);
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
assert(chrome,'no Chrome found');
const port=await new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
writeFileSync(join(state,'state.json'),JSON.stringify({projects:[{id:'pl',name:'Later project',priority:'later'},{id:'pn',name:'Now project',priority:'now'},{id:'pn2',name:'Second now',priority:'now'}],workstreams:[{id:'wn',project_id:'pn',name:'Stream',priority:'now'}],runs:[],questions:[]}));
let hub,browser;
try {
 hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',state,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore'});
 for(let i=0;;i++){try{if(existsSync(join(state,'auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)break;}catch{}assert(i<100&&hub.exitCode===null,'hub startup');await pause(100);}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 const page=await browser.newPage();page.setDefaultTimeout(15000);const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 await page.goto(`http://127.0.0.1:${port}`);await loginWhenReady(page,readFileSync(join(state,'auth-token'),'utf8').trim());await page.waitForSelector('#project-name');
 await page.waitForSelector('#rail .desktop-tree .row.proj');
 await page.evaluate(()=>{clearInterval(timer);});await page.waitForFunction(()=>refreshing===0);

 // Buckets: empty ones are hidden, projects sit under their own priority, original order is kept inside a bucket.
 const order=()=>page.$$eval('#rail .desktop-tree [data-bucket], #rail .desktop-tree .row.proj',els=>els.map(e=>e.dataset.bucket?'bucket:'+e.dataset.bucket:'proj:'+e.dataset.sel.slice(5)));
 assert.deepEqual(await order(),['bucket:now','proj:pn','proj:pn2','bucket:later','proj:pl'],'next and parked are empty and hidden');
 assert.deepEqual(await page.$$eval('#rail .desktop-tree [data-bucket]',els=>els.map(e=>e.textContent.trim())),['now','later']);
 await page.evaluate(()=>{drafts.filter='later';render();});
 assert.deepEqual(await order(),['bucket:later','proj:pl'],'a bucket with no visible project is hidden while filtering');
 await page.evaluate(()=>{drafts.filter='';render();});

 // Synthetic tree data: one open workstream with a live agent, a finished and an archived run, a map, a doc and a link.
 const tree=await page.evaluate(()=>{
  const run=(id,extra)=>({id,workstream_id:'wn',cli:'claude',cwd:'/tmp',status:'running',created_ms:Number(id.slice(1)),agent_kind:'none',verification:{state:'verified'},...extra});
  D.runs=[run('r1',{}),run('r2',{completed_ms:5}),run('r3',{archived_ms:6,completed_ms:6})];
  D.questions=[{id:'q1',status:'waiting',asked_ms:1,text:'Pick one',run_id:'r1'}];
  D.planning.maps=[{id:'m1',project_id:'pn',default_workstream_id:'wn',source:{host:'local',path:'map.md'},snapshot:{title:'Map one',tickets:[{number:1,title:'T',kind:'build',status:'open',blockers:[]}]},attention_since_ms:1,unavailable:null}];
  D.artifact_data={...(D.artifact_data??{}),attention:[],artifacts:[{id:'a1',title:'Design doc',group:'doc',identity:{kind:'url',url:'https://example.com/doc'},access:'Public',source_runs:[]},{id:'a2',title:'Reference link',group:'link',identity:{kind:'url',url:'https://example.com/ref'},access:'Public',source_runs:[]}],attachments:[{id:'t1',active:true,scope:{kind:'workstream',id:'wn'},artifact_id:'a1',revision:1},{id:'t2',active:true,scope:{kind:'workstream',id:'wn'},artifact_id:'a2',revision:1}]};
  open.add('pn');open.add('wn');drafts.includeArchived=true;render();
  const rail=document.querySelector('#rail .desktop-tree'),ws=rail.querySelector('.row.ws'),after=[];
  for(let e=ws.nextElementSibling;e&&!e.classList.contains('proj')&&!e.dataset.bucket;e=e.nextElementSibling)after.push(e.className.split(' ').slice(0,2).join(' ')+(e.dataset.panelGroup?'['+e.dataset.panelGroup+':'+e.open+']':'')+(e.dataset.runGroup?'['+e.dataset.runGroup.split(':').pop()+']':''));
  return {after,wsText:ws.querySelector('.t').textContent,need:ws.querySelector('.need')?.textContent,needTone:ws.querySelector('.need')?.dataset.tone};
 });
 assert.equal(tree.wsText,'Stream');
 // Agents come first, directly under the workstream; Finished/Archived follow; then the collapsed Maps, Docs and Other groups.
 assert.equal(tree.after[0].startsWith('row run'),true,'the agent row is directly under its workstream');
 const firstGroup=tree.after.findIndex(s=>s.includes('[map-tree')||s.includes('[rail-'));
 assert(firstGroup>0,'sub-groups come after the agents: '+JSON.stringify(tree.after));
 for(const key of ['map-tree:workstream:wn','rail-docs:workstream:wn:doc','rail-docs:workstream:wn:other'])assert(tree.after.some(s=>s.includes('['+key+':false]')),'collapsed by default: '+key+' in '+JSON.stringify(tree.after));
 assert.equal(tree.after.filter(s=>s.includes('Finished]')||s.includes('Archived]')).length,2,'Finished and Archived toggles remain');

 // Quiet marker: "● n", no filled badge.
 assert.equal(tree.need,'● 1');
 const quiet=await page.$eval('#rail .row.ws .need',e=>{const s=getComputedStyle(e);return {bg:s.backgroundColor,color:s.color};});
 assert.equal(quiet.bg,'rgba(0, 0, 0, 0)','the need marker has no filled badge');
 // Needs-you section count takes its tone colour (rail .sec data-tone has CSS).
 const secTone=await page.evaluate(()=>{const e=document.querySelector('#rail .sec [data-tone]'),probe=document.createElement('span');probe.style.color='var(--'+(e.dataset.tone==='info'?'info':e.dataset.tone)+')';document.body.append(probe);const r={tone:e.dataset.tone,own:getComputedStyle(e).color,want:getComputedStyle(probe).color,muted:(probe.style.color='var(--muted)',getComputedStyle(probe).color)};probe.remove();return r;});
 if(secTone.tone!=='muted')assert.equal(secTone.own,secTone.want,'.sec data-tone colours the count');

 // Muted Finished/Archived toggles keep their text.
 assert.deepEqual(await page.$$eval('#rail [data-run-group]',els=>els.map(e=>e.textContent)),['Finished (1)','Archived (1)']);
 const toggle=await page.$eval('#rail [data-run-group]',e=>{const s=getComputedStyle(e);return {bg:s.backgroundColor,border:s.borderTopWidth,size:parseFloat(s.fontSize)};});
 assert.equal(toggle.bg,'rgba(0, 0, 0, 0)');assert.equal(toggle.border,'0px');assert(toggle.size<=12,'toggle is small text');

 // Create project: collapsed behind "+ Project"; the input stays in the DOM (login readiness) but is not shown.
 assert.equal(await page.$eval('[data-add-project]',e=>e.textContent.trim()),'+ Project');
 assert.equal(await page.$eval('[data-add-project]',e=>e.getAttribute('aria-expanded')),'false');
 assert.equal(await page.$eval('#project-form',e=>e.getClientRects().length),0,'collapsed form is not rendered');
 await page.click('[data-add-project]');
 assert.equal(await page.$eval('[data-add-project]',e=>e.getAttribute('aria-expanded')),'true');
 assert.equal(await page.$eval('#project-form',e=>e.getClientRects().length>0),true,'expanded form is shown');
 assert.equal(await page.evaluate(()=>document.activeElement?.id),'project-name','expanding focuses the name input');
 assert.equal(await page.$eval('#project-form [data-key="project-slug"]',e=>e.getClientRects().length>0),true,'slug stays available inside the form');
 await page.type('#project-name','Brand new');await page.click('#project-form button');
 await page.waitForFunction(()=>D.projects.some(p=>p.name==='Brand new'));
 await page.waitForFunction(()=>document.querySelector('#project-form').getClientRects().length===0);
 assert.equal(await page.$eval('[data-add-project]',e=>e.getAttribute('aria-expanded')),'false','form collapses after creating');

 // Focus returns to "+ Project" on Escape and after a successful create.
 await page.click('[data-add-project]');await page.waitForFunction(()=>document.activeElement?.id==='project-name');
 await page.keyboard.press('Escape');
 assert.equal(await page.$eval('#project-form',e=>e.getClientRects().length),0,'Escape closes the form');
 assert.equal(await page.evaluate(()=>document.activeElement?.hasAttribute('data-add-project')),true,'Escape returns focus to + Project');
 await page.click('[data-add-project]');await page.type('#project-name','Second new');await page.click('#project-form button');
 await page.waitForFunction(()=>D.projects.some(p=>p.name==='Second new'));await page.waitForFunction(()=>document.querySelector('#project-form').getClientRects().length===0);
 assert.equal(await page.evaluate(()=>document.activeElement?.hasAttribute('data-add-project')),true,'a successful create returns focus to + Project');

 // The sticky filter never covers a row that was scrolled or focused into view.
 const covered=await page.evaluate(()=>{
  const filler=i=>({id:'fill-'+i,name:'Filler '+i,priority:'later',slug:'fill-'+i});
  D.projects=[...D.projects,...Array.from({length:60},(_,i)=>filler(i))];render();
  const rail=document.querySelector('#rail'),out=[];
  const hit=row=>{const r=row.getBoundingClientRect(),el=document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);return el?.closest('[data-sel]')===row;};
  for(const id of ['proj:fill-3','proj:fill-40','proj:pn']){
   const row=rail.querySelector('[data-sel="'+id+'"]');rail.scrollTop=rail.scrollHeight;row.scrollIntoView();out.push(['scrollIntoView '+id,hit(row)]);
   rail.scrollTop=rail.scrollHeight;row.focus();out.push(['focus '+id,hit(row)]);
  }
  return out.filter(([,ok])=>!ok).map(([n])=>n);
 });
 assert.deepEqual(covered,[],'rows scrolled or focused into view must not sit under the sticky filter');

 // The banner hint container is a live region.
 assert.equal(await page.$eval('#banner-more',e=>e.getAttribute('role')),'status');
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',proof:'real hub and Chrome for create-project; synthetic in-page data for the tree'}));
} finally {await browser?.close();if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}rmSync(dir,{recursive:true,force:true});}
