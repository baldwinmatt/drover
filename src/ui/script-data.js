// ---- data ---------------------------------------------------------------------
let refreshing=0,refreshGeneration=0;
async function refresh(force) {
  if(!force&&(refreshing || document.hidden)) return;
  refreshing++;
  const generation=++refreshGeneration,epoch=connectionEpoch;
  try {
    const [o, r, q, p, hs, a, planning, settings] = await Promise.all([api('/overview'), readRunPages(), api('/questions'), api('/panes'), api('/hosts'), api('/artifacts'),api('/planning'),api('/settings')]);
    if(generation!==refreshGeneration || epoch!==connectionEpoch || !authenticated || !navigator.onLine) return;
    const next = {settings:settings.settings, planning:planning.planning, artifact_data:a.artifact_data, artifact_map_associations:a.map_associations??{}, projects: o.projects, queueAcks: o.queue_acks??{}, workstreams: o.workstreams, workflows: o.workflows, staleRuns: o.stale_runs??{}, unverifiedArchives: o.unverified_archives??{}, runs: [...r.runs].sort((a, b) => a.created_ms - b.created_ms), batches:q.batches??[], questions: [...q.questions].sort((a, b) => a.asked_ms - b.asked_ms), hosts: hs.hosts, panes: p, session: o.herdr_session };
    const ledgerWarning = $('ledger-warning');
    ledgerWarning.textContent = o.ledger_error || '';
    ledgerWarning.hidden = !o.ledger_error;
    const s = JSON.stringify({data:next,page:{...r.page,next_cursor:!!r.page.next_cursor}},(key,value)=>['last_checked_ms','read_ms','last_seen_ms','last_sync_ms','last_success_ms','observation_ms'].includes(key)?undefined:value);
    $('session').textContent = `Herdr session: ${o.herdr_session}`;$('session').title=$('session').textContent;
    const recovering=connection.lastUpdated!==null && ['browser','hub'].includes(connection.scope);
    if(recovering){controlViews.clear();continuationViews.clear();runDetailErrors.clear();}
    connection={scope:'connected',since:null,lastUpdated:Date.now(),uncertain:false};
    if(recovering&&$('banner').dataset.connectionBlocked==='true')banner('');
    if(!p.error)hostObservations.set('local',Date.now());
    for(const host of next.hosts)if(host.last_seen_ms)hostObservations.set(host.id,host.last_seen_ms);
    D = next;runPage=r.page;if(Array.isArray(q.batches)){reconcileBatchSubmissions();pruneBatchDrafts();}
    if (force || recovering || s !== sig) { sig = s; if(sourcePreview && !sourceStillCurrent(sourcePreview.expected))invalidateSourcePreview(); render(); }
    $('session').classList.toggle('bad', !!p.error);
    updateConnection();applyConnectionControls();
    if(recovering)void reconcileConnection();
    const [controlKind,...controlParts]=sel.split(':');const controlId=controlParts.join(':');
    if(recovering&&['run','t','control'].includes(controlKind)&&runOf(controlId))requestRunDetail(controlId,true);
    if(['run','t','control'].includes(controlKind)&&runOf(controlId)&&(!controlViews.has(controlId)||Date.now()-controlViews.get(controlId).read_ms>5000))void loadControls(controlId);
    if(['run','t'].includes(controlKind)&&runOf(controlId)&&(!promptViews.has(controlId)||Date.now()-promptViews.get(controlId).read_ms>3000))void loadPrompts(controlId);
    void refreshHistory();
  } catch (err) { if (generation===refreshGeneration && epoch===connectionEpoch && err.message !== 'not authenticated') { if (/restart pagination/.test(err.message)) {
      runPageCount=1; searchPageCount=1;
      banner('The run list changed; reloading from the first page…');
      setTimeout(() => void refresh(true), 0);
    } else connectionFailed(navigator.onLine?'hub':'browser'); } } finally {refreshing--;}
}
document.addEventListener('visibilitychange',()=>{if(!document.hidden && !$('shell').hidden) void refresh(true);});
// Each act owns its busy key and launch origin through a token, so a call that released its key early cannot clear a newer call's hold.
const actionBusy = new Map(), busyNotices = new Set();
let launchOwner = null;
const BUSY_NOTICE = 'Still finishing the previous request; try again when this message clears.';
async function act(fn, refusal, key) {
  if(!mutationsAvailable()){showConnectionBlock();return false;}
  // A click on a busy action is never silent: the notice stays until that action ends.
  if(key && actionBusy.has(key)) {busyNotices.add(key);banner(BUSY_NOTICE,'warn');return false;}
  const token = {}, owns = () => actionBusy.get(key) === token;
  if(key) actionBusy.set(key, token);
  if(key?.startsWith('launch:')) {lastLaunchOrigin = key.slice(7);launchOwner = token;}
  try {
    try { await fn(); if(!busyNotices.size) banner(''); } catch (err) {
      if (err.message === 'not authenticated'||err.mutationOutcome==='settled') return false;
      // Only a refusal known to have sent nothing (a canceled authentication review, a definitive 4xx) frees the key early; an unknown outcome keeps it held through the refresh.
      if(key && err.definitive && err.mutationOutcome!=='unknown' && owns()) {actionBusy.delete(key);busyNotices.delete(key);}
      await refresh(true); banner(err.mutationOutcome==='unknown'?'Outcome unknown. The hub may have accepted this change. Nothing was resent. Read the current records or check the existing request before acting again. '+err.message:refusal + ': ' + err.message); return false; }
    await refresh(true); return true;
  } finally {
    if(key) {if(owns())actionBusy.delete(key);if(!actionBusy.has(key) && busyNotices.delete(key) && $('banner').textContent===BUSY_NOTICE)banner('');}
    if(launchOwner === token) {launchOwner = null;lastLaunchOrigin = null;}
    if(busyNotices.size && !$('banner').textContent)banner(BUSY_NOTICE,'warn');
  }
}

// Diagnostic selection is navigation; it never saves settings or starts a run.
document.addEventListener('change',event=>{if(event.target.matches('[data-doctor-host]')){doctorHost=event.target.value;render();}});

