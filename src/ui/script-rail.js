// ---- rail ---------------------------------------------------------------------
function attentionRow(n,presentation) {
    const label = n.kind==='map' && n.map.unavailable ? 'Map source problem' : KIND[n.kind] ?? 'Attention', chip = needTone(n), clears = n.kind==='map' && n.map.unavailable ? 'the source problem is fixed' : CLEARS[n.attention?.kind] ?? CLEARS[n.kind] ?? CLEARS_DEFAULT;
    return `<div class="qrow" data-tone="${chip}" role="${presentation==='attention'?'treeitem':'button'}" tabindex="0" data-reading-key="${esc(presentation)}:${esc(n.id)}" data-sel="${esc(n.id)}" aria-selected="${sel === n.id}"><div class="l1"><span class="chip ${chip}">${label}</span><span class="tx">${n.run ? esc(runName(n.run)) + ' · ' : ''}${esc(n.host ? hostLine(n.host) : n.kind === 'host' ? `Local host unreachable · ${plural(n.affected,'run')} affected` : n.kind==='map' ? `${n.map.snapshot?.title ?? n.map.source.path} · ${n.map.unavailable ? 'Source unavailable · frontier unverified' : plural(n.count,'frontier ticket')}` : n.kind === 'github_watch' ? `${watchSubject(n)} · ${watchText(n.watch)}` : n.kind === 'artifact' ? `${attentionText(n.attention)} · ${n.artifact?.title ?? 'PR'}` : n.q ? n.q.text : n.kind === 'blocked' ? openBlocker(n.run) : n.kind === 'uncertain' ? 'Input may have reached the pane; inspect it before acting' : n.kind==='finished' ? 'Agent reports it finished successfully' : n.kind==='reported' ? (n.run.completion_outcome==='failed'?'Agent reports failure':n.run.completion_outcome==='blocked'?'Agent reports a blocker':'Completion outcome needs verification') : n.kind === 'trust' ? 'Claude Code asks to trust the working directory' : n.run.cli + ' needs a decision in its pane')}</span></div><div class="l2">${n.run ? kindTag(n.run) + ' · ' + esc(n.run.cli) + ' · ' : ''}${esc(n.host ? hostLine(n.host) : n.kind === 'host' ? D.session : n.kind==='map' || n.kind==='github_watch' ? proj(n.project_id)?.name ?? '' : n.kind==='artifact' ? (wsOf(n.workstream_id)?.name ?? proj(n.project_id)?.name ?? '') : where(n.run))} · ${ago(n.ms)}${n.attention?.stale?' · <span data-stale>stale, GitHub not confirmed</span>':''}</div><div class="clears">Clears when ${esc(clears)}</div>${n.run?.verification?.focusable?`<button class="b" data-focus="${esc(n.run.id)}" title="Show this agent's pane in Herdr">${n.kind==='trust'||n.kind==='native'?'Open pane':'Focus pane'}</button>`:''}${prUrl(n.artifact)?`<a class="b" href="${esc(prUrl(n.artifact))}" target="_blank" rel="noreferrer">Open on GitHub</a>`:''}${isAcked(n)?'':`<button class="b ack" data-ack-need="${esc(n.id)}" data-ack-version="${ackVersion(n)}" title="Take this out of the attention queue; it stays in its workstream's Needs you">Ack</button>`}</div>`;
}
// The desktop strip has room for two items; the phone home screen is the queue. Same breakpoint as styles.css.
const phoneLayout = matchMedia('(max-width: 760px)');
function workspaceAttention() {
 const N=queue(), shown=phoneLayout.matches&&m==='list'?N:N.slice(0,2);
 document.title=`Drover (${N.length})`;
 $('workspace-attention').innerHTML=`<div class="attention-heading"><strong data-tone="${worstTone(N)}">◉ Needs you · ${N.length}</strong><small>Blocked first, finished last; then priority, then oldest</small><button class="b" data-sel="attention:">Open attention queue</button><button class="b" data-sel="runs:">All agent runs</button></div>${N.length?shown.map(n=>attentionRow(n,'workspace-attention')).join(''):'<div class="attention-empty">Nothing needs your attention.</div>'}${N.length>shown.length?`<div class="attention-more" data-sel="attention:">(${plural(N.length-shown.length,'more item')}, open queue to see full list)</div>`:''}`;
}
function attentionPanel() {
  const A=allNeeds(),all=needs(A),N=all.filter(n=>!isAcked(n)),acked=all.filter(isAcked),hidden=A.filter(n=>!admitted(n)).sort((a,b)=>kindGroup(a)-kindGroup(b)||a.ms-b.ms);
  const group=(name,items)=>{if(!items.length)return '';const key='attention:'+name,open=runGroupOpen(key);return `<button class="b" data-run-group="${esc(key)}" aria-expanded="${open}">${name} (${items.length})</button>${open?items.map(n=>attentionRow(n,'detail-attention')).join(''):''}`;};
  return `<h2 data-tone="${worstTone(N)}">Needs you</h2><p class="muted">${N.length} ${N.length===1?'item':'items'}</p>${N.map(n=>attentionRow(n,'detail-attention')).join('')||'<p class="muted">Nothing needs your attention.</p>'}${group('Acknowledged',acked)}${group('Hidden below next',hidden)}`;
}

const panelGroupPreferences = new Map();
function panelGroupOpen(key, fallback=true) {
 if(panelGroupPreferences.has(key))return panelGroupPreferences.get(key);
 try {const saved=localStorage.getItem('drover.panelGroup:'+key);if(saved==='true'||saved==='false')return saved==='true';}catch{}
 return fallback;
}
function rememberPanelGroup(element) {
 if(!element.matches?.('details[data-panel-group]')||!element.isConnected)return;
 panelGroupPreferences.set(element.dataset.panelGroup,element.open);
 try {localStorage.setItem('drover.panelGroup:'+element.dataset.panelGroup,String(element.open));}catch{}
}
function panelGroup(key,label,count,body,fallback=true,extra='') {return `<details class="panel-group ${extra}" data-panel-group="${esc(key)}" data-reading-key="panel-group:${esc(key)}" ${panelGroupOpen(key,fallback)?'open':''}><summary data-reading-key="panel-group-summary:${esc(key)}">${esc(label)}${count==null?'':`<span class="count">${count}</span>`}</summary>${body}</details>`;}
document.addEventListener('toggle',event=>rememberPanelGroup(event.target),true);
function mapProgress(map) {
 if(!map.snapshot)return null;
 const tickets=[...map.snapshot.tickets].sort((a,b)=>a.number-b.number);
 return {tickets,frontier:tickets.filter(mapTicketFrontier),resolved:tickets.filter(t=>t.status==='resolved').length,total:tickets.length};
}
function mapSummaryText(map) {if(map.archive)return 'Archived · frozen';const progress=mapProgress(map);return progress?`${progress.frontier.length} frontier · ${progress.resolved}/${progress.total} resolved${map.unavailable?' · stale':''}`:`${map.unavailable?'Source unavailable':'Not yet read'} · frontier unverified`;}
function mapRows(maps,presentation) {return maps.map(map=>`<div class="row map" role="treeitem" tabindex="0" data-reading-key="${esc(presentation)}:map:${esc(map.id)}" data-sel="map:${esc(map.id)}" aria-selected="${sel==='map:'+map.id}"><span class="t">◇ ${esc(map.snapshot?.title??map.source.path)}</span><span class="meta" title="${esc(mapSummaryText(map))}">${esc(mapSummaryText(map))}</span></div>`).join('');}
function workstreamMaps(w) {return D.planning.maps.filter(map=>!map.archive&&map.project_id===w.project_id&&map.default_workstream_id===w.id);}

const needMark = (count, tone) => `<span class="need" data-tone="${tone}" title="${count} need you">● ${count}</span>`;
function docRows(w) {
  const rows = (D.artifact_data?.attachments ?? []).filter(a => a.active && a.scope.kind === 'workstream' && a.scope.id === w.id).map(a => ({att: a, art: artifactOf(a.artifact_id)})).filter(x => x.art);
  const row = ({att, art}) => `<div class="row doc" role="treeitem" tabindex="0" data-reading-key="rail-doc:${esc(att.id)}" data-sel="document:${esc(att.id)}" aria-selected="${sel === 'document:' + att.id}"><span class="t" title="${esc(art.title)}">${esc(art.title)}</span></div>`;
  const part = (group, label, items) => items.length ? panelGroup('rail-docs:workstream:' + w.id + ':' + group, label, items.length, items.map(row).join(''), false, 'map-tree') : '';
  return part('doc', 'Docs', rows.filter(x => x.art.group === 'doc')) + part('link', 'Links', rows.filter(x => x.art.group === 'link')) + part('other', 'Other', rows.filter(x => x.art.group !== 'doc' && x.art.group !== 'link'));
}
// Rank: position among the unarchived siblings that share a priority (the overview already lists them in rank order).
// Archived items take no rank; "finished" is a run state, so workstreams have no finished state to exclude.
function rankOf(kind, item) {
  if (item.archive || (kind === 'ws' && scopeIsArchived(item.id))) return null;
  const peers = kind === 'proj' ? D.projects.filter(p => !p.archive && p.priority === item.priority) : D.workstreams.filter(w => !w.archive && w.project_id === item.project_id && w.priority === item.priority);
  const at = peers.findIndex(x => x.id === item.id);
  return at < 0 ? null : { n: at + 1, of: peers.length };
}
function rankCells(kind, item) {
  const r = rankOf(kind, item);
  if (!r) return { num: '', ctl: '', attrs: '' };
  const btn = (dir, glyph, key, disabled) => `<button type="button" tabindex="-1" data-rank-move="${dir}" aria-label="Move ${esc(item.name)} ${dir}, rank ${r.n} of ${r.of} in ${esc(item.priority)} (${key})" title="Move ${dir} (${key})" ${disabled ? 'disabled' : ''}><span aria-hidden="true">${glyph}</span><kbd aria-hidden="true">${key}</kbd></button>`;
  return { num: `<span class="rank" aria-hidden="true" title="Rank ${r.n} of ${r.of} in ${esc(item.priority)}">${r.n}</span>`, ctl: `<span class="rank-ctl" role="group" aria-label="Rank">${btn('up', '▲', '[', r.n === 1)}${btn('down', '▼', ']', r.n === r.of)}</span>`, attrs: ` data-rank-kind="${kind}" aria-keyshortcuts="[ ]" aria-description="Rank ${r.n} of ${r.of} in ${esc(item.priority)}"` };
}
let rankBusy = false;
async function moveRank(kind, id, dir, viaButton) {
  const read = () => kind === 'proj' ? proj(id) : wsOf(id), item = read(), r = item && rankOf(kind, item);
  if (!r || rankBusy || (dir === 'up' ? r.n === 1 : r.n === r.of)) return;
  rankBusy = true;
  const rowSel = `#rail .desktop-tree [data-sel="${kind}:${CSS.escape(id)}"]`;
  let ok = false;
  try { ok = await act(() => post(`/${kind === 'proj' ? 'projects' : 'workstreams'}/${encodeURIComponent(id)}/move`, { direction: dir }), 'Move refused'); }
  finally { rankBusy = false; }
  const row = document.querySelector(rowSel), target = (viaButton && row?.querySelector(`[data-rank-move="${dir}"]:not(:disabled)`)) || row;
  if (target && (viaButton || document.activeElement === document.body)) target.focus({ preventScroll: true });
  row?.scrollIntoView({ block: 'nearest' });
  // Read the item again: the refresh may have changed its rank, or removed it. Say "moved" only if the rank changed.
  const fresh = ok && read(), now = fresh && rankOf(kind, fresh);
  if (now && now.n !== r.n) showQueueToast(`${fresh.name} moved ${dir} · rank ${now.n} of ${now.of} in ${fresh.priority}`);
}
function rail() {
  const f = (drafts.filter || '').toLowerCase(), hit = (s) => !f || s.toLowerCase().includes(f), A = allNeeds(), N = queue(A), NC = needCounts(N), HC = needCounts(A.filter(n => !admitted(n))), wsNeeds = (w) => NC[w] || 0, wsTone = id => worstTone(N.filter(n => (n.run?.workstream_id ?? n.workstream_id) === id));
  const matchesWorkstream = w => (!scopeIsArchived(w.id)||drafts.includeArchived) && (hit(w.name) || hit(w.slug ?? '') || hit(proj(w.project_id)?.name ?? '') || hit(proj(w.project_id)?.slug ?? '') || runsOf(w.id).some(r => (!r.archived_ms || drafts.includeArchived) && (hit(runName(r)) || hit(r.id))));
  let h = `<div class="filter"><input data-key="filter" placeholder="Filter…  ( / )" aria-label="Filter" id="filter"><label><input type="checkbox" data-include-archived ${drafts.includeArchived?'checked':''}> Include archived (${D.runs.filter(r=>r.archived_ms).length+D.projects.filter(p=>p.archive).length+D.workstreams.filter(w=>w.archive).length})</label></div>`;
  h += `<div class="row" role="treeitem" tabindex="0" data-reading-key="navigation:runs" data-sel="runs:"><span class="t">All agent runs</span>${runPage?.scope===''?`<span class="meta">${runPage.unfiltered_total}</span>`:''}</div>`;
  h += `<div class="row" role="treeitem" tabindex="0" data-reading-key="navigation:outcomes" data-sel="outcomes:" aria-selected="${sel === 'outcomes:'}"><span class="t">Outcomes</span></div>`;
  h += `<div class="sec"><span>Hosts</span><span>${D.hosts.length}</span></div>`;
  for (const x of D.hosts) h += `<div class="row host" role="treeitem" tabindex="0" data-reading-key="host:${esc(x.id)}" data-sel="host:${esc(x.id)}" aria-selected="${sel === 'host:' + x.id}"><span class="dot ${x.state === 'connected' ? 'running' : x.state === 'connecting' ? 'launching' : 'failed'}"></span><span class="t">${esc(x.id)}</span><span class="meta">${esc(HSTATE[x.state] ?? x.state)}</span></div>`;
  h += `<div class="desktop-tree"><div class="sec"><span>Projects</span><span>${D.workstreams.length} workstreams</span></div>`;
  if (!D.projects.length) h += `<div class="row muted">No projects yet.</div>`;
  const projectBlock = p => {
    let h = '';
    const wss = D.workstreams.filter(w => w.project_id === p.id && matchesWorkstream(w)).sort(byPriority);
    const maps = D.planning.maps.filter(x=>x.project_id===p.id && (!x.archive||drafts.includeArchived) && (hit(x.snapshot?.title ?? x.source.path) || hit(p.name) || hit(p.slug ?? '')));
    if (f && !hit(p.name) && !hit(p.slug ?? '') && !wss.length && !maps.length) return '';
    const isOpen = open.has(p.id) || !!f, nn = wss.reduce((a, w) => a + wsNeeds(w.id), 0) + N.filter(n=>needInProject(n,p.id) && !n.workstream_id && !n.run).length;
    const pr = rankCells('proj', p);
    h += `<div class="row proj" role="treeitem" tabindex="0" data-reading-key="desktop:project:${esc(p.id)}" data-sel="proj:${esc(p.id)}"${pr.attrs} aria-expanded="${isOpen}" aria-selected="${sel === 'proj:' + p.id}">${pr.num}<span class="caret" aria-hidden="true" data-tog="${esc(p.id)}">${isOpen ? '▼' : '▶'}</span><span class="t">${esc(p.name)}${p.archive?' · Archived':''}</span>${nn ? needMark(nn, worstTone(N.filter(n=>needInProject(n,p.id)||wss.some(w=>(n.run?.workstream_id??n.workstream_id)===w.id)))) : ''}<span class="meta">${plural(wss.length,'workstream')}</span>${pr.ctl}</div>`;
    if (!isOpen) return h;
    const projectMaps=maps.filter(map=>!wss.some(w=>w.id===map.default_workstream_id));
    if(projectMaps.length)h+=panelGroup('map-tree:project:'+p.id,'Project maps',projectMaps.length,'<small class="muted">Unassigned or workstream not shown</small>'+mapRows(projectMaps,'desktop'),false,'map-tree');
    for (const w of wss) {
      const rs = runsOf(w.id), nw = wsNeeds(w.id), wo = open.has(w.id) || !!f;
      const wr = rankCells('ws', w);
      h += `<div class="row ws" role="treeitem" tabindex="0" data-reading-key="desktop:workstream:${esc(w.id)}" data-sel="ws:${esc(w.id)}"${wr.attrs} aria-expanded="${wo}" aria-selected="${sel === 'ws:' + w.id}">${wr.num}<span class="caret" aria-hidden="true" data-tog="${esc(w.id)}">${rs.length ? (wo ? '▼' : '▶') : ''}</span><span class="t">${esc(w.name)}${w.archive?' · Archived':''}</span><span class="meta">${esc(w.priority)}${HC[w.id] ? ` · ${HC[w.id]} hidden` : ''}</span>${nw ? needMark(nw, wsTone(w.id)) : ''}<span class="meta">${rs.length ? rs.length + (rs.length === 1 ? ' run' : ' runs') : ''}</span>${wr.ctl}</div>`;
      const boundMaps=maps.filter(map=>map.default_workstream_id===w.id);
      if (wo) h += runGroups(rs,'rail:'+w.id,r=>`<div class="row run" role="treeitem" tabindex="0" data-reading-key="desktop:run:${esc(r.id)}" data-sel="run:${esc(r.id)}" aria-selected="${sel==='run:'+r.id}"><span class="dot ${dotOf(r)}"></span><span class="t">${esc(runName(r))}${r.archived_ms?' · Archived':''}</span>${kindTag(r)}${waitChip(r)}<span class="meta">${esc(r.cli)} · ${esc(STATUS(r))}</span>${r.archived_ms?`<button class="b" data-restore-run="${esc(r.id)}" ${scopeIsArchived(r.workstream_id)?'disabled title="Restore the parent project/workstream first"':''}>Restore</button>`:''}</div>`,!!drafts.includeArchived);
      if(boundMaps.length)h+=panelGroup('map-tree:workstream:'+w.id,'Maps',boundMaps.length,mapRows(boundMaps,'desktop'),false,'map-tree');
      h += docRows(w);
    }
    return h;
  };
  const shown = D.projects.filter(p=>!p.archive||drafts.includeArchived).map(p => [p, projectBlock(p)]).filter(([, block]) => block);
  for (const bucket of PRIORITIES) {
    const inBucket = shown.filter(([p]) => p.priority === bucket);
    if (inBucket.length) h += `<div class="bucket" role="presentation" data-bucket="${bucket}">${bucket}</div>` + inBucket.map(([, block]) => block).join('');
  }
  h += '</div>';
  h += `<div class="phone-workstreams"><div class="sec">Workstreams · priority order</div>${[...D.workstreams].filter(matchesWorkstream).sort(byPriority).map(w=>`<div class="row ws phone-workstream" role="treeitem" tabindex="0" data-reading-key="phone:workstream:${esc(w.id)}" data-sel="ws:${esc(w.id)}" aria-selected="${sel==='ws:'+w.id}"><span class="t">${esc(w.name)}${w.archive?' · Archived':''}<small class="muted"> · ${esc(proj(w.project_id)?.name)}</small></span><span class="meta">${esc(w.priority)}${HC[w.id] ? ` · ${HC[w.id]} hidden` : ''}</span>${NC[w.id] ? needMark(NC[w.id], wsTone(w.id)) : ''}</div>`).join('')}<div class="sec">Projects</div>${D.projects.filter(p=>(!p.archive||drafts.includeArchived)&&(hit(p.name)||hit(p.slug ?? '')||D.workstreams.some(w=>w.project_id===p.id&&matchesWorkstream(w)))).map(p=>`<div class="row proj" role="treeitem" tabindex="0" data-reading-key="phone:project:${esc(p.id)}" data-sel="proj:${esc(p.id)}">${esc(p.name)}${p.archive?' · Archived':''}</div>`).join('')}</div>`;
  h += `<div class="addp"><button class="b" type="button" data-add-project aria-expanded="${addingProject}" aria-controls="project-form">+ Project</button><button class="b" type="button" data-reading-key="navigation:new-project" data-open-wizard>New project wizard</button></div>`;
  h += `<form class="newproj" id="project-form" ${addingProject ? '' : 'hidden'}><input id="project-name" data-key="project-name" placeholder="New project name" required aria-label="New project name"><input data-key="project-slug" placeholder="Slug (optional)" aria-label="New project slug" maxlength="40" pattern="[a-z0-9]+(-[a-z0-9]+)*"><button class="b">Create project</button></form>`;
  h += `<p class="muted">${runPage?.runs.length??0} of ${runPage?.total??0} retained runs in this view loaded.</p>${runPage?.next_cursor ? '<button class="b" data-load-more-runs>Load older runs</button><p class="muted">Load older runs to include more history in lists and filtering. Needs you includes older actionable runs automatically.</p>' : ''}`;
  $('rail').innerHTML = h;
  if (focusAddProject) { focusAddProject = false; const at = document.activeElement; if (!at || at === document.body || $('rail').contains(at)) $('rail').querySelector('[data-add-project]')?.focus({preventScroll:true}); }
}

