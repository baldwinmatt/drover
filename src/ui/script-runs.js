// ---- all agent runs -----------------------------------------------------------
// Sort, selection and bulk archive live in these globals, so a background refresh redraws them unchanged.
let runSort=null, runBulk=null, runCandidates=null, runMatching=null;
const runSelection=new Set();
// Counts selection changes, so a reply about an earlier selection is dropped.
let runSelectionVersion=0;
// Under the hub's limit of 200, so one request stays well inside its call deadline.
const BULK_CHUNK=50;
// While a summary awaits an answer the selection is frozen: the summary is what gets archived.
const selectionFrozen=()=>runBulk?.step==='busy'||runBulk?.step==='review';
const RUN_COLUMNS=[['name','Agent run','18%'],['project','Project','13%'],['workstream','Workstream','15%'],['state','State','13%'],['report','Latest report','30%'],['cli','CLI','8%']];
const runSearch=()=>(drafts.filter||'').trim();
// First click: A to Z, or the newest report. Second: reversed. Third: newest runs first again.
function cycleRunSort(column) {
  const firstDescending=column==='report';
  if(runSort?.column!==column) runSort={column,descending:firstDescending};
  else runSort=runSort.descending===firstDescending?{column,descending:!firstDescending}:null;
  render();
  return refresh(true);
}
const listedRuns=()=>runPage.runs.filter(r=>drafts.includeArchived||(!r.archived_ms&&!scopeIsArchived(r.workstream_id)));
const selectableIds=()=>listedRuns().filter(r=>!r.archived_ms).map(r=>r.id);
async function archivableIds() {
  const search=runSearch(),query=new URLSearchParams(search?{search}:{});
  return {search,ids:(await api('/run-archive/candidates?'+query)).run_ids};
}
// Draws a changed selection and returns its version.
function selectionChanged() {runMatching=null;render();return ++runSelectionVersion;}
async function selectShownRuns(selected) {
  for(const id of selectableIds()) if(selected) runSelection.add(id); else runSelection.delete(id);
  runCandidates=null;
  const version=selectionChanged();
  if(!selected) return;
  try {
    const candidates=await archivableIds();
    if(version!==runSelectionVersion) return;
    runCandidates=candidates;render();
  } catch(error) {banner('Could not count the matching runs: '+error.message);}
}
// The matching runs are fixed at this click; runs that start matching later are not added.
async function selectMatchingRuns() {
  const version=runSelectionVersion;
  try {
    const matching=await archivableIds();
    if(version!==runSelectionVersion||matching.search!==runSearch()||selectionFrozen()) return;
    for(const id of matching.ids) runSelection.add(id);
    runSelectionVersion++;runMatching=matching;render();
  } catch(error) {banner('Could not select the matching runs: '+error.message);}
}
function toggleRunSelection(id,selected) {
  if(selected) runSelection.add(id); else runSelection.delete(id);
  selectionChanged();
}
function clearRunSelection() {runSelection.clear();selectionChanged();}

const chunked=items=>Array.from({length:Math.ceil(items.length/BULK_CHUNK)},(_,i)=>items.slice(i*BULK_CHUNK,(i+1)*BULK_CHUNK));
// No action key: the next step's button must work while this step's refresh is still running. The busy step blocks re-entry.
function previewRunArchive() {
  if(selectionFrozen()) return;
  const ids=[...runSelection];
  return act(async()=>{
    runBulk={step:'busy',message:`Checking ${plural(ids.length,'run')}…`};render();
    try {
      const previews=[];
      for(const run_ids of chunked(ids)) previews.push(...(await api('/run-archive/preview',{method:'POST',body:JSON.stringify({run_ids}),unrecorded:true})).runs);
      runBulk={step:'review',previews,done:[],reasked:false};
    } catch(error) {runBulk=null;throw error;}
    finally {render();}
  },'Archive refused');
}
const notArchived=(run,error)=>({run_id:run.run_id,run_name:run.run_name,outcome:'failed',error});
function confirmRunArchive() {
  if(runBulk?.step!=='review') return;
  const {previews,done}=runBulk,ready=previews.filter(p=>!p.problem);
  return act(async()=>{
    runBulk={step:'busy',message:`Archiving ${plural(ready.length,'run')}…`};render();
    const results=previews.filter(p=>p.problem).map(p=>notArchived(p,p.problem));
    const batches=chunked(ready);
    for(const [index,batch] of batches.entries()) {
      try {
        const runs=batch.map(p=>({run_id:p.run_id,acknowledged:p.warnings.map(w=>w.key)}));
        results.push(...(await post('/run-archive',{runs})).results);
      } catch(error) {
        const unsent=error.definitive||error.mutationOutcome==='not_sent';
        results.push(...batch.map(p=>notArchived(p,unsent?error.message:'Outcome unknown; check this run before trying again. '+error.message)));
        results.push(...batches.slice(index+1).flat().map(p=>notArchived(p,'Not sent, after the failure above.')));
        break;
      }
    }
    for(const r of results) if(r.outcome==='archived') runSelection.delete(r.run_id);
    const changed=results.filter(r=>r.outcome==='changed'),settled=[...done,...results.filter(r=>r.outcome!=='changed')];
    runMatching=null;
    runBulk=changed.length?{step:'review',previews:changed,done:settled,reasked:true}:{step:'done',done:settled};
    render();
  },'Archive refused');
}
// Closing a summary of changed warnings leaves those runs unarchived, and the result says so.
function closeRunArchive() {
  if(runBulk?.step==='review'&&runBulk.reasked) runBulk={step:'done',done:[...runBulk.done,...runBulk.previews.map(p=>notArchived(p,'Its warnings changed and you did not confirm them.'))]};
  else runBulk=null;
  render();
}

const bulkRunLink=r=>lnk('run:'+r.run_id,r.run_name);
const resultList=(title,results,line)=>results.length?`<h4>${title} (${results.length})</h4><ul>${results.map(r=>`<li data-bulk-run="${esc(r.run_id)}">${line(r)}</li>`).join('')}</ul>`:'';
function bulkResults(done) {
  return resultList('Archived',done.filter(r=>r.outcome==='archived'),bulkRunLink)+resultList('Not archived',done.filter(r=>r.outcome!=='archived'),r=>`${bulkRunLink(r)} · ${esc(r.error)}`);
}
function bulkPanel() {
  if(!runBulk) return '';
  if(runBulk.step==='busy') return `<div class="card" role="status" data-bulk-archive>${esc(runBulk.message)}</div>`;
  if(runBulk.step==='done') return `<div class="card" role="status" data-bulk-archive><h3>Bulk archive result</h3>${bulkResults(runBulk.done)}<button class="b" data-bulk-close>Dismiss</button></div>`;
  const {previews,done,reasked}=runBulk,ready=previews.filter(p=>!p.problem),warned=ready.filter(p=>p.warnings.length),clean=ready.filter(p=>!p.warnings.length);
  const heading=reasked?`Warnings changed for ${plural(previews.length,'run')}. Confirm again`:`Archive ${plural(ready.length,'run')}?`;
  return `<div class="card urgent" data-bulk-archive role="region" aria-label="Confirm bulk archive"><h3>${heading}</h3>${bulkResults(done)}<p>Archive changes Drover's records only: it sends no input to and closes no pane, and it never edits a map or releases a ticket.</p>`
    +(warned.length?'<p>Confirm what each run leaves behind:</p>'+warned.map(p=>`<div data-bulk-warnings="${esc(p.run_id)}"><h4>${bulkRunLink(p)}</h4><ul>${p.warnings.map(w=>`<li data-warning="${esc(w.code)}">${esc(w.detail)}</li>`).join('')}</ul></div>`).join(''):'')
    +resultList('No warnings',clean,bulkRunLink)
    +resultList('Cannot be archived',previews.filter(p=>p.problem),p=>`${bulkRunLink(p)} · ${esc(p.problem)}`)
    +`<button class="b primary" data-bulk-confirm ${ready.length?'':'disabled'}>Archive ${plural(ready.length,'run')}</button> <button class="b" data-bulk-close>Cancel</button></div>`;
}
function selectionBar(rows) {
  const selected=runSelection.size;
  if(!selected) return '<div class="run-selection muted">Select runs to archive them. The header box selects the shown runs only.</div>';
  const shownIds=new Set(rows.map(r=>r.id)),hidden=[...runSelection].filter(id=>!shownIds.has(id)).length;
  const selectable=selectableIds(),allShown=selectable.length&&selectable.every(id=>runSelection.has(id));
  const matching=runMatching?.search===runSearch()&&runMatching.ids.every(id=>runSelection.has(id))?runMatching.ids.length:null;
  const candidates=runCandidates?.search===runSearch()?runCandidates.ids.length:0;
  const frozen=selectionFrozen()?'disabled title="Confirm or cancel the summary first"':'';
  let meaning='';
  if(matching!==null) meaning=` All ${matching} matching unarchived runs are selected, as of when you chose them.`;
  else if(allShown) meaning=` All ${plural(selectable.length,'shown run')} selected.${candidates>selectable.length?` <button class="b" data-select-matching ${frozen}>Select all ${candidates} matching runs</button>`:''}`;
  return `<div class="run-selection" role="status"><strong>${selected} selected${hidden?` (${hidden} not shown)`:''}.</strong>${meaning} <button class="b" data-bulk-preview ${frozen}>Archive selected…</button> <button class="b" data-clear-selection ${frozen}>Clear selection</button></div>`;
}
function runColumnHeader([column,label]) {
  const sorted=runSort?.column===column;
  return `<th${sorted?` aria-sort="${runSort.descending?'descending':'ascending'}"`:''}><button class="sort-header" data-sort-runs="${column}" data-reading-key="all-runs-sort:${column}">${label}</button></th>`;
}
function runTableRow(r) {
  const w=wsOf(r.workstream_id),p=w&&proj(w.project_id);
  const box=`<input type="checkbox" data-select-run="${esc(r.id)}" data-reading-key="all-runs:${esc(r.id)}:select" aria-label="Select ${esc(runName(r))}" ${runSelection.has(r.id)&&!r.archived_ms?'checked':''} ${r.archived_ms?'disabled title="Already archived"':selectionFrozen()?'disabled title="Confirm or cancel the summary first"':''}>`;
  return `<tr data-run="${esc(r.id)}" data-reading-key="all-runs:${esc(r.id)}"><td>${box}</td><th scope="row"><span class="table-name table-label">${lnk('run:'+r.id,runName(r),'all-runs:'+r.id+':run')}</span><small>${kindTag(r)}</small></th><td><span class="table-label" title="${esc(p?.name??w?.project_id??'')}">${p?lnk('proj:'+p.id,p.name,'all-runs:'+r.id+':project'):'Project unavailable'}</span></td><td><span class="table-label" title="${esc(w?.name??r.workstream_id)}">${w?lnk('ws:'+w.id,w.name,'all-runs:'+r.id+':workstream'):'Workstream unavailable'}</span></td><td><span class="run-state ${r.exited_ms?'exited':dotOf(r)}">${esc(STATUS(r))}</span>${r.archived_ms?'<small>Archived</small>':''}</td><td><span class="table-label muted" title="${esc(r.reported_status||r.detail)}">${esc(r.reported_status||r.detail)}</span><small data-verification="${esc(r.verification.state)}">${esc(r.verification.state)}</small></td><td class="mono">${esc(r.cli)}</td></tr>`;
}
function allRunsPanel() {
  if(runPage?.scope!==''||runPage.search!==runSearch()) return '<h2>All agent runs</h2><p role="status">Loading the global run list…</p>';
  const rows=listedRuns(),more=runSort?'more':'older',kind=runPage.unarchived?'unarchived':'retained';
  return `<h2>All agent runs</h2><p class="muted">${rows.length} shown · ${runPage.runs.length} of ${runPage.total} ${kind} runs loaded${runPage.next_cursor?` · load ${more} runs for more history`:''}</p>${bulkPanel()}${selectionBar(rows)}<div class="all-runs-scroll" data-reading-key="all-runs-scroll" role="region" aria-label="Agent runs with project and workstream context" tabindex="0"><table class="all-runs-table"><colgroup><col style="width:3%">${RUN_COLUMNS.map(c=>`<col style="width:${c[2]}">`).join('')}</colgroup><thead><tr><th><input type="checkbox" data-select-shown data-reading-key="all-runs-select-shown" aria-label="Select all shown runs" title="Select all shown runs"></th>${RUN_COLUMNS.map(runColumnHeader).join('')}</tr></thead><tbody>${rows.map(runTableRow).join('')||'<tr><td colspan="7">No matching runs in the loaded view.</td></tr>'}</tbody></table></div>${runPage.next_cursor?`<button class="b" data-load-more-runs>Load ${more} runs</button>`:''}`;
}
// `indeterminate` has no HTML attribute, so it is set after each redraw.
function syncRunSelection() {
  const box=document.querySelector('[data-select-shown]');
  if(!box) return;
  const ids=selectableIds(),count=ids.filter(id=>runSelection.has(id)).length;
  box.disabled=!ids.length||selectionFrozen();
  box.checked=!!count&&count===ids.length;
  box.indeterminate=!!count&&count<ids.length;
}
