// ---- run lead: where a run is, as one of done / doing / blocked plus the next step -----
// "doing: ... | next: ... | blocked: ..." is the agent's own report convention; only a "|" before
// one of those keys separates parts, so a "|" inside the text stays in it.
function agentReportParts(line) {
 const parts = {};
 for (const piece of String(line ?? '').split(/\|(?=\s*(?:doing|next|blocked)\s*:)/i)) {
  const match = /^\s*(doing|next|blocked)\s*:\s*(.*?)\s*$/i.exec(piece);
  if (match) parts[match[1].toLowerCase()] = match[2];
 }
 const said = id => parts[id] && !/^(none|no)\.?$/i.test(parts[id]) ? parts[id] : null;
 const structured = Object.keys(parts).length > 0;
 return { doing: parts.doing ?? (structured ? null : String(line ?? '').trim() || null), next: said('next'), blocked: said('blocked') };
}
// The structured parts of a report win over the same parts written in its message.
function runReport(r) {
 const line = agentReportParts(r.reported_status);
 const parts = r.status_parts ?? {};
 return { doing: parts.doing ?? line.doing, next: parts.next ?? line.next, blocked: parts.blocked ?? line.blocked };
}
function leadWorld(r) {
 const host = hostOf(r.host || 'local');
 return {
  openQuestions: D.questions.filter(q => q.run_id === r.id && questionOpen(q)).length,
  hostDown: !!host && ['unreachable', 'identity_mismatch'].includes(host.state) || (!r.host || r.host === 'local') && !!D.panes?.error,
  hubStale: ['browser', 'hub'].includes(connection.scope),
  artifactAwaitingReview: (D.artifact_data?.attention ?? []).some(a => a.run_id === r.id && a.active && !a.acknowledged_ms),
 };
}
function leadBlock(r, world) {
 const verification = r.verification;
 if (world.hostDown) return { lastKnown: true, text: `Host ${r.host || 'local'} is unreachable; current run state is unknown.`, next: { who: 'you', text: 'Check the host. Drover re-checks when it reconnects.' } };
 if (world.hubStale) return { lastKnown: true, text: 'This browser cannot reach the hub; what is shown is last known.', next: { who: 'you', text: 'Check your network or restart the hub.' } };
 if (r.status === 'failed') return { text: `Launch failed: ${r.detail}`, next: { who: 'you', text: 'Fix the cause, then start a replacement run.' } };
 if (r.status === 'unknown') return { lastKnown: true, text: 'Launch outcome is unknown; the run may have started.', next: { who: 'you', text: 'Inspect Herdr for the run before launching again.' } };
 if (r.exited_ms) return { text: 'The run exited without reporting completion.', next: { who: 'you', text: 'Read the last report, then resume or launch again.' } };
 if (verification.state === 'gone') return { lastKnown: true, text: 'Herdr no longer has this pane; the run may have exited without reporting.', next: { who: 'you', text: 'Check the terminal Herdr restored it under, or start a replacement.' } };
 if (verification.state !== 'verified' && !(r.status === 'launching' && !r.awaiting_owner)) return { lastKnown: true, text: `Drover cannot verify this run's pane: ${verification.reason}`, next: { who: 'you', text: 'Re-check the run observation, or inspect the pane.' } };
 if (world.openQuestions) return { text: `Waiting for your answer to ${plural(world.openQuestions, 'question')}.`, next: { who: 'you', text: 'Answer below; the agent resumes by itself.' } };
 // Where Drover offered no answer, the detail says what yes would trust, which may be more than cwd.
 if (liveTrustRequest(r)) return { text: r.trust_request_id || r.trust_decision ? `${r.cli} asks whether to trust ${r.cwd}.` : r.detail, next: { who: 'you', text: r.trust_request_id ? 'Trust the folder or Exit.' : 'Open the pane and answer the dialog.' } };
 if (liveNativeRequest(r)) return { text: `${r.cli} is waiting on a native request.`, next: { who: 'you', text: 'Open the pane and answer it.' } };
 if (unacknowledgedInputs(r).length) return { text: 'Input delivery is unknown.', next: { who: 'you', text: 'Inspect the pane, then acknowledge.' } };
 return null;
}
// Decisions are offered only against a view that is current; showing a pane sends no input.
function leadPrimary(r, lastKnown) {
 if (r.archived_ms) return null;
 if (r.trust_request_id && liveTrustRequest(r) && !lastKnown) return { kind: 'trust', label: 'Trust folder' };
 if (unacknowledgedInputs(r).length && !lastKnown) return { kind: 'ack', label: 'Acknowledge after inspecting' };
 if (!r.verification.focusable) return null;
 return { kind: 'focus', label: liveTrustRequest(r) || liveNativeRequest(r) ? 'Open pane' : 'Focus pane' };
}
function runLead(r, world = leadWorld(r)) {
 const said = runReport(r);
 const blocker = openBlocker(r);
 const lead = { state: 'doing', unverified: false, lastKnown: world.hostDown || world.hubStale, report: said.doing, reportAge: r.reported_ms ? ago(r.reported_ms) + ' ago' : null, blocked: null, agentSaid: null, mismatch: null };
 const outcome = r.completion_outcome;
 const paneStillRunning = !r.archived_ms && r.status === 'running' && !r.exited_ms;
 const closedByOutcome = outcome === 'failed' || outcome === 'blocked';
 const reportedDone = !closedByOutcome && (outcome === 'succeeded' || !!r.completed_ms);
 lead.agentSaid = closedByOutcome && said.blocked ? null : said.blocked ?? said.doing;
 const finishedOrArchived = reportedDone || r.archived_ms && !closedByOutcome;
 const blocked = finishedOrArchived ? null : closedByOutcome ? { text: said.blocked ? `The agent finished ${outcome}: ${said.blocked}` : `The agent finished ${outcome}.`, next: { who: 'you', text: 'Read the report, then decide whether to relaunch.' } } : leadBlock(r, world);
 lead.lastKnown ||= !!blocked?.lastKnown;
 lead.primary = leadPrimary(r, lead.lastKnown);
 if (finishedOrArchived) {
  const word = r.completion_verified ? 'Succeeded' : 'Unverified';
  lead.state = 'done';
  lead.unverified = !r.archived_ms && !r.completion_verified;
  lead.report ??= `Completion outcome: ${word}`;
  lead.next = r.archived_ms ? { who: 'none', text: 'Nothing. Restore the run to bring it back to the rail.' }
   : lead.unverified ? { who: 'you', text: 'Open the pane and check the work before trusting "done".' }
   : { who: 'you', text: world.artifactAwaitingReview ? 'Review the reported artifact, then archive this run.' : 'Check the result, then archive this run.' };
  if (paneStillRunning) lead.mismatch = `Pane status reads "${STATUS(r)}" but the agent reported done (${word.toLowerCase()}); the strip follows the completion outcome.`;
 } else if (blocked) {
  lead.state = 'blocked';
  lead.blocked = blocked.text;
  lead.next = blocked.next;
  if (closedByOutcome && paneStillRunning) lead.mismatch = `Pane status reads "${STATUS(r)}" but the completion outcome is ${outcome}; the strip follows the completion outcome.`;
 } else if (blocker) {
  lead.state = 'blocked';
  lead.blocked = `The agent is blocked: ${blocker}`;
  lead.agentSaid = null;
  lead.next = { who: 'you', text: 'Read the report and unblock the agent.' };
 } else {
  lead.next = said.next ? { who: 'agent', text: said.next } : { who: 'none', text: 'The agent has not said what is next.' };
 }
 return lead;
}
const ackButton = (r, primary = false) => `<button class="b${primary ? ' primary' : ''}" data-ack-uncertain="${esc(r.id)}" data-inputs="${esc(JSON.stringify(uncertainInputIds(r)))}">Acknowledge after inspecting</button>`;
const focusButton = (r, label, primary = false) => `<button class="b${primary ? ' primary' : ''}" data-focus="${esc(r.id)}">${label}</button>`;
const LEAD_CELLS = [['done', 'Done', 'Nothing finished yet'], ['doing', 'Doing', 'Nothing running'], ['next', 'Next'], ['blocked', 'Blocked', 'Nothing blocked']];
function leadStrip(r, lead = runLead(r)) {
 const cellText = {
  done: lead.report + (lead.unverified ? ' (unverified)' : ''),
  doing: lead.report ?? 'Running',
  next: (lead.next.who === 'none' ? '' : (lead.next.who === 'you' ? 'You: ' : 'Agent: ')) + lead.next.text,
  blocked: lead.blocked,
 };
 const cells = LEAD_CELLS.map(([id, label, empty]) => {
  const lit = id === 'next' || lead.state === id;
  const agentSaid = lit && id === 'blocked' && lead.agentSaid ? `<span class="muted"> Agent said ${esc(lead.reportAge ?? 'earlier')}: ${esc(lead.agentSaid)}</span>` : '';
  const stale = lit && id !== 'next' && lead.lastKnown ? ' <span class="chip">last known</span>' : '';
  return `<div class="lead-cell" data-lead-cell="${id}" data-lit="${lit}"><div class="lead-label">${label}</div><div class="lead-text">${esc(lit ? cellText[id] : empty)}${stale}${agentSaid}</div></div>`;
 }).join('');
 const p = lead.primary;
 const buttons = !p ? '' : p.kind === 'trust'
  ? `<button class="b primary" data-trust="${esc(r.id)}" data-request="${esc(r.trust_request_id)}" data-allow="true">Trust folder</button><button class="b" data-trust="${esc(r.id)}" data-request="${esc(r.trust_request_id)}" data-allow="false">Exit</button>${r.verification.focusable ? focusButton(r, 'Open pane') : ''}`
  : p.kind === 'ack' ? ackButton(r, true)
  : focusButton(r, p.label, true);
 return `<section class="run-lead" data-run-lead="${lead.state}"${lead.unverified ? ' data-lead-unverified' : ''}><div class="lead-strip">${cells}</div>${lead.mismatch ? `<p class="muted" data-lead-mismatch>${esc(lead.mismatch)}</p>` : ''}${buttons ? `<div class="actions">${buttons}</div>` : ''}</section>`;
}
