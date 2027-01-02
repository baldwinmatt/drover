// ---- detail -------------------------------------------------------------------
let dismissingQuestion;
function wakeHeld(q) { return `Waiting to wake the session. ${esc(q.wake_wait)}.`; }
function qcard(q, withRun) {
  if(q.batch_id) return batchcard(q.batch_id, withRun);
  const run = runOf(q.run_id);
  let h = `<div class="card ${q.status === 'waiting' ? 'urgent' : ''}" data-question="${esc(q.id)}" data-status="${q.status}"><span class="chip ${q.status === 'waiting' ? 'bad' : q.status === 'delivered' ? 'ok' : ''}">${QLABEL[q.status] ?? q.status}</span> <span class="muted">${esc(q.id)} · ${ago(q.asked_ms)} ago${withRun && run ? ' · ' + lnk('run:' + run.id, runName(run)) : ''}</span><p style="font-size:14px;margin:8px 0">${esc(q.text)}</p>`;
  if(run?.exited_ms) h+='<p class="warn">Agent exited. Your answer will wait for explicit verified resume.</p>';
  if (q.status === 'waiting') {
    h += `<div class="actions">${q.choices.map(c => `<button class="b" data-answer="${esc(q.id)}" data-v="${esc(c)}">${esc(c)}</button>`).join('')}</div>`;
    h += `<form class="actions" data-answer-form="${esc(q.id)}"><input data-key="a:${esc(q.id)}" placeholder="${q.choices.length ? 'Or type an answer' : 'Your answer'}" aria-label="Your answer" ${q.choices.length ? '' : 'required'}><button class="b primary">Answer</button></form>`;
  } else {
    if (q.answer != null) h += `<p>Answer: ${esc(q.answer)}</p>`;
    if (q.status === 'answer_saved') h += `<p class="muted">Saved. ${q.wake_outcome === 'submitted' ? 'A wake-up was submitted; retrieval is not yet confirmed.' : q.wake_outcome ? 'Wake-up delivery is unknown; inspect the pane before acting.' : (q.wake_wait ? wakeHeld(q) : 'Drover will wake the recorded session when it is verified idle. It can retrieve the answer by question ID.')}</p>`;
  }
  if (questionOpen(q) && run?.verification.terminal_absent) {
    const id = esc(q.id);
    h += dismissingQuestion === q.id
      ? `<div class="card warn" data-question-dismissal><h3>Dismiss this question?</h3><p>The question and any saved answer stay in run history. Drover will close the question without requiring delivery.</p><button class="b" data-confirm-question-dismissal="${id}">Dismiss question</button> <button class="b" data-cancel-question-dismissal>Cancel</button></div>`
      : `<button class="b" data-dismiss-question="${id}">Dismiss question…</button>`;
  }
  return h + '</div>';
}
// Batch drafts and exact retry payloads survive refresh and a tab reload.
// Storage is scoped to this tab; private answer bodies never enter the ledger.
const batchDraftStorage='drover.question-batch-drafts.v1';
let batchDrafts={};const batchBusy=new Set();
try {const saved=JSON.parse(sessionStorage.getItem(batchDraftStorage)||'{}');if(saved&&typeof saved==='object'&&!Array.isArray(saved))batchDrafts=saved;} catch {}
function persistBatchDrafts() {try {sessionStorage.setItem(batchDraftStorage,JSON.stringify(batchDrafts));} catch {}}
function pruneBatchDrafts() {
  let changed=false;
  for(const id of Object.keys(batchDrafts)) if(!D.batches.some(b=>b.id===id)) {
    const draft=batchDrafts[id];if(draft.pending)settleMutation(draft.pending.request_id,true);
    for(const qid of new Set([...Object.keys(draft.answers??{}),...Object.keys(draft.notes??{})])) {delete drafts['batch-answer:'+qid];delete drafts['batch-own:'+qid];delete drafts['batch-note:'+qid];}
    delete drafts['batch-shared:'+id];delete batchDrafts[id];changed=true;
  }
  if(changed)persistBatchDrafts();
}
function batchDraft(id) {
  if(!batchDrafts[id]) {batchDrafts[id]={version:D.batches.find(b=>b.id===id)?.version,answers:{},notes:{},shared:''};persistBatchDrafts();}
  return batchDrafts[id];
}
function questionCards(qs) {
  const seen=new Set();return qs.filter(q=>!q.batch_id || (!seen.has(q.batch_id)&&seen.add(q.batch_id))).map(q=>qcard(q,false)).join('');
}
function batchSubmissionValue(value) {
  if(!value||typeof value.request_id!=='string'||!Number.isSafeInteger(value.version)||!Array.isArray(value.answers)||!value.answers.every(a=>a&&typeof a.question_id==='string'&&typeof a.answer==='string'&&(a.note==null||typeof a.note==='string'))||(value.shared_note!=null&&typeof value.shared_note!=='string'))return null;
  return JSON.stringify({request_id:value.request_id,version:value.version,answers:value.answers.map(a=>({question_id:a.question_id,answer:a.answer,note:a.note??null})),shared_note:value.shared_note??null});
}
function finishBatchSubmission(id,draft,payload) {
  settleMutation(payload.request_id,true);
  if(draft.pending?.request_id!==payload.request_id)return;
  for(const a of payload.answers){delete draft.answers[a.question_id];delete draft.notes[a.question_id];delete drafts['batch-answer:'+a.question_id];delete drafts['batch-own:'+a.question_id];delete drafts['batch-note:'+a.question_id];}
  draft.shared='';delete drafts['batch-shared:'+id];delete draft.pending;delete draft.checked_missing;draft.version=payload.version+1;persistBatchDrafts();
}
function reconcileBatchSubmissions() {
  let changed=false;
  for(const [id,draft] of Object.entries(batchDrafts)) {
    const pending=draft?.pending,batch=D.batches.find(b=>b.id===id);if(!pending||!batch)continue;
    if(!Array.isArray(batch.submissions)||!batch.submissions.every(s=>batchSubmissionValue(s)!==null)||!Number.isSafeInteger(batch.version)||batchSubmissionValue(pending)===null)continue;
    const receipt=batch.submissions.find(s=>s.request_id===pending.request_id);
    if(receipt&&batchSubmissionValue(receipt)===batchSubmissionValue(pending)){finishBatchSubmission(id,draft,pending);continue;}
    if(receipt){draft.checked_missing=false;changed=true;continue;}
    if(batchBusy.has(id))continue;
    // A complete owner read records no submission; only now can an explicit same-ID retry be offered.
    draft.checked_missing=true;settleMutation(pending.request_id);changed=true;
  }
  if(changed)persistBatchDrafts();
}
// A question with choices has a select and a free-text input sharing one draft
// answer; each shows it only when it is its kind of answer.
function batchAnswerFields(batchId,q,answer) {
  const attrs=(key,value)=>`data-batch-input="${esc(batchId)}" data-question-id="${esc(q.id)}" data-field="answers" data-key="${key}:${esc(q.id)}" data-default="${esc(value)}"`;
  if(!q.choices.length) return `<label>Answer <input maxlength="4000" ${attrs('batch-answer',answer)} placeholder="Unanswered"></label>`;
  const picked=q.choices.includes(answer);
  return `<label>Answer <select ${attrs('batch-answer',picked?answer:'')}><option value="">Unanswered</option>${q.choices.map(c=>`<option value="${esc(c)}">${esc(c)}</option>`).join('')}</select></label><label>Or type an answer <input maxlength="4000" ${attrs('batch-own',picked?'':answer)}></label>`;
}
function batchcard(id, withRun) {
  const batch=D.batches.find(b=>b.id===id);if(!batch)return '<p>Batch unavailable. Refresh to reconcile.</p>';
  const qs=batch.question_ids.map(id=>D.questions.find(q=>q.id===id)).filter(Boolean),draft=batchDraft(id),waiting=qs.filter(q=>q.status==='waiting'),stale=draft.version!==batch.version,pending=!!draft.pending,retryable=pending&&draft.checked_missing&&draft.pending.version===batch.version&&!batchBusy.has(id);
  return `<section class="card" data-batch="${esc(id)}"><h3>Question batch · ${qs.length} questions</h3><p class="muted">${esc(id)} · version ${batch.version}${withRun?' · '+runReferenceLink(batch.run_id):''}</p>
    ${waiting.length?`<p>${waiting.length} unanswered. Saved answers remain available to this run until delivery is confirmed.</p>${stale?'<p role="status">This batch changed. Review the saved answers and remaining draft before using the current version.</p>':''}
    <button class="b" data-batch-recommended="${esc(id)}" ${pending||stale?'disabled':''}>Take recommended</button>`:''}
    <form data-batch-form="${esc(id)}" data-version="${batch.version}"><fieldset ${pending?'disabled':''} style="border:0;padding:0;margin:0">
    ${qs.map(q=>`<div class="card" data-question="${esc(q.id)}" data-status="${q.status}"><span class="chip">${QLABEL[q.status]}</span><p>${esc(q.text)}</p>${q.recommendation!==null && q.recommendation!==undefined?`<p class="muted">Recommended: ${esc(q.recommendation)}</p>`:''}
    ${q.status==='waiting'?`${batchAnswerFields(id,q,draft.answers[q.id]??'')}<label>Individual note (optional)<textarea maxlength="4000" data-batch-input="${esc(id)}" data-question-id="${esc(q.id)}" data-field="notes" data-key="batch-note:${esc(q.id)}" data-default="${esc(draft.notes[q.id]??'')}"></textarea></label>`:q.answer==null?'':`<p>Answer: ${esc(q.answer)}</p>${q.note?`<p>Individual note: ${esc(q.note)}</p>`:''}${q.shared_note?`<p>Shared note for this answer: ${esc(q.shared_note)}</p>`:''}<p class="muted">${q.status==='delivered'?'Delivered to this run.':q.wake_outcome==='submitted'?'Saved. A wake-up was submitted; retrieval is not yet confirmed.':q.wake_outcome?'Saved. Wake-up delivery is unknown; inspect the pane before acting.':q.wake_wait?`Saved. ${wakeHeld(q)}`:'Saved. Waiting for this run to retrieve it.'}</p>`}</div>`).join('')}
    ${waiting.length?`<label>Shared note for the answers submitted together (optional)<textarea maxlength="4000" data-batch-input="${esc(id)}" data-field="shared" data-key="batch-shared:${esc(id)}" data-default="${esc(draft.shared)}"></textarea></label><p class="muted">Questions without an answer stay pending. Take recommended only fills explicit recommendations for your review.</p><button class="b primary" data-batch-save="${esc(id)}" ${stale?'disabled':''}>Save answered questions together</button>`:''}
    </fieldset></form>${pending?`<p role="status">${draft.checked_missing?'No accepted submission is recorded.':'Submission outcome unknown. Check the existing outcome; nothing is resent.'}</p><button class="b" data-check-batch="${esc(id)}">Check submission outcome</button>${retryable?`<button class="b primary" data-batch-retry="${esc(id)}">Retry not-sent submission ${esc(draft.pending.request_id)}</button>`:''}`:''}
    ${(stale||pending)&&(!pending||draft.checked_missing)?`<button class="b" data-batch-review="${esc(id)}">Review and edit remaining answers</button>`:''}${batchDismissal(id,batch,qs)}</section>`;
}
// Offered only while the recorded terminal is verifiably gone, as for one question.
function batchDismissal(id,batch,qs) {
  if(!qs.some(questionOpen)||!runOf(batch.run_id)?.verification.terminal_absent)return '';
  return dismissingQuestion==='batch:'+id
    ? `<div class="card warn" data-batch-dismissal><h3>Dismiss this batch?</h3><p>The questions and any saved answers stay in run history. Drover will close every open question in this batch without requiring delivery.</p><button class="b" data-confirm-batch-dismissal="${esc(id)}">Dismiss batch</button> <button class="b" data-cancel-question-dismissal>Cancel</button></div>`
    : `<button class="b" data-dismiss-batch="${esc(id)}">Dismiss batch…</button>`;
}
async function submitBatch(id) {
  if(!mutationsAvailable()){showConnectionBlock();return;}
  if(batchBusy.has(id))return;
  const batch=D.batches.find(b=>b.id===id),draft=batchDraft(id);if(!batch)return;
  if(draft.pending&&(!draft.checked_missing||draft.pending.version!==batch.version)){banner('Check the submission outcome before retrying. A retry requires a settled not-sent result and the same reviewed batch.');return;}
  if(!draft.pending) {
    if(draft.version!==batch.version){banner('Batch changed. Review it before submitting.');return;}
    const answers=batch.question_ids.filter(qid=>D.questions.find(q=>q.id===qid)?.status==='waiting'&&draft.answers[qid]?.trim()).map(question_id=>({question_id,answer:draft.answers[question_id].trim(),note:draft.notes[question_id]?.trim()||null}));
    if(!answers.length){banner('Choose at least one answer. Other questions stay pending.');return;}
    draft.pending={request_id:crypto.randomUUID(),version:draft.version,answers,shared_note:draft.shared.trim()||null};
  }
  const payload=JSON.parse(JSON.stringify(draft.pending));draft.checked_missing=false;persistBatchDrafts();batchBusy.add(id);render();
  try {
    await act(async()=>{
      try {
        const result=await post('/question-batches/'+encodeURIComponent(id)+'/answer',payload);
        if(settledRequestIds.has(payload.request_id))return;
        const receipt=result?.view?.batch?.submissions?.find(s=>s.request_id===payload.request_id);
        if(!receipt||batchSubmissionValue(receipt)!==batchSubmissionValue(payload))throw Error('The batch receipt is incomplete. Check the submission outcome.');
        finishBatchSubmission(id,draft,payload);
      } catch(error) {
        if(error.definitive&&draft.pending?.request_id===payload.request_id){draft.checked_missing=true;persistBatchDrafts();}
        throw error;
      }
    },'Batch answer refused','batch:'+id);
  } finally {batchBusy.delete(id);render();}
}

function artifactOf(id) { return D.artifact_data?.artifacts.find(a=>a.id===id || a.aliases?.includes(id)); }
function artifactType(a) {const c=a.classification??{};return c.owner_override??(c.detected?.verified?c.detected.artifact_type:'doc');}
function artifactMap(a,attachment) {const id=D.artifact_map_associations?.[a.id]?.[artifactProject(a,attachment)];return id?mapOf(id):null;}
function artifactProject(a,attachment) {if(attachment)return attachment.scope.kind==='project'?attachment.scope.id:wsOf(attachment.scope.id)?.project_id;return wsOf(a.source_runs.map(runOf).find(Boolean)?.workstream_id)?.project_id??(D.artifact_data?.attachments??[]).filter(x=>x.active&&x.artifact_id===a.id).map(x=>x.scope.kind==='project'?x.scope.id:wsOf(x.scope.id)?.project_id).find(Boolean);}
function artifactTypeControls(a,attachment) {
 if(a.group==='pr')return '';
 const c=a.classification??{},type=artifactType(a),tracked=type==='map'&&artifactMap(a,attachment),project=artifactProject(a,attachment),possible=!c.detected?.verified&&c.declared==='map';
 return `<p data-artifact-type="${esc(type)}">${tracked?'Tracked map':type==='map'?'Map':'Doc'}${possible?' · Possible map — source unverified':''}${c.owner_override?' · Owner type override':''}</p>${c.detected?`<p class="muted" data-artifact-detection>${esc(c.detected.reason)} · ${ago(c.detected.observed_ms)}</p>`:''}<form data-artifact-type-form="${esc(a.id)}"><label>Artifact type<select data-key="artifact-type:${esc(a.id)}" data-default="${esc(c.owner_override??'auto')}"><option value="auto">Automatic</option><option value="doc">Doc</option><option value="map">Map</option></select></label><button class="b">Save type</button></form>${tracked?lnk('map:'+tracked.id,'Tracked map'):type==='map'&&project&&a.identity.kind==='file'?`<button class="b" data-register-artifact-map="${esc(a.id)}" data-project="${esc(project)}">Register as tracked map</button>`:type==='map'?'<p class="muted">Registration needs a verified file attached to a project with a configured checkout.</p>':''}`;
}
function markviewLocal(a) {return (a.identity.kind==='file'||(a.identity.kind==='unresolved_file'&&a.identity.host!=='local'));}
// Sessions whose command the owner copied; kept outside the DOM so the 2 s poll re-render keeps it.
const markviewCopied=new Set();
function markviewForward(s) {
  const f=s.forward;if(!f) return '';
  const lead={running:'Forward running',command:'Forward needed',port_mismatch:'',failed:'Forward failed'}[f.state]??'Forward';
  return `<div data-markview-forward="${esc(f.state)}"><p class="muted">${lead?esc(lead)+': ':''}${esc(f.detail)}</p>${f.state==='running'?'':`<p>Run on your browser machine: <code class="mono" data-markview-forward-command style="user-select:all">${esc(f.command)}</code> <button class="b" data-copy-forward="${esc(s.id)}">${markviewCopied.has(s.id)?'Copied':'Copy command'}</button></p>`}</div>`;
}
function markviewControls(a) {
  if(!markviewLocal(a)) return '';
  const all=(D.artifact_data?.markview?.sessions??[]).filter(s=>s.artifact_id===a.id),live=all.filter(s=>!s.ended_ms),done=all.filter(s=>s.ended_ms&&s.verdict).slice(-1);
  const outcome={approved:'Approved',changes_requested:'Changes requested',no_verdict:'No verdict recorded'};
  return `<div data-markview="${esc(a.id)}"><button class="b" data-markview-open="${esc(a.id)}">Open in Markview</button><button class="b" data-markview-review="${esc(a.id)}">Review in Markview</button>${live.map(s=>`<p data-markview-session="${esc(s.id)}" data-markview-kind="${esc(s.kind)}">${s.kind==='review'?'Review':'Session'} at ${s.forward&&s.forward.state!=='running'?`<span class="mono">127.0.0.1:${s.port}</span> on host ${esc(s.host)} (reachable after the forward)`:`<a href="${esc(s.url??'http://127.0.0.1:'+s.port+'/')}" target="_blank" rel="noreferrer">127.0.0.1:${s.port}</a> ${s.host&&s.host!=='local'?'on host '+esc(s.host)+' through the forward':'on the hub host'}`} · root <span class="mono">${esc(s.root)}</span> · ${s.read_only?'read-only':'annotate on'} · ${s.kind==='review'?'stays until a verdict or you stop it':'stops after 30 minutes idle'} <button class="b" data-stop-markview="${esc(s.id)}">Stop session</button></p>${markviewForward(s)}${s.notice?`<p class="muted" data-markview-notice>${esc(s.notice)}</p>`:''}`).join('')}${done.map(s=>`<p data-markview-verdict="${esc(s.verdict.outcome)}">Review verdict: ${esc(outcome[s.verdict.outcome]??s.verdict.outcome)} · from ${esc(s.verdict.source.replaceAll('_',' '))}${s.verdict.detail?` · <span class="mono">${esc(s.verdict.detail.split('\n')[0])}</span>`:''}</p>`).join('')}</div>`;
}
const startsRuns = a => a.group==='pr' || (a.group==='doc' && !String(a.access).startsWith('Directory')) || (a.group==='link' && a.identity.kind==='url');
const EVIDENCE={claimed:'claimed',pushed:'pushed',reported_pull_request:'reported the PR'};
function workTarget(t) {return t.kind==='pull_request'?`${esc(t.repository)}#${t.number}`:`${esc(t.repository)} <span class="mono">${esc(t.branch)}</span>`;}
function workRuns(runs) {return runs.map(w=>`${runReferenceLink(w.run_id)} <span class="muted">${w.evidence.map(e=>`${EVIDENCE[e.kind]??esc(e.kind)} ${ago(e.ms)} ago`).join(', ')}</span>`).join('; ');}
function workSection(r) {
 const items=D.work.filter(item=>item.runs.some(w=>w.run_id===r.id));
 if(!items.length)return '';
 return `<h3>Working on</h3>${items.map(item=>{const own=item.runs.filter(w=>w.run_id===r.id),others=item.runs.filter(w=>w.run_id!==r.id);return `<div data-work-item><p>${item.targets.map(workTarget).join(' · ')}<br>${workRuns(own)}</p><p class="${others.length?'warn':'muted'}" data-work-others="${others.length}">${others.length?'Also on it: '+workRuns(others):'No other live run has reported it.'}</p></div>`;}).join('')}`;
}
function pullWorkNote(a) {
 if(a.identity.kind!=='pull_request')return '';
 const item=D.work.find(item=>item.targets.some(t=>t.kind==='pull_request'&&t.repository===a.identity.repository&&t.number===a.identity.number));
 return item?`<p data-pull-work>Live runs: ${workRuns(item.runs)}</p>`:'';
}
// The unarchived attachment a card without one of its own starts from, favouring the viewer's scopes.
function startAttachment(a, preferredScopes) {
  const live=(D.artifact_data?.attachments??[]).filter(x=>x.active && (x.artifact_id===a.id || a.aliases?.includes(x.artifact_id)) && !(x.scope.kind==='workstream'?scopeIsArchived(x.scope.id):scopeIsArchived(undefined,x.scope.id)));
  return preferredScopes.map(id=>live.find(x=>x.scope.id===id)).find(Boolean) ?? live[0];
}
// onPage: the card is the body of the attachment's own page, so it offers no button that leads there.
function artifactCard(a, attachment, {onPage=false,preferredScopes=[]}={}) {
  if(!a) return '';
  const ref=a.identity, url=ref.kind==='url' ? ref.url : prUrl(a);
  const key=(onPage?'artifact-page:':'artifact:')+(attachment?.id??a.id);
  const startFrom=!onPage && startsRuns(a) ? attachment ?? startAttachment(a,preferredScopes) : null;
  return `<details class="artifact-entry" data-artifact="${esc(a.id)}" data-panel-group="${esc(key)}" ${panelGroupOpen(key,onPage && (a.group==='pr' || !startsRuns(a)))?'open':''}><summary data-reading-key="artifact-summary:${esc(key)}"><strong>${url ? `<a href="${esc(url)}" target="_blank" rel="noreferrer">${esc(a.title)}</a>` : markviewLocal(a) ? `<a href="#" data-markview-open="${esc(a.id)}" title="Open in Markview">${esc(a.title)}</a>` : esc(a.title)}</strong>${!a.classification?.detected?.verified&&a.classification?.declared==='map'?'<span class="artifact-warning">Possible map — source unverified</span>':''}<small>Details &amp; actions</small>${startFrom ? `<button class="b" data-read-document="${esc(startFrom.id)}">Start an agent on this</button>` : ''}</summary><div class="artifact-actions"><p class="muted">${['file','unresolved_file'].includes(ref.kind) ? esc(ref.host+':'+ref.path)+' · ' : ''}${esc(a.access)}${a.github ? ' · '+esc(a.github.state)+' · '+(a.github.approved_reviews?.length ?? 0)+' approval reviews' : ''}</p>${artifactTypeControls(a,attachment)}${markviewControls(a)}${pullWorkNote(a)}${a.source_runs.length ? `<p>Reported by ${a.source_runs.map(id=>runReferenceLink(id) + (runOf(id) ? ' ' + kindTag(runOf(id)) : '')).join(', ')}</p>` : ''}${attachment ? `<button class="b" data-detach-artifact="${esc(attachment.id)}" data-attachment-revision="${attachment.revision}">Detach</button>` : ''}</div></details>`;
}
function artifactAttachmentForms(scope) {const key=scope.kind+':'+scope.id;return `<form class="card" data-attach-artifact="${esc(key)}"><strong>Attach artifact</strong>${field('artifact-ref:'+key,'URL or absolute file path')}${field('artifact-host:'+key,'File host (local by default)','local')}${field('artifact-title:'+key,'Artifact title (optional)')}<label>Group<select data-key="artifact-group:${esc(key)}" data-default="doc" aria-label="Artifact group"><option value="doc">Docs</option><option value="link">Links</option></select></label><button class="b">Attach</button></form><form class="actions" data-attach-existing="${esc(key)}">${field('artifact-existing:'+key,'Existing artifact ID')}<button class="b">Attach existing</button></form>`;}
function artifactPanel(scope,controls=true,heading=true) {
  const key=scope.kind+':'+scope.id, attachments=(D.artifact_data?.attachments ?? []).filter(a=>a.active && a.scope.kind===scope.kind && a.scope.id===scope.id);
  return `${heading?'<h3>Artifacts</h3>':''}${[['pr','PRs'],['doc','Docs'],['link','Links']].map(([group,label])=>{const rows=attachments.filter(x=>artifactOf(x.artifact_id)?.group===group);return panelGroup('artifacts:'+key+':'+group,label,rows.length,`<div data-artifact-group="${group}">${rows.map(x=>artifactCard(artifactOf(x.artifact_id),x)).join('')||'<p class="muted">None attached.</p>'}</div>`);}).join('')}${controls?artifactAttachmentForms(scope):''}`;
}
function githubWatchCard(w,p) {
  const owner=String(w.repository).split('/')[0];
  const status=w.health_code ? `<span data-health-code="${esc(w.health_code)}">${esc(w.error ?? w.health_code)}</span>` : w.error ? esc(w.error) : w.last_sync_ms ? 'Updated '+ago(w.last_sync_ms)+' ago' : w.health_since_ms ? 'Checked' : 'Not yet observed';
  return `<div class="card" data-watch-card="${esc(w.repository)}"><strong>${esc(w.repository)}</strong><p>${esc(w.owner_login)} · ${status}</p><p class="muted" data-credential-configured="${w.credential_configured ? 'true' : 'false'}">Credential configured for ${esc(owner)}: ${w.credential_configured ? 'yes' : 'no'}</p>${w.checks_unavailable ? '<p class="muted" data-checks-unavailable>Required checks are unavailable for this watch.</p>' : ''}${w.threads_unavailable && w.counts_for_needs_you ? '<p class="muted" data-threads-unavailable>Review threads could not be read for this watch.</p>' : ''}<label><input type="checkbox" data-count-watch="${esc(w.repository)}" data-project="${esc(p.id)}" ${w.counts_for_needs_you?'checked':''}> Show review requests and threads awaiting my reply in Needs you</label><button class="b" data-unwatch="${esc(w.repository)}" data-project="${esc(p.id)}" data-owner="${esc(w.owner_login)}">Stop watching</button></div>`;
}
function githubHelp(p) {
  return panelGroup('github-help:'+p.id,'? GitHub setup help',null,`<div class="card" data-github-help><p>Drover reads GitHub with a fine-grained, read-only token. It never shows or accepts a token here.</p><ol><li>In GitHub, create a fine-grained personal access token. Set the resource owner to the repository's owner (the account or organization in the URL).</li><li>Grant read access to Pull requests, Commit statuses, Checks, Administration and Contents, plus Metadata. Review threads awaiting your reply are read only with a token.</li><li>Save a JSON file with mode 0600 that maps the lowercase owner login to the token, for example <code>{"owner-login":"TOKEN"}</code>.</li><li>Name it <code>github-tokens.json</code> in Drover's config directory (<code>~/.config/drover/</code> by default). Drover re-reads the file on each refresh, so no restart is needed.</li><li>To keep it elsewhere, set <code>DROVER_GITHUB_TOKENS_FILE</code> to its path and restart the hub. While it is set, the default file is ignored.</li></ol><p><strong>Your GitHub login</strong> is matched against pull request authors and requested reviewers. It does not select the token; the repository owner does.</p><p class="muted">Each watch card shows only whether a credential is configured for its owner.</p></div>`,false);
}
function githubPanel(p,heading=true) {
  const watches=(D.artifact_data?.watches ?? []).filter(w=>w.project_id===p.id);
  return `${heading?'<h3>GitHub observation</h3>':''}<p class="muted">Read-only observation of selected repositories. Review and merge in GitHub.</p>${githubHelp(p)}${watches.map(w=>githubWatchCard(w,p)).join('')}<form class="card" data-watch-repository="${esc(p.id)}">${field('github-repo:'+p.id,'GitHub repository URL')}${field('github-owner:'+p.id,'Your GitHub login')}<p class="muted">Matched against pull request authors and requested reviewers. It does not choose the token; the repository owner does.</p><button class="b">Watch repository</button></form><button class="b" data-refresh-github>Refresh GitHub</button>`;
}
const kindLabels = {review:'Review',research:'Research',implementation:'Implementation',grilling:'Grilling',design:'Design',none:'Agent'};
const runName = r => r ? (r.custom_name || `${kindLabels[r.agent_kind] ?? 'Agent'} ${r.kind_number ?? '?'}`) : 'Unavailable run';
const kindTag = r => `<span class="chip mono" data-agent-kind="${esc(r.agent_kind ?? 'none')}">${esc(r.agent_kind ?? 'none')}</span>`;
const waitChip = r => r.waits?.length ? ' <span class="chip" data-waiting>Waiting</span>' : '';
function waitSection(r) {
 if(!r.waits?.length)return '';
 const latest=w=>` <span class="muted">· wakes at ${new Date(w.deadline_ms).toLocaleString()} at the latest</span>`;
 const on=w=>({run_finished:()=>`For ${runReferenceLink(w.target.run_id)} to finish`+latest(w),
  pull_request_checks:()=>`For required checks on ${esc(w.target.repository)}#${w.target.pull_request}`+latest(w),
  deadline:()=>`Until ${new Date(w.deadline_ms).toLocaleString()}`})[w.target.kind]();
 return `<h3>Waiting on</h3>${r.waits.map(w=>`<p data-wait="${esc(w.id)}">${on(w)}</p>`).join('')}`;
}
function kindSelect(key, value='none', inherit=false) {
  return `<label>Agent kind<select data-key="${esc(key)}" data-default="${esc(value ?? '')}" aria-label="Agent kind">${inherit ? '<option value="">Workflow / default kind</option>' : ''}${Object.keys(kindLabels).map(k=>`<option value="${k}">${k==='none'?'None (Agent)':kindLabels[k]}</option>`).join('')}</select></label>`;
}
function runCrumb(r) { const w = wsOf(r.workstream_id); if (!w) return ''; return `<div class="crumb">${lnk('proj:' + w.project_id, proj(w.project_id)?.name ?? '')} / ${lnk('ws:' + w.id, w.name)}</div>`; }
function sourceCrumb(r) {
  const source=r.source ?? r.source_preview?.source;if(!source) return '';
  if(source.kind==='commander') {const map=mapOf(source.map_id);return `<p>Build commander for ${map?lnk('map:'+map.id,map.snapshot?.title??map.source.path):'detached map: '+esc(D.planning.detached?.[source.map_id]?.title??source.map_id)}</p>`;}
  const claim=r.source_request_id?` · claim request <span class="mono">${esc(r.source_request_id)}</span>`:'';
  const detached=source.kind==='map'&&!mapOf(source.map_id)&&D.planning.detached?.[source.map_id];
  if(detached)return `<p data-detached-map>From detached map: ${esc(detached.title)} · ticket ${esc(source.ticket)}${claim}</p>`;
  if(source.kind!=='map') {const artifact=artifactOf(source.artifact_id),noun={pr:'pull request',link:'link'}[artifact?.group]??'document';return `<p>From ${noun} ${lnk('document:'+source.attachment_id,artifact?.title ?? source.artifact_id)}</p>`;}
  return `<p>From ${lnk('map:'+source.map_id,'map ticket '+source.ticket)}${claim}</p>`;
}
function targetLabel(t) { return t ? `${t.backend} · session ${t.session} · socket ${t.socket ?? 'session endpoint'} · machine ${t.machine ?? 'local to execution host'}${t.backend === 'core' ? ' · unsupported in 0.1.1' : ''}` : 'Unverified target; controls unavailable'; }
function updateRunDetails(id) {
  const section=document.querySelector(`[data-run-details="${CSS.escape(id)}"]`);
  const run=runOf(id);
  if(!section||!run){render();return;}
  if(pointerRenderHeld){deferredRender=true;return;}
  section.innerHTML=savedRunDetails(run);
}
function savedRunDetails(r) {
  r=runOf(r.id) ?? r;
  if(!runDetails.has(r.id))return loadingRun(r.id);
  return `   ${r.launch ? `<p data-launch-prompt>Initial task: ${r.launch_prompt_outcome === 'submitted' ? 'submitted to the verified pane (receipt is not confirmed)' : r.launch_prompt_outcome === 'delivery_unknown' ? 'Delivery unknown; inspect the pane before taking further action' : r.launch_prompt_outcome ?? 'not submitted'}</p><h3>Launch settings</h3><dl class="kv" data-launch-settings><dt>Workflow</dt><dd>${esc(r.launch.workflow_name)} · revision ${r.launch.workflow_revision}</dd><dt>Host</dt><dd>${esc(r.launch.host)}</dd><dt>CLI / model</dt><dd>${esc(r.launch.cli)} / ${esc(r.launch.model ?? 'CLI default')}</dd><dt>Directory</dt><dd>${esc(r.launch.cwd)}</dd></dl><pre style="white-space:pre-wrap" data-final-prompt>${esc(r.launch.final_prompt)}</pre>` : ''}
`;
}
const controlViews=new Map(),controlReads=new Set();
function controlPending(id) {try{return JSON.parse(localStorage.getItem('drover.control:'+id)||'null');}catch{return null;}}
// The run list and a controls view are read separately, so either can be the older one. A view is read
// again once per list version it disagrees with, or a list older than the view would refetch forever.
// A list row carries decision_count; a run detail or a controls view carries the decisions.
const autoCloseVersion=state=>state?state.phase+':'+(state.decision_count??state.decisions.length):'';
async function loadControls(id) {
 if(controlReads.has(id))return;controlReads.add(id);
 const listedVersion=autoCloseVersion(runOf(id)?.auto_close);
 try {const value=await api('/runs/'+encodeURIComponent(id)+'/controls');controlViews.set(id,{...value.controls,listedVersion,read_ms:Date.now()});if(controlPending(id)&&value.controls.attempts.some(a=>a.request_id===controlPending(id).request_id)){settleMutation(controlPending(id).request_id,true);localStorage.removeItem('drover.control:'+id);}}
 catch(error){controlViews.set(id,{error:error.message,read_ms:Date.now()});}
 finally{controlReads.delete(id);if(sel==='run:'+id||sel==='t:'+id||sel==='control:'+id||sel==='blocked:'+id)render();}
}
// A cleared conversation: the replaced run names its replacement, the new run its predecessor.
function replacementNote(r) {
 if(r.replaced_by)return `<p data-conversation-replaced="${esc(r.replaced_by)}">Conversation replaced by ${runReferenceLink(r.replaced_by)}. ${r.archived_ms?'This run is archived; its':'Its'} questions and approvals stay recorded here, and any ticket claim stays with it.</p>`;
 if(r.replaces)return `<p class="muted" data-replaces-run="${esc(r.replaces)}">Continues in this pane after ${runReferenceLink(r.replaces)} was cleared.</p>`;
 return '';
}
function runRenameForm(r) {
 return `<form class="card" data-run-name="${esc(r.id)}">${kindSelect('run-kind:'+r.id,r.agent_kind)}${field('run-name:'+r.id,'Custom run name (empty restores derived name)',r.custom_name ?? '')}<button class="b">Save run name</button></form>`;
}
function runObservationBlock(r) {
 return `<p data-run-observation="${esc(r.id)}">${runObservationContent(r)}</p><button class="b" data-refresh-run-observation="${esc(r.id)}">Re-check run observation</button>`;
}
function runMenu(r) {
 return `<details class="run-menu" data-disclosure="run-menu:${esc(r.id)}"><summary aria-label="Run actions">⋯</summary><div class="run-menu-panel">${archiveControls(r)}${runRenameForm(r)}</div></details>`;
}
function exitClosureNote(r) {
 const c=r.exit_closure;if(!c)return '';
 const pane=c.pane==='closed'?'Pane closed after a verified Exit.':c.pane==='failed'?'Pane still open: close it in Herdr. Drover does not retry.':'Pane close was attempted and its result is unknown: check Herdr. Drover does not retry.';
 const archive=r.archived_ms?'':c.archive_blocked&&c.pane==='closed'?' Not archived: '+esc(c.archive_blocked):'';
 return `<p data-exit-closure="${esc(c.pane)}">${esc(pane)}${archive}</p>`;
}
function disabledControlsNote(view) {
 const reasons=[...new Set(['interrupt','exit'].filter(action=>!view[action].enabled).map(action=>view[action].reason))];
 return reasons.length?`<p class="muted" data-controls-off>Some controls are off: ${reasons.map(esc).join(' ')}</p>`:'';
}
function controlPanel(r, row = {buttons: '', note: ''}) {
 let view=controlViews.get(r.id);const pending=controlPending(r.id);
 const listedVersion=autoCloseVersion(r.auto_close);
 if(view?.auto_close && listedVersion && listedVersion!==view.listedVersion && listedVersion!==autoCloseVersion(view.auto_close)){controlViews.delete(r.id);view=null;}
 if(!view || Date.now()-view.read_ms>5000)void loadControls(r.id);
 if(!view)return `<p>Checking native controls…</p><div class="actions">${row.buttons}</div>${row.note}`;
 if(view.error)return `<p class="muted">Controls unavailable: ${esc(view.error)}</p><div class="actions">${row.buttons}<button class="b" data-check-control="${esc(r.id)}">Re-check controls</button></div>${row.note}`;
 return `<section data-native-controls><h3>Conversation controls</h3><p class="muted">${esc(view.identity.cli_version)} · ${esc(view.identity.host)}</p><div class="actions">${['interrupt','exit'].map(action=>{const cap=view[action];return `<button class="b" data-control-run="${esc(r.id)}" data-action="${action}" ${cap.enabled&&cap.method?`title="${esc(cap.method)}"`:''} ${!cap.enabled||pending?'disabled':''}>${action==='exit'?'Exit…':'Interrupt'}</button>`;}).join('')}${row.buttons}</div>${disabledControlsNote(view)}${row.note}${pending?'<p>Control outcome needs checking. Nothing will be resent.</p>':''}<button class="b" data-check-control="${esc(r.id)}">Check outcome</button>${view.exited_ms?'<p>Agent exited. Questions and saved answers remain for explicit verified resume.</p>':''}${view.exit_unconfirmed?'<p class="warn" data-exit-unconfirmed>Exit not confirmed: the agent was still seen after 30 seconds. Its pane stays open and the run stays live.</p>':''}${exitClosureNote(r)}${view.native_request_pending&&!view.exited_ms?'<p>A previously verified native request remains pending. Reconcile the run or open its pane before archiving.</p>':''}${view.exited_approval_pending?`<p>Agent exited with a native request pending. The request cannot be answered in the exited agent.</p><button class="b" data-dismiss-exited-approval="${esc(r.id)}" data-exited-ms="${view.exited_ms}">Dismiss exited request record</button>`:''}${view.claimed_work?'<p class="warn">Dispatched map work may still be claimed. Open the source ticket to review it; Drover did not release or resolve it.</p>':''}${view.attempts.map(a=>`<p data-control-action="${esc(a.action)}" data-control-outcome="${esc(a.outcome)}">${esc(a.action)} · ${esc(a.outcome)} · ${esc(a.detail)}</p>${['sending','submitted','uncertain'].includes(a.outcome)&&!a.owner_confirmed_running_ms&&!a.observed_absent_ms&&!view.exited_ms?`<button class="b" data-control-still-running="${esc(r.id)}" data-request="${esc(a.request_id)}">I inspected: same conversation still running</button>`:''}`).join('')}</section>`;
}
