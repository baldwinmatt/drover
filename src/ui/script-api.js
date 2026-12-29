const $ = (id) => document.getElementById(id);
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

// ---- API ----------------------------------------------------------------------
async function api(path, opts = {}) {
  const mutating = !['GET','HEAD'].includes((opts.method || 'GET').toUpperCase());
  if(mutating && path !== '/login' && !mutationsAvailable()) {
    const error=new Error(connectionReason());error.mutationOutcome='not_sent';throw error;
  }
  // An unrecorded write leaves no receipt to reconcile: its caller reports the outcome.
  const attempt=mutating && path!=='/login' && !opts.unrecorded ? mutationIdentity(path,opts.body) : null;
  // Only metadata is retained, before I/O; an in-flight write is unconfirmed too.
  if(attempt)trackMutation(attempt);
  let res;
  try {res = await fetch('/api' + path, { credentials: 'same-origin', signal:AbortSignal.timeout(110000), ...opts, headers: {...opts.headers, ...(opts.body ? { 'content-type': 'application/json' } : {})} });}
  catch(error) {
    markMutationFailure(attempt,error);
    connectionFailed(!navigator.onLine || error.name === 'TypeError' ? 'browser' : 'hub', error.name === 'TypeError' && navigator.onLine);
    throw error;
  }
  opts.onResponse?.(res);
  if(res.status===304)return null;
  let body = null, bodyError = null;
  try { body = await res.json(); } catch(error) {bodyError=error;}
  if (res.status === 401 && path !== '/login') {
    if(attempt)settleMutation(attempt.id);
    showLogin();const error=new Error('not authenticated');
    // The hub refuses before acting, so a write is known not to have happened.
    if(mutating)error.definitive=true;
    throw error;
  }
  if(res.status >= 500 || res.status === 408) connectionFailed('hub');
  if(path==='/authentication/confirm' && body?.result)body=body.result;
  if(!res.ok && body?.authentication && body?.preview){if(attempt)settleMutation(attempt.id);return reviewAuthentication(body);}
  if (!res.ok) {
    const error=new Error((body && body.error) || res.statusText);
    error.status=res.status;error.blockers=body?.blockers;error.warnings=body?.warnings;
    error.definitive=res.status>=400 && res.status<500 && ![408,429].includes(res.status);
    if(attempt) {
      if(error.definitive){error.mutationOutcome='refused';settleMutation(attempt.id);}else markMutationFailure(attempt,error);
    }
    throw error;
  }
  if(bodyError || (attempt && body===null)) {
    const error=new Error('The hub reply could not be read.');error.status=res.status;
    markMutationFailure(attempt,error);
    connectionFailed('hub');throw error;
  }
  if(attempt)settleMutation(attempt.id);
  return body;
}
const post = async (path, body) => { const value=await api(path, { method: 'POST', body: JSON.stringify(body ?? {}) }); if(value?.run && Object.hasOwn(value.run,'launch')) rememberRunDetail(value.run); return value; };

// Connection loss is a UI safety boundary. Only a complete fresh read restores writes.
// 'loading' means no read has succeeded or failed yet for this sign-in.
let connection = {scope:'loading', since:null, lastUpdated:null, uncertain:false};
let connectionEpoch=0, authenticated=false, reconnectText='';
const runObservations=new Map(),runAliveObservations=new Map(),hostObservations=new Map(),unconfirmedMutations=readUnconfirmed(),settledRequestIds=new Set();
function readUnconfirmed(){try{return new Map(JSON.parse(sessionStorage.getItem('drover.unconfirmed')||'[]'));}catch{return new Map();}}
// Terminal receipts/absence settle client bookkeeping, not historical delivery.
function markMutationFailure(attempt,error){if(!attempt)return;if(settledRequestIds.has(attempt.id)){error.mutationOutcome='settled';return;}trackMutation({...attempt,outcome:'unknown'});error.mutationOutcome='unknown';}
function trackMutation(value){if(settledRequestIds.has(value.id))return;unconfirmedMutations.set(value.id,value);saveUnconfirmed();}
function settleMutation(id,terminal=false){if(terminal)settledRequestIds.add(id);unconfirmedMutations.delete(id);saveUnconfirmed();}
function saveUnconfirmed(){try{sessionStorage.setItem('drover.unconfirmed',JSON.stringify([...unconfirmedMutations]));}catch{}}
function mutationIdentity(path,body) {let request;try{request=JSON.parse(body);}catch{}const target=request?.expected?.target;return {id:request?.request_id??(path==='/deletions'&&target?'deletion:'+target.kind+':'+target.id:'request:'+crypto.randomUUID()), path, outcome:'pending',...(typeof request?.decision_binding==='string'&&/^sha256:[a-f0-9]{64}$/.test(request.decision_binding)?{decision_binding:request.decision_binding}:{})};}
const readOnlyButton = '[data-open-wizard],[data-wizard="back"],[data-wizard="cancel"],[data-wizard="skip"],[data-scroll-section],[data-sel],[data-tog],[data-back],[data-run-group],[data-add-project],[data-history-action],[data-load-more-runs],[data-sort-runs],[data-select-matching],[data-clear-selection],[data-bulk-close],[data-check-decision],[data-check-batch],[data-batch-review],[data-retry-run-detail],[data-refresh-run-observation],[data-read-document],[data-check-control],[data-check-continuation],[data-read-continuation],[data-check-source],[data-reconcile-launch],[data-cancel-continuation],[data-delete-cancel],[data-reload-settings],[data-retry-connection],[data-service-refresh],[data-doctor-check],[data-authentication-check],[data-authentication-cancel],[data-authentication-read]';
function mutationsAvailable() {return authenticated && connection.scope==='connected' && navigator.onLine;}
function connectionReason() {
  if(connection.scope==='loading')return 'Changes disabled: still loading from the hub.';
  return 'Changes disabled: '+(connection.scope==='browser'?'browser connection lost':'hub unavailable')+'. Nothing is queued; reconnect and review before acting.';
}
function showConnectionBlock(){banner(connectionReason());$('banner').dataset.connectionBlocked='true';}
function exactTime(ms) {return ms ? new Date(ms).toISOString() : '';}
function observationTime(ms) {return ms ? `<time datetime="${esc(exactTime(ms))}" title="${esc(exactTime(ms))}">${esc(ago(ms))} ago</time>` : 'not observed';}
function connectionFailed(scope, uncertain=false) {
  if(!navigator.onLine)scope='browser';
  if(!['browser','hub'].includes(connection.scope))connection.since=Date.now();
  connection.scope=scope;connection.uncertain=uncertain;connectionEpoch++;reconnectText='';
  updateConnection();applyConnectionControls();
}
function applyConnectionControls() {
  const down=!mutationsAvailable();
  for(const button of document.querySelectorAll('#shell button, #top button')) {
    if(button.matches(readOnlyButton))continue;
    if(down && !button.hasAttribute('data-connection-disabled')) {
      button.dataset.connectionDisabled=String(button.disabled);button.dataset.connectionTitle=button.getAttribute('title')??'';
      button.disabled=true;button.title=connectionReason();
    } else if(!down && button.hasAttribute('data-connection-disabled')) {
      button.disabled=button.dataset.connectionDisabled==='true';
      if(button.dataset.connectionTitle)button.title=button.dataset.connectionTitle;else button.removeAttribute('title');
      delete button.dataset.connectionDisabled;delete button.dataset.connectionTitle;
    }
  }
}
function activeRecovery() {
  const hosts=D.hosts.filter(h=>['unreachable','identity_mismatch'].includes(h.state));
  if(D.panes?.error && !hosts.some(h=>h.id==='local'))hosts.unshift({id:'local',state:'unreachable'});
  if(hosts.length)return {scope:'host',html:`Host ${hosts.map(h=>lnk('host:'+h.id,h.id)).join(', ')} ${hosts.some(h=>h.state==='identity_mismatch')?'offline or answers as a different spoke':'offline'}. Run state on affected hosts is unknown; inspect the host for recovery.`};
  const [kind,...parts]=sel.split(':'),r=['run','t','control'].includes(kind)?runOf(parts.join(':')):null;
  if(r?.exited_ms && r.verification.state!=='unchecked')return {scope:'agent',html:`Agent stopped: ${lnk('run:'+r.id,runName(r))}. Exit observed ${observationTime(r.exited_ms)}. Last seen alive in this browser: ${observationTime(runAliveObservations.get(r.id))}. Review supported Resume or Launch again below; availability is checked separately.`};
  return {scope:'connected',html:'Connected to hub. Host and run observations are independent; this does not establish agent readiness.'};
}
function updateConnection() {
  const outer=['browser','hub'].includes(connection.scope),recovery=outer?null:activeRecovery(),node=$('connection');
  node.hidden=!authenticated||connection.scope==='loading'||(!outer&&recovery.scope==='connected');node.dataset.scope=outer?connection.scope:recovery.scope;
  let message=outer?(connection.scope==='browser'?(connection.uncertain?'Browser cannot reach the hub. The network failure does not locate the fault. Check your network.':'Browser disconnected. Check your network.'):'Hub unavailable. Retry now, or restart the hub using its existing startup method.'):recovery.html;
  if(outer)message+=' Host and agent state cannot currently be checked. Nothing is queued.';
  node.innerHTML=message+` Last updated ${observationTime(connection.lastUpdated)}.${outer?' Retrying automatically. <button class="b" data-retry-connection>Retry now</button>':''}`;
  $('stale-since').hidden=!authenticated||!outer;
  $('stale-since').innerHTML=`Last-known view · stale since ${observationTime(connection.since)}. Read-only navigation and drafts remain available.`;
  if(reconnectText)reconnectText=reconnectNotice();
  $('reconnect-notice').hidden=!authenticated||!reconnectText||!reconnectPendingCount();
  $('reconnect-notice').textContent=reconnectText;
}
function reconnectPendingCount() {
  const ids=new Set(unconfirmedMutations.keys());
  try {for(const key of Object.keys(localStorage)) {
    if(['drover.pendingConfirmation:','drover.sourceConfirmation:','drover.continuation:','drover.control:','drover.deletion:','drover.mapDecision:'].some(prefix=>key.startsWith(prefix))) {
      const value=JSON.parse(localStorage.getItem(key));if(!value?.checked_missing)ids.add(value?.request_id??(key.startsWith('drover.deletion:')?key.slice('drover.'.length):key));
    }
  }}catch{}
  const restart=servicePending();if(restart?.request?.request_id)ids.add(restart.request.request_id);
  for(const draft of Object.values(batchDrafts))if(draft?.pending&&!draft.checked_missing)ids.add(draft.pending.request_id);
  for(const r of D.runs) {
    for(const action of r.last_control?[r.last_control]:[])if(['sending','submitted','uncertain'].includes(action.outcome)&&!action.observed_absent_ms&&!action.owner_confirmed_running_ms&&!r.exited_ms)ids.add(action.request_id);
    if(['sending','submitted','delivery_unknown'].includes(r.launch_prompt_outcome))ids.add(r.id+':initial_task');
    if(['sending','submitted','delivery_unknown'].includes(r.trust_decision?.outcome))ids.add(r.id+':trust:'+r.trust_decision.request_id);
  }
  for(const q of D.questions)if(['sending','submitted','delivery_unknown'].includes(q.wake_outcome))ids.add('question:'+q.id);
  return ids.size;
}
function validateLaunchStatus(result){
 const run=result?.run;
 if(!result||typeof result!=='object'||!Object.hasOwn(result,'run')||(run!==null&&(typeof run!=='object'||Array.isArray(run)||typeof run.id!=='string'||!run.id.trim())))throw Error('The hub status reply is incomplete. The outcome remains unknown.');
}
function reconnectNotice(){return `Reconnected. ${plural(reconnectPendingCount(),'action')} unconfirmed; nothing was resent. Review each outcome before an explicit retry of a settled not-sent result.`;}
async function reconcileConnection() {
  // Existing request IDs are only read. No confirmation helpers or POSTs run here.
  const reads=[],decisionChecks=new Set();
  if(servicePending())reads.push(loadServiceStatus());
  for(const pending of pendingConfirmations())reads.push(api('/workflow-launches/'+encodeURIComponent(pending.request_id)).then(result=>{validateLaunchStatus(result);if(result.run){settleAcceptedWorkflow(pending.request_id);}else {settleMutation(pending.request_id);savePending({...pending,checked_missing:true});}}));
  for(const pending of sourcePendings())reads.push(api('/source-launches/'+encodeURIComponent(pending.request_id)).then(result=>{validateLaunchStatus(result);if(result.run){localStorage.removeItem(sourcePendingPrefix+pending.request_id);settleMutation(pending.request_id,true);}else {settleMutation(pending.request_id);localStorage.setItem(sourcePendingPrefix+pending.request_id,JSON.stringify({...pending,checked_missing:true}));}}));
  try {for(const key of Object.keys(localStorage)) {
    if(key.startsWith('drover.continuation:')) {const pending=JSON.parse(localStorage.getItem(key));reads.push(api('/continuation-requests/'+encodeURIComponent(pending.request_id)).then(result=>{validateLaunchStatus(result);if(result.run){localStorage.removeItem(key);settleMutation(pending.request_id,true);}else {settleMutation(pending.request_id);localStorage.setItem(key,JSON.stringify({...pending,checked_missing:true}));}}));}
    if(key.startsWith('drover.control:'))reads.push(loadControls(key.slice('drover.control:'.length)));
    if(key.startsWith(decisionPendingPrefix)){const [map,ticket]=key.slice(decisionPendingPrefix.length).split(':'),pending=JSON.parse(localStorage.getItem(key));if(pending?.request_id&&!decisionChecks.has(pending.request_id)){decisionChecks.add(pending.request_id);reads.push(checkMapDecision(map,Number(ticket),pending.request_id,true));}}
    if(key.startsWith('drover.deletion:')) {const pending=JSON.parse(localStorage.getItem(key)),target=pending.target;
      if(target.kind==='run')reads.push(api('/runs/'+encodeURIComponent(target.id)+'/detail/v1').catch(error=>{if(error.definitive&&(error.status===404||(error.status===400&&error.message==='unknown run '+target.id))){localStorage.removeItem(key);settleMutation('deletion:'+target.kind+':'+target.id,true);}else throw error;}));
      else if(!(target.kind==='project'?D.projects:D.workstreams).some(item=>item.id===target.id)){localStorage.removeItem(key);settleMutation('deletion:'+target.kind+':'+target.id,true);}
    }
  }}catch{}
  for(const pending of unconfirmedMutations.values()){const route=pending.path?.match(/^\/maps\/([^/]+)\/decisions\/(\d+)(?:\/prepare)?$/);if(route&&pending.decision_binding&&!decisionChecks.has(pending.id)){decisionChecks.add(pending.id);reads.push(checkMapDecision(decodeURIComponent(route[1]),Number(route[2]),pending.id,true));}}
  await Promise.allSettled(reads);
  if(!mutationsAvailable())return;
  reconnectText=reconnectNotice();
  updateConnection();render();
}
window.addEventListener('offline',()=>connectionFailed('browser'));
window.addEventListener('online',()=>{connectionFailed('hub');void refresh(true);});
// Capture also blocks synthetic clicks/Enter submissions before draft or journal changes.
document.addEventListener('click',event=>{const button=event.target.closest('button');if(button?.matches('[data-retry-connection]')){event.preventDefault();void refresh(true);return;}if(button?.closest('#shell,#top')&&!button.matches(readOnlyButton)&&!mutationsAvailable()){event.preventDefault();event.stopImmediatePropagation();showConnectionBlock();}},true);
document.addEventListener('submit',event=>{if(event.target.id!=='login-form'&&!mutationsAvailable()){event.preventDefault();event.stopImmediatePropagation();showConnectionBlock();}},true);
new MutationObserver(()=>applyConnectionControls()).observe($('shell'),{childList:true,subtree:true});

