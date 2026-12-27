let settingsEditing=null;
function settingsInput(key,label,value,flag='',multiline=false) {
 const attrs=`data-key="settings:${esc(key)}" data-default="${esc(value??'')}" ${flag?'readonly':''}`;
 return `<label>${esc(label)}${multiline?`<textarea ${attrs}>${esc(value??'')}</textarea>`:`<input ${attrs}>`}${flag?`<small class="muted">Overridden by ${esc(flag)} · read-only</small>`:''}</label>`;
}
function sameSettingsTarget(a,b) {
 return (!a&&!b)||!!(a&&b&&['backend','session','socket','machine'].every(key=>(a[key]??null)===(b[key]??null)));
}
function settingsTarget(key,target,session='default') {
 return `<label>Backend<select data-key="settings:${esc(key)}:backend" data-default="${esc(target?.backend??'auto')}"><option value="auto">Keep verified target / automatic</option><option value="tui">Herdr TUI</option><option value="core">Herdr Core (unsupported)</option></select></label>${settingsInput(key+':session','Session',target?.session??session)}${settingsInput(key+':socket','Socket override (optional; unsupported for TUI)',target?.socket??'')}${settingsInput(key+':machine','Machine override (optional; unsupported for TUI)',target?.machine??'')}`;
}
let serviceView=null,serviceLoading=false,serviceError='',serviceMessage='',serviceRestartBusy=false;
const servicePendingKey=dir=>'drover.serviceRestart:'+dir;
const serviceStateArg=dir=>"'"+String(dir).replaceAll("'","'\\''")+"'";
function servicePending(dir=D.settings?.state_dir??serviceView?.state_dir) {try{return dir?JSON.parse(localStorage.getItem(servicePendingKey(dir))||'null'):null;}catch{return null;}}
function sameServiceRequest(a,b) {
 return !!a&&!!b&&a.request_id===b.request_id&&a.generation===b.generation&&a.revision===b.revision&&['pid','parent','group','terminal','executable','uid'].every(key=>a.process?.[key]===b.process?.[key])&&JSON.stringify(a.process?.started)===JSON.stringify(b.process?.started)&&['device','inode','address','size'].every(key=>a.process?.image?.[key]===b.process?.image?.[key])&&['modified','changed'].every(key=>JSON.stringify(a.process?.image?.[key])===JSON.stringify(b.process?.image?.[key]));
}
function reconcileServiceStatus(result,pending) {
 const s=result?.service,receipt=result?.receipt;
 if(!s||typeof s!=='object'||typeof s.state_dir!=='string'||typeof s.installed!=='boolean'||typeof s.state!=='string'||typeof s.can_restart!=='boolean'||!Array.isArray(s.warnings))throw Error('Service status is incomplete. The restart outcome remains unknown.');
 serviceView=s;
 if(!pending||pending.state_dir!==s.state_dir||!sameServiceRequest(receipt?.request,pending.request))return;
 const notSent=receipt.outcome==='not_sent';
 const newProcess=['queued','attempted'].includes(receipt.outcome)&&s.can_restart===true&&s.generation===pending.request.generation&&s.process&&typeof pending.process_epoch==='string'&&pending.process_epoch.length>0&&typeof s.process_epoch==='string'&&s.process_epoch!==pending.process_epoch;
 if(!notSent&&!newProcess)return;
 localStorage.removeItem(servicePendingKey(s.state_dir));
 settleMutation(pending.request.request_id,true);
 serviceMessage=notSent?'The recorded restart was not sent. Review saved settings before explicitly requesting a new restart.':'A new service-owned hub is running. This does not prove delivery of the previous restart request. Nothing was resent.';
}
async function loadServiceStatus() {
 if(serviceLoading)return;serviceLoading=true;
 const pending=servicePending();
 try {const result=await api('/service'+(pending?.request?.request_id?'?request_id='+encodeURIComponent(pending.request.request_id):''));reconcileServiceStatus(result,pending);serviceError='';}
 catch(error){serviceError=error.message;}
 finally {serviceLoading=false;updateConnection();if(sel==='settings')render();}
}
function servicePanel() {
 if(!serviceView&&!serviceError&&!serviceLoading)void loadServiceStatus();
 const s=serviceView,pending=servicePending(),samePending=pending&&pending.state_dir===s?.state_dir;
 const stateFlag=s?.state_dir_flag?' --state-dir '+esc(serviceStateArg(s.state_dir_flag)):'';
 return `<section data-service-panel><h3>Hub service</h3><button class="b" data-service-refresh ${serviceLoading?'disabled':''}>Check service</button>${serviceError?`<p class="perr">${esc(serviceError)}</p>`:''}${!s?(serviceError?'<p>Native service status unavailable.</p>':'<p>Loading native service status…</p>'):!s.installed?`<p>This hub is not service-managed. Install explicitly with <code>drover service install${stateFlag}</code>, then use <code>drover service start${stateFlag}</code>.</p>`:`<p>${esc(s.manager)} · ${esc(s.state)}${s.pid?' · PID '+s.pid:''}</p><p class="mono">${esc(s.state_dir)}<br>${esc(s.config_path)}</p><details data-disclosure="service-environment"><summary>Service environment</summary><p>Captured PATH: <code>${esc(s.captured_path)}</code></p><p>Captured Herdr: ${esc(s.captured_herdr??'not found at install')}<br>Current configured Herdr: ${esc(s.configured_herdr??'not found in service PATH')}</p><p class="mono">${esc(s.unit_path)}</p></details>${s.warnings.map(w=>`<p class="warn">${esc(w)}</p>`).join('')}${s.can_restart?`<p>Restart applies saved pending settings to this same state directory. Herdr and agent panes are not supervised by this service.</p><button class="b" data-service-restart ${!mutationsAvailable()||serviceRestartBusy||samePending?'disabled':''}>Restart service…</button>`:'<p>Restart from this page is unavailable because this hub is not verified as the installed service process.</p>'}`}${samePending?'<p>A restart request needs checking. Nothing will be resent automatically. Use Check service or drover open for this state directory.</p>':''}${serviceMessage?`<p data-service-message>${esc(serviceMessage)}</p>`:''}${s?.last_restart?`<p>Last restart: ${esc(s.last_restart.outcome)} · ${esc(s.last_restart.detail)}</p>`:''}</section>`;
}
async function restartManagedService() {
 const s=serviceView;if(!s?.can_restart||!mutationsAvailable()||serviceRestartBusy||servicePending())return;
 if(!confirm('Restart this service-managed hub with saved settings? The UI connection and login will end. Run drover open for this same state directory afterward. Herdr and agent panes stay independently owned.'))return;
 const request={request_id:crypto.randomUUID(),generation:s.generation,revision:D.settings.revision,process:s.process};
 try{localStorage.setItem(servicePendingKey(s.state_dir),JSON.stringify({state_dir:s.state_dir,process_epoch:s.process_epoch,request}));}catch{return banner('Cannot preserve restart recovery. Nothing was requested.');}
 serviceRestartBusy=true;render();
 try{const result=await post('/service/restart',request);if(servicePending(s.state_dir)?.request?.request_id===request.request_id)serviceMessage=result.receipt.detail;}
 catch(error){if(servicePending(s.state_dir)?.request?.request_id===request.request_id){if(error.definitive)localStorage.removeItem(servicePendingKey(s.state_dir));serviceMessage=error.definitive?'Restart refused: '+error.message:'Restart confirmation was lost. Nothing will be resent. Check service or run drover open.';}}
 finally{serviceRestartBusy=false;render();}
}
// A pending authentication confirmation is never admitted by reconnect or poll.
const authenticationResults=new Map();
let cancelAuthenticationPreview=null;
function invalidateAuthenticationPreview(){cancelAuthenticationPreview?.();}
function authenticationLabel(status){return {signed_in:'Signed in (probe context)',signed_out:'Signed out',missing:'CLI unavailable',unable_to_determine:'Unable to determine',unsupported:'Not supported on this host'}[status]??'Unable to determine';}
function authenticationPanel(){
 const host=doctorHost,entry=authenticationResults.get(host),valid=entry?.key===doctorContext(host);
 return `<section data-authentication-panel><h3>CLI authentication</h3><p>CLI-owned read-only observations in the named checkout and process environment. Launches check their own exact context.</p><button class="b" data-authentication-check>Re-check authentication</button>${!valid?'':entry.observations.map(o=>`<article class="card" data-authentication-cli="${esc(o.cli)}"><strong>${esc(o.cli)} · ${esc(authenticationLabel(o.status))}</strong><p>${esc(o.reason)}</p><dl class="kv"><dt>Host / target</dt><dd>${esc(o.host)} · ${esc(targetLabel(o.target))}</dd><dt>Context</dt><dd>${esc(o.context)}</dd><dt>Method</dt><dd>${esc(o.method)}</dd><dt>Observed</dt><dd>${observationTime(o.observed_ms)}</dd></dl>${o.status==='unsupported'?'':`<p>Login command (not run automatically):</p><pre style="white-space:pre-wrap;overflow-wrap:anywhere">${esc(o.login_command)}</pre>`}</article>`).join('')}</section>`;
}
async function loadAuthentication(){const host=doctorHost,key=doctorContext(host);try{const v=await api('/authentication/'+encodeURIComponent(host)+'?force=true');if(doctorContext(host)===key)authenticationResults.set(host,{key,observations:v.authentication});}catch(e){banner('Authentication check unavailable: '+e.message);}finally{if(sel.split(':')[0]==='settings')render();}}
let lastLaunchOrigin=null;
function reviewAuthentication(value){
 return new Promise((resolve,reject)=>{
  const previous=document.getElementById('authentication-confirmation');if(previous){const e=new Error('Finish or cancel the current authentication preview first');e.definitive=true;return reject(e);}
  let admitted=false,invalidated=false;const o=value.authentication,p=value.preview,dialog=document.createElement('dialog');dialog.id='authentication-confirmation';dialog.style.cssText='max-width:min(680px,calc(100vw - 32px));max-height:85vh;overflow:auto;background:var(--panel);color:var(--ink);border:1px solid var(--line);border-radius:8px';
  const signedIn=o.status==='signed_in',verdictTone=signedIn?'info':'bad',verdictMarker={signed_in:'✓',signed_out:'✕',missing:'✕'}[o.status]??'⚠';
  const promptText=value.operation?.startsWith('Resume ')?'No initial task is resent on Resume':p.final_prompt||'Idle conversation; no initial task';
  dialog.innerHTML=`<h2>Review authentication before launch</h2><p>${esc(value.operation??'Launch')}</p><p class="auth-verdict" data-authentication-verdict data-tone="${verdictTone}"><span aria-hidden="true" data-authentication-marker>${verdictMarker}</span> <strong>${esc(authenticationLabel(o.status))}</strong></p><p>${esc(value.error)}</p><p>Run this in a terminal, then launch (not run automatically):</p><div class="auth-login"><pre data-authentication-login style="white-space:pre-wrap;overflow-wrap:anywhere">${esc(o.login_command)}</pre><button class="b" type="button" data-authentication-copy>Copy</button></div><p class="muted" data-authentication-copy-status role="status"></p><p data-authentication-error role="status"></p><div class="actions">${value.confirmation_id?`<button class="b${signedIn?' primary':''}" data-authentication-anyway>Launch anyway</button>`:''}<button class="b" data-authentication-read hidden>Check outcome</button><button class="b" data-authentication-cancel>Cancel</button></div><details data-authentication-details><summary>Details</summary><dl class="kv"><dt>Host / target</dt><dd>${esc(o.host)} · ${esc(targetLabel(o.target))}</dd><dt>CLI / model</dt><dd>${esc(p.cli)} / ${esc(p.model??'CLI default')}</dd><dt>Checkout</dt><dd>${esc(p.cwd)}</dd><dt>Method / age</dt><dd>${esc(o.method)} · ${observationTime(o.observed_ms)}</dd><dt>Probe context</dt><dd>${esc(o.context)}</dd></dl><pre data-authentication-prompt style="white-space:pre-wrap;overflow-wrap:anywhere">${esc(promptText)}</pre></details>`;
  const active=document.activeElement,opener=active&&active!==document.body&&active!==$('detail')?active:null,launchId=opener?opener.closest?.('[data-launch]')?.dataset.launch:lastLaunchOrigin;
  $('shell').append(dialog);dialog.showModal();const copyButton=dialog.querySelector('[data-authentication-copy]');copyButton.focus();
  // The opener may be re-rendered away while the dialog is open: fall back to that workstream's launch button, then the detail pane (tabindex only while it holds focus). Restored once; render() keeps it there.
  const restoreFocus=()=>{let target=opener?.isConnected?opener:launchButton(launchId);if(launchId&&lastLaunchOrigin===launchId)lastLaunchOrigin=null;if(!target){target=$('detail');if(target){target.setAttribute('tabindex','-1');target.focus();if(document.activeElement===target)target.addEventListener('blur',()=>target.removeAttribute('tabindex'),{once:true});else target.removeAttribute('tabindex');return;}}target?.focus?.();};
  const close=()=>{invalidated=true;if(cancelAuthenticationPreview===invalidate)cancelAuthenticationPreview=null;dialog.close();dialog.remove();restoreFocus();};
  const copyStatus=dialog.querySelector('[data-authentication-copy-status]');
  copyButton.onclick=async()=>{let ok=false;copyStatus.textContent='';
   try{await navigator.clipboard.writeText(o.login_command);ok=true;}catch{
    const t=document.createElement('textarea');t.value=o.login_command;t.setAttribute('aria-hidden','true');t.tabIndex=-1;t.style.cssText='position:fixed;top:0;left:0;opacity:0;pointer-events:none';
    try{dialog.append(t);t.select();ok=document.execCommand('copy');}catch{}finally{t.remove();}
   }
   copyButton.focus();
   copyStatus.textContent=ok?'Copied the login command.':'Copy failed. Select the command above and copy it yourself.';};
  const fail=message=>{close();const e=new Error(message);e.definitive=true;reject(e);};
  const invalidate=()=>{if(!admitted)fail('Launch draft changed; review a new source preview before confirming. Nothing launched');};
  cancelAuthenticationPreview=invalidate;
  dialog.querySelector('[data-authentication-cancel]').onclick=()=>fail('Launch canceled before confirmation; inspect any unknown outcome before trying again');
  dialog.oncancel=e=>{e.preventDefault();if(admitted){close();const error=new Error('Launch outcome remains unknown. Check the original accepted request or Runs before any new launch');error.mutationOutcome='unknown';reject(error);}else fail('Launch canceled; nothing will be automatically repeated');};
  const settle=result=>{if(result?.ok){close();resolve(result);}else fail(result?.error??'Launch was refused; preview again');};
  const read=dialog.querySelector('[data-authentication-read]');
  read.onclick=async()=>{try{const status=await api('/authentication/confirm/'+encodeURIComponent(value.confirmation_id));if(status.result)settle(status.result);else dialog.querySelector('[data-authentication-error]').textContent='Outcome remains unknown. Inspect the original accepted request or Runs. Nothing will be repeated.';}catch(e){dialog.querySelector('[data-authentication-error]').textContent=e.message;}};
  const confirm=dialog.querySelector('[data-authentication-anyway]');
  if(confirm)confirm.onclick=async()=>{
   if(admitted||invalidated||!dialog.isConnected)return;
   if(!mutationsAvailable()){dialog.querySelector('[data-authentication-error]').textContent=connectionReason();return;}
   admitted=true;confirm.disabled=true;dialog.querySelector('[data-authentication-cancel]').hidden=true;
   try{settle(await api('/authentication/confirm',{method:'POST',body:JSON.stringify({confirmation_id:value.confirmation_id})}));}
   catch(e){if(e.definitive)return fail(e.message);read.hidden=false;dialog.querySelector('[data-authentication-error]').textContent='Launch outcome unknown. Check outcome reads only; no launch will be resent. '+e.message;}
  };
  applyConnectionControls();
 });
}

let doctorHost='local';
const doctorResults=new Map(),doctorLoading=new Map(),doctorErrors=new Map();
const DOCTOR_OUTCOMES={pass:['✓','Pass',''],fail:['!','Fail','perr'],warn:['△','Warn','warn'],unable_to_determine:['?','Unable to determine','muted']};
function doctorTarget(host) {return D.settings?.resolved_targets&&Object.hasOwn(D.settings.resolved_targets,host)?D.settings.resolved_targets[host]:D.hosts.find(h=>h.id===host)?.herdr_target;}
function doctorContext(host) {return JSON.stringify([D.settings?.revision,D.settings?.active_restart,doctorTarget(host),D.hosts.find(h=>h.id===host)?.target]);}
function validateDiagnostics(value) {
 if(!value||!Array.isArray(value.checks)||value.checks.length>64||!Number.isFinite(value.observed_ms)||!value.totals)throw Error('Diagnostic reply is incomplete. Re-check explicitly.');
 const totals={pass:0,fail:0,warn:0,unable_to_determine:0};
 for(const c of value.checks){if(!Object.hasOwn(DOCTOR_OUTCOMES,c.outcome)||typeof c.check!=='string'||typeof c.host!=='string'||typeof c.context!=='string'||typeof c.method!=='string'||typeof c.detail!=='string'||!Number.isFinite(c.observed_ms)||!Object.hasOwn(c,'target')||(c.remedy!==null&&typeof c.remedy!=='string')||(c.guidance!=null&&typeof c.guidance!=='string'))throw Error('Diagnostic observation is incomplete.');totals[c.outcome]++;}
 for(const key of Object.keys(totals))if(value.totals[key]!==totals[key])throw Error('Diagnostic totals do not match the observations.');
 return value;
}
async function loadDiagnostics() {
 const host=doctorHost,key=doctorContext(host);if(doctorLoading.get(host)===key)return;
 doctorLoading.set(host,key);doctorErrors.delete(host);render();
 try {const result=await api('/diagnostics/'+encodeURIComponent(host));const report=validateDiagnostics(result.diagnostics);
  if(doctorContext(host)!==key)return;
  if(report.checks.some(c=>c.host!==host||(c.target&&!sameSettingsTarget(c.target,doctorTarget(host)))))throw Error('Diagnostic host or target does not match the selected route.');
  doctorResults.set(host,{key,report});
 }catch(error){if(doctorContext(host)===key)doctorErrors.set(host,{key,message:error.message});}
 finally{if(doctorLoading.get(host)===key)doctorLoading.delete(host);if(sel.split(':')[0]==='settings')render();}
}
function doctorPanel() {
 if(!D.hosts.some(h=>h.id===doctorHost))doctorHost='local';
 const host=doctorHost,key=doctorContext(host),cached=doctorResults.get(host),report=cached?.key===key?cached.report:null,error=doctorErrors.get(host),busy=doctorLoading.get(host)===key;
 const totals=report?.totals;
 return `<section data-doctor-panel style="min-width:0;overflow-wrap:anywhere"><h3>Diagnostics</h3><p>Read-only checks for the selected execution host. No setup or authentication changes are made.</p><label>Execution host<select data-doctor-host>${D.hosts.map(h=>`<option value="${esc(h.id)}" ${h.id===host?'selected':''}>${esc(h.local?'Local':h.id)}</option>`).join('')}</select></label><p data-doctor-target class="mono">${esc(targetLabel(doctorTarget(host)))}</p><button class="b" data-doctor-check ${busy?'disabled':''}>${busy?'Checking…':report?'Re-check':'Run checks'}</button>${error?.key===key?`<p class="perr" role="status">${esc(error.message)}. Previous results are last-known only.</p>`:''}${cached&&cached.key!==key?'<p class="warn">Host or execution context changed. Previous observations do not apply; run checks again.</p>':''}${!report?'':`<p data-doctor-age>Observed ${observationTime(report.observed_ms)}. These are last-known observations, not proof of current agent attachment.</p><p data-doctor-totals>Pass: ${totals.pass} · Fail: ${totals.fail} · Warn: ${totals.warn} · Unable to determine: ${totals.unable_to_determine}</p>${report.checks.map(c=>{const [icon,label,style]=DOCTOR_OUTCOMES[c.outcome];return `<article class="card" data-doctor-check-name="${esc(c.check)}" data-doctor-outcome="${esc(c.outcome)}"><h4><span class="${style}">${icon} ${label}</span> · ${esc(c.check)}</h4><p>${esc(c.detail)}</p><dl class="kv"><dt>Host / context</dt><dd>${esc(c.host)} · ${esc(c.context)}</dd><dt>Resolved target</dt><dd class="mono">${esc(targetLabel(c.target))}</dd><dt>Method</dt><dd>${esc(c.method)}</dd><dt>Observed</dt><dd>${observationTime(c.observed_ms)}</dd></dl>${c.guidance?`<p data-doctor-guidance>${esc(c.guidance)}</p>`:''}${c.remedy?`<p>Command for this host (not run automatically):</p><pre style="white-space:pre-wrap;overflow-wrap:anywhere" data-doctor-remedy>${esc(c.remedy)}</pre>`:''}</article>`;}).join('')}`}${host!=='local'?'<p class="muted">Remote CLI diagnostics cover Claude only. Codex and OpenCode are not supported on this host.</p>':''}<p class="muted">CLI: <code>drover doctor --socket &lt;hub-socket&gt;</code>. Authentication and launch policy checks are separate.</p></section>`;
}
function settingsPanel() {
 if(!D.settings)return '<p>Loading settings…</p>';
 const s=settingsEditing??=structuredClone(D.settings),c=s.stored,e=s.effective;
 const choice=(key,value,options)=>`<select data-key="settings:${esc(key)}" data-default="${esc(value)}">${options.map(([v,n])=>`<option value="${v}">${n}</option>`).join('')}</select>`;
 const hosts=Object.keys(e.hosts).map(id=>{const h=e.hosts[id],flag=s.overrides['host:'+id];return `<fieldset class="card" data-settings-host="${esc(id)}"><legend>${esc(id)}</legend>${settingsInput('host:'+id+':target','SSH target',h.target,flag)}${settingsTarget('host:'+id,h.herdr_target??s.resolved_targets[id])}<p class="muted">Resolved target: ${esc(targetLabel(s.resolved_targets[id]))}</p>${flag?'<p class="muted">Supplied by --host; remove the startup flag to remove this host.</p>':`<label>Keep host${choice('host:'+id+':keep','yes',[['yes','Keep'],['no','Remove from new execution routes']])}</label>`}</fieldset>`;}).join('');
 return `<h2>Settings</h2><p>Hosts and defaults apply to new launches. Existing runs retain their recorded settings and target.</p>${D.settings.revision!==s.revision?'<p class="perr">Settings changed elsewhere. Reload before saving.</p>':''}<button class="b" data-reload-settings>Reload settings</button><form data-settings-form data-revision="${s.revision}"><h3>Launch defaults</h3><div class="card">${settingsInput('default-host','Host',e.defaults.host)}${settingsInput('default-cli','CLI (claude, codex or opencode)',e.defaults.cli)}${kindSelect('settings:default-kind',e.defaults.agent_kind)}${settingsInput('default-model','Model (empty uses CLI default)',e.defaults.model??'')}${settingsInput('default-instructions','Instructions for tasks',e.defaults.instructions,'',true)}</div><h3>Local target</h3><div class="card">${settingsTarget('local',e.local_target_selected?e.local_target:(e.local_target??s.resolved_targets.local),s.active_restart.herdr_session)}<p class="muted">Running endpoint: ${esc(targetLabel(s.resolved_targets.local))}. A target must match the running endpoint. Unsupported or changed targets refuse launch/control; there is no fallback.</p></div><h3>Remote hosts</h3>${hosts}<fieldset class="card"><legend>Add host</legend>${settingsInput('new-host-id','Name (lowercase letters, digits, hyphen or underscore)','')}${settingsInput('new-host-target','SSH target','')}${settingsTarget('new-host',null)}</fieldset><h3>Restart settings</h3><p>${s.pending_restart?'Changes pending restart.':'No restart changes pending.'} Saving does not restart the hub or any agent.</p><div class="card">${['listen','herdr_bin','herdr_session','ssh_bin','remote_drover','spoke_socket'].map(key=>settingsInput('restart:'+key,key.replaceAll('_',' '),e.restart[key]??'',s.overrides[key]??'')).join('')}<p class="muted">Active now: ${esc(JSON.stringify(s.active_restart))}</p></div><h3>State directory</h3><p class="mono">Current: ${esc(s.state_dir)}</p>${settingsInput('restart:state_dir','Migration destination (optional)',e.restart.state_dir??'',s.overrides.state_dir??'')}<p class="muted">${esc(s.state_directory_guidance)}</p>${serviceView?.installed?'<p class="warn">For this service-managed state, finish and exit active agents, then stop and uninstall the old service before copying. Reinstall explicitly for the destination after migration; copied service metadata never redirects the original installation.</p>':''}<h3>Auto-close preferences</h3><p>Projects default to Off. Workstreams inherit unless overridden. Exit requires verified eligibility; this preference never archives work.</p>${D.projects.filter(p=>!p.archive).map(p=>`<div class="card"><label>${esc(p.name)}${choice('auto-project:'+p.id,String(c.project_auto_close[p.id]??false),[['false','Off'],['true','On']])}</label>${D.workstreams.filter(w=>w.project_id===p.id&&!w.archive).map(w=>`<label>${esc(w.name)}${choice('auto-workstream:'+w.id,c.workstream_auto_close[w.id]===undefined?'inherit':String(c.workstream_auto_close[w.id]),[['inherit','Inherit project'],['false','Off'],['true','On']])}</label>`).join('')}</div>`).join('')}<button class="b primary">Save settings</button></form>${servicePanel()}${doctorPanel()}${authenticationPanel()}<h3>Signed-in browsers</h3><p>Sign out every browser, this one included, and cancel unused sign-in links. The login token does not change.</p><button class="b" data-sign-out="/logout-all">Sign out everywhere</button>`;
}
async function saveSettingsForm(f) {
 const s=settingsEditing;if(!s)return;
 const read=key=>f.querySelector(`[data-key="${CSS.escape('settings:'+key)}"]`).value;
 const c=structuredClone(s.stored);
 c.defaults={host:read('default-host'),cli:read('default-cli'),agent_kind:read('default-kind'),model:read('default-model')||null,instructions:read('default-instructions')};
 const target=key=>read(key+':backend')==='auto'?null:({backend:read(key+':backend'),session:read(key+':session'),socket:read(key+':socket')||null,machine:read(key+':machine')||null});
 const local=target('local');
 // Do not materialize implicit observed targets merely by saving unrelated fields.
 const initialLocal=s.effective.local_target_selected?s.effective.local_target:(s.effective.local_target??s.resolved_targets.local??null);
 if(!sameSettingsTarget(local,initialLocal)){c.local_target=local;c.local_target_selected=true;}
 for(const id of Object.keys(s.effective.hosts)) {
  const h=s.effective.hosts[id],flag=s.overrides['host:'+id],t=target('host:'+id);
  if(!flag&&read('host:'+id+':keep')==='no'){delete c.hosts[id];continue;}
  const oldTarget=h.herdr_target??s.resolved_targets[id],changed=!sameSettingsTarget(t,oldTarget);
  if(c.hosts[id]||!flag||changed){c.hosts[id]={target:flag?(c.hosts[id]?.target??h.target):read('host:'+id+':target'),herdr_target:changed?t:(c.hosts[id]?.herdr_target??null)};}
 }
 const id=read('new-host-id');if(id){if(s.effective.hosts[id])return banner('Host name already exists. Edit it above.');c.hosts[id]={target:read('new-host-target'),herdr_target:target('new-host')};}
 for(const key of ['listen','herdr_bin','herdr_session','ssh_bin','remote_drover','spoke_socket','state_dir'])if(!s.overrides[key])c.restart[key]=read('restart:'+key)||null;
 // Archived scopes are not listed; their stored preference is kept as is.
 const keep=(map,scopes)=>Object.fromEntries(Object.entries(map??{}).filter(([id])=>scopes.some(x=>x.id===id&&(x.archive||scopeIsArchived(x.id)))));
 c.project_auto_close=keep(c.project_auto_close,D.projects);c.workstream_auto_close=keep(c.workstream_auto_close,D.workstreams);
 for(const p of D.projects.filter(p=>!p.archive))c.project_auto_close[p.id]=read('auto-project:'+p.id)==='true';
 for(const w of D.workstreams.filter(w=>!w.archive&&!scopeIsArchived(w.id))){const v=read('auto-workstream:'+w.id);if(v!=='inherit')c.workstream_auto_close[w.id]=v==='true';}
 return act(async()=>{await post('/settings',{revision:s.revision,config:c});settingsEditing=null;for(const key of Object.keys(drafts))if(key.startsWith('settings:'))delete drafts[key];},'Settings refused','settings');
}
