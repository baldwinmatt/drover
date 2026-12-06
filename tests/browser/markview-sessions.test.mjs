import {installSyntheticAuthentication} from './synthetic-authentication.mjs';
installSyntheticAuthentication();
// Real Chrome + real hub process. Markview is a SYNTHETIC python stand-in by default
// (daemon launch, argv, loopback listener); set DROVER_MARKVIEW_REAL=1 to drive the
// installed `markview` binary instead. The result line says which one ran.
import puppeteer from 'puppeteer-core';
import {loginWhenReady} from './login.mjs';
import {spawn,execFileSync} from 'node:child_process';
import {mkdtempSync,mkdirSync,readFileSync,writeFileSync,existsSync,rmSync,chmodSync,realpathSync,unlinkSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import net from 'node:net';
import assert from 'node:assert/strict';
const root=resolve(dirname(fileURLToPath(import.meta.url)),'../..');
const chrome=[process.env.CHROME_PATH,'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome','/usr/bin/google-chrome','/usr/bin/chromium'].find(p=>p&&existsSync(p));
const dir=mkdtempSync(join(realpathSync(tmpdir()),'d23-mv-'));
const real=process.env.DROVER_MARKVIEW_REAL==='1';
const freePort=()=>new Promise(r=>{const s=net.createServer().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>r(p));});});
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
else{markview=join(tools,'markview');writeFileSync(markview,FAKE);chmodSync(markview,0o755);}
const work=mkdtempSync(join(realpathSync(tmpdir()),'d23-mvw-'));const home=join(work,'home');mkdirSync(home);const docs=join(work,'docs');mkdirSync(join(docs,'sub'),{recursive:true});writeFileSync(join(docs,'design.md'),'# Design\n');writeFileSync(join(docs,'sub','more.md'),'# More\n');
const port=await freePort();let hub,browser;const opened=[];
const start=async()=>{hub=spawn(join(root,'target/debug/drover'),['hub','--state-dir',dir,'--herdr-session','demo','--herdr-bin',join(root,'tests/fixtures/fake-herdr.sh'),'--listen',`127.0.0.1:${port}`],{stdio:'ignore',env:{...process.env,HOME:home,DROVER_MARKVIEW_BIN:markview}});for(let i=0;i<100;i++){try{if(existsSync(join(dir,'auth-token'))&&(await fetch(`http://127.0.0.1:${port}/api/session`)).ok)return;}catch{}assert(hub.exitCode===null);await new Promise(r=>setTimeout(r,100));}throw Error('hub did not start');};
const stopHub=async()=>{if(hub?.exitCode===null){const exited=new Promise(r=>hub.once('exit',r));hub.kill();await exited;}};
let session,page;
try{
 await start();browser=await puppeteer.launch({executablePath:chrome,headless:true,args:['--no-sandbox']});
 browser.on('targetcreated',t=>opened.push(t.url()));
 page=await browser.newPage();const errors=[];page.on('pageerror',e=>errors.push(String(e)));
 const select=selector=>page.evaluate(sel=>{const element=document.querySelector(sel);if(!element)throw Error('missing element '+sel);element.click();},selector);
 const api=(path,body)=>page.evaluate(async(path,body)=>{const r=await fetch('/api'+path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});const v=await r.json();if(!r.ok)throw Error(v.error);return v;},path,body);
 await page.goto(`http://127.0.0.1:${port}/`);await loginWhenReady(page,readFileSync(join(dir,'auth-token'),'utf8').trim(),{submit:()=>select('#login-form button')});await page.waitForSelector('#project-name',{visible:true});
 const project=(await api('/projects',{name:'Markview demo'})).project.id;
 const file=(await api('/artifacts/attach',{scope:{kind:'project',id:project},reference:{kind:'file',host:'local',path:join(docs,'design.md')},group:'doc',title:'Design doc'})).artifact.id;
 const folder=(await api('/artifacts/attach',{scope:{kind:'project',id:project},reference:{kind:'file',host:'local',path:docs},group:'doc',title:'Docs folder'})).artifact.id;
 const url=(await api('/artifacts/attach',{scope:{kind:'project',id:project},reference:{kind:'url',url:'https://docs.example.test/x.md'},group:'link',title:'Web doc'})).artifact.id;
 await page.reload();await loginWhenReady(page,readFileSync(join(dir,'auth-token'),'utf8').trim(),{submit:()=>select('#login-form button')});await page.waitForSelector('#rail .proj');await select('#rail .proj');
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
 assert.deepEqual(errors,[]);
 console.log(`markview sessions browser test passed (${real?'REAL markview binary':'SYNTHETIC markview stand-in'}): title link, new tab, reuse, collection, stop session, missing-source banner`);
}finally{
 // Ask the hub to stop what this run started first: it verifies start time and argv itself.
 try{if(hub?.exitCode===null&&page){const recorded=JSON.parse(readFileSync(join(dir,'state.json'),'utf8')).artifact_data?.markview?.sessions??[];for(const s of recorded)await page.evaluate(async id=>{await fetch('/api/markview/'+id+'/stop',{method:'POST',headers:{'Content-Type':'application/json'},body:'{}'});},s.id).catch(()=>{});}}catch{}
 await browser?.close();await stopHub();
 // Sessions outlive the hub by design; stop only ones this run started, and only after
 // their command line proves it is our Markview on the recorded port and target.
 try{const data=JSON.parse(readFileSync(join(dir,'state.json'),'utf8')).artifact_data?.markview?.sessions??[];for(const s of data){try{const args=execFileSync('ps',['-ww','-o','args=','-p',String(s.pid)]).toString();if(args.includes(markview)&&args.includes(`--port ${s.port}`)&&args.includes(docs))process.kill(s.pid,'SIGTERM');}catch{}}}catch{}
 rmSync(dir,{recursive:true,force:true});rmSync(work,{recursive:true,force:true});
}
