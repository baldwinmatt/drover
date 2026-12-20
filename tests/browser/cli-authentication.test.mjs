// Ticket26: owned synthetic status CLIs + actual hub/Chrome, no upstream CLI/model.
import puppeteer from 'puppeteer-core';
import {activate,clickStable,setValue} from './actions.mjs';
import {loginWhenReady} from './login.mjs';
import {guardRequest} from './request-interception.mjs';
import {startSyntheticHub} from './synthetic-hub.mjs';
import {spawnSync} from 'node:child_process';
import {mkdtempSync,mkdirSync,writeFileSync,readFileSync,existsSync,rmSync,realpathSync,statSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {tmpdir} from 'node:os';
import net from 'node:net';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..'),owned=mkdtempSync(join(realpathSync(tmpdir()),'d26-')),state=join(owned,'state'),tools=join(owned,'tools'),home=join(owned,'home'),mode=join(owned,'mode'),calls=join(owned,'calls');
for(const p of [state,tools,home])mkdirSync(p,{mode:0o700});
writeFileSync(mode,'signed-out');
mkdirSync(join(owned,'issues'));const mapTicket=join(owned,'issues/01-auth.md');writeFileSync(join(owned,'map.md'),'# Owned authentication map\n\n## Decisions so far\n');writeFileSync(mapTicket,'# Authentication guard\nType: build\nStatus: open\n\n## Demo\nSynthetic only.\n');
for(const name of ['claude','codex','opencode'])writeFileSync(join(tools,name),`#!/bin/sh
if [ "$#" = 1 ] && [ "$1" = --version ]; then printf '2.1.336\\n'; exit 0; fi
if [ "$#" = 1 ] && [ "$1" = --help ]; then printf 'Commands:\\n  ${name==='opencode'?'opencode auth':name==='codex'?'login':'auth'}  Owned interface\\n'; exit 0; fi
if [ "$#" = 2 ] && [ "$1 $2" = '${name==='codex'?'login':'auth'} --help' ]; then printf 'Commands:\\n  ${name==='opencode'?'opencode auth list':'status'}  Owned read-only status\\n'; exit 0; fi
if [ '${name}' = claude ] && [ "$1 $2" = 'auth status' ]; then
 printf 'claude-status\\n' >> '${calls}'
 case "$(cat '${mode}')" in
 signed-out) printf '%s\\n' '{"loggedIn":false,"authMethod":"none","email":"D26_PRIVATE_ACCOUNT"}'; exit 1;;
 signed-in) printf '%s\\n' '{"loggedIn":true,"authMethod":"claude.ai","token":"D26_PRIVATE_CREDENTIAL"}'; exit 0;;
 slow) exec /bin/sleep 10;;
 *) printf 'unparseable-owned-reply\\n'; exit 0;;
 esac
fi
if [ '${name}' = codex ] && [ "$1 $2" = 'login status' ]; then printf 'Error loading auth: D26_PRIVATE_CREDENTIAL\\n' >&2; exit 1; fi
if [ '${name}' = opencode ] && [ "$1 $2" = 'auth list' ]; then printf '%s\\n' '{"providers":["anthropic"],"account":"D26_PRIVATE_ACCOUNT"}'; exit 0; fi
exit 93
`,{mode:0o700});
const target={backend:'tui',session:'demo',socket:null,machine:null},conversation='01234567-89ab-cdef-0123-456789abcdef';
const previousSettings={agent_kind:'none',workstream_id:'w',workflow_id:'old',workflow_revision:1,workflow_name:'Recorded auth fixture',host:'local',cwd:owned,cli:'claude',model:null,instructions:'',prompt:'',final_prompt:''};
const previous={workstream_id:'w',cli:'claude',cwd:owned,status:'running',detail:'Synthetic stopped fixture',herdr_session:'demo',herdr_target:target,pane_id:'w1:p77',terminal_id:'auth-old-terminal',agent_session:conversation,created_ms:1,exited_ms:2,launch:previousSettings};
// A fixture-supplied historical witness exercises only authentication admission.
// It is not a measured native CLI/Resume capability claim. Its PID was an owned,
// already reaped no-op child, and its image metadata names our strict status stub.
const ended=spawnSync('/usr/bin/true',[]);assert.equal(ended.status,0);const image=statSync(join(tools,'claude'),{bigint:true}),times=n=>[Number(n/1000000000n),Number(n%1000000000n)];
const native={identity:{host:'local',spoke_id:null,target,pane_id:previous.pane_id,terminal_id:previous.terminal_id,conversation,cli:'claude',cli_version:'2.1.336 (Claude Code)',process:{pid:ended.pid,parent:process.pid,started:[0,0],group:ended.pid,terminal:0,executable:join(tools,'claude'),uid:process.getuid(),image:{device:Number(image.dev),inode:Number(image.ino),address:1,modified:times(image.mtimeNs),changed:times(image.ctimeNs),size:Number(image.size)}}}};
writeFileSync(stateFile(state),JSON.stringify({projects:[{id:'p',name:'Auth project',cwd:owned}],workstreams:[{id:'w',project_id:'p',name:'Auth work',priority:'now'}],runs:[{...previous,id:'auth-old-again'},{...previous,id:'auth-old-resume',native_session:native}]}));
const binary=process.env.DROVER_BINARY??join(root,'target/debug/drover'),chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));assert(chrome);
const port=await new Promise(resolve=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const n=s.address().port;s.close(()=>resolve(n));});}),origin=`http://127.0.0.1:${port}`;
const env={...process.env,HOME:home,PATH:tools+':/usr/bin:/bin'};for(const k of ['HERDR_SESSION','HERDR_SOCKET_PATH','HERDR_MACHINE','OPENAI_API_KEY','CODEX_API_KEY','ANTHROPIC_API_KEY','CLAUDE_CODE_OAUTH_TOKEN'])delete env[k];
let lifecycle,browser,page,failed=false,dropConfirmation=false,hold=null,abortRuns=false;const holdOverview=()=>{let release;hold=new Promise(r=>{release=r;});return()=>{hold=null;release();};};const confirmations=[],errors=[],writes=[],blocked=[];
// Optional visual evidence of the real synthetic workflow, without changing its actions.
const captureDesktopThemes=async(name,selectors)=>{
 const destination=process.env.DROVER_34_VISUAL_EVIDENCE;if(!destination)return;
 mkdirSync(destination,{recursive:true});const viewport=page.viewport(),positions=await page.evaluate(()=>['#detail','#rail','#authentication-confirmation'].map(selector=>[selector,document.querySelector(selector)?.scrollTop??0]));
 try{await page.setViewport({width:1512,height:1050});for(const theme of ['light','dark']){await page.emulateMediaFeatures([{name:'prefers-color-scheme',value:theme}]);for(let i=0;i<selectors.length;i++){await page.$eval(selectors[i],e=>e.scrollIntoView({block:'center'}));await page.screenshot({path:join(destination,name+'-'+theme+'-'+i+'.png')});}}}
 finally{await page.emulateMediaFeatures([]);await page.setViewport(viewport);await page.evaluate(positions=>{for(const [selector,top] of positions){const e=document.querySelector(selector);if(e)e.scrollTop=top;}},positions);}
};
try {
 lifecycle=await startSyntheticHub({binary:resolve(binary),stateDir:state,fixtureRoot:owned,listen:`127.0.0.1:${port}`,env});
 for(let i=0;;i++){try{if(existsSync(authTokenPath(state))&&(await fetch(origin+'/api/session')).ok)break;}catch{}assert(i<100&&lifecycle.child.exitCode===null,'owned hub startup');await new Promise(r=>setTimeout(r,100));}
 browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});page=await browser.newPage();page.setDefaultTimeout(15000);page.on('pageerror',e=>errors.push(String(e)));await page.setRequestInterception(true);
 page.on('request',guardRequest(errors,async request=>{if(hold&&new URL(request.url()).pathname==='/api/overview')await hold;if(request.method()==='POST')writes.push(new URL(request.url()).pathname);if(abortRuns&&request.method()==='POST'&&new URL(request.url()).pathname==='/api/workstreams/w/runs')return request.respond({status:429,contentType:'application/json',body:JSON.stringify({error:'slow down'})});if(new URL(request.url()).pathname==='/api/authentication/confirm'&&request.method()==='POST'){
  confirmations.push(JSON.parse(request.postData()).confirmation_id);
  if(dropConfirmation){dropConfirmation=false;const response=await fetch(request.url(),{method:'POST',headers:request.headers(),body:request.postData()});assert(response.ok);await response.json();return request.abort('failed');}
 }await request.continue();}));
 await page.goto(origin+'/#ws:w');await loginWhenReady(page,readFileSync(authTokenPath(state),'utf8').trim());await page.waitForSelector('[data-launch="w"]');const servedLabel=await page.$eval('#build-identity',e=>e.textContent.trim());if(process.env.DROVER_EXPECTED_BUILD_LABEL)assert.equal(servedLabel,process.env.DROVER_EXPECTED_BUILD_LABEL);
 await page.evaluate(async cwd=>{await post('/projects/p/execution',{default_host:'local',checkouts:{local:cwd}});await refresh(true);},owned);
 const waitForRefusal=async id=>{const receipt=await page.evaluate(id=>api('/authentication/confirm/'+encodeURIComponent(id)),id);assert.equal(receipt.result?.ok,false);assert.match(receipt.result.error,/changed|preview/i);await page.waitForFunction(()=>/changed|preview/i.test(document.querySelector('#banner')?.innerText??''));assert.match(await page.$eval('#banner',e=>e.innerText),/changed|preview/i);};
 const recheckFromSettings=async label=>{await page.evaluate(()=>go('settings:hub'));await page.waitForSelector('[data-authentication-check]');await activate(page,'[data-authentication-check]');await page.waitForFunction(label=>document.querySelector('[data-authentication-cli="claude"]')?.innerText.includes(label),{},label);await page.evaluate(()=>go('ws:w'));await page.waitForSelector('[data-launch="w"]');};
 // Slice 05: the dialog leads with the verdict and the login command; everything else sits under a collapsed, keyboard-operable Details.
 const inspectDialog=async({tone,verdict,prompt,marker})=>{
  const shape=await page.evaluate(()=>{const d=document.querySelector('#authentication-confirmation'),v=d.querySelector('[data-authentication-verdict]'),det=d.querySelector('details[data-authentication-details]'),copy=d.querySelector('[data-authentication-copy]'),pres=[...d.querySelectorAll('pre')],login=d.querySelector('[data-authentication-login]'),visible=e=>!!e&&e.checkVisibility();
   return {tone:v?.dataset.tone,verdict:v?.innerText,marker:v?.querySelector('[data-authentication-marker]')?.textContent.trim(),detailsOpen:det?.open,summary:det?.querySelector('summary')?.textContent.trim(),copyLabel:copy?.textContent.trim(),copyIsButton:copy?.tagName==='BUTTON',loginText:login?.textContent,loginVisible:visible(login),copyVisible:visible(copy),preCount:pres.length,
    hiddenWhileCollapsed:['dl','pre[data-authentication-prompt]'].map(s=>visible(det?.querySelector(s))),loginOutsideDetails:!!login&&!det.contains(login),promptInsideDetails:!!det?.querySelector('pre[data-authentication-prompt]'),status:d.querySelector('[data-authentication-copy-status]')?.getAttribute('role'),
    focusInside:d.contains(document.activeElement),copyFocused:document.activeElement===copy,markerHidden:v?.querySelector('[data-authentication-marker]')?.getAttribute('aria-hidden'),anywayPresent:!!d.querySelector('[data-authentication-anyway]'),anywayPrimary:d.querySelector('[data-authentication-anyway]')?.classList.contains('primary')};});
  assert.equal(shape.tone,tone);assert.match(shape.verdict,verdict);assert(shape.marker&&shape.marker.length>0,'verdict has a non-colour marker');
  assert.equal(shape.summary,'Details');assert.equal(shape.detailsOpen,false,'Details is collapsed by default');assert.deepEqual(shape.hiddenWhileCollapsed,[false,false],'host, checkout and prompt are not visible while collapsed');
  assert.equal(shape.preCount,2,'both pre elements remain');assert(shape.loginOutsideDetails&&shape.loginVisible&&shape.copyVisible&&shape.promptInsideDetails);assert.equal(shape.loginText,'claude auth login');assert.equal(shape.copyLabel,'Copy');assert(shape.copyIsButton);assert.equal(shape.status,'status');assert(shape.focusInside&&shape.copyFocused,'focus lands on Copy, not Launch anyway, when the dialog opens');assert.equal(shape.markerHidden,'true','marker glyph is decorative; the verdict text carries the meaning');if(marker)assert.equal(shape.marker,marker);
  if(shape.anywayPresent)assert.equal(shape.anywayPrimary,tone==='info','Launch anyway is secondary when the verdict is red');
  const shot=async name=>{if(process.env.DROVER_EVIDENCE_DIR){mkdirSync(process.env.DROVER_EVIDENCE_DIR,{recursive:true});await page.screenshot({path:join(process.env.DROVER_EVIDENCE_DIR,`authentication-dialog-${tone}-${name}.png`)});}};await shot('collapsed');
  // Copy confirms in a polite live region and really copies the exact command.
  await browser.defaultBrowserContext().overridePermissions(origin,['clipboard-read','clipboard-write']);
  await page.focus('[data-authentication-copy]');await page.keyboard.press('Enter');
  await page.waitForFunction(()=>/Copied/.test(document.querySelector('[data-authentication-copy-status]').textContent));assert.equal(await page.evaluate(()=>navigator.clipboard.readText()),'claude auth login');
  // Details opens from the keyboard and then shows the full, correct content.
  await page.focus('#authentication-confirmation summary');await page.keyboard.press('Enter');
  await page.waitForFunction(()=>document.querySelector('#authentication-confirmation details').open);
  const opened=await page.evaluate(()=>{const det=document.querySelector('#authentication-confirmation details');return {text:det.innerText,prompt:det.querySelector('pre[data-authentication-prompt]').textContent,visible:det.querySelector('dl').checkVisibility()};});
  await shot('details-open');
  // Phone width: the dialog fits, Copy stays reachable; then the light scheme at desktop width.
  const desktop=page.viewport();await page.setViewport({width:390,height:844});
  try{const fit=await page.evaluate(()=>{const d=document.querySelector('#authentication-confirmation'),c=d.querySelector('[data-authentication-copy]').getBoundingClientRect(),s=d.querySelector('summary').getBoundingClientRect();return {noOverflow:d.scrollWidth<=d.clientWidth,copyInside:c.left>=0&&c.right<=innerWidth,summaryHeight:s.height};});
   assert(fit.noOverflow&&fit.copyInside,'dialog fits a 390 px viewport');assert(fit.summaryHeight>=32,'Details summary is a usable touch target');await shot('phone');}
  finally{await page.setViewport(desktop);}
  try{await page.emulateMediaFeatures([{name:'prefers-color-scheme',value:'light'}]);await shot('light');}finally{await page.emulateMediaFeatures([]);}
  assert(opened.visible);for(const label of ['Host / target','CLI / model','Checkout','Method / age','Probe context'])assert(opened.text.includes(label),label);if(prompt!==undefined)assert.equal(opened.prompt,prompt);
 };
 const launch=async()=>{await setValue(page,'[data-launch="w"] [data-key="cwd"]',owned);await setValue(page,'[data-launch="w"] [data-key="direct-prompt:w"]','Owned auth task');await activate(page,'[data-launch="w"] button');await page.waitForSelector('#authentication-confirmation');};
 const attempt=async(path,body)=>{await page.evaluate((path,body)=>{window.authenticationAttempt=null;void post(path,body).then(value=>window.authenticationAttempt={ok:true,value}).catch(error=>window.authenticationAttempt={ok:false,error:error.message});},path,body);await page.waitForSelector('#authentication-confirmation');};
 const blockSignedOut=async(path,body)=>{const reply=page.waitForResponse(r=>new URL(r.url()).pathname==='/api'+path&&r.request().method()==='POST');await attempt(path,body);const response=await reply,value=await response.json();const row={path,status:response.status(),probe_status:value.authentication?.status,confirmation_id_present:typeof value.confirmation_id==='string',launch_anyway_present:!!(await page.$('[data-authentication-anyway]')),map_claim_present:readFileSync(mapTicket,'utf8').includes('Drover claim:')};blocked.push(row);if(process.env.DROVER_EVIDENCE_DIR){mkdirSync(process.env.DROVER_EVIDENCE_DIR,{recursive:true});writeFileSync(join(process.env.DROVER_EVIDENCE_DIR,'signed-out-admission-results.json'),JSON.stringify(blocked,null,2)+'\n');if(blocked.length===1)await page.screenshot({path:join(process.env.DROVER_EVIDENCE_DIR,'signed-out-blocked.png'),fullPage:true});}assert.equal(response.status(),400);assert.equal(value.authentication?.status,'signed_out');assert.equal(value.confirmation_id,null,'no opaque bypass ID for definitive signed-out');assert.match(await page.$eval('#authentication-confirmation',e=>e.innerText),/Signed out/);assert.equal(await page.$('[data-authentication-anyway]'),null,'known signed-out has no Launch anyway');if(blocked.length===1)await captureDesktopThemes('signed-out-blocked',['#authentication-confirmation pre','[data-authentication-cancel]']);await activate(page,'[data-authentication-cancel]');await page.waitForFunction(()=>window.authenticationAttempt!==null);};
 const cancelInconclusiveResume=async(path,body)=>{await attempt(path,body);assert.match(await page.$eval('#authentication-confirmation',e=>e.innerText),/Unable to determine/);assert(await page.$('[data-authentication-anyway]'));await activate(page,'[data-authentication-cancel]');await page.waitForFunction(()=>window.authenticationAttempt!==null);};
 const matching=await page.evaluate(()=>api('/authentication/local?force=true'));assert.equal(matching.authentication.find(o=>o.cli==='claude').status,'signed_out','CLI probe retains its matching-context negative');
 const family=await page.evaluate(async()=>{
  const workflow=(await post('/projects/p/workflows',{name:'Auth workflow',instructions:'',cli:'claude',model:null,host:'local'})).workflow;
  const options={workflow_id:workflow.id,prompt:'Owned workflow task'};
  const expected=(await post('/workstreams/w/preview',options)).preview;
  await post('/artifacts/attach',{scope:{kind:'workstream',id:'w'},reference:{kind:'url',url:'https://example.invalid/owned-auth-document'},group:'doc',title:'Auth document'});
  const artifacts=(await api('/artifacts')).artifact_data,attachment=artifacts.attachments.find(a=>a.active&&a.scope.kind==='workstream'&&a.scope.id==='w');
  const source=(await post('/source-launches/preview',{request:{kind:'document',attachment_id:attachment.id},options:{workstream_id:'w',cli:'claude'}})).source_preview;
  const again=(await post('/runs/auth-old-again/continuations/preview',{action:'launch_again'})).continuation_preview;
  const map=(await post('/projects/p/maps',{host:'local',path:'map.md',workstream_id:'w'})).map.id;const mapPreview=(await post('/source-launches/preview',{request:{kind:'map',map_id:map,ticket:1},options:{workstream_id:'w',cli:'claude'}})).source_preview;
  return {map:{request_id:'auth-blocked-map',expected:mapPreview},workflow:{request_id:'auth-workflow',workstream_id:'w',options,expected},source:{request_id:'auth-source',expected:source},again:{request_id:'auth-again',expected:again}};
 });
 await blockSignedOut('/workstreams/w/runs',{cwd:owned,cli:'claude'});await blockSignedOut('/workstreams/w/workflow-runs',family.workflow);await blockSignedOut('/source-launches',family.source);await blockSignedOut('/source-launches',family.map);await blockSignedOut('/continuation-requests',family.again);assert(!readFileSync(mapTicket,'utf8').includes('Drover claim:'));assert(readFileSync(mapTicket,'utf8').includes('Status: open'));assert.equal(confirmations.length,0,'blocked families issued no confirmation POST');
 let resume=null;if(process.platform==='darwin'){resume=await page.evaluate(async()=>({request_id:'auth-resume',expected:(await post('/runs/auth-old-resume/continuations/preview',{action:'resume'})).continuation_preview}));await cancelInconclusiveResume('/continuation-requests',resume);}
 assert.equal(await page.evaluate(()=>D.runs.filter(r=>!r.id.startsWith('auth-old-')).length),0,'unconfirmed alternate entry points created no run');
 await launch();assert.match(await page.$eval('#authentication-confirmation',e=>e.innerText),/Signed out/);assert.equal(await page.$('[data-authentication-anyway]'),null);assert.equal(await page.evaluate(()=>D.runs.filter(r=>!r.id.startsWith('auth-old-')).length),0);await inspectDialog({tone:'bad',verdict:/Signed out/,prompt:'Owned auth task'});
 // Copy fallback: no async clipboard and a throwing execCommand leaves no stray node, Copy keeps focus, and failure is announced; a working execCommand reports success.
 for(const [works,expected] of [[false,/Copy failed/],[true,/Copied/]])await page.evaluate(works=>{Object.defineProperty(navigator,'clipboard',{value:undefined,configurable:true});document.execCommand=()=>{if(!works)throw new Error('blocked');return true;};},works).then(async()=>{
  await page.focus('[data-authentication-copy]');await page.keyboard.press('Enter');await page.waitForFunction(()=>document.querySelector('[data-authentication-copy-status]').textContent!=='');
  const after=await page.evaluate(()=>({text:document.querySelector('[data-authentication-copy-status]').textContent,textareas:document.querySelectorAll('#authentication-confirmation textarea').length,focused:document.activeElement===document.querySelector('[data-authentication-copy]')}));
  assert.match(after.text,expected);assert.equal(after.textareas,0,'fallback textarea is always removed');assert(after.focused,'Copy regains focus after the fallback');await page.evaluate(()=>{document.querySelector('[data-authentication-copy-status]').textContent='';});});
 await page.evaluate(()=>{delete navigator.clipboard;delete document.execCommand;});

 await activate(page,'[data-authentication-cancel]');await page.waitForFunction(()=>!document.querySelector('#authentication-confirmation'));assert.equal(await page.evaluate(()=>document.activeElement?.closest('[data-launch="w"]')!==null&&document.activeElement.tagName==='BUTTON'),true,'focus returns to the launch button when the dialog closes');
 // SYNTHETIC: hand-built challenges drive the real reviewAuthentication for statuses the live fixture cannot offer with a confirmation (signed_in, missing, unsupported).
 for(const [status,tone,verdict,marker] of [['signed_in','info',/Signed in/,'✓'],['missing','bad',/CLI unavailable/,'✕'],['unsupported','bad',/Not supported/,'⚠']]){
  await page.evaluate(status=>{const base={host:'local',target:{backend:'tui',session:'demo',socket:null,machine:null},context:'synthetic',observed_ms:Date.now(),method:'synthetic',login_command:'claude auth login'};void reviewAuthentication({error:'CLI reported signed in',operation:'Start a new direct conversation',confirmation_id:'synthetic-'+status,authentication:{...base,status},preview:{cli:'claude',model:null,cwd:'/synthetic',final_prompt:'Synthetic task'}}).catch(()=>{});},status);
  await page.waitForSelector('#authentication-confirmation');await inspectDialog({tone,verdict,prompt:'Synthetic task',marker});await activate(page,'[data-authentication-cancel]');await page.waitForFunction(()=>!document.querySelector('#authentication-confirmation'));
 }
 writeFileSync(mode,'signed-in');await recheckFromSettings('Signed in (probe context)');await page.evaluate(()=>{window.firstOpener=document.querySelector('[data-launch="w"] button');});await launch();assert.match(await page.$eval('#authentication-confirmation',e=>e.innerText),/Unable to determine/);assert.match(await page.$eval('#authentication-confirmation',e=>e.innerText),/reported signed in/);assert(await page.$('[data-authentication-anyway]'));await inspectDialog({tone:'bad',verdict:/Unable to determine/});await page.evaluate(()=>{render();});assert.equal(await page.evaluate(()=>window.firstOpener.isConnected),false,'the re-render detached the original opener');await activate(page,'[data-authentication-cancel]');await page.waitForFunction(()=>!document.querySelector('#authentication-confirmation'));await page.waitForFunction(()=>!!document.activeElement?.closest?.('[data-launch="w"]')&&document.activeElement.tagName==='BUTTON',{timeout:10000}).catch(()=>assert.fail('focus falls back to the workstream launch button when the opener was re-rendered away'));
 writeFileSync(mode,'unknown');await recheckFromSettings('Unable to determine');await launch();assert.match(await page.$eval('#authentication-confirmation',e=>e.innerText),/Unable to determine/);assert.equal(await page.$eval('#authentication-confirmation',e=>e.innerText.includes('D26_PRIVATE_')),false);
 await page.evaluate(async()=>{const {settings}=await api('/settings');const config=structuredClone(settings.stored);config.defaults.instructions='Changed after preview';await post('/settings',{revision:settings.revision,config});});await activate(page,'[data-authentication-anyway]');await page.waitForFunction(()=>!document.querySelector('#authentication-confirmation'));await waitForRefusal(confirmations.at(-1));assert.equal(await page.evaluate(()=>D.runs.filter(r=>!r.id.startsWith('auth-old-')).length),0);
 await launch();dropConfirmation=true;await activate(page,'[data-authentication-anyway]');await page.waitForSelector('[data-authentication-read]:not([hidden])');assert.equal(confirmations.length,2);const before=writes.length;await page.evaluate(()=>refresh(true));assert.equal(writes.length,before,'read-only reconnect never confirms a launch');await activate(page,'[data-authentication-read]');await page.waitForFunction(()=>!document.querySelector('#authentication-confirmation'));await page.waitForFunction(()=>D.runs.filter(r=>!r.id.startsWith('auth-old-')).length===1);
 const requestId=confirmations.at(-1);const duplicate=await page.evaluate(id=>api('/authentication/confirm',{method:'POST',body:JSON.stringify({confirmation_id:id})}),requestId);assert(duplicate.run?.id);await page.evaluate(()=>refresh(true));assert.equal(await page.evaluate(()=>D.runs.filter(r=>!r.id.startsWith('auth-old-')).length),1,'same confirmation cannot launch twice');
 // Refresh source/workflow previews after the deliberate Settings edit above.
 const refreshed=await page.evaluate(async family=>({workflow:{...family.workflow,expected:(await post('/workstreams/w/preview',family.workflow.options)).preview},source:{...family.source,expected:(await post('/source-launches/preview',{request:family.source.expected.request,options:family.source.expected.options})).source_preview}}),family);Object.assign(family,refreshed);
 // Each supported mutation family gets its own real product warning/consent.
 const admitted=[];
 for(const [path,body] of [['/workstreams/w/workflow-runs',family.workflow],['/source-launches',family.source],['/continuation-requests',family.again],...(resume?[['/continuation-requests',resume]]:[])]){
  await attempt(path,body);assert(await page.$('[data-authentication-anyway]'));await activate(page,'[data-authentication-anyway]');await page.waitForFunction(()=>window.authenticationAttempt!==null);const result=await page.evaluate(()=>window.authenticationAttempt);assert(result.ok,result.error);admitted.push({path,body,run:result.value.run.id});
 }
 // Changing a usable executable image after preview invalidates that preview.
 const runsBeforeImage=(await page.evaluate(()=>api('/run-summaries/v1'))).runs.length;
 await page.evaluate(()=>go('ws:w'));await launch();writeFileSync(join(tools,'claude'),readFileSync(join(tools,'claude'),'utf8')+'\n# changed owned executable image\n');await activate(page,'[data-authentication-anyway]');await page.waitForFunction(()=>!document.querySelector('#authentication-confirmation'));await waitForRefusal(confirmations.at(-1));assert.equal((await page.evaluate(()=>api('/run-summaries/v1'))).runs.length,runsBeforeImage,'changed executable consent must not launch');
 if(resume){await attempt('/continuation-requests',{...resume,request_id:'auth-resume-unavailable-image'});assert.match(await page.$eval('#authentication-confirmation',e=>e.innerText),/CLI unavailable/);assert.equal(await page.$('[data-authentication-anyway]'),null,'unusable recorded image cannot be bypassed');await captureDesktopThemes('executable-unavailable-blocked',['#authentication-confirmation pre','[data-authentication-cancel]']);await activate(page,'[data-authentication-cancel]');await page.waitForFunction(()=>window.authenticationAttempt!==null);}
 // A stale refresh timeout is unknown, never a positive cached result.
 writeFileSync(mode,'slow');await page.evaluate(()=>api('/authentication/local?force=true'));await page.evaluate(()=>go('ws:w'));await launch();assert.match(await page.$eval('#authentication-confirmation',e=>e.innerText),/bound|Unable to determine/);let releaseFirst=holdOverview();await activate(page,'[data-authentication-cancel]');

 // 01/02 (launch click and focus). Real clicks; every assertion is on an observable outcome.
 {const runs=()=>writes.filter(w=>w==='/api/workstreams/w/runs').length,settled=()=>page.waitForFunction(()=>actionBusy.size===0,{timeout:15000}),btn='[data-launch="w"] button',gone=()=>page.waitForFunction(()=>!document.querySelector('#authentication-confirmation'));
  await gone();
  // A launch click while a refresh or action is still in flight is refused with a busy notice, so wait for the state the click depends on.
  const idle=()=>page.waitForFunction(()=>refreshing===0&&actionBusy.size===0,{timeout:15000});
  const until=async(f,what)=>{for(let i=0;!f();i++){assert(i<200,what);await new Promise(r=>setTimeout(r,25));}};
  const onLaunchButton=()=>page.evaluate(()=>document.activeElement?.closest('form[data-launch="w"]')!==null&&document.activeElement.tagName==='BUTTON');
  // The refresh after Cancel is held open (releaseFirst) while Launch is clicked again.
  // 01: that click starts the launch (a POST is sent and the dialog reopens); it is not dropped.
  let before=runs();await clickStable(page,btn);
  await page.waitForFunction(()=>document.querySelector('#authentication-confirmation'),{timeout:8000});
  assert.equal(runs(),before+1,'a Launch click during the post-Cancel refresh sends the launch');
  assert.equal(await page.evaluate(()=>lastLaunchOrigin),'w');
  // Ownership: the first act's refresh ends while the second act is still running; the second keeps its busy hold and its origin.
  releaseFirst();await page.waitForFunction(()=>refreshing===0);await page.evaluate(()=>new Promise(r=>setTimeout(r,0)));
  assert.deepEqual(await page.evaluate(()=>[actionBusy.has('launch:w'),lastLaunchOrigin]),[true,'w'],'the first act ending does not release the second act key or origin');
  // A keyless act does not overwrite the in-flight launch origin.
  await page.evaluate(()=>act(async()=>{}));assert.equal(await page.evaluate(()=>lastLaunchOrigin),'w','a keyless act leaves the launch origin alone');
  await activate(page,'[data-authentication-cancel]');await gone();
  assert.equal(await page.evaluate(()=>lastLaunchOrigin),null,'the launch origin is cleared once consumed');
  // 02: focus returns once to the launch button, survives a render, and a real dead-space click is not pulled back.
  assert(await onLaunchButton(),'focus is on the launch button after the dialog closes');
  await page.evaluate(()=>render());assert(await onLaunchButton(),'render keeps focus on the launch button');
  await settled();
  const dead=await page.$eval('[data-launch="w"]',f=>{const h=f.closest('fieldset').querySelector('h3').getBoundingClientRect();return {x:h.right-4,y:h.top+h.height/2};});
  await page.mouse.click(dead.x,dead.y);
  assert(await page.evaluate(()=>!document.activeElement?.closest('form[data-launch]')),'a real dead-space click moves focus off the launch button');
  await page.evaluate(async()=>{render();await refresh(true);});
  assert(await page.evaluate(()=>!document.activeElement?.closest('form[data-launch]')),'render and refresh do not pull focus back to the launch button after a dead-space click');
  // 01 (unknown outcome): a lost launch reply keeps the key held; a second click sends no second POST and the notice stays until the action ends.
  abortRuns=true;const releaseUnknown=holdOverview();before=runs();await clickStable(page,btn);
  await until(()=>runs()>before,'the first launch POST was sent');
  await page.waitForFunction(()=>actionBusy.has('launch:w')&&refreshing>0);
  await clickStable(page,btn);
  await page.waitForFunction(()=>/Still finishing the previous request/.test(document.getElementById('banner').textContent),{timeout:3000});
  await page.evaluate(()=>render());
  assert.match(await page.$eval('#banner',e=>e.textContent),/Still finishing the previous request/,'the busy notice persists across render until the action ends');
  // An unrelated successful action does not clear the notice while the launch is still running.
  await page.evaluate(()=>{window.unrelated=act(async()=>{},'x','delete:1');});
  await page.waitForFunction(()=>refreshing>=2);
  assert.match(await page.$eval('#banner',e=>e.textContent),/Still finishing the previous request/,'an unrelated action does not clear the busy notice');
  assert.equal(runs(),before+1,'no second launch POST while the first outcome is unknown');
  releaseUnknown();await page.evaluate(()=>window.unrelated);
  await page.waitForFunction(()=>/Outcome unknown/.test(document.getElementById('banner').textContent),{timeout:8000});
  assert.equal(runs(),before+1,'still exactly one launch POST');
  abortRuns=false;await settled();
  await idle();
  // 02 (fallback): when the opener and its launch form are gone, focus lands on the detail pane, with tabindex only while it holds focus.
  await clickStable(page,btn);await page.waitForSelector('#authentication-confirmation');
  await page.evaluate(()=>document.querySelector('form[data-launch="w"]').remove());
  await activate(page,'[data-authentication-cancel]');await gone();
  assert(await page.evaluate(()=>document.activeElement===document.getElementById('detail')&&document.activeElement.getAttribute('tabindex')==='-1'),'focus falls back to the detail pane');
  await page.evaluate(()=>document.activeElement.blur());
  assert.equal(await page.$eval('#detail',e=>e.hasAttribute('tabindex')),false,'the transient tabindex is removed on blur');
  await settled();
  // The fallback leaves no tabindex or blur listener behind when #detail cannot take focus (hidden, as in the phone list layout).
  await page.evaluate(()=>go('ws:w'));await idle();
  await clickStable(page,btn);await page.waitForSelector('#authentication-confirmation');
  await page.evaluate(()=>{document.querySelector('form[data-launch="w"]').remove();document.getElementById('detail').style.display='none';});
  await activate(page,'[data-authentication-cancel]');await gone();
  assert.equal(await page.$eval('#detail',e=>e.hasAttribute('tabindex')),false,'a fallback that could not focus leaves no tabindex behind');
  await page.evaluate(()=>{document.getElementById('detail').style.display='';});await settled();
  // A busy click's notice entry is dropped when the key is released early: the banner can clear again and the notice does not come back.
  await page.evaluate(()=>go('ws:w'));await page.waitForFunction(()=>refreshing===0&&actionBusy.size===0);await launch();
  await page.evaluate(()=>document.querySelector('[data-launch="w"] button').click());
  assert.deepEqual(await page.evaluate(()=>[busyNotices.size,/Still finishing/.test(document.getElementById('banner').textContent)]),[1,true],'a click on the busy key shows the notice');
  const releaseRefusal=holdOverview();
  await activate(page,'[data-authentication-cancel]');await gone();
  assert.equal(await page.evaluate(()=>busyNotices.size),0,'releasing the key early drops its notice entry');
  releaseRefusal();await page.waitForFunction(()=>/Launch refused/.test(document.getElementById('banner').textContent)&&refreshing===0);
  await page.evaluate(()=>act(async()=>{},'x','delete:2'));
  assert.equal(await page.$eval('#banner',e=>e.textContent),'','the banner clears again after the refusal');
  await page.evaluate(()=>act(async()=>{},'x','delete:3'));
  assert.equal(await page.$eval('#banner',e=>e.textContent),'','no busy notice reappears with nothing in flight');
  // A dialog opened from a non-launch control returns focus to that control and leaves another launch's origin alone.
  await page.evaluate(()=>{const b=[...document.querySelectorAll('#detail button')].find(e=>!e.closest('form[data-launch]')&&e.offsetParent);b.id='other-opener';b.focus();lastLaunchOrigin='w';});
  assert.equal(await page.evaluate(()=>document.activeElement.id),'other-opener');
  await attempt('/workstreams/w/runs',{agent_kind:null,cwd:owned,cli:null,host:null,prompt:'Owned auth task'});
  await activate(page,'[data-authentication-cancel]');await gone();
  assert.deepEqual(await page.evaluate(()=>[document.activeElement.id,lastLaunchOrigin]),['other-opener','w'],'a connected non-launch opener keeps focus and the in-flight launch origin survives');
  await page.evaluate(()=>{lastLaunchOrigin=null;document.getElementById('other-opener').removeAttribute('id');});}
 writeFileSync(mode,'unknown');
 await page.evaluate(()=>go('settings:hub'));await page.waitForSelector('[data-authentication-check]');await activate(page,'[data-authentication-check]');await page.waitForSelector('[data-authentication-cli="opencode"]');assert.match(await page.$eval('[data-authentication-cli="opencode"]',e=>e.innerText),/Unable to determine/);assert.match(await page.$eval('[data-authentication-cli="codex"]',e=>e.innerText),/Unable to determine/);assert(!(await page.$eval('[data-authentication-panel]',e=>e.innerText)).includes('D26_PRIVATE_'));
 await page.setViewport({width:390,height:844});assert(await page.$eval('[data-authentication-panel]',e=>e.scrollWidth<=e.clientWidth));const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence){mkdirSync(evidence,{recursive:true});await page.screenshot({path:join(evidence,'authentication-phone.png'),fullPage:true});}
 assert.deepEqual(errors,[]);console.log(JSON.stringify({result:'passed',servedLabel,browser:await browser.version(),mode:'owned synthetic CLI status + actual hub/Chrome; no upstream auth/model',checks:['definitive selected preflight signed-out blocks direct/workflow/document/map/launch-again with no bypass IDs or claims','workflow/source/launch-again explicit consent','Resume with unapplied arguments stays explicitly inconclusive; fixture-only witness on macOS, no native parity proof','actual Settings Re-check clears signed-out launch checkout after simulated login without image change or expiry','unknown preview-bound confirmation','changed settings refusal','one-use duplicate receipt','lost reply read-only settlement','reconnect no confirmation','provider-list/error never pass','privacy','phone']}));
}catch(error){failed=true;const evidence=process.env.DROVER_EVIDENCE_DIR;if(evidence){mkdirSync(evidence,{recursive:true});writeFileSync(join(evidence,'authentication-first-failure.json'),JSON.stringify({name:error.name,message:error.message,stack:error.stack,owned,lifecycle_record:lifecycle?.recordPath,errors,writes,confirmations},null,2)+'\n',{flag:'wx'});if(page)await page.screenshot({path:join(evidence,'authentication-first-failure.png'),fullPage:true});}console.log(JSON.stringify({result:'failed',owned,message:error.message}));throw error;}
finally{await browser?.close();await lifecycle?.stop();if(process.env.DROVER_EVIDENCE_DIR&&lifecycle){mkdirSync(process.env.DROVER_EVIDENCE_DIR,{recursive:true});writeFileSync(join(process.env.DROVER_EVIDENCE_DIR,'authentication-synthetic-lifecycle.json'),readFileSync(lifecycle.recordPath));}if(!failed)rmSync(owned,{recursive:true,force:true});}
