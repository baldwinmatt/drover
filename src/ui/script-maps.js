function decisionTicketNumbers(mapId) {
 try {const prefix=decisionPendingPrefix+mapId+':';return [...new Set(Object.keys(localStorage).filter(k=>k.startsWith(prefix)).map(k=>Number(k.slice(prefix.length).split(':')[0])).filter(n=>Number.isSafeInteger(n)&&n>0))];}catch{return [];}
}
// Frontier includes direct owner decisions, which are dispatchable too. A decision stays pending while a linked Drover run holds the claim.
function mapTicketFrontier(t) {return t.status==='open'&&t.claim==null&&(t.reason==null||t.reason==='needs owner decision');}
function mapTicketDecisionPending(t) {return !!t.owner_decision&&(mapTicketFrontier(t)||(t.drover_claim&&t.status==='claimed'&&t.claim!=null&&t.reason==='claimed'));}
function mapTicketGroup(t) {return t.status==='resolved'?'resolved':t.status==='claimed'||t.claim!=null?'claimed':mapTicketFrontier(t)?'frontier':'blocked';}
const mapGroupPreferences=new Map();
function mapGroupKey(map,group) {return 'drover.mapGroup:'+map+':'+group;}
function mapGroupOpen(map,group) {
 const key=mapGroupKey(map,group);
 if(mapGroupPreferences.has(key))return mapGroupPreferences.get(key);
 try {const saved=localStorage.getItem(key);if(saved==='true'||saved==='false')return saved==='true';}catch{}
 return group==='frontier';
}
function rememberMapGroup(element) {
 if(!element.matches?.('details[data-map-group]')||!element.isConnected)return;
 const key=mapGroupKey(element.dataset.mapId,element.dataset.mapGroup);
 mapGroupPreferences.set(key,element.open);
 try {localStorage.setItem(key,String(element.open));}catch{}
}
document.addEventListener('toggle',event=>rememberMapGroup(event.target),true);
// Dependency graph: columns are layers of the map's own blocking edges (`blockers`). Positions are computed, not measured, so a refresh redraws the same picture. Layering and cycle detection are Kahn's algorithm, linear in tickets plus edges.
const GRAPH={W:216,H:100,GATE_H:34,COL:64,ROW:14,PAD:8};
function mapGraphModel(allTickets,nodeHeight=GRAPH.H) {
 const seen=new Set(),duplicates=[],tickets=[];
 for(const t of allTickets){if(seen.has(t.number)){if(!duplicates.includes(t.number))duplicates.push(t.number);}else{seen.add(t.number);tickets.push(t);}}
 const missing=[...new Set(tickets.flatMap(t=>t.blockers).filter(n=>!seen.has(n)))].sort((a,b)=>a-b);
 const nodes=[...missing.map(n=>({number:n,missing:true,blockers:[]})),...tickets];
 const deps=new Map(nodes.map(t=>[t.number,[...new Set(t.blockers)]])),dependents=new Map(nodes.map(t=>[t.number,[]]));
 for(const [n,d] of deps)for(const b of d)dependents.get(b).push(n);
 const layer=new Map(),indeg=new Map([...deps].map(([n,d])=>[n,d.length])),queue=nodes.filter(t=>!deps.get(t.number).length).map(t=>t.number);
 for(const n of queue)layer.set(n,0);
 for(let i=0;i<queue.length;i++){const n=queue[i];for(const m of dependents.get(n)){layer.set(m,Math.max(layer.get(m)??0,layer.get(n)+1));if(indeg.set(m,indeg.get(m)-1).get(m)===0)queue.push(m);}}
 // Left over: a cycle, or tickets below one. Peel the tickets with no dependents left to name the cycle itself.
 const done=new Set(queue),left=new Set(nodes.map(t=>t.number).filter(n=>!done.has(n))),cyclic=new Set(left),out=new Map();
 for(const n of left)layer.delete(n);
 for(const n of left)out.set(n,dependents.get(n).filter(m=>left.has(m)).length);
 const peel=[...left].filter(n=>out.get(n)===0);
 for(let i=0;i<peel.length;i++){const n=peel[i];cyclic.delete(n);for(const b of deps.get(n)){if(left.has(b)&&out.set(b,out.get(b)-1).get(b)===0)peel.push(b);}}
 if(cyclic.size){
  // All cycle members share a column after their already-placed blockers; what hangs below keeps its own depth.
  let column=0;for(const n of cyclic)for(const b of deps.get(n))if(done.has(b))column=Math.max(column,layer.get(b)+1);
  for(const n of cyclic)layer.set(n,column);
  const wait=new Map();for(const n of left)if(!cyclic.has(n))wait.set(n,deps.get(n).filter(b=>!(done.has(b)||cyclic.has(b))).length);
  const below=[...left].filter(n=>!cyclic.has(n)&&wait.get(n)===0);
  for(const n of below)layer.set(n,Math.max(...deps.get(n).map(b=>layer.get(b)))+1);
  for(let i=0;i<below.length;i++){const n=below[i];for(const m of dependents.get(n)){if(cyclic.has(m)||!wait.has(m))continue;if(wait.set(m,wait.get(m)-1).get(m)===0){layer.set(m,Math.max(...deps.get(m).map(b=>layer.get(b)))+1);below.push(m);}}}
 }
 const rows=new Map(),placed=nodes.sort((a,b)=>layer.get(a.number)-layer.get(b.number)||a.number-b.number).map(t=>{
  const l=layer.get(t.number),row=rows.get(l)??0;rows.set(l,row+1);
  return {t,layer:l,x:GRAPH.PAD+l*(GRAPH.W+GRAPH.COL),y:GRAPH.PAD+row*(nodeHeight+GRAPH.ROW)};
 });
 const at=new Map(placed.map(p=>[p.t.number,p])),columns=Math.max(0,...layer.values())+1,tallest=Math.max(1,...rows.values());
 const edges=placed.flatMap(p=>deps.get(p.t.number).filter(b=>b!==p.t.number).map(b=>({from:at.get(b),to:p,cycle:cyclic.has(b)&&cyclic.has(p.t.number)})));
 return {nodes:placed,edges,missing,duplicates:duplicates.sort((a,b)=>a-b),cycle:[...cyclic].sort((a,b)=>a-b),belowCycle:new Set([...left].filter(n=>!cyclic.has(n))),
  width:GRAPH.PAD*2+columns*GRAPH.W+(columns-1)*GRAPH.COL,height:GRAPH.PAD*2+tallest*nodeHeight+(tallest-1)*GRAPH.ROW};
}
// Every state has an icon and a text label as well as a tone; the tone is never the only signal. In progress needs a linked run that is live by the record the page already has: running or launching, not exited or archived, and verified against Herdr (`verification.state`). A claim without that reads as its own warning state.
function mapGraphRunLive(run) {return (run.status==='running'||run.status==='launching')&&!run.exited_ms&&!run.archived_ms&&run.verification?.state==='verified';}
function mapGraphState(t,run,belowCycle) {
 if(t.missing)return {key:'missing',icon:'?',label:'Missing ticket',tone:'bad'};
 if(t.status==='resolved')return {key:'done',icon:'✓',label:'Done',tone:'ok'};
 if(t.status==='claimed'||t.claim!=null) {
  if(run&&mapGraphRunLive(run))return {key:'in-progress',icon:'▶',label:'In progress · '+STATUS(run),tone:'info'};
  if(run) {
   const ended=run.status==='failed'||run.exited_ms||run.archived_ms||['gone','reused'].includes(run.verification?.state);
   return ended?{key:'run-ended',icon:'■',label:'Claimed, run ended',tone:'warn'}:{key:'run-unverified',icon:'◌',label:'Claimed, run not verified',tone:'warn'};
  }
  return t.drover_claim?{key:'run-missing',icon:'⚠',label:'Claimed, run not found',tone:'warn'}:{key:'external',icon:'⚑',label:'Claimed outside Drover',tone:'muted'};
 }
 if(mapTicketFrontier(t))return t.owner_decision?{key:'decision',icon:'◆',label:'Needs your decision',tone:'warn'}:{key:'ready',icon:'●',label:'Ready',tone:'ok'};
 if(t.blockers.some(n=>n!==t.number))return {key:'waiting',icon:'⏸',label:belowCycle?.has(t.number)?'Waiting · behind a cycle':'Waiting',tone:'muted'};
 return {key:'problem',icon:'⚠',label:t.reason??'Problem',tone:'bad'};
}
// Review counts per ticket, from GET /api/maps/:id/gates. Read again when a linked run reports a new gate or the page is entered.
const GATE_LABEL={review:'In review',fix:'Fixing',pass:'Passed',pass_with_minors:'Passed with minors',blocked:'Blocked'};
let mapGatesView={mapId:null,key:null,gates:null,error:null};
async function refreshMapGates(mapId) {
 const key=JSON.stringify(D.runs.filter(r=>r.ticket_gate&&(r.source??r.source_preview?.source)?.map_id===mapId).map(r=>[r.id,r.ticket_gate]));
 if(mapGatesView.mapId===mapId&&mapGatesView.key===key)return;
 const view=mapGatesView={mapId,key,gates:mapGatesView.mapId===mapId?mapGatesView.gates:null,error:null};
 // Redraw only for a visible change: a needless redraw replaces the controls under the owner's pointer.
 const shown=()=>JSON.stringify([view.gates?.tickets??[],view.gates?.message,view.error]),before=shown();
 try {view.gates=(await api('/maps/'+encodeURIComponent(mapId)+'/gates')).gates;}
 catch(err) {if(err.message==='not authenticated'){view.key=null;return;}view.error='Review counts could not be loaded.';view.gates=null;}
 if(mapGatesView===view&&shown()!==before)render();
}
function mapGate(mapId,number) {
 const gates=mapGatesView.mapId===mapId?mapGatesView.gates:null,counts=gates?.tickets.find(t=>t.ticket===number);
 if(!counts)return undefined;
 const marker=counts.incomplete||gates.status==='incomplete'?' · incomplete':'';
 return {gate:GATE_LABEL[counts.latest]+marker,counts:`${plural(counts.reviews,'review')} · ${plural(counts.issues_found,'issue')} · ${counts.passes} ${counts.passes===1?'pass':'passes'}`};
}
function mapGateNote() {
 const view=mapGatesView,note=view.error??(view.gates&&view.gates.status!=='ready'?view.gates.message:null);
 return note?`<p class="muted" data-gate-note>${esc(note)}</p>`:'';
}
// One node of the graph is a Tab stop; the arrow keys, Home and End move between nodes (see script-events.js).
let graphTabStop=null;
function mapGraph(map,tickets) {
 if(!tickets.length)return '';
 const nodeHeight=GRAPH.H+(tickets.some(t=>mapGate(map.id,t.number))?GRAPH.GATE_H:0);
 const model=mapGraphModel(tickets,nodeHeight),nn=n=>String(n).padStart(2,'0'),resolved=new Set(model.nodes.filter(p=>p.t.status==='resolved').map(p=>p.t.number)),tabStop=model.nodes.some(p=>p.t.number===graphTabStop)?graphTabStop:model.nodes[0].t.number;
 const byTicket=new Map();
 for(const r of D.runs){const s=r.source??r.source_preview?.source;if(s?.kind==='map'&&s.map_id===map.id){const l=byTicket.get(s.ticket);if(l)l.push(r);else byTicket.set(s.ticket,[r]);}}
 const holder=t=>{const runs=byTicket.get(t.number)??[];return (t.claim!=null?runs.find(r=>r.source_request_id===t.claim):null)??(t.status==='claimed'||t.claim!=null?null:runs[runs.length-1])??null;};
 let h=`<section data-map-graph="${esc(map.id)}"><h3>Dependency graph</h3>`;
 if(model.duplicates.length)h+=`<p class="perr" data-graph-problem="duplicate">Duplicate ticket number${model.duplicates.length===1?'':'s'}: ${model.duplicates.map(nn).join(', ')}. Each is shown once.</p>`;
 if(model.missing.length)h+=`<p class="perr" data-graph-problem="missing">Missing blocker${model.missing.length===1?'':'s'}: ${model.missing.map(nn).join(', ')} ${model.missing.length===1?'is':'are'} named as a blocker but not in this map.</p>`;
 if(model.cycle.length)h+=`<p class="perr" data-graph-problem="cycle">Dependency cycle: ticket${model.cycle.length===1?'':'s'} ${model.cycle.map(nn).join(', ')} ${model.cycle.length===1?'blocks itself':'block each other'}, so ${model.cycle.length===1?'it':'none of them'} can start until the map is fixed.</p>`;
 h+=`<div class="map-graph-scroll" data-reading-key="map-graph-scroll:${esc(map.id)}" role="region" tabindex="0" aria-label="Ticket dependency graph, ${model.nodes.filter(p=>!p.t.missing).length} tickets"><div class="map-graph" role="group" aria-label="Tickets and their blockers" style="width:${model.width}px;height:${model.height}px"><svg class="map-graph-edges" width="${model.width}" height="${model.height}" aria-hidden="true" focusable="false">`;
 for(const e of model.edges){const x1=e.from.x+GRAPH.W,y1=e.from.y+nodeHeight/2,x2=e.to.x,y2=e.to.y+nodeHeight/2,dx=Math.max(24,Math.abs(x2-x1)/2);h+=`<path data-graph-edge="${e.from.t.number}-${e.to.t.number}" class="${e.cycle?'cycle':resolved.has(e.from.t.number)?'met':'open'}" d="M${x1} ${y1} C${x1+dx} ${y1} ${x2-dx} ${y2} ${x2} ${y2}"/>`;}
 h+='</svg>';
 for(const p of model.nodes){
  const t=p.t,run=t.missing?null:holder(t),st=mapGraphState(t,run,model.belowCycle),blockers=[...new Set(t.blockers)].map(nn),after=blockers.length?'after '+blockers.join(', '):'no blockers',title=t.missing?'Not in this map':t.title;
  const gate=t.missing?undefined:mapGate(map.id,t.number),gatePart=gate?`<div class="graph-gate" data-gate-counts title="${esc(gate.gate+': '+gate.counts)}"><div>${esc(gate.gate)}</div><div class="muted">${esc(gate.counts)}</div></div>`:'';
  const runPart=t.missing?'':run?`<a class="lnk" href="#run:${esc(run.id)}" data-sel="run:${esc(run.id)}" data-graph-run="${esc(run.id)}" title="${esc(runName(run))}">${esc(runName(run))}</a>`:t.claim!=null?'<span class="muted">no run linked</span>':'<span class="muted">no run yet</span>';
  h+=`<div class="graph-node" role="group" aria-label="${esc(`${nn(t.number)}, ${st.label}, ${title}, ${after}`+(gate?`, ${gate.gate}, ${gate.counts}`:''))}" tabindex="${t.number===tabStop?0:-1}" data-graph-node="${t.number}" data-graph-state="${st.key}" data-tone="${st.tone}" data-reading-key="map-graph:${esc(map.id)}:${t.number}" style="left:${p.x}px;top:${p.y}px;width:${GRAPH.W}px;height:${nodeHeight}px"><div class="graph-head"><span class="graph-icon" aria-hidden="true">${st.icon}</span><strong class="graph-label">${esc(st.label)}</strong><span class="graph-num">${nn(t.number)}</span></div><div class="graph-title" title="${esc(title)}">${esc(title)}</div>${gatePart}<div class="graph-foot"><span class="muted" data-graph-after title="${esc(after)}">${esc(after)}</span>${t.missing?'':' <span class="muted" aria-hidden="true">·</span> '}${runPart}</div></div>`;
 }
 return h+'</div></div></section>';
}
// Why the map itself cannot take a build commander, or null.
function commanderRefusal(map) {
 if(map.archive)return 'This map is archived.';
 if(map.unavailable)return 'The map source is unavailable.';
 if(!map.snapshot)return 'The map source has not been read yet.';
 if(map.source.host!=='local')return `A build commander runs on the hub's own machine, and this map's checkout is on host ${map.source.host}.`;
 const ws=wsOf(map.default_workstream_id);
 if(!ws)return 'This map has no default workstream.';
 if(ws.archive)return "This map's default workstream is archived.";
 return null;
}
// A map has one live commander. The hub also refuses when that run is on an unloaded page of the run list.
function commanderLaunch(map) {
 const request={kind:'commander',map_id:map.id},form=()=>sourceForm(request,map.project_id,map.default_workstream_id,map.source.host);
 if(sourcePendings().some(p=>p.origin===JSON.stringify(request)))return form();
 const refusal=commanderRefusal(map);
 const live=refusal?null:D.runs.find(r=>{const s=r.source??r.source_preview?.source;return s?.kind==='commander'&&s.map_id===map.id&&!r.archived_ms&&!r.exited_ms&&r.status!=='failed';});
 if(!refusal&&!live)return panelGroup('commander-launch:'+map.id,'Start build commander',null,form(),false,'ticket-launch');
 const why=live?'This map already has a live build commander: '+lnk('run:'+live.id,runName(live),'commander-run:'+map.id):esc(refusal);
 return `<div class="actions" data-commander-blocked><button class="b" disabled>Start build commander</button><span class="muted">${why}</span></div>`;
}
function mapPanel(map,selectedTicket) {
 const snapshot=map.snapshot,progress=mapProgress(map),ws=map.default_workstream_id,tickets=progress?.tickets??[],frontier=progress?.frontier??[];
 const number=n=>String(n).padStart(2,'0');
 let h=`<div class="map-toolbar"><div class="crumb">${lnk('proj:'+map.project_id,proj(map.project_id)?.name??'')}</div>${map.archive?`<button class="b" data-map-lifecycle="${esc(map.id)}" data-action="restore">Restore map</button>`:`<button class="b" data-refresh-map="${esc(map.id)}">Refresh map</button><button class="b" data-map-lifecycle="${esc(map.id)}" data-action="archive">Archive map</button><button class="b" data-map-lifecycle="${esc(map.id)}" data-action="detach">Detach map</button>`}</div><h2>${esc(snapshot?.title??map.source.path)}</h2><dl class="kv"><dt>Status</dt><dd>${progress?`<span data-map-summary>${progress.resolved}/${progress.total} resolved · Frontier: ${frontier.length?frontier.map(t=>number(t.number)).join(', '):'none'}${map.unavailable?' · stale — last valid snapshot':''}</span><small class="muted" data-map-frontier-count> · ${frontier.length} frontier</small>`:`<span data-map-summary>${esc(mapSummaryText(map))}</span>`}</dd><dt>Workstream</dt><dd>${wsOf(ws)?lnk('ws:'+ws,wsOf(ws).name):'No available default workstream'}</dd><dt>Source map</dt><dd class="mono">${esc(map.source.host)}:${esc(map.source.path)}</dd><dt>Observed</dt><dd>${snapshot?'Last valid '+ago(snapshot.read_ms)+' ago':'Not yet read'}</dd></dl>${map.archive?`<div class="perr" data-map-archived>Archived ${ago(map.archive.at_ms)} ago. Refresh, dispatch and decisions are off, and this map is out of Needs you. Its snapshot, claims, runs and attachments are kept. Restore re-reads the source.</div>`:''}${map.unavailable?`<div class="perr">Source unavailable: ${esc(map.unavailable)}. Dispatch is disabled; ${progress?'last valid state is shown':'no valid snapshot is available'}.</div>`:''}`;
 for(const number of map.retired_numbers??[]){const rc=D.planning.reconciliations?.[map.id]?.[number];if(rc){h+=`<p data-reconcile="${number}">Ticket ${number} now reads <strong>${esc(rc.new_title)}</strong> (${esc(rc.new_path)}) but earlier work was started on <strong>${esc(rc.old_title)}</strong> (${esc(rc.old_path)}): ${plural(rc.run_ids.length,'run')} and ${plural(rc.decision_ids.length,'recorded decision')} keep that history and are not rebound. Dispatch and decisions are off for this ticket only. Review them, then <button class="b" data-release-retired="${esc(map.id)}:${number}" data-registration="${map.registration_revision}">Accept new ticket ${number}</button>.</p>`;continue;}h+=`<p>Ticket ${number} is reserved after disappearing from this map. Restore its original file or <button class="b" data-release-retired="${esc(map.id)}:${number}" data-registration="${map.registration_revision}">Allow reuse of ticket ${number}</button>.</p>`;}
 h+=commanderLaunch(map);
 if(progress&&!map.unavailable&&!map.archive&&frontier.length)h+=batchPanel(map,frontier,ws);
 if(progress){void refreshMapGates(map.id);h+=mapGateNote()+mapGraph(map,tickets);}
 for(const group of progress?['frontier','claimed','blocked','resolved']:[]) {
 const members=tickets.filter(t=>mapTicketGroup(t)===group);
 if(group==='frontier'&&!members.length)continue;
 h+=`<details data-map-id="${esc(map.id)}" data-map-group="${group}" ${mapGroupOpen(map.id,group)?'open':''}><summary data-reading-key="map-group-summary:${esc(map.id)}:${group}">${group[0].toUpperCase()+group.slice(1)} (${members.length})</summary>`;
 for(const t of members){const eligible=mapTicketFrontier(t)||mapTicketDecisionPending(t),state=group==='resolved'?'resolved':group==='frontier'?(t.owner_decision?'needs your decision':'frontier'):t.owner_decision&&mapTicketDecisionPending(t)?'needs your decision':t.reason??group,runs=D.runs.filter(r=>(r.source ?? r.source_preview?.source)?.kind==='map'&&(r.source ?? r.source_preview?.source).map_id===map.id&&(r.source ?? r.source_preview?.source).ticket===t.number);h+=`<div class="card" data-map-ticket="${t.number}" data-ticket-state="${esc(state)}"><div class="map-ticket-heading"><h3 title="${esc(t.title)}">${number(t.number)} · ${esc(t.title)}</h3><span class="map-ticket-meta">${esc(t.kind)} · ${esc(state)}${t.blockers.filter(n=>snapshot.tickets.some(x=>x.number===n&&x.status!=='resolved')).length?' · blocked by '+t.blockers.filter(n=>snapshot.tickets.some(x=>x.number===n&&x.status!=='resolved')).join(', '):''}</span></div>${runs.map(r=>`<p>${lnk('run:'+r.id,runName(r))} ${kindTag(r)} · ${esc(STATUS(r))}</p>`).join('')}`;
 const gate=mapGate(map.id,t.number);if(gate)h+=`<p data-gate-counts>${esc(gate.gate)} · ${esc(gate.counts)}</p>`;
 if(t.owner_decision)h+='<p data-owner-decision-notice>Owner-decision ticket: only the owner can record the answer, through Record decision below. An agent run can discuss and propose but cannot answer it.</p>';
 const sourcePending=sourcePendings().some(p=>p.origin===JSON.stringify({kind:'map',map_id:map.id,ticket:t.number}));
 if(sourcePending)h+=sourceForm({kind:'map',map_id:map.id,ticket:t.number},map.project_id,ws,map.source.host);
 else if(!map.unavailable&&!map.archive&&mapTicketFrontier(t)&&!map.retired_numbers?.includes(t.number))h+=panelGroup('ticket-launch:'+map.id+':'+t.number,'Start agent run',null,sourceForm({kind:'map',map_id:map.id,ticket:t.number},map.project_id,ws,map.source.host),false,'ticket-launch');
 const decisions=decisionPendings(map.id,t.number),authority=decisionAuthority(map);
 for(const decision of decisions)h+=pendingDecisionForm(map.id,t.number,decision);
 if(!decisions.some(p=>sameDecisionAuthority(p.authority,authority))&&(t.status==='open'||mapTicketDecisionPending(t))) {
 const form=`<form data-map-decision="${esc(map.id)}:${t.number}" data-decision-authority="${esc(JSON.stringify(authority))}" data-decision-revision="${esc(snapshot.revision)}"><label>Decision<textarea data-key="${esc(decisionDraftKey(map.id,t.number,authority))}" required maxlength="4000"></textarea></label><button class="b ${t.owner_decision?'primary':''}" data-map-answer="${esc(map.id)}:${t.number}:new:${esc(decisionAuthorityKey(authority))}" ${map.unavailable||map.archive||!eligible?'disabled':''}>Record decision</button></form>`;
 h+=t.owner_decision?form:`<details data-disclosure="map-record:${esc(map.id)}:${t.number}"><summary data-reading-key="map-record-summary:${esc(map.id)}:${t.number}">Record decision</summary>${form}</details>`;
 }
 h+='</div>';}
 h+='</details>';}
 for(const number of decisionTicketNumbers(map.id).filter(n=>!snapshot?.tickets.some(t=>t.number===n))) {
  h+=`<div class="card"><h3>Saved decision for original ticket ${number}</h3><p>The original ticket is not in the current map. Its saved answer still belongs to its original authority.</p>${decisionPendings(map.id,number).map(p=>pendingDecisionForm(map.id,number,p)).join('')}</div>`;
 }
 h+=`<details data-disclosure="map-location:${esc(map.id)}"><summary>Update authoritative map location</summary><form class="card" data-update-map="${esc(map.id)}"><label>Host<select data-key="mapedit:${esc(map.id)}:host" data-default="${esc(map.source.host)}">${D.hosts.map(h=>`<option value="${esc(h.id)}">${esc(h.id)}</option>`).join('')}</select></label>${field('mapedit:'+map.id+':path','Checkout-relative map path',map.source.path)}<label>Default workstream<select data-key="mapedit:${esc(map.id)}:workstream" data-default="${esc(map.default_workstream_id)}"><option value="">No default workstream</option>${wsOptions(map.project_id,map.default_workstream_id)}</select></label><button class="b">Update map source</button></form></details>`;
 return h;
}
function mapLifecycleConfirmation(p) {
 const lead={archive:'Archive this map? It stops refreshing, leaves Needs you and cannot dispatch. Its snapshot, claims, runs and attachments are kept. Restore re-reads the source.',restore:'Restore this map? Drover re-reads its source and recomputes the frontier.',detach:'Detach this map permanently? Its runs, attachments and ledger history are kept, and their map links become "detached map: '+p.title+'". It cannot be restored; registering the source again starts a new, clean registration.'}[p.action];
 const claims=p.action==='detach'?`${p.claims} claim${p.claims===1?'':'s'} held by finished runs will be released in Drover.`:`${p.claims} claim${p.claims===1?'':'s'} held stay in place.`;
 return `${lead}\n\nMap: ${p.title}\nSource: ${p.host}:${p.source_path}\nLinked runs: ${p.runs}\nAttachments: ${p.attachments}\nClaims: ${claims}\n\n${p.notice}`;
}
function documentPanel(id) {
 const pending=sourcePendings().find(p=>p.origin===JSON.stringify({kind:'document',attachment_id:id}));if(pending)return sourceForm({kind:'document',attachment_id:id},'',pending.expected.settings.workstream_id,null);
 const a=D.artifact_data?.attachments.find(a=>a.id===id&&a.active),artifact=a&&artifactOf(a.artifact_id);if(!a||!artifact)return '<p>Document attachment is no longer active.</p>';
 const w=a.scope.kind==='workstream'?wsOf(a.scope.id):null,project=w?.project_id??a.scope.id,crumb=`<div class="crumb">${lnk('proj:'+project,proj(project)?.name??'')}</div>`;
 // An attachment that cannot start a run has only its details.
 if(!startsRuns(artifact)) return `${crumb}<h2>Artifact</h2>${artifactCard(artifact,a,{onPage:true})}`;
 const ws=w?.id??D.planning.project_workstreams[project]??D.workstreams.find(w=>w.project_id===project)?.id,host=['file','unresolved_file'].includes(artifact.identity.kind)?artifact.identity.host:null;
 return `${crumb}<h2>Read ${esc(artifact.title)}</h2>${artifactCard(artifact,a,{onPage:true})}${sourceForm({kind:'document',attachment_id:id},project,ws??'',host)}`;
}
function localHostPanel() {
  const outage=D.panes?.outage, affected=(D.panes?.affected_run_ids ?? []).map(runOf).filter(Boolean);
  return `<h2>Local execution host</h2><p data-host-observation>Last successful local Herdr read received: ${observationTime(hostObservations.get('local'))}.</p><p class="mono" data-herdr-target>${esc(targetLabel(hostOf('local')?.herdr_target))}</p>${D.panes?.error ? `<div class="perr">Herdr session ${esc(D.session)} is unavailable: ${esc(D.panes.error.message)}</div><p>${plural(affected.length,'run')} affected. Their last-known records are retained.</p>${outage && !outage.dismissed ? `<button class="b" data-dismiss-host="${esc(outage.id)}">Dismiss for this outage</button>` : '<p class="muted">Warning dismissed for this outage.</p>'}` : '<p class="ok">Host reconnected. The outage warning is cleared.</p>'}${affected.map(r=>`<p>${lnk('run:'+r.id,runName(r))}</p>`).join('')}`;
}
function needPanel(n) {
  if(n.kind==='map') return mapPanel(n.map);
  if(n.kind==='host') return n.host ? hostPanel(n.host) : localHostPanel();
  if(n.kind==='github_watch') return `<h2>GitHub watch</h2><div class="card warn"><strong>${n.repositories.length === 1 ? '1 repository' : `${n.repositories.length} repositories`}</strong><p data-health-code="${esc(n.watch.health_code)}">${esc(watchText(n.watch))}</p>${watchLacksToken(n.watch)?`<p><a href="https://github.com/baldwinmatt/drover/blob/main/docs/artifacts.md#read-only-github-access" target="_blank" rel="noopener noreferrer">Set up a GitHub token</a></p>`:''}<ul>${n.watches.map(w=>`<li><strong>${esc(w.repository)}</strong> · ${lnk('proj:'+w.project_id,proj(w.project_id)?.name ?? w.project_id)} · failing for ${esc(ago(failingSince(w)))}</li>`).join('')}</ul><p class="muted">Open a project's GitHub observation to fix the setup or stop watching.</p></div>`;
  if(n.kind==='artifact') return `<h2>PR attention</h2><p>${esc(attentionText(n.attention))}${n.attention.stale?' · stale, GitHub not confirmed':''}</p>${artifactCard(n.artifact,null,{preferredScopes:[n.attention.workstream_id,n.attention.project_id]})}<button class="b primary" data-ack-artifact="${esc(n.attention.id)}">Acknowledge</button>`;
  const r = n.run;
  if (['finished','blocked','reported','control','trust','native','uncertain'].includes(n.kind)) return runPanel(r);
  return `${r ? runCrumb(r) : ''}<div id="questions">${qcard(n.q, true)}</div>${r ? `<h3>Run</h3><p>${lnk('run:' + r.id, runName(r))} · ${esc(STATUS(r))} · ${esc(r.detail)}</p>` : ''}`;
}
function hostPanel(x) {
  if(x.local) return localHostPanel();
  const rs = D.runs.filter(r => r.host === x.id);
  const down = x.state === 'unreachable' || x.state === 'identity_mismatch';
  return `<h2>${esc(x.id)}</h2><div class="crumb">Host${x.local ? ' · this machine' : ' · ' + esc(x.target)}</div>
   <p><span class="dot ${x.state === 'connected' ? 'running' : x.state === 'connecting' ? 'launching' : 'failed'}"></span> <strong data-host-state="${esc(x.state)}">${esc(HSTATE[x.state] ?? x.state)}</strong>${down && x.down_since_ms ? ` · down for ${ago(x.down_since_ms)}` : ''}</p>
   ${x.detail ? `<p>${esc(x.detail)}</p>` : ''}
   ${down ? `<div class="card ${x.warning ? 'urgent' : ''}"><span class="chip bad">${x.state === 'identity_mismatch' ? 'Different spoke' : 'Unreachable'}</span><p>${plural(x.affected_runs, 'run')} on this host keep${x.affected_runs === 1 ? 's' : ''} the last known state with controls off.${x.warning ? '' : ' Warning dismissed for this outage.'}</p>
     <div class="actions">${x.warning ? `<button class="b" data-dismiss-host="${esc(x.id)}" data-remote="true" data-outage="${x.outage}">Dismiss warning</button>` : ''}${x.state === 'identity_mismatch' ? `<button class="b primary" data-rebind-host="${esc(x.id)}" data-spoke="${esc(x.spoke_id)}">Trust the new spoke</button>` : ''}</div></div>` : ''}
   <p class="mono" data-herdr-target>${esc(targetLabel(x.herdr_target))}</p><dl class="kv"><dt>Herdr session</dt><dd class="mono">${esc(x.herdr_session || '—')}</dd>${x.local ? '' : `<dt>Spoke</dt><dd class="mono">${esc(x.spoke_id || '—')}</dd><dt>Last seen</dt><dd>${observationTime(x.last_seen_ms)}</dd>`}</dl>
   <h3>Runs <span class="muted">· ${rs.length} loaded</span></h3>${rs.length ? runGroups(rs,'host:'+x.id,runRow,true) : '<div class="muted">No runs on this host.</div>'}`;
}
