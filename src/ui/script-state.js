// ---- state --------------------------------------------------------------------
let historyView = { workstream_id: null, history: null };
let historyGeneration = 0;
const historyRequests = new Map();
let historyPage = {workstream_id:null,cursor:null,previous:[],report_day:null,parent:null};
let D = { projects: [], workstreams: [], workflows: [], staleRuns: {}, unverifiedArchives: {}, runs: [], questions: [], batches: [], panes: null, session: '', hosts: [], planning: {maps:[],project_workstreams:{}} };
let runPageCount=1, searchPageCount=1, runFilterTimer=null, runPage=null;
const runDetails=new Map(), runDetailRequests=new Map(), runDetailErrors=new Map();
const linkedSummaryRequests=new Map(), missingRunSummaries=new Set();
const linkedSummaryCache=new Map(), LINKED_SUMMARY_TTL_MS=30000;
let sig = '', timer = null, sel = location.hash.slice(1) || '', m = 'list';
const open = new Set(), drafts = {};
let addingProject = false, focusAddProject = false;
try{localStorage.removeItem('drover.cwd');}catch{}
// Direct-launch drafts belong to one workstream; the checkout also belongs to one host.
const dk=el=>el.dataset.scope?el.dataset.scope+'|'+el.dataset.key:el.dataset.key;
const directHostKey=w=>'direct:'+w.id+'|host',directHost=w=>valueOf(directHostKey(w),'')||proj(w.project_id)?.default_host||D.settings?.effective.defaults.host||'local';
const proj = (id) => D.projects.find(p => p.id === id), wsOf = (id) => D.workstreams.find(w => w.id === id), runOf = (id) => {const summary=D.runs.find(r=>r.id===id), detail=runDetails.get(id);return detail ? {...detail,...summary} : summary;};
function fetchLinkedSummary(id) {
  // Polling re-asks for every linked run outside the loaded pages; answer from a short cache.
  const cached=linkedSummaryCache.get(id);
  if(cached&&Date.now()-cached.at<LINKED_SUMMARY_TTL_MS) return Promise.resolve(cached.run);
  if(!linkedSummaryRequests.has(id)) {
    const task=api('/runs/'+encodeURIComponent(id)+'/summary/v1').then(value=>{linkedSummaryCache.delete(id);linkedSummaryCache.set(id,{at:Date.now(),run:value.run});while(linkedSummaryCache.size>200)linkedSummaryCache.delete(linkedSummaryCache.keys().next().value);return value.run;}).catch(error=>{if(error.definitive)missingRunSummaries.add(id);return null;}).finally(()=>linkedSummaryRequests.delete(id));
    linkedSummaryRequests.set(id,task);
  }
  return linkedSummaryRequests.get(id);
}
function runReferenceLink(id,makeLink=lnk) {
  const run=runOf(id);
  if(!run&&!missingRunSummaries.has(id)) void fetchLinkedSummary(id).then(summary=>{
    if(summary&&!runOf(id)&&document.querySelector(`[data-run-reference="${CSS.escape(id)}"]`)){D.runs.push(summary);if(pointerRenderHeld)deferredRender=true;else for(const link of document.querySelectorAll(`[data-run-reference="${CSS.escape(id)}"]`))link.textContent=runName(summary);}
  });
  return makeLink('run:'+id,run ? runName(run) : id).replace('<a ',`<a data-run-reference="${esc(id)}" `);
}
function rememberRunDetail(run) {
  if(run.observation_ms){runObservations.set(run.id,run.observation_ms);if(run.verification?.state==='verified'&&!run.exited_ms)runAliveObservations.set(run.id,run.observation_ms);}
  const previous=runDetails.get(run.id);runDetails.delete(run.id);runDetails.set(run.id,{...previous,...run});runDetailErrors.delete(run.id);
  while(runDetails.size>8) runDetails.delete(runDetails.keys().next().value);
}
function requestRunDetail(id,force=false) {
  if(runDetailRequests.has(id)||(!force&&(runDetails.has(id)||runDetailErrors.has(id))))return;
  if(force)runDetailErrors.delete(id);
  const task=api('/runs/'+encodeURIComponent(id)+'/detail/v1').then(value=>{rememberRunDetail(value.run);if(sel==='run:'+id||sel==='t:'+id){expandFor(sel);updateRunDetails(id);updateRunObservation(id);updateConnection();}}).catch(error=>{runDetailErrors.set(id,error.message);if(sel==='run:'+id||sel==='t:'+id)updateRunDetails(id);}).finally(()=>runDetailRequests.delete(id));
  runDetailRequests.set(id,task);
}
function loadingRun(id) {
  requestRunDetail(id);
  return runDetailErrors.has(id) ? `<p>Run details unavailable: ${esc(runDetailErrors.get(id))}</p><button class="b" data-retry-run-detail="${esc(id)}">Retry details</button>` : '<p>Loading run details…</p>';
}
function runListScope() {
  const [kind,...parts]=sel.split(':'),id=parts.join(':'),q=new URLSearchParams();
  if(kind==='ws')q.set('workstream_id',id);
  if(kind==='host'||kind==='h')q.set('host',id);
  if(kind==='map'||kind==='map-decision')q.set('map_id',parts[0]);
  return q.toString();
}
// The last full snapshot; a 304 says it still holds, apart from its observation times.
let heldSnapshot=null;
async function readSnapshot(query) {
  let current=heldSnapshot,response;
  const body=await api('/snapshot?'+query,{headers:current?.etag?{'if-none-match':current.etag}:{},onResponse:value=>{response=value;}});
  if(response.status===304) {
    const values=JSON.parse(response.headers.get('x-drover-volatile'));
    current.body.volatile.forEach((pointer,index)=>setAtPointer(current.body,pointer,values[index]));
  } else current=heldSnapshot={etag:response.headers.get('etag'),body};
  return structuredClone(current.body);
}
function setAtPointer(target,pointer,value) {
  const keys=pointer.slice(1).split('/').map(key=>key.replace(/~1/g,'/').replace(/~0/g,'~')),field=keys.pop();
  keys.reduce((node,key)=>node[key],target)[field]=value;
}
// A part of the snapshot fails the refresh the way its own request would.
function snapshotPart(reply) {
  if(reply.ok!==true)throw new Error(reply.error);
  return reply;
}
async function readGlobalState() {
  const scope=runListScope(), search=(drafts.filter||'').trim();
  const [kind,...parts]=sel.split(':'),selected=kind==='run'||kind==='t'||kind==='control'?parts.join(':'):null;
  const linked=new Set([...document.querySelectorAll('[data-run-reference]')].map(e=>e.dataset.runReference));
  if(selected)linked.add(selected);
  const query=new URLSearchParams(scope);
  query.set('run_limit',runPageCount*50);
  if(search){query.set('search',search);query.set('search_limit',searchPageCount*50);}
  const wanted=[...linked].filter(id=>id===selected||!missingRunSummaries.has(id)).sort();
  if(wanted.length)query.set('linked',wanted.join(','));
  const value=await readSnapshot(query);
  const listed=snapshotPart(value.runs.listed),matching=value.runs.matching&&snapshotPart(value.runs.matching),attention=snapshotPart(value.runs.attention);
  const extra=value.runs.linked?snapshotPart(value.runs.linked).runs:[];
  const summaries=new Map([...listed.runs,...(matching?.runs??[]),...attention.runs,...extra].map(r=>[r.id,r]));
  // A run no part holds is one the hub does not record.
  for(const id of wanted)if(!summaries.has(id)) {
    missingRunSummaries.add(id);
    if(id===selected){runDetails.delete(id);runDetailErrors.delete(id);}
  }
  const visible=matching??listed;
  return {
    overview:snapshotPart(value.overview),questions:snapshotPart(value.questions),hosts:snapshotPart(value.hosts),artifacts:snapshotPart(value.artifacts),planning:snapshotPart(value.planning),settings:snapshotPart(value.settings),
    panes:snapshotPart(value.panes),
    runs:[...summaries.values()],
    volatile:value.volatile,
    page:{scope,search,runs:visible.runs,total:visible.total,next_cursor:visible.next_cursor,unfiltered_total:listed.total},
  };
}
const mapOf = id => D.planning.maps.find(m=>m.id===id);
const hostOf = (id) => D.hosts.find(h => h.id === id);
const runsOf = (w) => D.runs.filter(r => r.workstream_id === w);
// Browser preferences survive refresh/restart, with an in-memory fallback.
const runGroupPrefs = {};
function runGroupOpen(key) { try { return (runGroupPrefs[key] ?? localStorage.getItem('drover.run-group:'+key)) === 'true'; } catch { return runGroupPrefs[key] === 'true'; } }
function questionOpen(q) { return q.status==='waiting'||q.status==='answer_saved'; }
// Trust and native requests count only while a verified pane can answer them: the Needs you queue and run grouping share these.
const liveTrustRequest = r => !!r.awaiting_owner && r.status === 'launching' && r.verification.state === 'verified';
const liveNativeRequest = r => !!r.native_blocked && r.verification.state === 'verified';
function runNeedsAttention(r) { return r.completion_problem || r.control_unsettled || r.exit_claim_attention || D.questions.some(q=>q.run_id===r.id && questionOpen(q)) || liveNativeRequest(r) || r.native_request_pending || liveTrustRequest(r) || unacknowledgedInputs(r).length || (D.artifact_data?.attention ?? []).some(a=>a.run_id===r.id && a.active && !a.acknowledged_ms); }
function finishedRun(r) { return (!!r.completed_ms || r.closed_by_exit) && !runNeedsAttention(r); }
// Every group lists newest first; one key orders all of them.
const newestFirst = items => [...items].sort((a,b)=>b.created_ms-a.created_ms||(a.id<b.id?1:a.id>b.id?-1:0));
function runGroups(rs, scope, row, includeArchived) {
 const active=rs.filter(r=>!r.archived_ms&&!finishedRun(r)), finished=rs.filter(r=>!r.archived_ms&&finishedRun(r)), archived=rs.filter(r=>r.archived_ms);
 const group=(name,items)=>{const key=scope+':'+name, enabled=name!=='Archived'||includeArchived, expanded=enabled&&runGroupOpen(key);return `<button class="b" data-run-group="${esc(key)}" aria-expanded="${expanded}" ${enabled?'':'disabled title="Enable Include archived to show these runs"'}>${name} (${items.length})</button>${expanded?newestFirst(items).map(row).join(''):''}`;};
 return newestFirst(active).map(row).join('')+group('Finished',finished)+group('Archived',archived);
}
function runRow(r) { return `<div class="item click compact-run" role="button" tabindex="0" data-reading-key="workspace-run:${esc(r.id)}" data-sel="run:${esc(r.id)}" data-run="${esc(r.id)}"><div class="run-name"><strong>${esc(runName(r))}</strong><div class="run-kind">${kindTag(r)} · ${esc(r.cli)}</div></div><span class="run-state ${r.exited_ms?'exited':dotOf(r)}">${esc(STATUS(r))}</span><span class="t run-report" title="${esc(r.reported_status||r.detail)}">${r.archived_ms?'Archived · ':''}${esc(r.reported_status||r.detail)}${r.adopted?' (adopted)':''}</span><span class="verification" data-verification="${esc(r.verification.state)}" title="${esc(r.verification.reason)}">${r.verification.state==='verified'?'Verified':r.verification.state==='unchecked'?'Not checked':esc(r.verification.state)}</span>${r.archived_ms?`<button class="b" data-restore-run="${esc(r.id)}" ${scopeIsArchived(r.workstream_id)?'disabled title="Restore the parent project/workstream first"':''}>Restore</button>`:''}</div>`; }
function allRunsPanel() {
 if(runPage?.scope!==''||runPage.search!==(drafts.filter||'').trim())return '<h2>All agent runs</h2><p role="status">Loading the global run list…</p>';
 const rows=runPage.runs.filter(r=>(!r.archived_ms||drafts.includeArchived)&&(!scopeIsArchived(r.workstream_id)||drafts.includeArchived));
 return `<h2>All agent runs</h2><p class="muted">${rows.length} shown · ${runPage.runs.length} of ${runPage.total} retained runs loaded${runPage.next_cursor?' · load older runs for more history':''}</p><div class="all-runs-scroll" data-reading-key="all-runs-scroll" role="region" aria-label="Agent runs with project and workstream context" tabindex="0"><table class="all-runs-table"><colgroup><col style="width:18%"><col style="width:13%"><col style="width:16%"><col style="width:13%"><col style="width:32%"><col style="width:8%"></colgroup><thead><tr><th>Agent run</th><th>Project</th><th>Workstream</th><th>State</th><th>Latest report</th><th>CLI</th></tr></thead><tbody>${rows.map(r=>{const w=wsOf(r.workstream_id),p=w&&proj(w.project_id);return `<tr data-run="${esc(r.id)}" data-reading-key="all-runs:${esc(r.id)}"><th scope="row"><span class="table-name table-label">${lnk('run:'+r.id,runName(r),'all-runs:'+r.id+':run')}</span><small>${kindTag(r)}</small></th><td><span class="table-label" title="${esc(p?.name??w?.project_id??'')}">${p?lnk('proj:'+p.id,p.name,'all-runs:'+r.id+':project'):'Project unavailable'}</span></td><td><span class="table-label" title="${esc(w?.name??r.workstream_id)}">${w?lnk('ws:'+w.id,w.name,'all-runs:'+r.id+':workstream'):'Workstream unavailable'}</span></td><td><span class="run-state ${r.exited_ms?'exited':dotOf(r)}">${esc(STATUS(r))}</span>${r.archived_ms?'<small>Archived</small>':''}</td><td><span class="table-label muted" title="${esc(r.reported_status||r.detail)}">${esc(r.reported_status||r.detail)}</span><small data-verification="${esc(r.verification.state)}">${esc(r.verification.state)}</small></td><td class="mono">${esc(r.cli)}</td></tr>`;}).join('')||'<tr><td colspan="6">No matching runs in the loaded view.</td></tr>'}</tbody></table></div>${runPage.next_cursor?'<button class="b" data-load-more-runs>Load older runs</button>':''}`;
}
function scopeIsArchived(workstream,project) {const w=wsOf(workstream);return !!(w?.archive || proj(project ?? w?.project_id)?.archive);}
let deletionPreview=null;
const deletionBlockers=new Map();
async function deletionAction(target,action) {
 const key=target.kind+':'+target.id;
 try {const value=await action();deletionBlockers.delete(key);return value;}
 catch(error) {if(error.blockers)deletionBlockers.set(key,error.blockers);throw error;}
}
function deletionBlockerPanel(kind,id) {
 const blockers=deletionBlockers.get(kind+':'+id) ?? [];
 return blockers.length?`<div class="card urgent" data-deletion-blockers><h3>Deletion blocked</h3>${blockers.map(b=>`<p data-deletion-blocker="${esc(b.target.kind+':'+b.target.id)}">${lnk((b.target.kind==='project'?'proj':b.target.kind==='workstream'?'ws':'run')+':'+b.target.id,b.name)} <span class="muted mono">${esc(b.target.id)}</span> · ${esc(b.reason)}</p>`).join('')}</div>`:'';
}
function deletionControls(kind,id) {
 const target={kind,id},p=deletionPreview,pending=localStorage.getItem('drover.deletion:'+kind+':'+id),matching=p?.target.kind===kind&&p.target.id===id;
 if(pending)return '<p class="warn">Deletion outcome unknown. Refresh reads existing records; nothing is resent. Inspect the retained records before any further deletion.</p>';
 return `<button class="b" data-delete-preview="${esc(id)}" data-kind="${kind}">Review deletion…</button>${matching?`<div class="card urgent" data-deletion-preview><h3>Delete archived ${kind}</h3><p>This cannot be undone. Drover removes these records and scoped attachments. Source files, Git branches, PRs and panes remain unchanged; sanitized ledger history is retained.</p><dl class="kv">${Object.entries(p.counts).map(([k,v])=>`<dt>${esc(k.replaceAll('_',' '))}</dt><dd>${v}</dd>`).join('')}</dl><h4>Checkout paths left in place</h4>${Object.entries(p.checkout_paths_retained).flatMap(([host,paths])=>paths.map(path=>`<p>${esc(host)} · <span class="mono" style="overflow-wrap:anywhere;word-break:break-word;white-space:normal">${esc(path)}</span></p>`)).join('')||'<p>No checkout paths recorded.</p>'}${p.unverified_runs?.length?`<h4>Processes Drover could not verify</h4>${p.unverified_runs.map(u=>`<p data-unverified-run="${esc(u.run_id)}">${esc(u.run_name)} · recorded session ${esc(u.recorded_session)} · ${esc(u.probe)}. Deleting records does not stop or close anything.</p>`).join('')}`:''}${p.held_claims?.length?`<h4>Ticket claims left in map Markdown</h4>${p.held_claims.map(c=>`<p data-held-claim="${esc(c.run_id)}">Ticket ${c.ticket} in map ${esc(c.map_id)} stays claimed until you free it there.</p>`).join('')}`:''}<p>Shared artifacts listed above remain available to their other references. Existing Markdown claims stay unchanged. Type <strong>${esc(p.confirmation)}</strong> to confirm.</p><form data-delete-confirm="${esc(p.revision)}"><input data-key="delete-confirm:${esc(p.revision)}" aria-label="Confirm deletion" autocomplete="off" required><button class="b" data-delete-submit>Delete records permanently</button><button class="b" type="button" data-delete-cancel>Cancel</button></form></div>`:''}`;
}
function scopeLifecycle(item,kind) {
 const parent=kind==='workstream' && proj(item.project_id)?.archive;
 return `<p>${item.archive?'Archived · ':''}History, claims and source files are preserved. Archive changes Drover's records only: it never exits or closes panes; use Exit to stop a live agent.</p>${scopeStalePanel(item,kind)}<button class="b" data-scope-lifecycle="${esc(item.id)}" data-kind="${kind}" data-archived="${!item.archive}" ${parent?'disabled title="Restore the project first"':''}>${item.archive?'Restore':'Archive '+kind+'…'}</button>${item.archive?deletionControls(kind,item.id):''}${parent?'<p class="muted">Restore the project before this workstream.</p>':''}`;
}
const staleOf=r=>r.stale??D.staleRuns?.[r.id], unverifiedOf=r=>r.unverified_archive??D.unverifiedArchives?.[r.id];
const WARNING_LABELS={live_pane:'A live pane may still be running this agent',pane_identity_unclear:'The recorded pane now holds something else',host_unreachable:'Drover could not read the host',target_changed:'The recorded Herdr session is not the current target',session_unreachable:'The recorded Herdr session is not running',spoke_unreachable:'The host spoke is unreachable',launch_unproven:'Drover cannot prove no process started',unfinished:'The run has not reported completion',open_question:'Open questions',saved_answer:'Saved answers not yet delivered',pending_approval:'Pending approvals or controls',uncertain_input:'Input with uncertain delivery',map_claim:'A ticket claim stays held'};
const overrideCodes=u=>(u.codes?.length?u.codes:[u.kind]).filter(Boolean);
const warningLabel=code=>WARNING_LABELS[code]??code;
// The confirmation lists every warning with what is left behind. Archive changes Drover's records only.
function archiveWarningText(warnings) {
 return 'Archive changes Drover\'s records only: it sends no input to and closes no pane, and it never edits a map or releases a ticket. Confirm what it leaves behind:\n\n'+warnings.map(w=>'• '+w.run_name+' · '+warningLabel(w.code)+'. '+w.detail).join('\n')+'\n\nArchive anyway?';
}
// One action: Archive lists the warnings, the owner confirms them, and the same request repeats with their keys. Resolves to false when the owner cancels.
async function archiveConfirmed(url,body) {
 // The owner confirms the list they saw. If the hub answers that confirmation with a changed list, show that list too, up to three times.
 let acknowledged;
 for(let pass=0;pass<3;pass++) {
  try {return await post(url,acknowledged?{...body,acknowledged}:body);}
  catch(error) {
   if(!error.warnings?.length) throw error;
   if(!confirm(archiveWarningText(error.warnings))) return false;
   acknowledged=error.warnings.map(w=>w.key);
  }
 }
 return post(url,{...body,acknowledged});
}
function unverifiedBanner(r) {
 const u=unverifiedOf(r);
 if(!u) return '';
 const codes=overrideCodes(u);
 const process=u.kind?`<p>Drover could not verify that this run's process is gone. A process may still be running in Herdr session <strong>${esc(u.recorded_session)}</strong> (current target ${esc(u.current_target)}). Close the pane in Herdr yourself if you want the process gone.</p><p class="muted">Evidence: ${esc(u.probe)}</p>`:'';
 return `<div class="card urgent" role="note" data-unverified-banner="${esc(r.id)}"><h4>${u.kind?'Archived unverified':'Archived with warnings'}</h4><p>Confirmed when archiving: ${codes.map(c=>`<span data-archive-override="${esc(c)}">${esc(warningLabel(c))}</span>`).join('; ')}. Drover changed its records only and never sent input to or closed a pane. Open questions and approvals stay recorded on this run; Restore returns them.</p>${process}</div>`;
}
function staleNotice(r) {
 const s=staleOf(r);
 return `<div class="card urgent" data-stale-run="${esc(r.id)}"><h4>Cannot verify this run</h4><p>${esc(s.reason)}.</p><p class="muted" data-stale-probe>Evidence: ${esc(s.probe)}</p>${s.holds_claim?'<p data-stale-claim>This run holds a ticket claim. Archive keeps the claim; map Markdown is not edited.</p>':''}<ul>${s.actions.map(a=>`<li>${esc(a)}</li>`).join('')}</ul></div>`;
}
function scopeRuns(kind,id) {
 const ids=new Set(kind==='project'?D.workstreams.filter(w=>w.project_id===id).map(w=>w.id):[id]);
 return D.runs.filter(r=>ids.has(r.workstream_id));
}
function scopeStalePanel(item,kind) {
 const runs=scopeRuns(kind,item.id),stale=item.archive?[]:runs.filter(r=>staleOf(r)&&!r.archived_ms),marked=item.archive?runs.filter(r=>unverifiedOf(r)):[];
 return `${stale.length?`<div class="card urgent" data-scope-stale><h3>${stale.length} run${stale.length===1?'':'s'} cannot be verified</h3><p>Archive lists these runs and what it leaves behind, and you confirm the whole list in the same action. It changes Drover's records only.</p>${stale.map(r=>{const s=staleOf(r);return `<div data-stale-run="${esc(r.id)}"><p>${runReferenceLink(r.id)} · ${esc(s.reason)}</p><p class="muted">Evidence: ${esc(s.probe)}</p>${s.holds_claim?'<p>Holds a ticket claim; archive keeps it.</p>':''}</div>`;}).join('')}</div>`:''}${marked.length?`<div class="card urgent" role="note" data-scope-unverified-banner><h4>Archived with warnings</h4><p>Confirmed when archiving, for ${marked.length} run${marked.length===1?'':'s'}: ${marked.map(r=>{const u=unverifiedOf(r);return `${runReferenceLink(r.id)} (${overrideCodes(u).map(warningLabel).map(esc).join(', ')}${u.recorded_session?`; session ${esc(u.recorded_session)}`:''})`;}).join(', ')}. A process may still be running for runs with a live or unverified pane. Drover changed its records only.</p></div>`:''}`;
}
function archiveWarnings(r) {
 return `${unverifiedBanner(r)}${!r.archived_ms&&staleOf(r)?staleNotice(r):''}`;
}
function archiveControls(r) {
 if(r.archived_ms) return `<p>Archived · History, claims and ticket links are preserved.</p><button class="b" data-restore-run="${esc(r.id)}" ${scopeIsArchived(r.workstream_id)?'disabled title="Restore the parent project/workstream first"':''}>Restore</button>${deletionControls('run',r.id)}`;
 return `<p class="muted">Archive changes Drover's records only. It lists anything it leaves behind (a live process, open questions, a ticket claim) and you confirm the list in the same action.</p><button class="b" data-archive-run="${esc(r.id)}">Archive…</button>`;
}
const ago = (ms) => { const s = Math.max(0, (Date.now() - ms) / 1000); return s < 90 ? Math.round(s) + 's' : s < 5400 ? Math.round(s / 60) + 'm' : s < 172800 ? Math.round(s / 3600) + 'h' : Math.round(s / 86400) + 'd'; };
const lnk = (s, label, readingKey) => `<a class="lnk" href="#${esc(s)}" data-sel="${esc(s)}"${readingKey?` data-reading-key="${esc(readingKey)}"`:''}>${esc(label)}</a>`;
const STATUS = (r) => r.exited_ms ? 'Exited' : r.awaiting_owner && r.status === 'launching' ? 'Waiting for owner' : r.status === 'unknown' ? 'Launch outcome unknown' : r.status[0].toUpperCase() + r.status.slice(1);
const dotOf = (r) => r.awaiting_owner && r.status === 'launching' ? 'waiting' : r.status;
const QLABEL = { waiting: 'Waiting for owner', answer_saved: 'Answer saved', delivered: 'Delivered', dismissed: 'Dismissed' };

// Tone defaults from the message prefix (first match wins); unlisted messages stay red, as before.
// Red means broken and persists until settled; amber and blue are dismissible. The hint lives in
// a sibling element so `#banner` text stays exactly the message the tests and owner already see.
const BANNER_TONES = [
  ['Launch refused: Launch canceled', 'info', 'You canceled the review. Nothing launched. Start again from the workstream when ready.'],
  ['Launch canceled', 'info', 'You canceled the review. Nothing launched. Start again from the workstream when ready.'],
  ['Batch changed', 'info'], ['Nothing launched', 'info'],
  ['Launch outcome unknown', 'bad'], ['Control outcome needs checking', 'bad'], ['Continuation outcome needs checking', 'bad'], ['Cannot check', 'bad'], ['Read unavailable', 'bad'], ['Outcome unknown', 'bad'],
  ['Launch refused', 'warn'], ['Create refused', 'warn'], ['Adopt refused', 'warn'], ['Source launch refused', 'warn']
];
function banner(msg, tone, hint) {
  const el = $('banner'), entry = msg ? BANNER_TONES.find(e => msg.startsWith(e[0])) : null;
  delete el.dataset.connectionBlocked; el.textContent = msg; el.hidden = !msg;
  const t = msg ? (tone ?? entry?.[1] ?? 'bad') : '', h = msg ? (hint ?? entry?.[2] ?? '') : '';
  const set = (node, value) => { if (value) node.dataset.tone = value; else delete node.dataset.tone; };
  set(el, t); set($('banner-more'), t); set($('banner-hint'), t);
  $('banner-hint').textContent = h; $('banner-hint').hidden = !h;
  $('banner-dismiss').hidden = !msg || t === 'bad';
  $('banner-more').hidden = !h && $('banner-dismiss').hidden;
}
// Dismiss hides the button that had focus, so focus moves to the detail pane, or to the list
// where the detail pane is hidden (phone layout), rather than the body. tabindex is only
// held while the pane has focus.
function focusAfterDismiss() {
  for (const target of [$('detail'), $('rail')]) {
    if (!target) continue;
    target.setAttribute('tabindex', '-1');
    target.focus({ preventScroll: true });
    if (document.activeElement === target) { target.addEventListener('blur', () => target.removeAttribute('tabindex'), { once: true }); return; }
    target.removeAttribute('tabindex');
  }
}
$('banner-dismiss').addEventListener('click', () => { banner(''); focusAfterDismiss(); });
// The owner's next click clears an amber or blue banner. It runs in the capture phase, before
// any handler of the same click, so a banner that click itself raises (Cancel on the auth review)
// is never cleared. Red persists until settled, the busy notice stays until its action ends, and
// clicks inside the banner (selecting or copying it) and its Dismiss do not clear it.
function clearTransientBanner(target) {
  const el = $('banner');
  if (el.hidden || el.dataset.tone === 'bad' || el.textContent === BUSY_NOTICE || el.contains(target) || $('banner-more').contains(target)) return;
  banner('');
}
document.addEventListener('click', e => clearTransientBanner(e.target), true);

const PRIORITIES = ['now', 'next', 'later', 'parked'];
const byPriority = (a, b) => PRIORITIES.indexOf(a.priority) - PRIORITIES.indexOf(b.priority);
let priorityBusy = false, launchPreview = null, launchConfirmBusy = false, previewGeneration = 0;
// One key per confirmation: a tab must never rewrite another tab's registry.
const pendingPrefix = 'drover.pendingConfirmation:';
const pendingKey = id => pendingPrefix + id;
function pendingConfirmation(id) {
  try { const value=JSON.parse(localStorage.getItem(pendingKey(id)) || 'null');return value?.request_id===id ? value : null; } catch { return null; }
}
function pendingConfirmations() {
  try {return Object.keys(localStorage).filter(key=>key.startsWith(pendingPrefix)).map(key=>pendingConfirmation(key.slice(pendingPrefix.length))).filter(Boolean);}catch{return [];}
}
const savePending = pending => localStorage.setItem(pendingKey(pending.request_id),JSON.stringify(pending));
const clearPending = id => localStorage.removeItem(pendingKey(id));
// Preserve uncertain confirmations written by the earlier shared-array format.
try {
  const legacy=JSON.parse(localStorage.getItem('drover.pendingConfirmations') || '[]');
  if(Array.isArray(legacy)) {for(const pending of legacy) if(pending?.request_id && !pendingConfirmation(pending.request_id)) savePending(pending);localStorage.removeItem('drover.pendingConfirmations');}
} catch {}
window.addEventListener('storage',event=>{if(event.key===null || event.key.startsWith(pendingPrefix)) render();});
function clearLaunchDrafts(origin) {for(const key of Object.keys(drafts)) if(key.startsWith('launch:'+origin+':')) delete drafts[key];}
function clearDirectLaunchDrafts(ws) {for(const key of Object.keys(drafts)) if(key.startsWith('direct:'+ws+':') || key.startsWith('direct:'+ws+'|') || key==='launch-kind:'+ws || key==='direct-prompt:'+ws) delete drafts[key];}
function settleAcceptedWorkflow(requestId) {
  // Only the still-pending intent owns the old draft. A late accepted reply
  // must not clear a new draft entered after another reader settled it.
  const pending=pendingConfirmation(requestId);
  if(pending) {clearLaunchDrafts(pending.origin_id);clearPending(requestId);}
  settleMutation(requestId,true);
}
async function confirmWorkflow(preview, retry = false) {
 if(!mutationsAvailable()){showConnectionBlock();return;}
  if (!preview || !(preview.origin_id === sel.slice(3) || (retry && preview.workstream_id === sel.slice(3))) || launchConfirmBusy) return;
  const existing=pendingConfirmation(preview.request_id);
  if(retry ? !existing?.checked_missing || !existing.options || !existing.expected : pendingConfirmations().some(p=>[p.origin_id,p.workstream_id].some(id=>id===preview.origin_id || id===preview.workstream_id))) return;
  launchConfirmBusy=true;
  let saved=false;
  try {
    savePending({...existing,...preview,checked_missing:false});saved=true;render();
    const result=await post(`/workstreams/${encodeURIComponent(preview.workstream_id)}/workflow-runs`, {request_id:preview.request_id,options:preview.options,expected:preview.expected});
    validateLaunchStatus(result);if(!result.run)throw new Error('The launch response was incomplete');
    settleAcceptedWorkflow(preview.request_id);launchPreview=null;
    await refresh(true);go('run:'+result.run.id);banner('');
  } catch(error) {
    if(settledRequestIds.has(preview.request_id)&&!error.definitive)return;
    if(!saved) banner('Launch not attempted: cannot save the confirmation. '+error.message);
    else if(error.definitive) {clearPending(preview.request_id);launchPreview=null;banner('Launch refused: '+error.message);}
    else banner('Launch outcome unknown. Check the accepted run before starting another launch.');
  } finally {launchConfirmBusy=false;render();}
}
async function reconcileWorkflow(requestId) {
  try {
    const result=await api('/workflow-launches/'+encodeURIComponent(requestId));
    validateLaunchStatus(result);
    if(result.run) {settleAcceptedWorkflow(requestId);launchPreview=null;await refresh(true);go('run:'+result.run.id);banner('');}
    else { settleMutation(requestId);const pending=pendingConfirmation(requestId);if(pending) savePending({...pending,checked_missing:true});render();banner('No accepted run is recorded. Review the frozen settings before retrying this same confirmation.'); }
  } catch(error) {banner('Cannot check the launch outcome: '+error.message);}
}
const valueOf = (key, fallback = '') => Object.hasOwn(drafts, key) ? drafts[key] : fallback;
function priorityControls(item, kind) {
  const rank = PRIORITIES.indexOf(item.priority);
  return `<div class="actions" aria-label="Priority"><span>Priority: <strong data-priority="${esc(item.priority)}">${esc(item.priority)}</strong></span><button class="b" data-priority-step="-1" aria-label="Raise ${kind} priority" aria-disabled="${priorityBusy || rank === 0}" ${rank === 0 ? 'disabled' : ''}>+</button><button class="b" data-priority-step="1" aria-label="Lower ${kind} priority" aria-disabled="${priorityBusy || rank === PRIORITIES.length - 1}" ${rank === PRIORITIES.length - 1 ? 'disabled' : ''}>−</button></div>`;
}
let queueToastTimer=null;
function clearQueueToast() {clearTimeout(queueToastTimer);$('queue-toast').textContent='';}
function showQueueToast(message) {clearQueueToast();$('queue-toast').textContent=message;queueToastTimer=setTimeout(clearQueueToast,3000);}
async function changePriority(step) {
  const [kind, id] = sel.split(':'), item = kind === 'proj' ? proj(id) : kind === 'ws' ? wsOf(id) : null;
  if (!item || priorityBusy) return;
  const rank = PRIORITIES.indexOf(item.priority) + step;
  if (rank < 0 || rank >= PRIORITIES.length) return;
  const before = needs().length; let changed = false;
  priorityBusy = true;
  render();
  try { changed = await act(() => post(`/${kind === 'proj' ? 'projects' : 'workstreams'}/${encodeURIComponent(id)}/priority`, { priority: PRIORITIES[rank] }), 'Priority change refused'); }
  finally { priorityBusy = false; render(); const delta = needs().length - before; if(changed) showQueueToast(`Priority updated · ${needs().length} in Needs you (${delta >= 0 ? '+' : ''}${delta})`); }
}

// Needs you: agent questions awaiting an answer, saved answers not yet delivered (kept until delivery
// is confirmed), and native requests (with Open pane when this mode cannot address them). Oldest first.
// A failure that clears itself (rate limit, network, timeout) is the owner's only after 3 failing
// checks in a row and 15 minutes; any other health code is at once. `PERSISTENT_FAILED_CHECKS` in src/github.rs caps the count.
const SELF_CLEARING_WATCH_FAILURES = ['rate_limited','transport','timeout'];
const watchNeedsOwner = w => !!w.health_code && (!SELF_CLEARING_WATCH_FAILURES.includes(w.health_code) || (w.failed_checks_in_a_row >= 3 && Date.now() - failingSince(w) >= 15*60*1000));
// Watches failing with one code on one credential are one problem with one fix. A token is per
// repository owner; without one, every watch shares the anonymous access; a broken token file is
// shared by all. `watch_needs` in src/cli_read.rs groups the same way.
const watchScope = w => w.health_code === 'config_error' ? 'token-file' : w.credential_configured ? 'owner:' + w.repository.split('/')[0] : 'anonymous';
const watchLacksToken = w => !w.credential_configured && ['rate_limited','no_credential'].includes(w.health_code);
const watchText = w => !watchLacksToken(w) ? w.error ?? w.health_code : w.health_code === 'rate_limited' ? 'No GitHub token is configured, and anonymous requests are rate limited' : 'No GitHub token is configured';
const failingSince = w => w.failing_since_ms ?? w.health_since_ms ?? 0;
function watchNeeds() {
  const groups = new Map();
  for(const w of D.artifact_data?.watches ?? []) if(watchNeedsOwner(w) && !scopeIsArchived(undefined, w.project_id)) {
    const id = `ghwatch:${w.health_code}:${watchScope(w)}`;
    groups.set(id, [...(groups.get(id) ?? []), w]);
  }
  return [...groups].map(([id, watches]) => {
    watches.sort((a,b) => failingSince(a) - failingSince(b));
    // The item takes the most urgent project among its watches.
    const rank = w => PRIORITIES.indexOf(needPriority(w));
    const lead = watches.reduce((best, w) => rank(w) < rank(best) ? w : best);
    return {id, kind:'github_watch', watches, repositories:[...new Set(watches.map(w => w.repository))], watch:lead, project_id:lead.project_id, ms:failingSince(watches[0]), newestMs:failingSince(watches.at(-1))};
  });
}
// A watch group belongs to every project that has a watch in it.
const needInProject = (n, id) => n.kind === 'github_watch' ? n.watches.some(w => w.project_id === id) : n.project_id === id;
const watchSubject = n => n.repositories.length === 1 ? n.repositories[0] : `${n.repositories.length} repositories (${n.repositories.join(', ')})`;
const uncertainInputIds = r => [...(r.launch_prompt_outcome==='delivery_unknown'?['initial_task']:[]),...(r.trust_decision?.outcome==='delivery_unknown'?['trust:'+r.trust_decision.request_id]:[])].sort();
const unacknowledgedInputs = r => uncertainInputIds(r).filter(id=>!(r.delivery_acknowledgements??[]).includes(id));
function allNeeds() {
  const items = [];
  for(const map of D.planning.maps.filter(map=>!map.archive)) {
    const count=map.unavailable ? null : (map.snapshot?.tickets??[]).filter(t=>mapTicketFrontier(t)||mapTicketDecisionPending(t)).length;
    if(map.unavailable || count) items.push({id:'map:'+map.id,kind:'map',map,count,project_id:map.project_id,ms:map.attention_since_ms ?? map.source_problem_since_ms ?? map.snapshot?.read_ms ?? map.last_checked_ms});
  }
  const seenBatches=new Set();
  for (const q of D.questions) if (questionOpen(q)) {
    if(q.batch_id && seenBatches.has(q.batch_id)) continue;
    if(q.batch_id) seenBatches.add(q.batch_id);
    const waiting=q.batch_id ? D.questions.some(x=>x.batch_id===q.batch_id && x.status==='waiting') : q.status==='waiting';
    items.push({ id: 'q:' + q.id, kind: waiting ? 'question' : 'saved', blocking: waiting, q, run: runOf(q.run_id), ms: q.asked_ms });
  }
  for (const r of D.runs) {
    if(r.control_unsettled || r.exit_claim_attention || r.exited_approval_pending || (r.native_request_pending&&!r.native_blocked))items.push({id:'control:'+r.id,kind:'control',blocking:r.native_request_pending && !r.native_blocked && !r.exited_approval_pending,run:r,ms:r.last_control?.at_ms??r.exited_ms??r.created_ms});
    const uncertain = unacknowledgedInputs(r).length>0||promptUnknown(r), reported=!!r.completion_problem;
    if(r.completed_ms && r.completion_outcome==='succeeded' && !r.closed_by_exit && !reported && !r.archived_ms && !uncertain)items.push({id:'fin:'+r.id,kind:'finished',run:r,ms:r.completed_ms});
    const atPrompt = r.verification.state === 'verified' && (r.native_blocked || (r.awaiting_owner && r.status === 'launching'));
    if (uncertain || reported || atPrompt) items.push({ id: 't:' + r.id, blocking: atPrompt, kind: uncertain ? 'uncertain' : r.awaiting_owner === 'trust_folder' ? 'trust' : reported ? 'reported' : 'native', run: r, ms: r.attention_since_ms ?? r.reported_ms ?? r.created_ms });
  }
  if(D.panes?.error && D.panes.outage && !D.panes.outage.dismissed) items.push({id:'host:local',kind:'host',ms:D.panes.outage.started_ms,affected:D.panes.affected_run_ids.length});
  for (const h of D.hosts) if (h.warning) items.push({ id: "h:" + h.id, kind: "host", host: h, ms: h.down_since_ms || 0 });
  for(const a of D.artifact_data?.attention ?? []) if(a.active && !a.acknowledged_ms) items.push({id:'artifact-attention:'+a.id,kind:'artifact',attention:a,artifact:artifactOf(a.artifact_id),run:a.run_id ? runOf(a.run_id) : null,project_id:a.project_id,workstream_id:a.workstream_id,ms:a.created_ms});
  items.push(...watchNeeds());
  return items.filter(n => n.kind==='host' || (!n.run?.archived_ms && !scopeIsArchived(n.workstream_id ?? n.run?.workstream_id,n.project_id)));
}
const needPriority = n => n.kind === 'host' ? null : n.run ? wsOf(n.run.workstream_id)?.priority ?? 'next' : n.workstream_id ? wsOf(n.workstream_id)?.priority ?? 'next' : n.project_id ? proj(n.project_id)?.priority ?? 'next' : 'next';
const admitted = n => needPriority(n) === null || ['now', 'next'].includes(needPriority(n));
// Needs you lists what blocks an agent on the owner, then everything else, then finished agents.
// `kind_group` in src/cli_read.rs mirrors this.
const kindGroup = n => n.blocking ? 0 : n.kind === 'finished' ? 2 : 1;
const priorityOrder = n => needPriority(n) === null ? PRIORITIES.length : PRIORITIES.indexOf(needPriority(n));
function needs(items = allNeeds()) { return items.filter(admitted).sort((a,b) => kindGroup(a) - kindGroup(b) || priorityOrder(a) - priorityOrder(b) || a.ms - b.ms); }
// Acknowledging takes an item out of Needs you everywhere (the strip, the rail, the counts and the tab title); it returns if it recurs.
// A watch group stores its newest member and compares its oldest, so it stays acknowledged while
// any watch that was failing then still is, and returns once only later failures remain.
const ackVersion = n => n.kind==='map' ? (n.map.attention_since_ms ?? n.map.source_problem_since_ms ?? 0) : n.kind==='github_watch' ? n.newestMs : (n.ms ?? 0);
const isAcked = n => D.queueAcks && Object.hasOwn(D.queueAcks,n.id) && D.queueAcks[n.id] >= (n.kind==='github_watch' ? n.ms : ackVersion(n));
const queue = (items) => needs(items).filter(n => !isAcked(n));
const needCounts = (N) => { const c = {}; for (const n of N) if (n.run || n.workstream_id) {const id=n.run?.workstream_id ?? n.workstream_id;c[id]=(c[id]||0)+1;} return c; };
const where = (r) => { const w = r && wsOf(r.workstream_id); return w ? `${proj(w.project_id)?.name ?? ''} / ${w.name}` : ''; };
const KIND = { finished:'Finished', reported:'Reported outcome', control:'Agent control', question:'Question', saved:'Answer saved', trust:'Trust dialog', native:'Native request', uncertain:'Delivery unknown', host:'Host warning', artifact:'PR attention', map:'Map', github_watch:'GitHub watch' };
// Red = broken, amber = a choice is waiting, blue = FYI.
const NEED_TONE = { reported:'bad', uncertain:'bad', control:'warn', question:'warn', trust:'warn', native:'warn', artifact:'warn', github_watch:'warn', saved:'info', finished:'info' };
const needTone = n => n.kind === 'map' ? (n.map.unavailable ? 'bad' : 'info') : n.kind === 'host' ? (!n.host || n.host.state === 'unreachable' || n.host.state === 'identity_mismatch' ? 'bad' : 'warn') : NEED_TONE[n.kind] ?? 'warn';
const worstTone = items => items.some(n => needTone(n) === 'bad') ? 'bad' : items.some(n => needTone(n) === 'warn') ? 'warn' : items.length ? 'info' : 'muted';
// `reported` clears when `completion_needs_attention` turns false: a new verified success report,
// a resume (which resets the outcome) or archiving the run; there is no separate acknowledgement.
const CLEARS_DEFAULT = 'it is resolved or you act on it';
const CLEARS = { github_watch:'these watches check successfully again, or you stop watching them', finished:'you acknowledge it, resume the run, or archive it', reported:'the agent reports a verified success, you resume the run, or you archive it', control:'the control request settles, or you confirm the exit', question:'you answer it or dismiss it', saved:'delivery to the agent is confirmed', trust:'you answer the trust dialog in the pane or the run exits', native:'you handle the request in the pane or the run exits', uncertain:'you acknowledge the unknown delivery after inspecting the run', host:'the host reconnects or you dismiss the local outage', artifact:'you acknowledge the PR attention', map:'the frontier ticket is claimed or resolved, or the source problem is fixed' };
const HSTATE = { connecting: 'Connecting', connected: 'Connected', unreachable: 'Unreachable', identity_mismatch: 'Different spoke' };
const plural = (n, w) => `${n} ${w}${n === 1 ? '' : 's'}`;
const hostLine = (h) => h.state === 'identity_mismatch' ? `Host ${h.id} answers as a different spoke · ${plural(h.affected_runs, 'run')} affected` : `Host ${h.id} unreachable · ${plural(h.affected_runs, 'run')} affected`;

