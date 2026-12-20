// ---- Outcomes: what the agents did in a window, read from the ledger by GET /api/outcomes ----------
const OUTCOME_WINDOWS = [[1, '24 hours'], [7, '7 days'], [30, '30 days']];
const OUTCOME_FINISHED = { exited: 'Exited', failed: 'Failed', unknown: 'Unknown' };
// `dataDays` is the window the held data covers; `fresh` is false when the page is entered, so it reads again.
let outcomesView = { days: 7, dataDays: null, fresh: false, outcomes: null, error: null, loading: false };
async function refreshOutcomes(force = false) {
  const view = outcomesView;
  if (sel !== 'outcomes:' || view.loading || (!force && view.fresh && view.dataDays === view.days)) return;
  const days = view.days;
  view.loading = true;
  try { view.outcomes = (await api('/outcomes?since=' + (Date.now() - days * 86400000))).outcomes; view.error = null; }
  catch (err) { if (err.message === 'not authenticated') { view.loading = false; return; } view.outcomes = null; view.error = 'Outcomes could not be loaded.'; }
  view.dataDays = days;
  view.fresh = true;
  view.loading = false;
  if (sel !== 'outcomes:') return;
  if (days !== view.days) return refreshOutcomes();
  render();
}
const outcomeDuration = ms => ms === 'unknown' ? 'unknown' : ms < 90000 ? Math.round(ms / 1000) + 's' : ms < 5400000 ? Math.round(ms / 60000) + 'm' : (ms / 3600000).toFixed(1) + 'h';
const outcomeReference = (reference, label) => /^https?:\/\//.test(reference) ? `<a href="${esc(reference)}" target="_blank" rel="noopener noreferrer">${esc(label)}</a>` : esc(label);
function outcomeRow(run) {
  const artifacts = run.artifacts.map(a => outcomeReference(a.reference, a.reference === 'unknown' ? 'artifact' : a.reference)).join('<br>');
  const pushes = run.pushes.map(p => outcomeReference(p.reference, p.sha === 'unknown' ? 'push' : String(p.sha).slice(0, 8))).join('<br>');
  return `<tr data-outcome-run="${esc(run.run_id)}"><td class="table-name">${lnk('run:' + run.run_id, run.run_name === 'unknown' ? run.run_id : run.run_name)}</td><td data-outcome-finished="${esc(run.finished)}">${OUTCOME_FINISHED[run.finished] ?? esc(run.finished)}</td><td>${outcomeDuration(run.duration_ms)}</td><td>${run.owner_needed}</td><td>${artifacts || '—'}${run.artifacts_cut ? `<small>${run.artifacts_cut} more not listed</small>` : ''}</td><td>${pushes || '—'}${run.pushes_cut ? `<small>${run.pushes_cut} more not listed</small>` : ''}</td></tr>`;
}
function outcomesPanel() {
  void refreshOutcomes();
  const view = outcomesView, outcomes = view.outcomes;
  const windows = OUTCOME_WINDOWS.map(([days, label]) => `<button class="b${days === view.days ? ' primary' : ''}" data-outcomes-window="${days}" aria-pressed="${days === view.days}">${label}</button>`).join('');
  const head = `<h2>Outcomes</h2><p class="muted">What your agents did, from the ledger.</p><div class="actions">${windows}<button class="b" data-outcomes-refresh>Refresh</button></div>`;
  if (view.error) return head + `<p role="alert">${esc(view.error)}</p>`;
  if (!outcomes || view.dataDays !== view.days) return head + '<p role="status">Loading outcomes…</p>';
  const notes = [outcomes.status === 'ready' ? '' : outcomes.message ?? 'The ledger could not be read in full.', outcomes.truncated ? 'Some entries were left out to keep this list short.' : ''].filter(Boolean);
  const sections = outcomes.workstreams.map(w => `<h3>${lnk('ws:' + w.workstream_id, `${w.project_name === 'unknown' ? w.project_id : w.project_name} / ${w.workstream_name === 'unknown' ? w.workstream_id : w.workstream_name}`)}</h3><div class="all-runs-scroll"><table class="all-runs-table"><thead><tr><th>Run</th><th>Finished</th><th>Duration</th><th>Owner needed</th><th>Artifacts</th><th>Pushes</th></tr></thead><tbody>${w.runs.map(outcomeRow).join('')}</tbody></table></div>${w.runs_cut ? `<p class="muted">${plural(w.runs_cut, 'older run')} not listed</p>` : ''}`).join('');
  return head + notes.map(n => `<p class="muted" data-outcomes-note>${esc(n)}</p>`).join('') + (sections || '<p class="muted" data-outcomes-empty>No runs in this window.</p>');
}
