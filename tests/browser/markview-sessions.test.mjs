import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real Chrome + real hub process. Markview is a SYNTHETIC python stand-in by default
// (daemon launch, argv, loopback listener); set DROVER_MARKVIEW_REAL=1 to drive the
// installed `markview` binary instead. The result line says which one ran.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {freePort,tempDir,writeExecutable} from './fixture.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {mkdirSync,readFileSync,writeFileSync,existsSync,rmSync,unlinkSync,symlinkSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import assert from 'node:assert/strict';
import {authTokenPath,stateFile} from './tiers.mjs';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=tempDir('d23-mv-');
const real=process.env.DROVER_MARKVIEW_REAL==='1';
const FAKE=`#!/usr/bin/env python3
import os, socket, subprocess, sys, time
args = sys.argv[1:]
if args[:1] == ['--help']:
    print("Usage: markview --serve --annotate --daemon --review --annotations --recurse --port --no-open --gate"); sys.exit(0)
port = int(args[args.index('--port') + 1])
if '--daemon' in args:
    child = subprocess.Popen([sys.executable, os.path.abspath(__file__)] + [a for a in args if a != '--daemon'], start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(100):
        time.sleep(0.05)
        try:
            socket.create_connection(('127.0.0.1', port), 0.2).close()
            print('markview: serving in background (pid %d) at http://localhost:%d' % (child.pid, port)); sys.exit(0)
        except OSError:
            pass
    sys.exit(1)
server = socket.socket(); server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(('127.0.0.1', port)); server.listen(8); server.settimeout(0.1)
stop = time.time() + 120
while time.time() < stop:
    try:
        conn, _ = server.accept(); conn.recv(1024)
        conn.sendall(b'HTTP/1.1 200 OK\\r\\nContent-Type: text/html\\r\\nContent-Length: 18\\r\\nConnection: close\\r\\n\\r\\n<h1>fake viewer</h1>'); conn.close()
    except OSError:
        pass
`;
const tools=join(dir,'tools');mkdirSync(tools);
let markview=process.env.DROVER_MARKVIEW_BIN;
if(real){try{markview=execFileSync('sh',['-c','command -v markview']).toString().trim();}catch{console.log('SKIPPED real Markview browser proof: markview is not on PATH');rmSync(dir,{recursive:true,force:true});process.exit(0);}}
else{markview=join(tools,'markview');writeExecutable(markview,FAKE);}
const work=tempDir('d23-mvw-');const home=join(work,'home');mkdirSync(home);const docs=join(work,'docs');mkdirSync(join(docs,'sub'),{recursive:true});writeFileSync(join(docs,'design.md'),'# Design\n');writeFileSync(join(docs,'sub','more.md'),'# More\n');
// SYNTHETIC remote host: a real `drover spoke` on this machine behind the fake ssh relay, and a
// wrapper `ssh` that records every `-L` forward and sleeps instead of tunnelling. No real ssh forward
// and no real host is ever used; both "ends" share this machine's loopback.
const bin=join(root,'target/debug/drover'),spokeDir=join(dir,'spoke'),sshDir=join(dir,'ssh');mkdirSync(spokeDir);mkdirSync(sshDir);
const wrapper=join(sshDir,'ssh'),forwardLog=join(sshDir,'forward.log');
writeExecutable(wrapper,`#!/usr/bin/env python3
import os, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
if '-L' in args:
    open(os.path.join(HERE, 'forward.log'), 'a').write(' '.join(args) + '\\n')
    if os.path.exists(os.path.join(HERE, 'forward-fails')):
        sys.stderr.write('bind: Address already in use\\n'); sys.exit(255)
    end = time.time() + 300
    while time.time() < end:
        time.sleep(0.2)
    sys.exit(0)
os.execv(sys.argv[0] + '.relay', [sys.argv[0] + '.relay'] + args)
`);symlinkSync(join(root,'tests/fixtures/fake-ssh.sh'),wrapper+'.relay');
const remoteDocs=join(work,'remote-docs');mkdirSync(remoteDocs);writeFileSync(join(remoteDocs,'r.md'),'# Remote\n');
const spoke=spawn(bin,['spoke','--state-dir',spokeDir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh')],{stdio:'ignore',env:{...process.env,HOME:home,DROVER_MARKVIEW_BIN:markview}});
let hubEnv={};
const port=await freePort();let hub,browser;const opened=[];
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`,'--host','linux=fakehost','--ssh-bin',wrapper,'--remote-drover',bin,'--spoke-socket',join(spokeDir,'spoke.sock')],{stdio:'ignore',env:{...process.env,HOME:home,DROVER_MARKVIEW_BIN:markview,...hubEnv}});for(let i=0;i<100;i++){try{if(existsSync(authTokenPath(dir))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)return;}catch{}assert(hub.exitCode===null);await new Promise(r=>setTimeout(r,100));}throw Error('hub did not start');};
const stopHub=async()=>{if(hub?.exitCode===null){const exited=new Promise(r=>hub.once('exit',r));hub.kill();await exited;}};
let session,page;
try{
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 browser.on('targetcreated',t=>opened.push(t.url()));
 page=await browser.newPage();const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 const select=selector=>page.evaluate(sel=>{const element=document.querySelector(sel);if(!element)throw Error('missing element '+sel);element.click();},selector);
 const api=(path,body)=>page.evaluate(async(path,body)=>{const r=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});const v=await r.json();if(!r.ok)throw Error(v.error);return v;},path,body);
 // Project setup sections are collapsed by default; this test works inside them.
await page.evaluateOnNewDocument(()=>{const g=Storage.prototype.getItem;Storage.prototype.getItem=function(k){return typeof k==='string'&&k.startsWith('drover.panelGroup:proj:')?'true':g.call(this,k);};});await page.goto(`http://127.0.0.1:${port}/`);await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim(),{submit:()=>select('#login-form button')});await page.waitForSelector('#project-name');
 const project=(await api('/projects',{name:'Markview demo'})).project.id;
 const file=(await api('/artifacts/attach',{scope:{kind:'project',id:project},reference:{kind:'file',host:'local',path:join(docs,'design.md')},group:'doc',title:'Design doc'})).artifact.id;
 const folder=(await api('/artifacts/attach',{scope:{kind:'project',id:project},reference:{kind:'file',host:'local',path:docs},group:'doc',title:'Docs folder'})).artifact.id;
 const url=(await api('/artifacts/attach',{scope:{kind:'project',id:project},reference:{kind:'url',url:'https://docs.example.test/x.md'},group:'link',title:'Web doc'})).artifact.id;
 await page.reload();await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim(),{submit:()=>select('#login-form button')});await page.waitForSelector('#rail .proj');await select('#rail .proj');
 await page.waitForSelector(`[data-artifact="${file}"]`);
 // Existing URL links stay; file titles become Markview links.
 assert.equal(await page.$eval(`[data-artifact="${url}"] summary a`,a=>a.getAttribute('href')),'https://docs.example.test/x.md');
 assert.equal(await page.$eval(`[data-artifact="${file}"] summary a`,a=>a.dataset.markviewOpen),file);
 assert.equal(await page.$(`[data-artifact="${url}"] [data-markview-open]`),null,'a URL artifact never opens in Markview');
 assert.equal(await page.$(`[data-artifact="${folder}"] [data-read-document]`),null,'a directory cannot seed a document run');
 // Clicking the title opens a Drover-owned session in a new tab.
 await select(`[data-artifact="${file}"] summary a[data-markview-open]`);
 await page.waitForSelector(`[data-artifact="${file}"] [data-markview-session]`,{timeout:20000});
 session=await api('/artifacts');const live=session.artifact_data.markview.sessions[0];
 const target=await browser.waitForTarget(t=>t.url()===`http://127.0.0.1:${live.port}/`,{timeout:10000});
 assert(target,'the viewer tab opened on the hub-host loopback port');await (await target.page())?.close();await page.bringToFront();
 assert.equal(live.root,docs);assert(existsSync(join(docs,'.markview')),'Drover-created comment directory');
 assert(await page.$eval(`[data-artifact="${file}"] [data-markview-notice]`,e=>/never deletes/.test(e.textContent)));
 assert(await page.$eval(`[data-artifact="${file}"] [data-markview-session]`,e=>/stops after 30 minutes idle/.test(e.textContent)));
 // Reopen reuses the same listener.
 await select(`[data-artifact="${file}"] button[data-markview-open]`);await new Promise(r=>setTimeout(r,1500));
 session=await api('/artifacts');assert.equal(session.artifact_data.markview.sessions.length,1);assert.equal(session.artifact_data.markview.sessions[0].pid,live.pid);
 // A collection opens recursively; both sessions stop from the card.
 await select(`[data-artifact="${folder}"] button[data-markview-open]`);await page.waitForSelector(`[data-artifact="${folder}"] [data-markview-session]`,{timeout:20000});
 const argv=execFileSync('ps',['-axo','args=']).toString();assert(/--serve .*--recurse|--recurse .*--serve/.test(argv.split('\n').filter(l=>l.includes(docs)&&l.includes('markview')).join('\n')),'collection runs with --recurse');
 await select(`[data-artifact="${folder}"] [data-stop-markview]`);await page.waitForFunction(id=>!document.querySelector(`[data-artifact="${id}"] [data-markview-session]`),{timeout:15000,polling:100},folder);
 // Actionable failures reach the owner banner.
 unlinkSync(join(docs,'design.md'));await select(`[data-artifact="${file}"] button[data-markview-open]`);
 await page.waitForFunction(()=>/Source missing/.test(document.getElementById('banner').textContent),{timeout:15000,polling:100});
 await select(`[data-artifact="${file}"] [data-stop-markview]`);await page.waitForFunction(id=>!document.querySelector(`[data-artifact="${id}"] [data-markview-session]`),{timeout:15000,polling:100},file);
 assert.equal((await api('/artifacts')).artifact_data.markview.sessions.length,0);
 assert(existsSync(join(docs,'.markview')),'a Drover-created .markview is never deleted');

 // ---- Remote source host (ticket 24): synthetic spoke + wrapper ssh ----
 const remoteFile=(await api('/artifacts/attach',{scope:{kind:'project',id:project},reference:{kind:'file',host:'linux',path:join(remoteDocs,'r.md')},group:'doc',title:'Remote doc'})).artifact.id;
 await page.evaluate(()=>refresh(true));await page.waitForSelector(`[data-artifact="${remoteFile}"]`,{timeout:15000});
 assert.equal(await page.$(`[data-artifact="${remoteFile}"] [data-markview-unavailable]`),null,'a remote file is no longer refused as hub-only');
 assert.equal(await page.$eval(`[data-artifact="${remoteFile}"] summary a`,a=>a.dataset.markviewOpen),remoteFile,'remote title opens through its spoke');
 const waitUp=async()=>{for(let i=0;i<100;i++){const h=await api('/hosts').catch(()=>null);if(JSON.stringify(h??'').includes('"connected"'))return;await new Promise(r=>setTimeout(r,100));}};await waitUp();
 const card=`[data-artifact="${remoteFile}"]`;
 // Browser not declared on the hub: the exact ssh -L command is shown as text; no forward is started.
 await select(`${card} button[data-markview-open]`);
 await page.waitForSelector(`${card} [data-markview-forward="command"]`,{timeout:30000});
 let rs=(await api('/artifacts')).artifact_data.markview.sessions.find(x=>x.host==='linux');
 const expected=`ssh -N -L 127.0.0.1:${rs.port}:127.0.0.1:${rs.port} -- fakehost`;
 assert.equal(await page.$eval(`${card} code[data-markview-forward-command]`,e=>e.textContent),expected);
 assert.equal(await page.$eval(`${card} code[data-markview-forward-command]`,e=>e.children.length),0,'the command is text, never markup');
 assert(await page.$eval(`${card} [data-markview-forward="command"]`,e=>/read-only page/i.test(e.textContent)),'the same-port rule is stated');
 assert(!existsSync(forwardLog),'the hub starts no forward unless the owner declared the browser is on the hub');
 assert(!browser.targets().some(t=>t.url()===`http://127.0.0.1:${rs.port}/`),'no viewer tab opens before the owner runs the command');
 // Copy state and focus survive the 2 s poll re-render.
 await browser.defaultBrowserContext().overridePermissions(`http://127.0.0.1:${port}`,['clipboard-read','clipboard-write']);
 await page.evaluate(()=>{const w=navigator.clipboard.writeText.bind(navigator.clipboard);navigator.clipboard.writeText=t=>{window.__copied=t;return w(t).catch(()=>{});};});
 await page.bringToFront();await page.evaluate(c=>{document.querySelector(c).open=true;},card);await page.waitForFunction(c=>document.querySelector(c+' [data-copy-forward]').offsetParent!==null,{},card);await page.evaluate(sel=>document.querySelector(sel).focus(),`${card} [data-copy-forward]`);await page.keyboard.press('Enter');
 await page.waitForFunction(c=>/Copied/.test(document.querySelector(c+' [data-copy-forward]').textContent),{timeout:5000},card);
 assert.equal(await page.evaluate(()=>window.__copied),expected);
 await new Promise(r=>setTimeout(r,2600));
 assert(await page.$eval(`${card} [data-copy-forward]`,e=>/Copied/.test(e.textContent)&&document.activeElement===e),'poll re-render keeps copied state and focus');
 await select(`${card} [data-stop-markview]`);await page.waitForFunction(c=>!document.querySelector(c+' [data-markview-session]'),{timeout:15000,polling:100},card);
 // Declared on the hub: the hub starts the forward and records it; no command to run.
 await stopHub();hubEnv={DROVER_BROWSER_ON_HUB:'1',DROVER_TEST_REMOTE_SHARES_LOOPBACK:'1'};await start();
 await page.bringToFront();await page.reload();await loginWhenReady(page,readFileSync(authTokenPath(dir),'utf8').trim(),{submit:()=>select('#login-form button')});await page.waitForSelector('#rail .proj');await select('#rail .proj');await page.evaluate(()=>refresh(true));await page.waitForSelector(card);await waitUp();
 await select(`${card} button[data-markview-open]`);
 await page.waitForSelector(`${card} [data-markview-forward="running"]`,{timeout:30000});
 assert.equal(readFileSync(forwardLog,'utf8').trim().split('\n').length,1);
 assert.equal(await page.$(`${card} code[data-markview-forward-command]`),null,'nothing to run by hand');
 await select(`${card} [data-stop-markview]`);await page.waitForFunction(c=>!document.querySelector(c+' [data-markview-session]'),{timeout:15000,polling:100},card);
 // Port mismatch: a read-only page failure state, still stoppable, with the command to run elsewhere.
 writeFileSync(join(sshDir,'forward-fails'),'');
 await select(`${card} button[data-markview-open]`);
 await page.waitForSelector(`${card} [data-markview-forward="port_mismatch"]`,{timeout:30000});
 assert(await page.$eval(`${card} [data-markview-forward="port_mismatch"]`,e=>/Read-only page/.test(e.textContent)));
 assert.equal((await page.$$(`${card} code[data-markview-forward-command]`)).length,1);
 await select(`${card} [data-stop-markview]`);await page.waitForFunction(c=>!document.querySelector(c+' [data-markview-session]'),{timeout:15000,polling:100},card);
 assert.equal((await api('/artifacts')).artifact_data.markview.sessions.length,0);
 assert.deepEqual(errors,[]);
 console.log(`markview sessions browser test passed (${real?'REAL markview binary':'SYNTHETIC markview stand-in'}): title link, new tab, reuse, collection, stop session, missing-source banner, remote ssh -L command, hub forward, read-only port mismatch`);
}finally{
 // Ask the hub to stop what this run started first: it verifies start time and argv itself.
 try{if(hub?.exitCode===null&&page){const recorded=JSON.parse(readFileSync(stateFile(dir),'utf8')).artifact_data?.markview?.sessions??[];for(const s of recorded)await page.evaluate(async id=>{await fetch('/api/markview/'+id+'/stop',{method:'POST',headers:{'Content-Type':'application/json'},body:'{}'});},s.id).catch(()=>{});}}catch{}
 await browser?.close();await stopHub();if(spoke.exitCode===null)spoke.kill();
 // Sessions outlive the hub by design; stop only ones this run started, and only after
 // their command line proves it is our Markview on the recorded port and target.
 try{const data=JSON.parse(readFileSync(stateFile(dir),'utf8')).artifact_data?.markview?.sessions??[];for(const s of data){try{const args=execFileSync('ps',['-ww','-o','args=','-p',String(s.pid)]).toString();if(args.includes(markview)&&args.includes(`--port ${s.port}`)&&args.includes(docs))process.kill(s.pid,'SIGTERM');}catch{}}}catch{}
 rmSync(dir,{recursive:true,force:true});rmSync(work,{recursive:true,force:true});
}
