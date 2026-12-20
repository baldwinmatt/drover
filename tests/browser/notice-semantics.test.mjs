// Notice semantics (real hub + Chrome): banner tone, sibling hint and dismissal,
// plus Needs-you colour per kind, worst-colour heading and per-kind "clears when" lines.
// The Needs-you checks render synthetic in-page data (D) over a real hub page: SYNTHETIC proof.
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
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),dir=mkdtempSync(join(realpathSync(tmpdir()),'notice-')),state=join(dir,'state');mkdirSync(state);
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
 // Prefix table gives the default tone.
 const cases=[['Launch outcome unknown. Check the accepted run before starting another launch.','bad'],['Control outcome needs checking: x','bad'],['Cannot check the launch outcome: x','bad'],['Read unavailable: x','bad'],['Outcome unknown. The hub may have accepted this change.','bad'],['Launch refused: working directory must be an absolute path','warn'],['Create refused: duplicate','warn'],['Adopt refused: pane','warn'],['Source launch refused: x','warn'],['Batch changed. Review it before submitting.','info']];
 for(const [msg,tone] of cases){await show(msg);const b=await read();assert.equal(b.text,msg,'banner text stays byte-identical');assert.equal(b.tone,tone,msg);assert.equal(b.hintTone,tone);assert.equal(b.dismissHidden,tone==='bad','red persists; amber and blue can be dismissed: '+msg);assert.equal(b.hintInside,false);}
 // Launch canceled before the dialog was admitted is blue with a hint outside #banner.
 const canceled='Launch refused: Launch canceled before confirmation; inspect any unknown outcome before trying again';
 await show(canceled);let b=await read();assert.equal(b.text,canceled);assert.equal(b.tone,'info');assert.equal(b.hint,'You canceled the review. Nothing launched. Start again from the workstream when ready.');assert.equal(b.hintHidden,false);assert(!b.text.includes('You canceled'),'hint never goes inside #banner');
 // Explicit tone and hint override the table.
 await show('Something odd','warn','Try again later.');b=await read();assert.equal(b.tone,'warn');assert.equal(b.hint,'Try again later.');
 // A banner without a hint hides the hint element.
 await show('Read unavailable: x');b=await read();assert.equal(b.hint,'');assert.equal(b.hintHidden,true);
 // Dismiss clears an amber banner and its hint; a red banner has no usable Dismiss.
 await show(canceled);await page.click('#banner-dismiss');b=await read();assert.equal(b.hidden,true);assert.equal(b.text,'');assert.equal(b.hint,'');assert.equal(b.tone,null);assert.equal(b.dismissHidden,true);
 await show('Outcome unknown. x');assert.equal((await read()).dismissHidden,true);
 // A REAL click on the auth review's Cancel: the dialog closes and its catch sets the blue banner
 // inside the same click (microtasks drain between the button handler and the document listener), so
 // clearing a banner that this click itself raised would hide the cancel notice.
 await show('');await page.evaluate(()=>{const base={host:'local',target:{backend:'tui',session:'demo',socket:null,machine:null},context:'synthetic',observed_ms:Date.now(),method:'synthetic',login_command:'claude auth login',status:'signed_in'};void reviewAuthentication({error:'CLI reported signed in',operation:'Start a new direct conversation',confirmation_id:'synthetic-cancel',authentication:base,preview:{cli:'claude',model:null,cwd:'/synthetic',final_prompt:'Synthetic task'}}).catch(error=>{banner('Launch refused: '+error.message);});});
 await page.waitForSelector('#authentication-confirmation');
 {const at=await page.evaluate(()=>{const r=document.querySelector('[data-authentication-cancel]').getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2};});await page.mouse.click(at.x,at.y);}
 await page.waitForFunction(()=>!document.querySelector('#authentication-confirmation'));await pause(300);
 b=await read();assert.equal(b.hidden,false,'a real click on Cancel keeps its own Launch canceled banner');assert.match(b.text,/Launch canceled/);assert.equal(b.tone,'info');await show('');
 // Selecting or copying the message inside the banner does not clear it.
 await show(canceled);await page.click('#banner');b=await read();assert.equal(b.hidden,false,'a click inside the banner keeps it');await show('');
 // Dismiss hands focus to the detail pane instead of dropping it to the body.
 await show(canceled);await page.click('#banner-dismiss');assert.equal(await page.evaluate(()=>document.activeElement?.id),'detail','focus after Dismiss');
 assert.equal(await page.evaluate(()=>document.activeElement.getAttribute('tabindex')),'-1','tabindex is held while the pane has focus');
 await page.evaluate(()=>document.activeElement.blur());assert.equal(await page.$eval('#detail',e=>e.hasAttribute('tabindex')),false,'tabindex is removed on blur');
 // Phone layout: #detail is hidden in list mode, so focus falls back to the list instead of the body.
 await page.setViewport({width:600,height:800});await page.evaluate(()=>{$('shell').dataset.m='list';});assert.equal(await page.$eval('#detail',e=>getComputedStyle(e).display),'none','the phone list layout hides #detail');
 await show(canceled);await page.click('#banner-dismiss');assert.equal(await page.evaluate(()=>document.activeElement?.id),'rail','focus falls back to the list on a phone');
 await page.evaluate(()=>document.activeElement.blur());assert.equal(await page.$eval('#rail',e=>e.hasAttribute('tabindex')),false);
 await page.setViewport({width:800,height:600});await page.evaluate(()=>{$('shell').dataset.m='detail';});
 // The owner's next click clears an amber or blue banner; red persists, and so does the busy notice.
 await show(canceled);await page.evaluate(()=>document.body.click());b=await read();assert.equal(b.hidden,true,'blue banner clears on the next click');assert.equal(b.tone,null);
 await show('Something odd','warn','Try again later.');await page.evaluate(()=>document.body.click());b=await read();assert.equal(b.hidden,true,'amber banner clears on the next click');assert.equal(b.hint,'');
 await show('Outcome unknown. x');await page.evaluate(()=>document.body.click());b=await read();assert.equal(b.hidden,false,'red banner persists');assert.equal(b.tone,'bad');
 await show('Still finishing the previous request; try again when this message clears.','warn');await page.evaluate(()=>document.body.click());b=await read();assert.equal(b.hidden,false,'the busy notice stays until its action ends');
 await page.evaluate(()=>{document.querySelector('#banner-dismiss').click();banner('');});
 // Clicking Dismiss itself is not an extra action and does not break the dismissal.
 await show(canceled);await page.click('#banner-dismiss');assert.equal((await read()).hidden,true);
 // Settling clears red: banner('') resets everything.
 await show('');b=await read();assert.equal(b.hidden,true);assert.equal(b.tone,null);assert.equal(b.hintHidden,true);
 // Connection block keeps working and stays red.
 await page.evaluate(()=>showConnectionBlock());b=await read();assert.equal(b.tone,'bad');assert.equal(await page.$eval('#banner',e=>e.dataset.connectionBlocked),'true');await show('');

 // Needs you: colour per kind, worst-colour heading, clears line.
 const result=await page.evaluate(()=>{
  const run=(id,extra)=>({id,workstream_id:'w',cli:'claude',cwd:'/tmp',status:'running',created_ms:1,agent_kind:'none',verification:{state:'verified'},...extra});
  const saved=D,out={};
  try {
   const base={...D,artifact_data:{attention:[]},panes:{}};
   const tones=(over)=>{D={...base,questions:[],runs:[],hosts:[],...over};workspaceAttention();const n=needs();return {tones:Object.fromEntries(n.map(x=>[x.id,needTone(x)])),rows:n.map(x=>attentionRow(x,'attention')),heading:document.querySelector('#workspace-attention .attention-heading strong').dataset.tone};};
   out.question=tones({questions:[{id:'q1',status:'waiting',asked_ms:1,text:'Pick one'}]});
   out.saved=tones({questions:[{id:'q2',status:'answer_saved',asked_ms:2,text:'Saved one'}]});
   out.reported=tones({runs:[run('r-rep',{completion_problem:true,completion_outcome:'failed',reported_ms:3})]});
   out.uncertain=tones({runs:[run('r-unc',{launch_prompt_outcome:'delivery_unknown'})]});
   out.trust=tones({runs:[run('r-trust',{status:'launching',awaiting_owner:'trust_folder'})]});
   out.control=tones({runs:[run('r-ctl',{control_unsettled:true})]});
   out.hostDown=tones({hosts:[{id:'hx',warning:true,state:'unreachable',affected_runs:1,down_since_ms:7}]});
   out.hostIdentity=tones({hosts:[{id:'hz',warning:true,state:'identity_mismatch',affected_runs:1,down_since_ms:7}]});
   out.hostOther=tones({hosts:[{id:'hy',warning:true,state:'connecting',affected_runs:0,down_since_ms:8}]});
   out.mixed=tones({questions:[{id:'q1',status:'waiting',asked_ms:1,text:'Pick one'},{id:'q2',status:'answer_saved',asked_ms:2,text:'Saved one'}]});
   out.worst=tones({questions:[{id:'q1',status:'waiting',asked_ms:1,text:'Pick one'},{id:'q2',status:'answer_saved',asked_ms:2,text:'Saved one'}],runs:[run('r-rep',{completion_problem:true,completion_outcome:'failed',reported_ms:3})]});
   out.none=tones({});
   out.heading=document.querySelector('#workspace-attention .attention-heading strong').textContent;
  } finally {D=saved;render();}
  return out;
 });
 const one=(k)=>Object.values(result[k].tones)[0];
 assert.equal(one('question'),'warn');assert.equal(one('saved'),'info');assert.equal(one('reported'),'bad');assert.equal(one('uncertain'),'bad');assert.equal(one('trust'),'warn');assert.equal(one('control'),'warn');
 assert.equal(one('hostDown'),'bad');assert.equal(one('hostIdentity'),'bad');assert.equal(one('hostOther'),'warn');
 for(const k of ['question','saved','reported','uncertain','trust','control','hostDown','hostIdentity','hostOther']){const t=one(k);assert.equal(result[k].heading,t,'heading takes the worst tone: '+k);assert(result[k].rows[0].includes(`data-tone="${t}"`),'qrow carries its own tone: '+k);assert.match(result[k].rows[0],/<div class="clears">Clears when /,'clears line: '+k);}
 assert.equal(result.mixed.heading,'warn','amber outranks blue');assert.equal(result.worst.heading,'bad','red outranks amber and blue');assert.equal(result.none.heading,'muted','empty queue keeps a neutral heading');
 const clears=k=>result[k].rows[0].match(/<div class="clears">([^<]+)</)[1];
 assert.match(clears('reported'),/verified success|archive/i,'reported clears on a verified success report, resume or archive (completion_needs_attention)');
 assert.match(clears('saved'),/delivery/);assert.match(clears('uncertain'),/acknowledge/);assert.match(clears('question'),/answer/);
 const unknownKind=await page.evaluate(()=>attentionRow({id:'x',kind:'brand_new_kind',q:{text:'Something new'}},'attention'));
 const unknownClears=unknownKind.match(/<div class="clears">([^<]*)</)?.[1]??'';assert.match(unknownClears,/^Clears when \S/,'an unknown kind still says when it clears');assert.doesNotMatch(unknownClears,/undefined/);assert.doesNotMatch(unknownKind,/undefined/,'an unknown kind has a chip label');
 assert.equal(result.heading.startsWith('◉ Needs you · '),true,'heading text unchanged');
 assert.deepEqual(errors,[]);
 console.log(JSON.stringify({result:'passed',proof:'real hub and Chrome for banner behaviour; synthetic in-page data for Needs-you tones'}));
} finally {await browser?.close();if(hub?.exitCode===null){const done=new Promise(r=>hub.once('exit',r));hub.kill();await done;}rmSync(dir,{recursive:true,force:true});}
