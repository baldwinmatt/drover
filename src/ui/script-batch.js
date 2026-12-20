// ---- Batch dispatch: browser-driven, one single-ticket launch at a time ----
const dispatchBatchMax=8,batchLaunchPrefix='drover.batchLaunch:',dispatchPicks=new Map(),batchReconciled=new Set();
let dispatchPreview=null,dispatchRun=null;
// Each tab has an id; a running batch stamps it and a heartbeat into its record so another tab never rewrites a live one.
const batchTabId=(()=>{try{let v=sessionStorage.getItem('drover.batchTab');if(!v){v=crypto.randomUUID();sessionStorage.setItem('drover.batchTab',v);}return v;}catch{return crypto.randomUUID();}})(),batchHeartbeatStaleMs=6000,batchChecks=new Map(),batchWatch=new Set();
const batchForeignLive=rec=>!!rec.owner_tab&&rec.owner_tab!==batchTabId&&Date.now()-(rec.heartbeat_ms??0)<batchHeartbeatStaleMs;
const batchUnsettled=rec=>rec.rows.some(r=>['pending','checking','starting','unknown outcome'].includes(r.state));
const batchPromptKey=(m,n)=>'dbatch:'+m+':prompt:'+n,batchWsKey=m=>'dbatch:'+m+':ws',batchRequestId=(b,n)=>b+'-'+String(n).padStart(2,'0');
function batchRecords(mapId) {const out=[];try{for(let i=0;i<localStorage.length;i++){const k=localStorage.key(i);if(k?.startsWith(batchLaunchPrefix)){const x=JSON.parse(localStorage.getItem(k)||'null');if(x?.map_id===mapId&&Array.isArray(x.rows))out.push(x);}}}catch{}return out;}
function persistBatch(rec) {if(rec.owner_tab===batchTabId)rec.heartbeat_ms=Date.now();try{localStorage.setItem(batchLaunchPrefix+rec.batch_id,JSON.stringify(rec));}catch{}}
function batchTitle(map,n) {return map.snapshot?.tickets.find(t=>t.number===n)?.title??'';}
// Every row ends in exactly one of seven states. The stored state keeps its finer internal name; batchEnd names what the owner sees.
const batchEndStates={'started':'started','already started':'already started','claim refused':'claim refused','changed since preview':'changed since preview','not started':'not started','not eligible':'not started','failed':'failed before launch','launch failed':'started','unknown outcome':'outcome unknown'};
const batchEnd=r=>batchEndStates[r.state]??r.state;
// These match the hub's own wording for a failed Source launch (src/daemon/sources.rs: launch_source, fail_before_source_launch, recover_unstarted_sources).
// The suite reads a real refused claim from a running hub and checks claimRefused against it, so a rewording there fails the test here.
const batchHubWording={claimRefused:/^Ticket claim refused/,claimUnknown:/^Ticket claim outcome unknown/,beforeHerdr:/^(Ticket claimed; no Herdr launch attempted|No Herdr attempt; nothing started|Source launch stopped before the Herdr attempt)/};
function batchRunState(run) {
 const d=run.detail??'';
 if(run.status==='failed') {
  if(batchHubWording.claimRefused.test(d))return ['claim refused',d];
  if(batchHubWording.claimUnknown.test(d))return ['unknown outcome',d];
  // A failed run the hub accepted keeps its run record. The hub releases the claim of ANY failed map run, so a released stage proves nothing.
  // Only the run's own proof that no Herdr attempt reached the agent (as Run::proven_never_started), or the hub's pre-Herdr wording, makes it a failure before launch.
  // Anything unproven is shown as started and then failed, which is truthful because a run record exists.
  const never=run.no_herdr_launch_attempt===true||run.start_refused_before_input===true||['preparing','claimed'].includes(run.source_stage)||batchHubWording.beforeHerdr.test(d);
  return never?['failed',d]:['launch failed','The run was accepted and then failed: '+d];
 }
 if(run.status==='unknown')return ['unknown outcome',d||'The launch outcome is unknown'];
 return ['started',''];
}
// A Drover run already holds this ticket only while the ticket carries Drover's own claim and a live (not failed, finished or archived) run of this map was launched with that exact claim token.
function batchHeld(mapId,n) {
 const t=mapOf(mapId)?.snapshot?.tickets.find(x=>x.number===n);if(t?.status!=='claimed'||!t.drover_claim||!t.claim)return null;
 const run=D.runs.find(r=>{const s=r.source??r.source_preview?.source;return s?.kind==='map'&&s.map_id===mapId&&s.ticket===n&&r.source_request_id===t.claim&&r.status!=='failed'&&!r.archived_ms&&!finishedRun(r);});
 return run?{run_id:run.id}:null;
}
async function batchMarkHeld(mapId,row,fresh=true) {
 if(fresh)try{await refresh(true);}catch{}
 const held=batchHeld(mapId,row.ticket);if(!held)return false;
 row.state='already started';row.detail='A Drover run already holds this ticket; nothing was launched by this batch';if(held.run_id)row.run_id=held.run_id;return true;
}
// Closing or reloading the tab ends the loop; rows it never attempted are recorded as not started at once.
addEventListener('pagehide',()=>{if(!dispatchRun)return;let changed=false;for(const r of dispatchRun.rows)if(['pending','checking'].includes(r.state)){r.state='not started';r.detail='The tab closed before this row was attempted';changed=true;}if(changed)persistBatch(dispatchRun);});
// After a bfcache restore the loop may have been frozen past other tabs' reconciliation; show the stored record and let the panel reconcile it.
addEventListener('pageshow',e=>{if(e.persisted){batchReconciled.clear();render();}});
const batchOwnerNotice=picker=>'<p data-batch-owner-decision><strong>Owner-decision ticket.</strong> '+(picker?'It is unchecked until you pick it. ':'')+'The agent will discuss and propose an answer but cannot record it; you record the decision afterwards.</p>';
function batchPanel(map,frontier,ws) {
 const picks=dispatchPicks.get(map.id)??new Set();for(const n of [...picks])if(!frontier.some(t=>t.number===n))picks.delete(n);
 const full=picks.size>=dispatchBatchMax,pv=dispatchPreview?.map_id===map.id?dispatchPreview:null,num=n=>String(n).padStart(2,'0');
 let body=`<p class="muted">Pick up to ${dispatchBatchMax} frontier tickets (${picks.size} picked). They launch one at a time, in ascending ticket number, each as its own ordinary run into one destination workstream. Closing this tab stops the batch.</p>`;
 for(const t of frontier) {const on=picks.has(t.number);body+=`<div data-batch-row="${t.number}"><label><input type="checkbox" data-batch-pick="${esc(map.id)}:${t.number}" ${on?'checked':''} ${!on&&full?'disabled':''}> ${num(t.number)} · ${esc(t.title)}</label>${t.owner_decision?batchOwnerNotice(true):''}${on?`<label>Appended prompt<textarea data-key="${esc(batchPromptKey(map.id,t.number))}" maxlength="16000" aria-label="Appended prompt for ticket ${t.number}" placeholder="Optional text appended to this ticket's generated task"></textarea></label>`:''}</div>`;}
 body+=`<label>Destination workstream<select data-key="${esc(batchWsKey(map.id))}" data-default="${esc(ws??'')}" aria-label="Batch destination workstream"><option value="">Choose a destination workstream</option>${wsOptions(map.project_id,ws)}</select></label><button class="b" data-batch-preview="${esc(map.id)}" ${picks.size&&!dispatchRun?'':'disabled'}>Preview batch</button>`;
 if(pv) {
  const ready=pv.rows.filter(r=>r.preview);
  body+=`<div class="card" data-batch-confirmation><h3>Confirm batch</h3><p data-batch-hosts>${Object.entries(pv.hosts).map(([h,l])=>`${esc(h)}: ${l.live} live · ${l.waiting} waiting for the owner`).join(' | ')||'No live runs'} (information only; there is no live-run limit)</p>`;
  for(const r of pv.rows) body+=r.preview?`<div data-batch-preview-row="${r.ticket}" data-batch-ready><strong>${num(r.ticket)} · ${esc(batchTitle(map,r.ticket))}</strong> · ready · ${esc(wsOf(r.preview.settings.workstream_id)?.name??r.preview.settings.workstream_id)} · ${esc(r.preview.settings.host)}${map.snapshot?.tickets.find(t=>t.number===r.ticket)?.owner_decision?batchOwnerNotice(false):''}${r.preview.options.prompt?`<pre style="white-space:pre-wrap">${esc(r.preview.options.prompt)}</pre>`:''}</div>`:`<div data-batch-preview-row="${r.ticket}" data-batch-ineligible><strong>${num(r.ticket)} · ${esc(batchTitle(map,r.ticket))}</strong> · will not launch: ${esc(r.error)}</div>`;
  body+=`<button class="b primary" data-batch-confirm ${ready.length&&!dispatchRun?'':'disabled'}>Claim and dispatch ${ready.length} ticket${ready.length===1?'':'s'}</button></div>`;
 }
 for(const rec of batchRecords(map.id).sort((a,b)=>a.batch_id<b.batch_id?-1:1)) {
  body+=`<div class="card" data-batch-record="${esc(rec.batch_id)}"><h3>Batch ${esc(rec.batch_id)}</h3>${batchForeignLive(rec)&&batchUnsettled(rec)?'<p data-batch-foreign>Running in another tab. This tab shows it read-only.</p>':''}${rec.rows.map(r=>`<p data-batch-state="${r.ticket}" data-state="${esc(r.state)}" data-end="${esc(batchEnd(r))}">${num(r.ticket)} · ${esc(batchTitle(map,r.ticket))} · ${esc(batchEnd(r))}${r.detail?' · '+esc(r.detail):''}${r.run_id?' · '+lnk('run:'+r.run_id,'open run'):''}</p>`).join('')}${dispatchRun?.batch_id===rec.batch_id||batchForeignLive(rec)&&batchUnsettled(rec)?'':`${batchUnsettled(rec)?`<button class="b" data-batch-check="${esc(rec.batch_id)}">Check again</button>`:''}<button class="b" data-batch-dismiss="${esc(rec.batch_id)}">Dismiss</button>`}</div>`;
  if(!dispatchRun&&batchUnsettled(rec)) {
   if(batchForeignLive(rec)){if(!batchWatch.has(rec.batch_id)){batchWatch.add(rec.batch_id);setTimeout(()=>{batchWatch.delete(rec.batch_id);render();},3000);}}
   else if(!batchReconciled.has(rec.batch_id)){batchReconciled.add(rec.batch_id);queueMicrotask(()=>reconcileBatch(rec.batch_id));}
  }
 }
 return panelGroup('batch-dispatch:'+map.id,'Batch dispatch',null,body,false,'batch-dispatch');
}
async function reconcileBatch(id,manual=false) {
 let rec;try{rec=JSON.parse(localStorage.getItem(batchLaunchPrefix+id)||'null');}catch{}
 if(!rec||dispatchRun?.batch_id===id||batchForeignLive(rec))return;
 if(manual)batchChecks.delete(id);
 let failed=false;
 for(const row of rec.rows) {
  if(['pending','checking'].includes(row.state)){row.state='not started';row.detail='The tab closed before this row was attempted';continue;}
  if(!['starting','unknown outcome'].includes(row.state))continue;
  try {const result=await api('/source-launches/'+encodeURIComponent(row.request_id));validateLaunchStatus(result);if(result.run){[row.state,row.detail]=batchRunState(result.run);row.run_id=result.run.id;}else{row.state='not started';row.detail='No accepted run is recorded for this request';}}
  catch{failed=true;row.state='unknown outcome';row.detail='Could not check the accepted request; use Check again before launching this ticket again';}
 }
 persistBatch(rec);
 // A failed check retries a few times with a growing delay, then waits for the owner's explicit Check again.
 if(failed){const n=(batchChecks.get(id)??0)+1;batchChecks.set(id,n);if(n<3)setTimeout(()=>reconcileBatch(id),1000*n);}
 render();
}
async function previewBatch(mapId) {
 if(!mutationsAvailable()){showConnectionBlock();return;}
 const map=mapOf(mapId),picks=[...(dispatchPicks.get(mapId)??[])].sort((a,b)=>a-b);if(!map||!picks.length)return;
 const tickets=picks.map(n=>({ticket:n,prompt:valueOf(batchPromptKey(mapId,n),'')||null})),workstream=valueOf(batchWsKey(mapId),map.default_workstream_id??'')||null;
 return act(async()=>{const result=await post('/source-launches/batch-preview',{map_id:mapId,tickets,options:{workstream_id:workstream}});dispatchPreview={map_id:mapId,batch_id:'b'+crypto.randomUUID().replaceAll('-',''),tickets,workstream,rows:result.batch_preview.rows,hosts:result.batch_preview.hosts};},'Batch preview refused');
}
async function runBatch() {
 const pv=dispatchPreview;if(!pv||dispatchRun)return;
 if(!mutationsAvailable()){showConnectionBlock();return;}
 const map=mapOf(pv.map_id),now=pv.tickets.map(t=>valueOf(batchPromptKey(pv.map_id,t.ticket),'')||null);
 if(!map||pv.tickets.some((t,i)=>t.prompt!==now[i])||pv.workstream!==(valueOf(batchWsKey(pv.map_id),map.default_workstream_id??'')||null)){dispatchPreview=null;render();banner('Batch inputs changed since preview. Preview again.');return;}
 const rec={batch_id:pv.batch_id,map_id:pv.map_id,owner_tab:batchTabId,heartbeat_ms:Date.now(),rows:pv.rows.map(r=>({ticket:r.ticket,request_id:batchRequestId(pv.batch_id,r.ticket),state:r.preview?'pending':'not eligible',detail:r.preview?'':r.error}))};
 dispatchPreview=null;dispatchRun=rec;dispatchPicks.delete(pv.map_id);persistBatch(rec);render();
 let stop=false;
 const beat=setInterval(()=>persistBatch(rec),1000);
 try {
  // A row that was already not eligible at preview because a Drover run holds it ends as already started.
  if(rec.rows.some(r=>r.state==='not eligible')) {
   try{await refresh(true);}catch{}
   for(const row of rec.rows)if(row.state==='not eligible'&&await batchMarkHeld(pv.map_id,row,false)){persistBatch(rec);render();}
  }
  for(const row of rec.rows) {
   if(row.state!=='pending')continue;
   if(stop){row.state='not started';row.detail='The batch stopped before this row';persistBatch(rec);render();continue;}
   const src=pv.rows.find(r=>r.ticket===row.ticket);let fresh;
   row.state='checking';persistBatch(rec);render();
   try {fresh=(await post('/source-launches/batch-row',{expected:src.preview,ticket_digest:src.ticket_digest})).source_preview;}
   catch(e) {
    if(e.definitive){row.state=/^changed since preview/.test(e.message)?'changed since preview':'failed';row.detail=e.message;if(row.state==='changed since preview')await batchMarkHeld(pv.map_id,row);}
    else if(e.message==='not authenticated'){row.state='not started';row.detail='Authentication was lost; sign in again before starting another batch';stop=true;}
    else{row.state='not started';row.detail='The hub could not be reached: '+e.message;stop=true;}
    persistBatch(rec);render();continue;}
   // The tab may have closed while the re-derive was in flight; pagehide already recorded this row as not started.
   if(row.state!=='checking')continue;
   row.state='starting';row.detail='';persistBatch(rec);render();
   try {const result=await post('/source-launches',{request_id:row.request_id,expected:fresh});validateLaunchStatus(result);if(!result.run)throw Error('The launch response was incomplete');[row.state,row.detail]=batchRunState(result.run);row.run_id=result.run.id;if(row.state==='unknown outcome')stop=true;}
   catch(e) {if(e.definitive){row.state='failed';row.detail=e.message;}else if(e.message==='not authenticated'){row.state='failed';row.detail='Authentication was lost; nothing was launched for this row';stop=true;}else{row.state='unknown outcome';row.detail='Check this request before launching the ticket again';stop=true;}}
   persistBatch(rec);render();
  }
 } finally {clearInterval(beat);dispatchRun=null;await refresh(true);render();}
}
function decisionAuthority(map) {return {registration:map.source,registration_revision:map.registration_revision,checkout:map.snapshot.checkout,location:map.snapshot.location};}
function decisionAuthorityKey(authority) {return authority?JSON.stringify([authority.registration.host,authority.registration.spoke_id,authority.checkout,authority.location,authority.registration_revision]):null;}
function sameDecisionAuthority(a,b) {return !!a&&!!b&&decisionAuthorityKey(a)===decisionAuthorityKey(b);}
function decisionDraftKey(map,ticket,authority) {return 'map-answer:'+map+':'+ticket+':'+encodeURIComponent(decisionAuthorityKey(authority));}
function decisionPendings(map,ticket) {
 const prefix=decisionPendingPrefix+map+':'+ticket;
 try {return Object.keys(localStorage).filter(k=>k===prefix||k.startsWith(prefix+':')).flatMap(storage_key=>{try{const p=JSON.parse(localStorage.getItem(storage_key));return p?.request_id&&typeof p.answer==='string'?[{...p,storage_key}]:[];}catch{return [];}}).sort((a,b)=>a.request_id.localeCompare(b.request_id));}catch{return [];}
}
async function decisionDigest(value){const digest=await crypto.subtle.digest('SHA-256',new TextEncoder().encode(value));return 'sha256:'+Array.from(new Uint8Array(digest),byte=>byte.toString(16).padStart(2,'0')).join('');}
async function decisionBinding(authority,revision,answerHash){return decisionDigest(JSON.stringify([decisionAuthorityKey(authority),revision,answerHash]));}
function decisionContextMatches(mapId,ticket,pending){const map=mapOf(mapId),snapshot=map?.snapshot,project=map&&proj(map.project_id);return !!snapshot&&!!project&&!map.unavailable&&!map.archive&&!project.archive&&!map.retired_numbers?.includes(Number(ticket))&&sameDecisionAuthority(pending.authority,decisionAuthority(map))&&snapshot.revision===pending.revision&&snapshot.tickets.some(row=>row.number===Number(ticket)&&mapTicketFrontier(row));}
async function applyDecisionStatus(mapId,ticket,requestId,pending,status){
 const metadata=unconfirmedMutations.get(requestId),record=status?.record;
 const expected=pending?await decisionBinding(pending.authority,pending.revision,await decisionDigest(pending.answer.trim())):metadata?.decision_binding;
 const matches=!!record&&status.request_id===requestId&&record.map_id===mapId&&record.ticket===Number(ticket)&&expected===await decisionBinding(record.authority,record.revision,record.answer_hash);
 const candidate=pending&&decisionPendings(mapId,ticket).find(value=>value.request_id===requestId&&value.storage_key===pending.storage_key);
 const live=candidate&&candidate.answer===pending.answer&&candidate.revision===pending.revision&&sameDecisionAuthority(candidate.authority,pending.authority)?candidate:null;
 if(!matches){if(live)localStorage.setItem(live.storage_key,JSON.stringify({...live,outcome:'uncertain',retry_allowed:false,checked_missing:false}));return 'uncertain';}
 if(status.outcome.kind==='confirmed'||status.outcome.kind==='refused'){
  if(live){localStorage.removeItem(live.storage_key);if(status.outcome.kind==='refused')drafts[decisionDraftKey(mapId,ticket,live.authority)]=live.answer;else delete drafts[decisionDraftKey(mapId,ticket,live.authority)];}
  settleMutation(requestId,true);return status.outcome.kind;
 }
 const notSent=status.outcome.kind==='not_sent';
 if(live)localStorage.setItem(live.storage_key,JSON.stringify({...live,answer_hash:record.answer_hash,decision_binding:expected,outcome:notSent?'not_sent':'uncertain',retry_allowed:notSent&&status.retry_allowed,checked_missing:notSent}));
 if(notSent)settleMutation(requestId);
 return status.outcome.kind;
}
async function checkMapDecision(mapId,ticket,requestId,quiet=false){
 const pending=decisionPendings(mapId,ticket).find(value=>value.request_id===requestId);
 try{
  const result=await api('/maps/'+encodeURIComponent(mapId)+'/decisions/'+Number(ticket)+'/requests/'+encodeURIComponent(requestId));
  const outcome=await applyDecisionStatus(mapId,ticket,requestId,pending,result.decision);
  if(!quiet){await refresh(true);banner(outcome==='confirmed'?'Decision confirmed by read-only inspection; nothing was resent.':outcome==='not_sent'?'Decision was not sent. Retry is available only while the frozen source still matches.':outcome==='refused'?'Decision was refused without source writes. Review the current source and saved text before a fresh answer.':'Outcome unknown or partial. Inspect the original ticket and map; checking never completes or repeats source writes.');render();}
 }catch(error){if(!quiet)banner('Decision inspection unavailable: '+error.message);}
}
async function recordMapDecision(f) {
 if(!mutationsAvailable()){showConnectionBlock();return;}
 const [id,number]=f.dataset.mapDecision.split(':');
 let pending=f.dataset.decisionRequest?decisionPendings(id,number).find(value=>value.request_id===f.dataset.decisionRequest):null;
 const fresh=!f.dataset.decisionRequest;
 if(!fresh&&(!pending||pending.outcome!=='not_sent'||!pending.retry_allowed||!decisionContextMatches(id,number,pending))){banner('Check the saved decision outcome. Only a settled not-sent request with the same frozen source can be retried.');return;}
 if(fresh){
  const map=mapOf(id),authority=JSON.parse(f.dataset.decisionAuthority),request_id=crypto.randomUUID(),answer=f.querySelector('textarea').value,revision=f.dataset.decisionRevision;
  if(!map||!sameDecisionAuthority(authority,decisionAuthority(map))||decisionPendings(id,number).some(value=>sameDecisionAuthority(value.authority,authority))){render();return;}
  const answer_hash=await decisionDigest(answer.trim()),decision_binding=await decisionBinding(authority,revision,answer_hash);
  if(decisionPendings(id,number).some(value=>sameDecisionAuthority(value.authority,authority))){render();return;}
  pending={authority,revision,request_id,answer,answer_hash,decision_binding,outcome:'uncertain',retry_allowed:false,checked_missing:false,storage_key:decisionPendingPrefix+id+':'+number+':'+request_id};
  try{localStorage.setItem(pending.storage_key,JSON.stringify(pending));}catch{banner('Cannot preserve decision recovery; recording was not attempted.');return;}
 }
 if(!pending.authority){banner('This saved answer has no original authority binding. Inspect the original source before recovering it.');return;}
 return act(async()=>{
  if(fresh){
   let prepared;
   try{prepared=await post('/maps/'+encodeURIComponent(id)+'/decisions/'+number+'/prepare',pending);}
   catch(error){if(error.definitive){localStorage.removeItem(pending.storage_key);settleMutation(pending.request_id,true);drafts[decisionDraftKey(id,number,pending.authority)]=pending.answer;throw Error('No decision files were written. Refresh and review the editable answer again: '+error.message);}throw error;}
   if(settledRequestIds.has(pending.request_id))return;
   const outcome=await applyDecisionStatus(id,number,pending.request_id,pending,prepared.decision);
   if(outcome==='confirmed'||outcome==='refused')return;
   pending=decisionPendings(id,number).find(value=>value.request_id===pending.request_id);
   if(!pending||outcome!=='not_sent'||!pending.retry_allowed||!decisionContextMatches(id,number,pending))throw Error('The frozen decision source changed or could not be verified. Inspect it before recording a fresh answer.');
  }
  // Save uncertainty before admitting any source write, including an explicit retry.
  pending={...pending,outcome:'uncertain',retry_allowed:false,checked_missing:false};localStorage.setItem(pending.storage_key,JSON.stringify(pending));
  const result=await post('/maps/'+encodeURIComponent(id)+'/decisions/'+number,pending);
  if(settledRequestIds.has(pending.request_id))return;
  if(result.outcome?.kind==='committed'){localStorage.removeItem(pending.storage_key);settleMutation(pending.request_id,true);delete drafts[decisionDraftKey(id,number,pending.authority)];return;}
  if(result.outcome?.kind==='refused'){localStorage.removeItem(pending.storage_key);settleMutation(pending.request_id,true);drafts[decisionDraftKey(id,number,pending.authority)]=pending.answer;throw Error('No decision files were written. Refresh and review the editable answer again: '+result.outcome.error);}
  const error=new Error(result.outcome?.error||'Decision outcome is uncertain; inspect the original ticket and map. Nothing will be repeated.');error.mutationOutcome='unknown';throw error;
 },'Decision completion needs checking','decision:'+pending.request_id);
}
window.addEventListener('storage',event=>{if(event.key?.startsWith(decisionPendingPrefix))render();});
function pendingDecisionForm(mapId,ticket,decision){const matching=decisionContextMatches(mapId,ticket,decision),retry=decision.outcome==='not_sent'&&decision.retry_allowed&&matching&&!actionBusy.has('decision:'+decision.request_id);return `<form data-map-decision="${esc(mapId)}:${ticket}" data-decision-request="${esc(decision.request_id)}"><p>${decision.outcome==='not_sent'?'Not sent. Review this frozen answer before an explicit retry.':'Outcome unknown or partial. Inspect the original ticket and map; checking never repeats or completes source writes.'}</p><p>Original authority: ${decision.authority?esc(decision.authority.registration.host)+':'+esc(decision.authority.location)+' · spoke '+esc(decision.authority.registration.spoke_id??'local')+' · registration '+esc(decision.authority.registration_revision):'not recorded; inspect the original source before recovery'}</p><label>Saved owner decision<textarea readonly required maxlength="4000" data-frozen-decision="${esc(decision.request_id)}">${esc(decision.answer)}</textarea></label><button type="button" class="b" data-check-decision="${esc(mapId)}:${ticket}:${esc(decision.request_id)}">Check decision outcome</button><button class="b primary" data-map-answer="${esc(mapId)}:${ticket}:${esc(decision.request_id)}" ${retry?'':'disabled'}>Retry saved decision for ticket ${ticket}</button>${!matching?`<button type="button" class="b" data-discard-decision="${esc(decision.storage_key)}">Discard saved answer</button>`:''}</form>`;}
function pruneDecisionState(target){if(target.kind!=='project')return;for(const map of D.planning.maps.filter(map=>map.project_id===target.id)){for(const ticket of decisionTicketNumbers(map.id)){for(const pending of decisionPendings(map.id,ticket)){localStorage.removeItem(pending.storage_key);settleMutation(pending.request_id,true);}}}}

