// ---- events -------------------------------------------------------------------
document.addEventListener('click', (e) => {
  const c = (s) => e.target.closest(s);
  let t;
  if((t=c('[data-sign-out]')))return signOut(t.dataset.signOut);
  if((t=c('[data-scroll-section]'))) {const section=$(t.dataset.scrollSection);section?.scrollIntoView({block:'start'});section?.querySelector('input,select,textarea')?.focus({preventScroll:true});return;}
  if(c('[data-cancel-continuation]')){continuationPreview=null;return render();}
  if((t=c('[data-preview-continuation]'))){const id=t.dataset.previewContinuation,action=t.dataset.action;return act(async()=>{const value=await post('/runs/'+encodeURIComponent(id)+'/continuations/preview',{action});continuationPreview={request_id:crypto.randomUUID(),expected:value.continuation_preview};},'Continuation preview refused');}
  if(c('[data-confirm-continuation]'))return confirmContinuation(continuationPreview);
  if((t=c('[data-check-continuation]')))return checkContinuation(t.dataset.checkContinuation);
  if((t=c('[data-retry-continuation]')))return confirmContinuation(pendingContinuation(t.dataset.retryContinuation),true);
  if((t=c('[data-read-continuation]')))return api('/continuation-requests/'+encodeURIComponent(t.dataset.readContinuation)).then(result=>{if(result.run)go('run:'+result.run.id);}).catch(error=>banner('Continuation check unavailable: '+error.message));
  if(c('[data-doctor-check]'))return loadDiagnostics();
  if(c('[data-authentication-check]'))return loadAuthentication();
  if(c('[data-service-refresh]'))return loadServiceStatus();
  if(c('[data-service-restart]'))return restartManagedService();
  if(c('[data-reload-settings]')) {if(confirm('Discard unsaved settings and reload?')){settingsEditing=null;for(const key of Object.keys(drafts))if(key.startsWith('settings:'))delete drafts[key];render();}return;}
  if((t=c('[data-auto-close-keep]'))) {const id=t.dataset.autoCloseKeep;return act(async()=>{await post('/runs/'+encodeURIComponent(id)+'/auto-close/keep-open',{expected_started_ms:Number(t.dataset.started)});controlViews.delete(id);},'Keep open refused','auto-close:'+id);}
  if((t=c('[data-auto-close-now]'))) {const id=t.dataset.autoCloseNow,run=runOf(id);if(!confirm('Close now using '+(run?.auto_close?.exit_method??'the verified native Exit')+'? All rules will be checked again.'))return;return act(async()=>{await post('/runs/'+encodeURIComponent(id)+'/auto-close/close-now',{expected_started_ms:Number(t.dataset.started)});controlViews.delete(id);},'Auto-close refused or needs reconciliation','auto-close:'+id);}
  if((t=c('[data-control-still-running]'))) {const id=t.dataset.controlStillRunning,view=controlViews.get(id);if(!view||!confirm('Confirm you inspected the same conversation and it is still running? This does not prove prior delivery or resend the request.'))return;return act(async()=>{await post('/runs/'+encodeURIComponent(id)+'/controls/still-running',{request_id:t.dataset.request,expected:view.identity});await loadControls(id);},'Reconciliation refused');}
  if((t=c('[data-dismiss-exited-approval]'))) {const id=t.dataset.dismissExitedApproval;if(!confirm('Dismiss the record of this exited native request? No approval or input will be sent.'))return;return act(async()=>{await post('/runs/'+encodeURIComponent(id)+'/exited-approval/dismiss',{expected_exited_ms:Number(t.dataset.exitedMs)});await loadControls(id);},'Dismissal refused');}
  if((t=c('[data-check-control]')))return loadControls(t.dataset.checkControl);
  if((t=c('[data-edit-prompt]'))) {promptEditing.add(t.dataset.editPrompt+'|'+t.dataset.request);return render();}
  if((t=c('[data-clear-edit-note]'))) {const id=t.dataset.clearEditNote;promptEditStale.delete(id+'|'+t.dataset.request);delete drafts[promptEditKey(id,t.dataset.request)];return render();}
  if((t=c('[data-cancel-prompt-edit]'))) {const id=t.dataset.cancelPromptEdit;promptEditing.delete(id+'|'+t.dataset.request);delete drafts[promptEditKey(id,t.dataset.request)];return render();}
  if((t=c('[data-save-prompt-edit]'))) {const id=t.dataset.savePromptEdit,request=t.dataset.request,key=promptEditKey(id,request),p=promptViews.get(id)?.prompts?.find(x=>x.request_id===request);if(!p)return;const text=Object.hasOwn(drafts,key)?drafts[key]:p.content;if(!text.trim()){banner('A prompt cannot be empty.');return;}return act(async()=>{let value;try{value=await post('/runs/'+encodeURIComponent(id)+'/owner-prompts/'+encodeURIComponent(request)+'/edit',{content:text});}catch(error){promptReads.delete(id);void loadPrompts(id);throw error;}promptEditing.delete(id+'|'+request);delete drafts[key];promptViews.set(id,promptView(value));},'Edit refused; the prompt is unchanged','prompt:'+id);}
  if((t=c('[data-drop-prompt]'))) {const id=t.dataset.dropPrompt,request=t.dataset.request,dismiss=t.dataset.dismiss==='true';promptEditing.delete(id+'|'+request);if(dismiss&&!confirm('Dismiss this unknown prompt? Delivery stays unknown and it is never sent again. Inspect the pane first.'))return;return act(async()=>{const value=await post('/runs/'+encodeURIComponent(id)+'/owner-prompts/'+encodeURIComponent(request)+'/drop',{});promptViews.set(id,promptView(value));},dismiss?'Dismissal refused':'Drop refused','prompt:'+id);}
  if((t=c('[data-copy-prompt]'))) {const id=t.dataset.copyPrompt,p=promptViews.get(id)?.prompts?.find(x=>x.request_id===t.dataset.request);if(!p)return;const key=promptDraftKey(id),current=Object.hasOwn(drafts,key)?drafts[key]:promptDraft(id),next=current.trim()?current+'\n\n'+p.content:p.content;drafts[key]=next;lsSet(promptDraftStore(id),next);render();return;}
  if((t=c('[data-control-run]')))return sendControl(t.dataset.controlRun,t.dataset.action);
  if((t=c('[data-run-group]'))) {const key=t.dataset.runGroup;runGroupPrefs[key]=String(!runGroupOpen(key));try{localStorage.setItem('drover.run-group:'+key,runGroupPrefs[key]);}catch{}return render();}
  if((t=c('[data-include-archived]'))) {drafts.includeArchived=t.checked;render();if(sel==='runs:'&&runSort)void refresh(true);return;}
  if((t=c('[data-sort-runs]'))) return cycleRunSort(t.dataset.sortRuns);
  if((t=c('[data-select-run]'))) return toggleRunSelection(t.dataset.selectRun,t.checked);
  if((t=c('[data-select-shown]'))) return selectShownRuns(t.checked);
  if(c('[data-select-matching]')) return selectMatchingRuns();
  if(c('[data-clear-selection]')) return clearRunSelection();
  if(c('[data-bulk-preview]')) return previewRunArchive();
  if(c('[data-bulk-confirm]')) return confirmRunArchive();
  if(c('[data-bulk-close]')) return closeRunArchive();
  if((t=c('[data-restore-run]'))) return act(()=>post('/runs/'+encodeURIComponent(t.dataset.restoreRun)+'/restore',{}),'Restore refused','lifecycle:'+t.dataset.restoreRun);
  if((t=c('[data-delete-cancel]'))) {deletionPreview=null;return render();}
  if((t=c('[data-delete-preview]'))) {const target={kind:t.dataset.kind,id:t.dataset.deletePreview};return act(async()=>{deletionPreview=(await deletionAction(target,()=>post('/deletions/preview',{target}))).deletion_preview;},'Deletion preview refused','delete-preview:'+target.kind+':'+target.id);}
  if((t=c('[data-scope-lifecycle]'))) {const archived=t.dataset.archived==='true',scope={kind:t.dataset.kind,id:t.dataset.scopeLifecycle},key=scope.kind+':'+scope.id;if(archived&&!confirm('Archive this '+scope.kind+' and its descendants? Drover changes its records only; anything it leaves behind is listed next for you to confirm.'))return;return act(async()=>{await archiveConfirmed('/scopes/lifecycle',{scope,archived});},'Lifecycle refused','scope:'+key);}
  if((t=c('[data-archive-run]'))) {return act(()=>archiveConfirmed('/runs/'+encodeURIComponent(t.dataset.archiveRun)+'/archive',{}),'Archive refused','lifecycle:'+t.dataset.archiveRun);}
  if((t=c('[data-outcomes-window]'))) {outcomesView.days=Number(t.dataset.outcomesWindow);return render();}
  if(c('[data-outcomes-refresh]')) return refreshOutcomes(true);
  if((t=c('[data-load-more-runs]'))) {if((drafts.filter||'').trim())searchPageCount++;else runPageCount++;return refresh(true);}
  if((t=c('[data-refresh-run-observation]')))return requestRunDetail(t.dataset.refreshRunObservation,true);
  if((t=c('[data-retry-run-detail]'))) {runDetailErrors.delete(t.dataset.retryRunDetail);return render();}
  if((t=c('[data-read-document]'))) return go('document:'+t.dataset.readDocument);
  if((t=c('[data-check-decision]'))){const [map,ticket,request]=t.dataset.checkDecision.split(':');return checkMapDecision(map,Number(ticket),request);}
  if((t=c('[data-discard-decision]'))) {if(confirm('Discard this saved answer? This removes local recovery text only. Inspect the original source before recording another decision.')) {localStorage.removeItem(t.dataset.discardDecision);render();}return;}
  if((t=c('[data-release-retired]'))) {const [id,number]=t.dataset.releaseRetired.split(':');return act(()=>post('/maps/'+encodeURIComponent(id)+'/retired/'+number+'/release',{registration_revision:Number(t.dataset.registration)}),'Ticket release refused');}
  if((t=c('[data-map-lifecycle]'))) {const id=t.dataset.mapLifecycle,action=t.dataset.action,project=mapOf(id)?.project_id;return act(async()=>{const preview=(await post('/maps/'+encodeURIComponent(id)+'/lifecycle/preview',{action})).lifecycle_preview;if(preview.blockers.length)throw new Error('a linked run is still live or a decision is pending: '+preview.blockers.map(b=>b.run_id+' ('+b.reason+')').join('; '));if(!confirm(mapLifecycleConfirmation(preview)))return;invalidateSourcePreview();await post('/maps/'+encodeURIComponent(id)+'/lifecycle',{action,registration_revision:preview.registration_revision});if(action==='detach'&&project)go('proj:'+project);},{archive:'Map archive refused',restore:'Map restore refused',detach:'Map detach refused'}[action]);}
  if((t=c('[data-refresh-map]'))) {invalidateSourcePreview();return act(()=>post('/maps/'+encodeURIComponent(t.dataset.refreshMap)+'/refresh',{}),'Map refresh refused');}
  if((t=c('[data-batch-pick]'))) {const [id,n]=t.dataset.batchPick.split(':'),set=dispatchPicks.get(id)??new Set();if(t.checked&&set.size<dispatchBatchMax)set.add(Number(n));else set.delete(Number(n));dispatchPicks.set(id,set);if(dispatchPreview?.map_id===id)dispatchPreview=null;return render();}
  if((t=c('[data-batch-preview]'))) return previewBatch(t.dataset.batchPreview);
  if(c('[data-batch-confirm]')) return runBatch();
  if((t=c('[data-batch-check]'))) return reconcileBatch(t.dataset.batchCheck,true);
  if((t=c('[data-batch-dismiss]'))) {try{localStorage.removeItem(batchLaunchPrefix+t.dataset.batchDismiss);}catch{}return render();}
  if(c('[data-confirm-source]')) return confirmSource(sourcePreview);
  if((t=c('[data-check-source]'))) return checkSource(t.dataset.checkSource);
  if((t=c('[data-retry-source]'))) return confirmSource(readSourcePending(t.dataset.retrySource),true);
  if((t=c('[data-dismiss-host]:not([data-remote])'))) return act(()=>post('/host-warning/dismiss',{outage_id:t.dataset.dismissHost}),'Dismiss refused');
  if((t=c('[data-register-artifact-map]'))) {const id=t.dataset.registerArtifactMap,project_id=t.dataset.project;return act(async()=>{const preview=await post('/artifacts/'+encodeURIComponent(id)+'/map-preview',{project_id});if(!confirm(`Register this file as a tracked map?\nHost: ${preview.host}\nCheckout: ${preview.checkout}\nPath: ${preview.path}\nThis does not start an agent or claim a ticket.`))return;const result=await post('/artifacts/'+encodeURIComponent(id)+'/register-map',{project_id,checkout:preview.checkout,path:preview.path});go('map:'+result.map.id);},'Map registration refused');}
  if((t=c('[data-markview-open],[data-markview-review]'))) {e.preventDefault();const id=t.dataset.markviewOpen??t.dataset.markviewReview,review=t.hasAttribute('data-markview-review'),tab=window.open('','_blank');if(tab)tab.opener=null;return act(async()=>{try{const r=await post('/artifacts/'+encodeURIComponent(id)+'/markview',{review});if(tab){if(r.session?.forward&&r.session.forward.state!=='running')tab.close();else tab.location.href=r.url;}}catch(x){tab?.close();throw x;}},'Markview did not open','markview:'+id);}
  if((t=c('[data-copy-forward]'))) {const id=t.dataset.copyForward,f=(D.artifact_data?.markview?.sessions??[]).find(x=>x.id===id)?.forward;return (async()=>{try{await navigator.clipboard.writeText(f.command);markviewCopied.add(id);}catch{banner('Copy failed. Select the command and copy it by hand.');}render();document.querySelector(`[data-copy-forward="${CSS.escape(id)}"]`)?.focus({preventScroll:true});})();}
  if((t=c('[data-stop-markview]'))) return act(()=>post('/markview/'+encodeURIComponent(t.dataset.stopMarkview)+'/stop',{}),'Stop refused','markview-stop:'+t.dataset.stopMarkview);
  if((t=c('[data-detach-artifact]'))) {const id=t.dataset.detachArtifact,revision=Number(t.dataset.attachmentRevision),{scope}=D.artifact_data.attachments.find(a=>a.id===id);return act(async()=>{await post('/attachments/'+encodeURIComponent(id)+'/detach',{revision});if(sel==='document:'+id)go((scope.kind==='workstream'?'ws:':'proj:')+scope.id);},'Detach refused');}
  if((t=c('[data-ack-need]'))) {e.stopPropagation();return act(()=>post('/attention/ack',{item_id:t.dataset.ackNeed,version:Number(t.dataset.ackVersion)}),'Acknowledgment refused');}
  if((t=c('[data-ack-artifact]'))) return act(()=>post('/artifact-attention/'+encodeURIComponent(t.dataset.ackArtifact)+'/ack',{}),'Acknowledgment refused');
  if(c('[data-refresh-github]')) return act(()=>post('/github/refresh',{}),'GitHub refresh refused');
  if((t=c('[data-count-watch]'))) return act(()=>post('/projects/'+encodeURIComponent(t.dataset.project)+'/github/watches/needs-you',{repository:t.dataset.countWatch,counted:t.checked}),'Watch change refused');
  if((t=c('[data-unwatch]'))) return act(()=>post('/projects/'+encodeURIComponent(t.dataset.project)+'/github/watches',{repository:t.dataset.unwatch,owner_login:t.dataset.owner,enabled:false}),'Watch change refused');
  if((t=c('[data-retry-confirmation]'))) return confirmWorkflow(pendingConfirmation(t.dataset.retryConfirmation),true);
  if((t=c('[data-reconcile-launch]'))) return reconcileWorkflow(t.dataset.reconcileLaunch);
  if ((t = c('[data-confirm-launch]'))) return confirmWorkflow(launchPreview);
  if ((t = c('[data-history-action]'))) { e.preventDefault(); return navigateHistory(t); }
  if ((t = c('[data-rank-move]'))) { e.stopPropagation(); const row = t.closest('[data-rank-kind]'); return row && moveRank(row.dataset.rankKind, row.dataset.sel.slice(row.dataset.rankKind.length + 1), t.dataset.rankMove, true); }
  if ((t = c('[data-priority-step]'))) return changePriority(Number(t.dataset.priorityStep));
  if (c('[data-open-wizard]')) return openWizard();
  if ((t = c('[data-wizard]')) && t.dataset.wizard !== 'next') return wizardAction(t);
  if ((t = c('[data-wizard-host]'))) return toggleWizardHost(t);
  if (c('[data-add-project]')) { addingProject = !addingProject; focusAddProject = !addingProject; render(); if (addingProject) $('project-name')?.focus(); return; }
  if ((t = c('[data-tog]'))) { const k = t.dataset.tog; open.has(k) ? open.delete(k) : open.add(k); e.stopPropagation(); return render(); }
  if (c('[data-back]')) { previewGeneration++;launchPreview=null;m = 'list'; return render(); }
  if ((t = c('[data-dismiss-question]'))) {dismissingQuestion=t.dataset.dismissQuestion;return render();}
  if ((t = c('[data-dismiss-batch]'))) {dismissingQuestion='batch:'+t.dataset.dismissBatch;return render();}
  if ((t = c('[data-confirm-batch-dismissal]'))) {
    const id=t.dataset.confirmBatchDismissal;
    return act(async()=>{await post('/question-batches/'+encodeURIComponent(id)+'/dismiss',{});dismissingQuestion=null;},'Dismiss refused','dismiss-batch:'+id);
  }
  if (c('[data-cancel-question-dismissal]')) {dismissingQuestion=null;return render();}
  if ((t = c('[data-confirm-question-dismissal]'))) {
    const id=t.dataset.confirmQuestionDismissal;
    return act(async()=>{await post('/questions/'+encodeURIComponent(id)+'/dismiss',{});dismissingQuestion=null;},'Dismiss refused','dismiss-question:'+id);
  }
  if((t=c('[data-batch-recommended]'))) {const id=t.dataset.batchRecommended,draft=batchDraft(id);for(const q of D.questions.filter(q=>q.batch_id===id && q.status==='waiting' && q.recommendation!=null)) {draft.answers[q.id]=q.recommendation;delete drafts['batch-answer:'+q.id];delete drafts['batch-own:'+q.id];}persistBatchDrafts();return render();}
  if(c('[data-check-batch]'))return refresh(true);
  if((t=c('[data-batch-retry]'))) return submitBatch(t.dataset.batchRetry);
  if((t=c('[data-batch-review]'))) {const id=t.dataset.batchReview,draft=batchDraft(id);if(draft.pending&&!draft.checked_missing)return;delete draft.pending;delete draft.checked_missing;draft.version=D.batches.find(b=>b.id===id).version;persistBatchDrafts();return render();}
  if ((t = c('[data-answer]'))) return act(() => post(`/questions/${encodeURIComponent(t.dataset.answer)}/answer`, { answer: t.dataset.v }), 'Answer refused');
  if((t=c('[data-ack-uncertain]'))) {if(!confirm('Acknowledge this uncertain input after inspecting the pane? This clears its reminder. Delivery remains unknown and no input will be resent.')) return;return act(()=>post('/runs/'+encodeURIComponent(t.dataset.ackUncertain)+'/uncertainty/ack',{expected:JSON.parse(t.dataset.inputs)}),'Acknowledgement refused','uncertainty:'+t.dataset.ackUncertain);}
  if ((t = c('[data-trust]'))) return act(() => post(`/runs/${encodeURIComponent(t.dataset.trust)}/trust`, { request_id: t.dataset.request, allow: t.dataset.allow === 'true' }), 'Trust decision refused');
  if ((t = c('[data-dismiss-host][data-remote]'))) return act(() => post(`/hosts/${encodeURIComponent(t.dataset.dismissHost)}/dismiss`,{outage:Number(t.dataset.outage)}), 'Dismiss refused');
  if ((t = c('[data-rebind-host]'))) return act(() => post(`/hosts/${encodeURIComponent(t.dataset.rebindHost)}/rebind`,{spoke_id:t.dataset.spoke}), 'Rebind refused','rebind:'+t.dataset.rebindHost);
  if ((t = c('[data-show-screen]'))) return showScreen(t.dataset.showScreen);
  if (c('[data-hide-screen]')) return hideScreen();
  if (c('[data-fit-screen]')) return toggleScreenFit();
  if (c('[data-start-input]')) return startInput();
  if (c('[data-stop-input]')) return stopInput(screenView);
  if ((t = c('[data-screen-key]'))) return sendInput('', [t.dataset.screenKey]);
  if ((t = c('[data-focus]'))) {e.stopPropagation();return act(() => post(`/runs/${encodeURIComponent(t.dataset.focus)}/focus`), 'Focus refused');}
  if ((t = c('[data-pane]'))) { const w = sel.startsWith('ws:') ? sel.slice(3) : null; if (!w) return;
    return act(() => post(`/workstreams/${encodeURIComponent(w)}/adopt`, { pane_id: t.dataset.pane, agent_kind:drafts['adopt-kind:'+w] || null }), 'Adopt refused'); }
  if (c('a[target="_blank"]')) return;
  if ((t = c('[data-sel]'))) {e.preventDefault();go(t.dataset.sel);}
});
document.addEventListener('submit', (e) => {
  e.preventDefault();
  const f = e.target; let t;
  if (f.id === 'login-form') return login();
  if(f.hasAttribute('data-settings-form'))return saveSettingsForm(f);
  if(f.dataset.batchForm) return submitBatch(f.dataset.batchForm);
  if(f.dataset.ownerPromptForm) return sendOwnerPrompt(f.dataset.ownerPromptForm,f.querySelector('textarea').value);

  if(f.dataset.registerMap) return saveMapForm(f);
  if(f.dataset.updateMap) {const map=mapOf(f.dataset.updateMap),read=n=>f.querySelector(`[data-key="${CSS.escape('mapedit:'+map.id+':'+n)}"]`).value;return act(()=>post('/projects/'+encodeURIComponent(map.project_id)+'/maps',{map_id:map.id,host:read('host'),path:read('path'),workstream_id:read('workstream')||null}),'Map update refused');}
  if(f.dataset.defaultWorkstream) return act(()=>post('/projects/'+encodeURIComponent(f.dataset.defaultWorkstream)+'/default-workstream',{workstream_id:f.querySelector('select').value}),'Default workstream refused');
  if(f.dataset.mapDecision) return recordMapDecision(f);
  if(f.dataset.sourcePreview) return previewSourceForm(f);

  if(f.dataset.newProject!==undefined) return wizardNext();

  const read = key => f.querySelector(`[data-key="${CSS.escape(key)}"]`).value;
  if((t=f.dataset.artifactTypeForm))return act(()=>post('/artifacts/'+encodeURIComponent(t)+'/type',{owner_override:read('artifact-type:'+t)==='auto'?null:read('artifact-type:'+t)}),'Type change refused');
  if((t=f.dataset.attachArtifact)) { const [kind,...rest]=t.split(':'),id=rest.join(':'),raw=read('artifact-ref:'+t),reference=/^https?:\/\//.test(raw) ? {kind:'url',url:raw} : {kind:'file',host:read('artifact-host:'+t)||'local',path:raw};return act(()=>post('/artifacts/attach',{scope:{kind,id},reference,group:read('artifact-group:'+t),title:read('artifact-title:'+t)}),'Attach refused'); }
  if((t=f.dataset.attachExisting)) {const [kind,...rest]=t.split(':');return act(()=>post('/artifacts/attach',{scope:{kind,id:rest.join(':')},artifact_id:read('artifact-existing:'+t)}),'Attach refused');}
  if((t=f.dataset.watchRepository)) return act(()=>post('/projects/'+encodeURIComponent(t)+'/github/watches',{repository:read('github-repo:'+t),owner_login:read('github-owner:'+t),enabled:true}),'Watch refused');
  if ((t=f.dataset.execution)) { const p=proj(t), checkouts={...p.checkouts};for(const host of D.hosts){const value=read(host.local ? 'checkout:'+t : 'checkout:'+t+':'+host.id);if(value) checkouts[host.id]=value;else delete checkouts[host.id];}return act(() => post(`/projects/${encodeURIComponent(t)}/execution`,{default_host:read('host:'+t)||null,checkouts}),'Settings refused'); }
  if ((t=f.dataset.runName)) return act(async()=>{await post('/runs/'+encodeURIComponent(t)+'/name',{agent_kind:read('run-kind:'+t),custom_name:read('run-name:'+t)});delete drafts['run-kind:'+t];delete drafts['run-name:'+t];},'Name change refused');
  if ((t=f.dataset.workflow)) { const draftId=t==='new' ? 'new:'+f.dataset.project : t, optional=key=>read(key+':'+draftId)||null; return act(async()=>{await post(`/projects/${encodeURIComponent(f.dataset.project)}/workflows`,{workflow_id:t==='new'?null:t,name:read('wf-name:'+draftId),instructions:read('wf-instructions:'+draftId),agent_kind:optional('wf-kind'),cli:optional('wf-cli'),model:optional('wf-model'),host:optional('wf-host')});for(const i of f.querySelectorAll('[data-key]')) delete drafts[i.dataset.key];},'Workflow refused'); }
  if ((t=f.dataset.workflowPreview)) {
    const w=wsOf(t), key='launch:'+t+':';for(const i of f.querySelectorAll('[data-key]')) if(Object.hasOwn(drafts,i.dataset.key) || i.value!==(i.dataset.default??'')) drafts[i.dataset.key]=i.value;
    const options=launchOptions(w),target=read(key+'workstream'),generation=++previewGeneration,selection=sel;
    launchPreview=null;
    return act(async()=>{const result=await post(`/workstreams/${encodeURIComponent(target)}/preview`,options);if(generation===previewGeneration && sel===selection) launchPreview={origin_id:t,workstream_id:target,options,expected:result.preview,request_id:crypto.randomUUID()};},'Preview refused');
  }
  if ((t=f.dataset.deleteConfirm)) {const p=deletionPreview;if(!p||p.revision!==t)return;const confirmation=read('delete-confirm:'+t);return act(async()=>{const key='drover.deletion:'+p.target.kind+':'+p.target.id;if(localStorage.getItem(key))throw Error('Deletion outcome unknown; reconcile records before any further deletion.');localStorage.setItem(key,JSON.stringify({target:p.target,revision:p.revision}));try{await deletionAction(p.target,()=>post('/deletions',{expected:p,confirmation}));localStorage.removeItem(key);}catch(error){if(error.definitive)localStorage.removeItem(key);throw error;}pruneContinuationState(p.target);pruneDecisionState(p.target);deletionPreview=null;delete drafts['delete-confirm:'+t];runDetails.clear();runDetailErrors.clear();controlViews.clear();go('');},'Deletion refused or unconfirmed; refresh records before acting again','delete:'+t);}
  if ((t=f.dataset.identity)) { const kind=f.dataset.kind,key='identity:'+kind+':'+t+':';return act(async()=>{await post('/'+(kind==='project'?'projects':'workstreams')+'/'+encodeURIComponent(t)+'/edit',{name:read(key+'name'),slug:read(key+'slug')});delete drafts[key+'name'];delete drafts[key+'slug'];},'Edit refused'); }
  if (f.id === 'project-form') { const name = drafts['project-name']; return act(async () => { await post('/projects', { name, slug: drafts['project-slug'] || null }); drafts['project-name'] = ''; drafts['project-slug']=''; addingProject = false; focusAddProject = true; }, 'Create refused'); }
  if ((t = f.dataset.newws)) { const k = 'ws-name:' + t, name = drafts[k]; return act(async () => { await post(`/projects/${encodeURIComponent(t)}/workstreams`, { name, slug:drafts['ws-slug:'+t] || null }); drafts[k] = ''; drafts['ws-slug:'+t]=''; open.add(t); }, 'Create refused'); }
  if ((t = f.dataset.launch)) { const w=wsOf(t),scope='direct:'+t,host=drafts[directHostKey(w)]||null,cwdKey=scope+':'+directHost(w)+'|cwd',cwd=drafts[cwdKey]||'',selection=sel;let launched;return act(async () => { const result=await post(`/workstreams/${encodeURIComponent(t)}/runs`, { agent_kind:drafts['launch-kind:'+t] || null, cwd, cli: drafts[scope+'|cli'] || null, host, prompt:drafts['direct-prompt:'+t]||null }); clearDirectLaunchDrafts(t); launched=result.run.id; }, 'Launch refused','launch:'+t).then(()=>{if(launched && sel===selection) go('run:'+launched);}); }
  if ((t = f.dataset.answerForm)) { const k = 'a:' + t, answer = drafts[k]; if (!answer) return; return act(async () => { await post(`/questions/${encodeURIComponent(t)}/answer`, { answer }); delete drafts[k]; }, 'Answer refused'); }
});
document.addEventListener('input', (e) => { const bi=e.target;if(bi.dataset.batchInput) {const draft=batchDraft(bi.dataset.batchInput);if(bi.dataset.field==='shared')draft.shared=bi.value;else draft[bi.dataset.field][bi.dataset.questionId]=bi.value;if(bi.dataset.field==='answers') for(const other of bi.closest('[data-question]').querySelectorAll('[data-field="answers"]')) if(other!==bi) drafts[dk(other)]=other.value='';persistBatchDrafts();} const k = e.target.dataset && e.target.dataset.key; if (!k) return; drafts[dk(e.target)] = e.target.value; if(k.startsWith('np:path:'))render(); if(k.startsWith('owner-draft:')){try{if(e.target.value)localStorage.setItem(promptDraftStore(k.slice('owner-draft:'.length)),e.target.value);else localStorage.removeItem(promptDraftStore(k.slice('owner-draft:'.length)));}catch{}} if(k==='host'&&e.target.dataset.scope) render(); if(k.startsWith('source:')) {invalidateSourcePreview();const form=e.target.closest('[data-source-preview]'),prefix=k.slice(0,k.lastIndexOf(':')+1);if(k.endsWith(':instructions')) {drafts[prefix+'instructions-mode']='replace';const mode=form?.querySelector('[data-key$=":instructions-mode"]');if(mode)mode.value='replace';}else if(k.endsWith(':instructions-mode')&&e.target.value==='inherit') {delete drafts[prefix+'instructions'];render();}else if(k.endsWith(':workflow')) {if(valueOf(prefix+'instructions-mode','inherit')==='inherit')delete drafts[prefix+'instructions'];render();}} if (k.startsWith('launch:')) { previewGeneration++;launchPreview=null; if(k.endsWith(':workflow')) { delete drafts[k.replace(/workflow$/, 'instructions')]; delete drafts[k.replace(/workflow$/, 'model')]; render(); } else document.querySelector('[data-preview]')?.remove(); } if (k === 'filter') {render();searchPageCount=1;clearTimeout(runFilterTimer);runFilterTimer=setTimeout(()=>refresh(true),200);} });
document.addEventListener('keydown', (e) => {
  let rankRow;
  if (e.key === 'Escape' && addingProject && e.target.closest?.('#project-form')) { e.preventDefault(); addingProject = false; focusAddProject = true; return render(); }
  if (e.key === 'Escape') { if (/INPUT|TEXTAREA|SELECT/.test(document.activeElement.tagName)) document.activeElement.blur(); else {previewGeneration++;launchPreview=null;m = 'list'; render(); } return; }
  const row = document.activeElement.closest && document.activeElement.closest('[role=treeitem],[role=button][data-sel]');
  if (row && (e.key === 'Enter' || e.key === ' ') && document.activeElement === row) { e.preventDefault(); return go(row.dataset.sel); }
  if (document.activeElement.classList?.contains('graph-node') && ['ArrowDown', 'ArrowRight', 'ArrowUp', 'ArrowLeft', 'Home', 'End'].includes(e.key)) {
    e.preventDefault();
    const nodes = [...document.activeElement.closest('.map-graph').querySelectorAll('.graph-node')], at = nodes.indexOf(document.activeElement);
    const to = e.key === 'Home' ? 0 : e.key === 'End' ? nodes.length - 1 : Math.min(nodes.length - 1, Math.max(0, at + (e.key === 'ArrowDown' || e.key === 'ArrowRight' ? 1 : -1)));
    nodes[at].tabIndex = -1; nodes[to].tabIndex = 0; graphTabStop = Number(nodes[to].dataset.graphNode); nodes[to].focus();
    return;
  }
  if (/^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement.tagName) || document.activeElement.isContentEditable || e.metaKey || e.ctrlKey || e.altKey || $('shell').hidden) return;
  if ((e.key === '[' || e.key === ']') && (rankRow = document.activeElement.closest?.('#rail .desktop-tree [data-rank-kind]'))) { e.preventDefault(); if (e.repeat) return; return moveRank(rankRow.dataset.rankKind, rankRow.dataset.sel.slice(rankRow.dataset.rankKind.length + 1), e.key === '[' ? 'up' : 'down', document.activeElement !== rankRow); }
  if ((e.key === '+' || e.key === '-') && /^(proj|ws):/.test(sel)) { e.preventDefault(); if(e.repeat) return; return changePriority(e.key === '+' ? -1 : 1); }
  if (/^(BUTTON|A|SUMMARY)$/.test(document.activeElement.tagName)) return;
  const rows = [...document.querySelectorAll('#rail [data-sel]')].filter(e=>e.getClientRects().length), i = rows.findIndex(r => r.dataset.sel === sel), k = sel.split(':').slice(1).join(':');
  if (e.key === 'j' && rows[i + 1]) go(rows[i + 1].dataset.sel); else if (e.key === 'k' && rows[i - 1]) go(rows[i - 1].dataset.sel);
  else if (e.key === '/') { e.preventDefault(); $('filter').focus(); }
  else if (e.key === 'l' || (e.key === 'h' && open.has(k))) { e.key === 'l' ? open.add(k) : open.delete(k); render(); }
  else if (e.key === 'Enter') { const a = document.querySelector('#detail [data-answer-form] input, #detail [data-focus], #detail .primary:not(:disabled)'); if (a) { e.preventDefault(); a.focus(); } }
});

phoneLayout.addEventListener('change',()=>{if(authenticated)render();});
// iOS lays the keyboard over the page and shrinks only the visual viewport: scroll the field being typed in,
// and the button that sends it, above the keyboard. When both cannot fit, the field wins.
function revealTypedField() {
  const page=document.documentElement,covered=phoneLayout.matches?Math.max(0,page.clientHeight-visualViewport.height*visualViewport.scale):0;
  // The page must be able to scroll its last field above the keyboard.
  document.body.style.paddingBottom=covered?covered+'px':'';
  const field=document.activeElement;
  if(!covered||!field?.matches('input:not([type=checkbox],[type=radio]),textarea'))return;
  const send=[...field.form?.querySelectorAll('button:not([type=button])')??[]].find(b=>field.compareDocumentPosition(b)&Node.DOCUMENT_POSITION_FOLLOWING);
  const above=field.getBoundingClientRect().top-visualViewport.offsetTop-$('notices').offsetHeight-8;
  const below=(send??field).getBoundingClientRect().bottom-visualViewport.offsetTop-visualViewport.height+8;
  const distance=below>0?Math.min(below,above):Math.min(above,0);
  if(distance)scrollBy(0,distance);
}
visualViewport.addEventListener('resize',revealTypedField);
// A redraw putting focus back is not the owner choosing a field: they may have scrolled away to read.
document.addEventListener('focusin',()=>{if(!restoringFocus)revealTypedField();});

function showLogin() {
  if(authenticated)$('session-ended').hidden=false;
  // An open modal would leave the login form inert.
  $('authentication-confirmation')?.dispatchEvent(new Event('cancel',{cancelable:true}));
  authenticated=false;screenView=null;$('detail').innerHTML='';document.title='Drover';connection.scope='loading';connectionEpoch++;updateConnection();clearQueueToast();clearInterval(timer); $('login').hidden = false; for (const id of ['top', 'workspace-attention', 'shell', 'keys']) $(id).hidden = true; }
async function start() {
  authenticated=true;
  $('login').hidden = true; $('session-ended').hidden = true; for (const id of ['top', 'workspace-attention', 'shell', 'keys']) $(id).hidden = false;
  await refresh(true);
  if(!authenticated)return;
  expandFor(sel);
  if (!sel) { const n = needs()[0]; sel = n ? n.id : D.projects[0] ? 'proj:' + D.projects[0].id : ''; if (D.projects[0]) open.add(D.projects[0].id); render(); }
  render();
  clearInterval(timer); timer = setInterval(() => refresh(false), 2000);
}
async function login() {
  try { await post('/login', { token: $('token').value }); $('token').value = ''; $('login-err').hidden = true; start(); }
  catch (err) { $('login-err').textContent = err.message; $('login-err').hidden = false; }
}
// Signing in from another tab signs this one in too. Resuming here spares the
// owner a reload, which would discard unsent text.
window.addEventListener('focus',()=>{if(authenticated||$('login').hidden)return;api('/session').then(s=>{if(s.authenticated&&!authenticated)start();}).catch(()=>{});});
// The hub counts only this as activity, so polling never keeps a session alive.
// Not through api(): losing one is harmless and it is not an action to confirm.
const ACTIVITY_REPORT_INTERVAL_MS=60000;
let activityReportedMs=0;
function reportActivity(event) {
  if(!event.isTrusted||!authenticated||Date.now()-activityReportedMs<ACTIVITY_REPORT_INTERVAL_MS)return;
  activityReportedMs=Date.now();
  fetch('/api/session/activity',{method:'POST',credentials:'same-origin'}).then(response=>{if(response.status===401&&authenticated)showLogin();}).catch(()=>{});
}
for(const type of ['pointerdown','keydown','input','wheel','touchstart'])document.addEventListener(type,reportActivity,{capture:true,passive:true});
// Signing out reloads so nothing read or typed stays in the page.
function signOut(path) {
  return act(async()=>{await post(path);location.reload();},'Sign out failed','sign-out');
}
api('/session').then(s => s.authenticated ? start() : showLogin()).catch(showLogin);
