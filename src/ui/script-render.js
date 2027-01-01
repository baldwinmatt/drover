function home() {
  return D.projects.length ? `<div class="empty">${needs().length ? 'Pick something from Needs you.' : 'Nothing needs you. Pick a workstream to launch an agent.'}</div>`
    : `<div class="empty"><strong>Welcome to Drover.</strong><br>Create a project in the left rail, then add a workstream and launch an agent.<br><button class="b" data-open-wizard>New project wizard</button></div>`;
}
function detail() {
  const [t, ...rest] = sel.split(':'), id = rest.join(':'); let h = '';
  if(t==='runs') h=allRunsPanel();
  else if(t==='attention') h=attentionPanel();
  else if(t==='outcomes') h=outcomesPanel();
  else if(t==='new-project') h=newProjectPanel();
  else if (t === 'q') { const q = D.questions.find(x => x.id === id); h = q ? needPanel({ kind: 'question', q, run: runOf(q.run_id), ms: q.asked_ms }) : ''; }
  else if(t==='control'&&runOf(id)) h=runPanel(runOf(id));
  else if((t==='fin'||t==='blocked')&&runOf(id)) h=runPanel(runOf(id));
  else if (t === 't') { const n = needs().find(x => x.id === sel); h = n ? needPanel(n) : runOf(id) ? runPanel(runOf(id)) : ''; }
  else if (t === 'h' && hostOf(id)) h = hostPanel(hostOf(id));
  else if(t==='artifact-attention'||t==='ghwatch') {const n=allNeeds().find(n=>n.id===sel);h=n ? needPanel(n) : '<p>This attention item is cleared.</p>';}
  else if (t === 'artifact' && artifactOf(id)) h = `<h2>Artifact</h2>${artifactCard(artifactOf(id),null)}`;
  else if (t === 'map' && mapOf(id)) h=mapPanel(mapOf(id));
  else if (t === 'map-decision') {const [mid,num]=id.split(':');if(mapOf(mid)) h=mapPanel(mapOf(mid),Number(num));}
  else if(t==='document') h=documentPanel(id);
  else if (t === 'run') h = runOf(id) ? runPanel(runOf(id)) : loadingRun(id);
  else if (t === 'ws' && wsOf(id)) h = wsPanel(wsOf(id));
  else if (t === 'proj' && proj(id)) h = projPanel(proj(id));
  else if(t==='settings')h=settingsPanel();
  else if (t === 'host' && hostOf(id)) h = hostPanel(hostOf(id));
  if (!h) h = home();
  $('detail').innerHTML = `<div class="wrap"><button class="b backbtn" data-back>← Needs you &amp; work</button>${deletionBlockerPanel(t==='proj'?'project':t==='ws'?'workstream':t,id)}${h}</div>`;
  const k = { q: ['Enter answer'], t: ['Enter open pane'], run: ['Esc back'], ws: ['+/- priority', '[/] reorder'], proj: ['+/- priority', '[/] reorder'] }[t] || [];
  $('keys').innerHTML = [...k, 'j/k move', 'h/l collapse/expand', '/ filter'].map(x => { const [a, ...b] = x.split(' '); return `<span><kbd>${esc(a)}</kbd>${esc(b.join(' '))}</span>`; }).join('');
}

// ---- render (keeps scroll, typed text, focus and caret across refreshes) ----------
// Keep the pressed DOM node alive until the browser dispatches its click.
// A periodic refresh may finish between pointerdown and pointerup; replacing
// that node would otherwise discard the owner action before our click handler.
const renderingPointers = new Set();
let pointerRenderHeld = false, deferredRender = false;
const deferredHistorySections = new Set();
document.addEventListener('pointerdown', e => { if(e.button!==0 || e.ctrlKey) return; renderingPointers.add(e.pointerId); pointerRenderHeld = true; }, true);
function releasePointerRender(e) {
  if(e) renderingPointers.delete(e.pointerId); else renderingPointers.clear();
  setTimeout(() => {
    if(renderingPointers.size) return;
    pointerRenderHeld = false;
    if(deferredRender) render();
    else {
      const sections = [...deferredHistorySections];deferredHistorySections.clear();
      for(const id of sections) updateHistorySection(id);
    }
  }, 0);
}
// Click identity is now fixed; owner handlers retain synchronous rendering.
document.addEventListener('click', () => { if(!renderingPointers.size) pointerRenderHeld = false; }, true);
document.addEventListener('contextmenu', () => releasePointerRender(), true);
window.addEventListener('pointerup', releasePointerRender, true);
window.addEventListener('pointercancel', releasePointerRender, true);
window.addEventListener('lostpointercapture', releasePointerRender, true);
window.addEventListener('blur', e => { if(e.target === window) releasePointerRender(); }, true);
// Reading positions belong to the pane's actual scroller. On compact layouts
// that can be the document; on desktop the rail and detail scroll independently.
const readingAttributes = ['data-reading-key', 'data-history-entry', 'data-question', 'data-artifact', 'data-map-ticket', 'data-run-group', 'data-disclosure', 'data-key', 'data-sel'];
function readingScroller(pane) {
  for(let node=pane;node && node!==document.body;node=node.parentElement) {
    if(/^(auto|scroll|overlay)$/.test(getComputedStyle(node).overflowY)) return node;
  }
  return document.scrollingElement;
}
function readingViewport(scroller) {
  if(scroller===document.scrollingElement) return {top:0,bottom:innerHeight};
  const box=scroller.getBoundingClientRect(), top=box.top+scroller.clientTop;
  return {top:Math.max(0,top),bottom:Math.min(innerHeight,top+scroller.clientHeight)};
}
function captureReadingPosition(pane) {
  if(!pane.getClientRects().length) return null;
  const scroller=readingScroller(pane), viewport=readingViewport(scroller);
  const anchors=[];
  for(const node of pane.querySelectorAll('h2,'+readingAttributes.map(a=>'['+a+']').join(','))) {
    const box=node.getBoundingClientRect();
    if(!box.width || !box.height || node.closest('.filter')) continue;
    // Prefer semantic blocks over the links and fields nested inside them.
    if(node.parentElement.closest('[data-history-entry], [data-question], [data-artifact], [data-map-ticket]')) continue;
    const attribute=readingAttributes.find(a=>node.hasAttribute(a));
    const selector=attribute ? '['+attribute+'="'+CSS.escape(node.getAttribute(attribute))+'"]' : 'h2';
    const visible=box.bottom>viewport.top && box.top<viewport.bottom;
    anchors.push({selector,offset:box.top-viewport.top,visible,distance:Math.abs(box.top-viewport.top)+(visible?0:innerHeight)});
  }
  anchors.sort((a,b)=>a.distance-b.distance);
  return {pane,scroller,top:scroller.scrollTop,left:scroller.scrollLeft,anchors:anchors.some(a=>a.visible)?anchors:[]};
}
function restoreReadingPosition(reading) {
  if(!reading) return;
  const {pane,scroller,top,left,anchors}=reading;
  scroller.scrollTop=top;scroller.scrollLeft=left;
  const viewport=readingViewport(scroller);
  // Keep nearby former neighbors too: if the visible block was removed, the
  // nearest surviving content retains its old offset. Otherwise clamp numerically.
  for(const anchor of anchors) {
    const node=[...pane.querySelectorAll(anchor.selector)].find(n=>n.getClientRects().length && n.getBoundingClientRect().height);
    if(!node) continue;
    scroller.scrollTop+=node.getBoundingClientRect().top-viewport.top-anchor.offset;
    break;
  }
}
// The one button of a workstream's launch form (render keeps focus on it; the authentication dialog restores it).
const launchButton = id => [...document.querySelectorAll('form[data-launch]')].find(f=>f.dataset.launch===id)?.querySelector('button');
let renderedSelection=null, renderedMode=null, restoringFocus=false;
function render() {
  if(pointerRenderHeld) { deferredRender = true; return; }
  deferredRender = false;
  deferredHistorySections.clear();
  const a = document.activeElement, key = a && a.dataset && a.dataset.key, caret = key ? [a.selectionStart, a.selectionEnd] : null;
  const fsel = !key && a && a.dataset && ['reading-key', 'scroll-section', 'batch-recommended', 'batch-save', 'check-batch', 'batch-review', 'batch-retry', 'ack-uncertain', 'dismiss-host', 'rebind-host', 'confirm-launch', 'reconcile-launch', 'retry-confirmation', 'answer', 'dismiss-question', 'confirm-question-dismissal', 'focus', 'show-screen', 'screen-text', 'hide-screen', 'fit-screen', 'start-input', 'stop-input', 'screen-key', 'pane', 'sel', 'priority-step', 'trust', 'detach-artifact', 'copy-forward', 'ack-artifact', 'refresh-github', 'unwatch', 'read-document', 'refresh-map', 'confirm-source', 'check-source', 'retry-source', 'source-submit', 'map-answer', 'service-refresh', 'service-restart', 'run-group', 'archive-run', 'restore-run', 'include-archived'].map(n => a.hasAttribute('data-' + n) && `[data-${n}="${CSS.escape(a.getAttribute('data-' + n))}"]` + (n === 'answer' ? `[data-v="${CSS.escape(a.dataset.v ?? '')}"]` : n === 'trust' ? `[data-allow="${CSS.escape(a.dataset.allow)}"]` : '')).find(Boolean);
  const launchForm = a?.tagName==='BUTTON' ? a.closest('form[data-launch]') : null, launchFocus = launchForm ? launchForm.dataset.launch : null;
  const historyFocus = historyFocusSelector(a), historyScope = a?.closest?.('[data-workstream-history]')?.dataset.workstreamHistory;
  const fin = a && a.closest ? (a.closest('#rail') ? '#rail ' : a.closest('#workspace-attention') ? '#workspace-attention ' : '#detail ') : '';
  // A poll may replace a disclosure before its queued toggle event is delivered.
  for(const element of document.querySelectorAll('details[data-map-group]'))rememberMapGroup(element);
  for(const element of document.querySelectorAll('details[data-panel-group]'))rememberPanelGroup(element);
  const disclosures=[...document.querySelectorAll('details[data-disclosure][open]')].map(e=>e.dataset.disclosure);
  const samePane=renderedSelection===sel && renderedMode===m;
  const allRunsScroll=samePane&&document.querySelector('.all-runs-scroll'),allRunsReading=allRunsScroll?{left:allRunsScroll.scrollLeft,top:allRunsScroll.scrollTop}:null;
  const restoreScreen=samePane?keepScreen():null;
  // The map graph scrolls on its own and holds focus on a node: keep both across a redraw.
  const graphScroll=samePane&&document.querySelector('.map-graph-scroll'),graphReading=graphScroll?{left:graphScroll.scrollLeft,top:graphScroll.scrollTop,node:document.activeElement?.closest?.('[data-graph-node]')?.dataset.graphNode??null,region:document.activeElement===graphScroll}:null;
  // Panes that share a scroller, as on a phone, have one reading position between them.
  const onePage=readingScroller($('workspace-attention'))===readingScroller($('rail'));
  const attentionReading=captureReadingPosition(onePage ? document.body : $('workspace-attention'));
  const railReading=onePage ? null : captureReadingPosition($('rail')), detailReading=samePane ? captureReadingPosition($('detail')) : null;
  $('shell').dataset.m = m;
  workspaceAttention();rail(); detail();updateConnection();applyConnectionControls();
  for(const id of disclosures) {const e=document.querySelector(`details[data-disclosure="${CSS.escape(id)}"]`);if(e)e.open=true;}
  for (const i of document.querySelectorAll('[data-key]')) i.value = valueOf(dk(i), i.dataset.default ?? '');
  restoreScreen?.();
  syncRunSelection();
  restoreReadingPosition(attentionReading);
  restoreReadingPosition(railReading);
  if(samePane) restoreReadingPosition(detailReading);
  else readingScroller($(m==='list' ? 'rail' : 'detail')).scrollTop=0;
  if(allRunsReading){const table=document.querySelector('.all-runs-scroll');if(table){table.scrollLeft=allRunsReading.left;table.scrollTop=allRunsReading.top;}}
  if(graphReading){const region=document.querySelector('.map-graph-scroll');if(region){region.scrollLeft=graphReading.left;region.scrollTop=graphReading.top;if(graphReading.node)document.querySelector(`[data-graph-node="${CSS.escape(graphReading.node)}"]`)?.focus({preventScroll:true});else if(graphReading.region)region.focus({preventScroll:true});}}
  renderedSelection=sel;renderedMode=m;
  if(launchFocus)launchButton(launchFocus)?.focus({preventScroll:true});
  else if(historyFocus) { const section = document.querySelector(`[data-workstream-history="${CSS.escape(historyScope)}"]`);(section?.querySelector(historyFocus) || section?.querySelector('[data-history-title]'))?.focus({preventScroll:true}); }
  else if (fsel) { let i = document.querySelector(fin + fsel); if (i?.disabled && i.hasAttribute('data-priority-step')) i = document.querySelector('#detail [data-priority-step]:not(:disabled)'); if (i) i.focus({preventScroll:true}); }
  if (key) { const i = document.querySelector(`[data-key="${CSS.escape(key)}"]`); if (i) { restoringFocus=true; i.focus({preventScroll:true}); restoringFocus=false; try { i.setSelectionRange(...caret); } catch {} } }
}
// Expand the tree so the selected row is visible.
function expandFor(s) {
  const [t, ...r] = s.split(':'), id = r.join(':');
  if (t === 'run' && runOf(id)) { open.add(runOf(id).workstream_id); const w = wsOf(runOf(id).workstream_id); if (w) open.add(w.project_id); }
  if (t === 'ws' && wsOf(id)) open.add(wsOf(id).project_id);
  if(['map','map-decision'].includes(t) && mapOf(r[0])) open.add(mapOf(r[0]).project_id);
}
const go = (s) => { const priorScope=runListScope();clearQueueToast();if(s!==sel) {previewGeneration++;launchPreview=null;invalidateSourcePreview();historyGeneration++;} if(s==='outcomes:'&&sel!==s)outcomesView.fresh=false;if(s!==sel)mapGatesView.key=null;sel = s; m = 'detail'; history.replaceState(null, '', '#' + s); expandFor(s);if(priorScope!==runListScope()){runPageCount=1;void refresh(true);}else if(s==='runs:'&&runSort)void refresh(true); render(); void refreshHistory(); };

